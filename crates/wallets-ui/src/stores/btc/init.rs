//! High-level Dual Bitcoin L1 wallet orchestration, Esplora anti-correlation gating,
//! session-generation guards, NIP-BC signing dispatch (LocalKey / NIP-55 / WatchOnly PSBT),
//! BIP-321 & BIP-352 input parsing, RBF fee bumping, and `BtcOnChainPort` backend helpers.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{LazyLock, Mutex as StdMutex};

use base64::engine::general_purpose::STANDARD as BASE64_STD;
use base64::Engine;
use dioxus::prelude::*;
use nostrblue_core::lifecycle::{BtcFeeTiers, BtcOnChainSendOutcome, BtcOnChainSendPreview};
use nostrblue_core::stores::signer::{self, PsbtSigningCapability};
use nostrblue_core::stores::ui::settings_store::{
    self, AppSettingsStoreExt, OnchainBtcWalletMode, PaymentPreferences, SETTINGS,
};
use nostrblue_protocol::nips::nip_bc::parse_silent_payment_address;
use nostrblue_protocol::spark_uri::is_valid_mainnet_btc_address;
use nostrblue_protocol::wallet_uri::{parse_btc_decimal_to_sats, strip_ascii_prefix_ci};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::signals::{
    project_snapshot_granular, reset_btc_signals, BtcTxView, BtcOnChainStoreStateStoreExt,
    BTC_ONCHAIN_WALLET, CAP_EXTERNAL_NIP55, CAP_LOCAL_KEY, CAP_WATCH_ONLY,
};
use super::worker::{
    call_btc_engine, shutdown_sync, WireBroadcastOutcome, WireBtcUtxo, WireBtcWorkerRequest,
    WireBtcWorkerResponse, WireFeeRateEstimates, WireLegacyMnemonicSweepResult,
    WireSendPlanPreview, WireSendRecipient, WireWalletMode, WireWorkerStateSnapshot,
};
use crate::stores::{auth_store, onboarding};

const DEFAULT_PUBLIC_ESPLORA_ENDPOINTS: &[&str] = &[
    "https://mempool.space/api",
    "https://blockstream.info/api",
];

/// Metadata stored in memory for unconfirmed outgoing RBF transactions so the user
/// can bump fees seamlessly on both Native and Web Worker backends.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct PendingRbfTxMeta {
    raw_hex: String,
    inputs: Vec<WireBtcUtxo>,
    wallet_mode: WireWalletMode,
    change_output_index: Option<usize>,
    change_index: Option<u32>,
    #[serde(default)]
    uses_silent_payment: bool,
}

#[derive(Clone, Debug)]
struct CachedPortPreview {
    mode: OnchainBtcWalletMode,
    outputs: Vec<(String, u64)>,
    preview: WireSendPlanPreview,
}

#[derive(Default)]
struct BtcSessionRuntimeCaches {
    local_txs: Vec<BtcTxView>,
    rbf_meta: HashMap<String, PendingRbfTxMeta>,
    port_previews: Vec<CachedPortPreview>,
}

static RUNTIME_CACHES: LazyLock<StdMutex<BtcSessionRuntimeCaches>> =
    LazyLock::new(|| StdMutex::new(BtcSessionRuntimeCaches::default()));

/// Structured result of broadcasting a Bitcoin L1 transaction (standard send, sweep, PSBT, or RBF).
#[derive(Clone, Debug, PartialEq)]
pub struct BtcBroadcastSummary {
    pub txid: String,
    pub ambiguous: bool,
    pub ambiguous_reason: Option<String>,
    pub fee_sats: u64,
    pub vbytes: usize,
    pub effective_fee_rate: f64,
    pub recipient_total_sats: u64,
    pub uses_silent_payment: bool,
}

/// Classification of a parsed Bitcoin on-chain send input (standard address, BIP-352 Silent
/// Payment `sp1…`, or BIP-321 `bitcoin:` URI with optional `amount=` & `sp=`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedBtcOnchainTarget {
    /// Target address passed into the wallet engine (`bc1q…`, `bc1p…`, `1…`, `3…`, or `sp1…`).
    pub address: String,
    /// Optional amount in satoshis decoded losslessly from `amount=` in a BIP-321 URI.
    pub amount_sats: Option<u64>,
    pub label: Option<String>,
    pub message: Option<String>,
    pub is_silent_payment: bool,
    pub from_bip321_uri: bool,
}

fn btc_seed_fingerprint_8hex(mnemonic: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"nostrblue-btc-seed-fp-v1:");
    hasher.update(mnemonic.trim().as_bytes());
    let digest = hasher.finalize();
    hex::encode(&digest[..4])
}

fn funding_storage_key(pubkey_hex: &str, mnemonic: &str) -> String {
    let pk = pubkey_hex.trim().to_ascii_lowercase();
    let fp = btc_seed_fingerprint_8hex(mnemonic);
    format!("btc_wallet_{pk}_{fp}")
}

fn nipbc_fallback_storage_key(pubkey_hex: &str) -> String {
    let pk = pubkey_hex.trim().to_ascii_lowercase();
    format!("btc_nipbc_{pk}")
}

pub(crate) fn active_pubkey_hex() -> Option<String> {
    if dioxus::core::Runtime::try_current().is_some() {
        auth_store::AUTH_STATE
            .peek()
            .pubkey
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
    } else {
        auth_store::mirrored_pubkey()
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
    }
}

pub(crate) fn check_btc_session_matches(
    session_current: bool,
    active_pk: Option<&str>,
    expected_pk_hex: &str,
) -> Result<(), String> {
    if !session_current {
        return Err("Session changed; aborting Bitcoin L1 operation.".to_string());
    }
    let expected = expected_pk_hex.trim();
    if expected.is_empty()
        || !active_pk.is_some_and(|cur| cur.trim().eq_ignore_ascii_case(expected))
    {
        return Err("Active account changed; aborting Bitcoin L1 operation.".to_string());
    }
    Ok(())
}

fn ensure_btc_session_matches(session_gen: u64, expected_pk_hex: &str) -> Result<(), String> {
    let active_pk = active_pubkey_hex();
    check_btc_session_matches(
        auth_store::session_current(session_gen),
        active_pk.as_deref(),
        expected_pk_hex,
    )
}

fn signer_capability_str(cap: PsbtSigningCapability) -> &'static str {
    match cap {
        PsbtSigningCapability::LocalKey => CAP_LOCAL_KEY,
        PsbtSigningCapability::ExternalNip55 => CAP_EXTERNAL_NIP55,
        PsbtSigningCapability::WatchOnly => CAP_WATCH_ONLY,
    }
}

fn configured_custom_esplora_url() -> Option<String> {
    dioxus::core::Runtime::try_current()?;
    SETTINGS
        .resolve()
        .payments()
        .peek()
        .esplora_endpoint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Non-reactive check of whether the user has explicitly opted into self-custodial Bitcoin L1.
pub fn has_accepted_terms() -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    SETTINGS.resolve().payments().peek().accept_btc_onchain_terms
}

/// Reactive check of whether the user has opted into Bitcoin L1 (triggers re-render on change).
pub fn terms_accepted_reactive() -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    SETTINGS.resolve().payments().read().accept_btc_onchain_terms
}

/// Non-reactive peek of active On-Chain Bitcoin mode (defaults to `FundingKey` BIP-84 SegWit).
pub fn active_mode_peek() -> OnchainBtcWalletMode {
    if dioxus::core::Runtime::try_current().is_none() {
        return OnchainBtcWalletMode::FundingKey;
    }
    let st = BTC_ONCHAIN_WALLET.resolve();
    if *st.initialized().peek() {
        *st.mode().peek()
    } else {
        SETTINGS.resolve().payments().peek().onchain_btc_wallet_mode
    }
}

/// Returns `true` when the Bitcoin L1 wallet engine has been initialized in this session.
pub fn is_wallet_ready() -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    *BTC_ONCHAIN_WALLET.resolve().initialized().peek()
}

/// Accept self-custodial Bitcoin L1 terms (`settings.payments.accept_btc_onchain_terms = true`),
/// persist via NIP-78 payment preferences, and perform initial wallet setup & Esplora sync.
pub async fn accept_btc_onchain_terms() -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex().ok_or("Sign in to enable On-Chain Bitcoin Wallet.")?;

    let mut prefs = if dioxus::core::Runtime::try_current().is_some() {
        SETTINGS.resolve().payments().peek().clone()
    } else {
        PaymentPreferences::default()
    };
    prefs.accept_btc_onchain_terms = true;
    settings_store::update_payment_preferences(prefs).await;
    ensure_btc_session_matches(session_gen, &expected_pk)?;

    if dioxus::core::Runtime::try_current().is_some() {
        BTC_ONCHAIN_WALLET.resolve().terms_accepted().set(true);
    }

    init_and_sync_wallet().await
}

/// Switch active Bitcoin L1 sub-wallet mode (`FundingKey` SegWit default vs `NipBc` Taproot),
/// updating reactive UI state immediately and persisting to `settings.payments`.
pub async fn set_active_mode(mode: OnchainBtcWalletMode) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    if dioxus::core::Runtime::try_current().is_some() {
        BTC_ONCHAIN_WALLET.resolve().mode().set(mode);
    }
    let mut prefs = if dioxus::core::Runtime::try_current().is_some() {
        SETTINGS.resolve().payments().peek().clone()
    } else {
        PaymentPreferences::default()
    };
    if prefs.onchain_btc_wallet_mode != mode {
        prefs.onchain_btc_wallet_mode = mode;
        settings_store::update_payment_preferences(prefs).await;
    }
    if !auth_store::session_current(session_gen) {
        return Err("Session changed while updating Bitcoin L1 wallet mode.".to_string());
    }
    Ok(())
}

fn project_with_caches(
    snapshot: &WireWorkerStateSnapshot,
    fee_estimates: Option<&WireFeeRateEstimates>,
    explicit_spent_warning: Option<bool>,
    update_balance_cache: bool,
) {
    let cap = signer_capability_str(signer::psbt_signing_capability());
    let legacy_count = onboarding::load_legacy_btc_mnemonics().len();
    let (local_txs, rbf_txids) = {
        let caches = RUNTIME_CACHES.lock().unwrap_or_else(|e| e.into_inner());
        let txids: HashSet<String> = caches.rbf_meta.keys().cloned().collect();
        (caches.local_txs.clone(), txids)
    };
    project_snapshot_granular(
        snapshot,
        fee_estimates,
        cap,
        legacy_count,
        explicit_spent_warning,
        &local_txs,
        &rbf_txids,
        update_balance_cache,
    );
}

/// Initialize the Dual Bitcoin L1 engine (Funding Key BIP-84 SegWit + NIP-BC BIP-341 Taproot)
/// in-process (native) or inside the lazy `/btc-worker.js` sidecar (Web).
///
/// Performs ZERO Esplora network calls — call [`sync_wallet`] after terms opt-in to query Esplora.
pub async fn init_wallet_engine(allow_explicit_click_without_terms: bool) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex().ok_or("Sign in to use the On-Chain Bitcoin Wallet.")?;

    let pay_prefs = if dioxus::core::Runtime::try_current().is_some() {
        SETTINGS.resolve().payments().peek().clone()
    } else {
        PaymentPreferences::default()
    };
    if !pay_prefs.accept_btc_onchain_terms && !allow_explicit_click_without_terms {
        return Err(
            "Enable the On-Chain Bitcoin Wallet first before initializing or syncing Esplora."
                .to_string(),
        );
    }

    if dioxus::core::Runtime::try_current().is_some() {
        let st = BTC_ONCHAIN_WALLET.resolve();
        st.terms_accepted().set(pay_prefs.accept_btc_onchain_terms);
        st.mode().set(pay_prefs.onchain_btc_wallet_mode);
        st.last_error().set(None);
    }

    let custom_esplora_url = pay_prefs
        .esplora_endpoint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let mut latest_snapshot: Option<WireWorkerStateSnapshot> = None;

    // 1. Initialize Funding Key BIP-84 SegWit wallet if the unified Funding Key exists.
    if let Some(mnemonic) = onboarding::load_funds_mnemonic() {
        let storage_key = funding_storage_key(&expected_pk, &mnemonic);
        let resp = call_btc_engine(WireBtcWorkerRequest::InitFundingWallet {
            mnemonic: mnemonic.0.clone(),
            storage_key,
            custom_esplora_url: custom_esplora_url.clone(),
        })
        .await?;
        ensure_btc_session_matches(session_gen, &expected_pk)?;
        if let WireBtcWorkerResponse::State { snapshot, .. } = resp {
            latest_snapshot = Some(*snapshot);
        }
    }

    // 2. Initialize NIP-BC Taproot sub-wallet according to active Nostr signer capability.
    let cap = signer::psbt_signing_capability();
    let nipbc_sk_fallback = Some(nipbc_fallback_storage_key(&expected_pk));
    let nipbc_req = match cap {
        PsbtSigningCapability::LocalKey => {
            match signer::export_local_nostr_secret_key_for_nipbc() {
                Ok(secret_bytes) => {
                    let secret_hex = Zeroizing::new(hex::encode(secret_bytes.as_slice()));
                    WireBtcWorkerRequest::InitNipbcSigning {
                        nostr_secret_key_hex: (*secret_hex).clone(),
                        storage_key: nipbc_sk_fallback,
                        custom_esplora_url,
                    }
                }
                Err(_) => WireBtcWorkerRequest::InitNipbcWatchOnly {
                    nostr_pubkey_hex: expected_pk.clone(),
                    storage_key: nipbc_sk_fallback,
                    custom_esplora_url,
                },
            }
        }
        PsbtSigningCapability::ExternalNip55 | PsbtSigningCapability::WatchOnly => {
            WireBtcWorkerRequest::InitNipbcWatchOnly {
                nostr_pubkey_hex: expected_pk.clone(),
                storage_key: nipbc_sk_fallback,
                custom_esplora_url,
            }
        }
    };

    let nipbc_resp = call_btc_engine(nipbc_req).await?;
    ensure_btc_session_matches(session_gen, &expected_pk)?;
    if let WireBtcWorkerResponse::State { snapshot, .. } = nipbc_resp {
        latest_snapshot = Some(*snapshot);
    }

    if let Some(snapshot) = latest_snapshot {
        // Hydrate cached/local balances without overwriting cache until Esplora sync verifies them.
        project_with_caches(&snapshot, None, None, false);
    }
    Ok(())
}

/// Synchronize both Funding Key SegWit (gap-limit 20 external + change) and NIP-BC Taproot
/// UTXOs, fee estimates, and tip height from the configured Esplora endpoint.
///
/// Strictly refuses to query Esplora unless `settings.payments.accept_btc_onchain_terms == true`
/// (or invoked explicitly from a user click inside `BtcOnChainWorkspace` / `ZapModal`).
pub async fn sync_wallet() -> Result<(), String> {
    sync_wallet_inner(false).await
}

/// Initialize the engine (if not yet initialized) and perform a full Esplora sync.
pub async fn init_and_sync_wallet() -> Result<(), String> {
    sync_wallet_inner(false).await
}

async fn sync_wallet_inner(allow_explicit_click_without_terms: bool) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex().ok_or("Sign in to sync the On-Chain Bitcoin Wallet.")?;

    if !has_accepted_terms() && !allow_explicit_click_without_terms {
        return Err(
            "On-Chain Bitcoin Wallet terms must be accepted before syncing with Esplora."
                .to_string(),
        );
    }

    if !is_wallet_ready() {
        init_wallet_engine(allow_explicit_click_without_terms).await?;
        ensure_btc_session_matches(session_gen, &expected_pk)?;
    }

    if dioxus::core::Runtime::try_current().is_some() {
        let st = BTC_ONCHAIN_WALLET.resolve();
        st.syncing().set(true);
        st.last_error().set(None);
    }

    let custom_esplora_url = configured_custom_esplora_url();
    let res = call_btc_engine(WireBtcWorkerRequest::SyncWallet {
        wallet_mode: None,
        custom_esplora_url,
        gap_limit: None,
    })
    .await;

    ensure_btc_session_matches(session_gen, &expected_pk)?;

    match res {
        Ok(WireBtcWorkerResponse::State {
            snapshot,
            fee_estimates,
        }) => {
            // Reconcile local broadcast records: if an unconfirmed local tx is now confirmed in
            // vault.tx_history, drop its stale RBF entry.
            {
                let mut caches = RUNTIME_CACHES.lock().unwrap_or_else(|e| e.into_inner());
                let confirmed_txids: HashSet<String> = snapshot
                    .vault
                    .tx_history
                    .iter()
                    .filter(|t| t.confirmed)
                    .map(|t| t.txid.to_ascii_lowercase())
                    .collect();
                for txid in &confirmed_txids {
                    caches.rbf_meta.remove(txid);
                }
                for local in &mut caches.local_txs {
                    let norm = local.txid.to_ascii_lowercase();
                    if confirmed_txids.contains(&norm) {
                        local.confirmed = true;
                        local.is_rbf = false;
                        local.ambiguous = false;
                    }
                }
            }

            project_with_caches(&snapshot, fee_estimates.as_ref(), None, true);
            if dioxus::core::Runtime::try_current().is_some() {
                let st = BTC_ONCHAIN_WALLET.resolve();
                st.syncing().set(false);
                st.last_error().set(None);
            }
            Ok(())
        }
        Ok(other) => {
            let err = format!("Unexpected BTC sync response: {other:?}");
            if dioxus::core::Runtime::try_current().is_some() {
                let st = BTC_ONCHAIN_WALLET.resolve();
                st.syncing().set(false);
                st.last_error().set(Some(err.clone()));
            }
            Err(err)
        }
        Err(e) => {
            if dioxus::core::Runtime::try_current().is_some() {
                let st = BTC_ONCHAIN_WALLET.resolve();
                st.syncing().set(false);
                st.last_error().set(Some(e.clone()));
            }
            Err(e)
        }
    }
}

/// Fetch live Slow / Normal / Fast fee tiers (sat/vB) from the configured Esplora endpoint
/// using `platform::http::http_client()` (honoring Tor / SOCKS5h proxy and custom `.onion`
/// isolation — never failing over to clearnet when a custom endpoint is set!).
pub async fn fetch_live_fee_tiers() -> Result<BtcFeeTiers, String> {
    let session_gen = auth_store::session_generation();
    let custom = configured_custom_esplora_url();
    let endpoints: Vec<String> = match custom {
        Some(url) => {
            let lower = url.to_ascii_lowercase();
            if !lower.starts_with("https://") && !lower.starts_with("http://") {
                return Err("Custom Esplora URL must start with https:// or http://".to_string());
            }
            vec![url.trim_end_matches('/').to_string()]
        }
        None => DEFAULT_PUBLIC_ESPLORA_ENDPOINTS
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
    };

    let client = crate::platform::http::http_client()?;
    let mut last_err = "Failed to fetch Esplora fee estimates".to_string();
    for base in endpoints {
        let url = format!("{base}/fee-estimates");
        match client.get(&url).send().await {
            Ok(resp) if resp.status().is_success() => {
                if let Ok(text) = resp.text().await
                    && let Ok(map) = serde_json::from_str::<BTreeMap<String, f64>>(&text)
                {
                    let tiers = normalize_fee_estimates_map(&map);
                    if auth_store::session_current(session_gen)
                        && dioxus::core::Runtime::try_current().is_some()
                    {
                        BTC_ONCHAIN_WALLET.resolve().fee_tiers().set(tiers);
                    }
                    return Ok(tiers);
                }
            }
            Ok(resp) => {
                last_err = format!("Esplora fee-estimates HTTP {}", resp.status().as_u16());
            }
            Err(e) => {
                last_err = format!("Esplora fee-estimates request failed: {e}");
            }
        }
    }
    Err(last_err)
}

pub(crate) fn normalize_fee_estimates_map(map: &BTreeMap<String, f64>) -> BtcFeeTiers {
    let pick = |keys: &[&str], fallback: f64| -> f64 {
        for k in keys {
            if let Some(&v) = map.get(*k)
                && v.is_finite()
                && v >= 1.0
            {
                return v;
            }
        }
        fallback
    };
    let min_rate = pick(&["144", "504", "1008"], 1.0).max(1.0);
    let slow = pick(&["6", "12", "25"], min_rate).max(1.0);
    let normal = pick(&["3", "4", "6"], slow).max(slow);
    let fast = pick(&["1", "2", "3"], normal).max(normal);
    BtcFeeTiers {
        slow_sat_vb: slow,
        normal_sat_vb: normal,
        fast_sat_vb: fast,
    }
}

/// Rotate to the next unused BIP-84 Native SegWit v0 (`bc1q…`) receive address.
pub async fn allocate_next_funding_address() -> Result<(String, u32, Option<String>), String> {
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex().ok_or("Not authenticated")?;

    if !is_wallet_ready() {
        init_wallet_engine(true).await?;
        ensure_btc_session_matches(session_gen, &expected_pk)?;
    }

    let resp = call_btc_engine(WireBtcWorkerRequest::NextReceiveAddress { allocate: true }).await?;
    ensure_btc_session_matches(session_gen, &expected_pk)?;

    match resp {
        WireBtcWorkerResponse::Address {
            address,
            index,
            reuse_warning,
            snapshot,
        } => {
            let spent_warn = reuse_warning
                .as_deref()
                .is_some_and(|w| w.to_ascii_lowercase().contains("spent"));
            project_with_caches(&snapshot, None, Some(spent_warn), false);
            let next_addr = snapshot
                .funding_receive_address
                .unwrap_or(address);
            let next_idx = snapshot
                .vault
                .funding_address_book
                .peek_fresh_receive_index()
                .max(index);
            Ok((next_addr, next_idx, reuse_warning))
        }
        other => Err(format!("Unexpected address rotation response: {other:?}")),
    }
}

/// Build an exact-`vsize()` pre-send preview (supporting standard addresses + BIP-352 Silent
/// Payments `sp1…`) for the mandatory Pre-Send Review Modal and `FEE_ABOVE_PREVIEW` guard.
pub async fn preview_send(
    mode: OnchainBtcWalletMode,
    recipients: Vec<(String, u64)>,
    fee_rate_sat_vb: f64,
    enable_rbf: bool,
) -> Result<WireSendPlanPreview, String> {
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex().ok_or("Sign in to build a Bitcoin L1 transaction.")?;

    if !is_wallet_ready() {
        sync_wallet_inner(true).await?;
        ensure_btc_session_matches(session_gen, &expected_pk)?;
    }

    let wire_recipients: Vec<WireSendRecipient> = recipients
        .into_iter()
        .map(|(address, amount_sats)| WireSendRecipient {
            address,
            amount_sats,
        })
        .collect();

    let resp = call_btc_engine(WireBtcWorkerRequest::PreviewSend {
        wallet_mode: mode.into(),
        recipients: wire_recipients,
        fee_rate_sat_vb,
        enable_rbf,
    })
    .await?;
    ensure_btc_session_matches(session_gen, &expected_pk)?;

    match resp {
        WireBtcWorkerResponse::Preview { preview } => Ok(*preview),
        other => Err(format!("Unexpected send preview response: {other:?}")),
    }
}

/// Build an unsigned BIP-174 PSBT preview for watch-only / external signer workflows.
pub async fn build_unsigned_psbt(
    mode: OnchainBtcWalletMode,
    recipients: Vec<(String, u64)>,
    fee_rate_sat_vb: f64,
    enable_rbf: bool,
) -> Result<WireSendPlanPreview, String> {
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex().ok_or("Sign in to build an unsigned PSBT.")?;

    if !is_wallet_ready() {
        sync_wallet_inner(true).await?;
        ensure_btc_session_matches(session_gen, &expected_pk)?;
    }

    let wire_recipients: Vec<WireSendRecipient> = recipients
        .into_iter()
        .map(|(address, amount_sats)| WireSendRecipient {
            address,
            amount_sats,
        })
        .collect();

    let resp = call_btc_engine(WireBtcWorkerRequest::BuildUnsignedPsbt {
        wallet_mode: mode.into(),
        recipients: wire_recipients,
        fee_rate_sat_vb,
        enable_rbf,
    })
    .await?;
    ensure_btc_session_matches(session_gen, &expected_pk)?;

    match resp {
        WireBtcWorkerResponse::Preview { preview } => Ok(*preview),
        other => Err(format!("Unexpected PSBT build response: {other:?}")),
    }
}

/// Convert a Base64-encoded BIP-174 PSBT into lowercase Hex for signers expecting hex input.
pub fn psbt_base64_to_hex(psbt_base64: &str) -> Result<String, String> {
    let raw = BASE64_STD
        .decode(psbt_base64.trim().as_bytes())
        .map_err(|e| format!("Invalid Base64 PSBT: {e}"))?;
    Ok(hex::encode(raw))
}

/// Enforce `FEE_ABOVE_PREVIEW` before signing/broadcasting any transaction.
pub fn verify_fee_within_approved_preview(
    actual_fee_sats: u64,
    approved_max_fee_sats: Option<u64>,
) -> Result<(), String> {
    if let Some(max_fee) = approved_max_fee_sats
        && actual_fee_sats > max_fee
    {
        return Err(format!(
            "FEE_ABOVE_PREVIEW: fee {actual_fee_sats} sats exceeds approved preview {max_fee} sats"
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn record_runtime_broadcast(
    preview: Option<&WireSendPlanPreview>,
    mode: OnchainBtcWalletMode,
    txid: &str,
    raw_hex: &str,
    recipient_total_sats: u64,
    fee_sats: u64,
    ambiguous: bool,
    is_self: bool,
) {
    let norm_txid = txid.trim().to_ascii_lowercase();
    let is_rbf = preview.is_some_and(|p| p.is_rbf_enabled);
    let mut caches = RUNTIME_CACHES.lock().unwrap_or_else(|e| e.into_inner());
    caches
        .local_txs
        .retain(|t| !(t.mode == mode && t.txid.eq_ignore_ascii_case(&norm_txid)));
    caches.local_txs.push(BtcTxView {
        txid: norm_txid.clone(),
        mode,
        direction: if is_self {
            "self_transfer".to_string()
        } else {
            "outgoing".to_string()
        },
        amount_sats: recipient_total_sats,
        fee_sats,
        confirmed: false,
        block_height: None,
        timestamp: Some(crate::platform::timestamp::now_secs()),
        is_rbf,
        ambiguous,
    });
    if let Some(p) = preview
        && p.is_rbf_enabled
        && !raw_hex.is_empty()
    {
        let change_output_index = p
            .change_address
            .as_ref()
            .map(|_| p.resolved_outputs.len());
        caches.rbf_meta.insert(
            norm_txid,
            PendingRbfTxMeta {
                raw_hex: raw_hex.to_string(),
                inputs: p.selected_inputs.clone(),
                wallet_mode: p.wallet_mode,
                change_output_index,
                change_index: p.change_index,
                uses_silent_payment: p.uses_silent_payment,
            },
        );
    }
}

/// Sign and broadcast an approved [`WireSendPlanPreview`], routing NIP-BC spends through
/// LocalKey, External NIP-55 PSBT signing, or WatchOnly export error cleanly.
pub async fn sign_and_broadcast_preview(
    preview: WireSendPlanPreview,
    approved_max_fee_sats: Option<u64>,
) -> Result<BtcBroadcastSummary, String> {
    sign_and_broadcast_preview_inner(preview, approved_max_fee_sats, None).await
}

async fn sign_and_broadcast_preview_inner(
    preview: WireSendPlanPreview,
    approved_max_fee_sats: Option<u64>,
    replaces_txid: Option<String>,
) -> Result<BtcBroadcastSummary, String> {
    verify_fee_within_approved_preview(preview.fee_sats, approved_max_fee_sats)?;
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex().ok_or("Sign in to broadcast a Bitcoin transaction.")?;
    let custom_esplora_url = configured_custom_esplora_url();
    let max_fee = Some(approved_max_fee_sats.unwrap_or(preview.fee_sats));

    let resp = match preview.wallet_mode {
        WireWalletMode::FundingKeySegwit => {
            call_btc_engine(WireBtcWorkerRequest::SignAndBroadcast {
                preview: Box::new(preview.clone()),
                custom_esplora_url,
                max_fee_sats: max_fee,
                max_fee_rate_sat_vb: None,
                replaces_txid,
            })
            .await?
        }
        WireWalletMode::NipBcTaproot => match signer::psbt_signing_capability() {
            PsbtSigningCapability::LocalKey => {
                call_btc_engine(WireBtcWorkerRequest::SignAndBroadcast {
                    preview: Box::new(preview.clone()),
                    custom_esplora_url,
                    max_fee_sats: max_fee,
                    max_fee_rate_sat_vb: None,
                    replaces_txid,
                })
                .await?
            }
            PsbtSigningCapability::ExternalNip55 => {
                let signed_psbt =
                    signer::sign_psbt_via_external_signer(&preview.unsigned_psbt_base64).await?;
                ensure_btc_session_matches(session_gen, &expected_pk)?;
                call_btc_engine(WireBtcWorkerRequest::FinalizeAndBroadcastPsbt {
                    psbt_input: signed_psbt,
                    sign_locally: false,
                    expected_unsigned_psbt: Some(preview.unsigned_psbt_base64.clone()),
                    replaces_txid,
                    custom_esplora_url,
                    max_fee_sats: max_fee,
                    max_fee_rate_sat_vb: None,
                })
                .await?
            }
            PsbtSigningCapability::WatchOnly => {
                return Err(
                    "Active Nostr signer is watch-only for NIP-BC Taproot. Export the unsigned PSBT, sign it externally, and paste the signed PSBT to broadcast."
                        .to_string(),
                );
            }
        },
    };
    ensure_btc_session_matches(session_gen, &expected_pk)?;

    match resp {
        WireBtcWorkerResponse::BroadcastResult {
            signed,
            outcome,
            snapshot,
        } => {
            let (ambiguous, ambiguous_reason) = match outcome {
                WireBroadcastOutcome::ConfirmedBroadcast { .. } => (false, None),
                WireBroadcastOutcome::Ambiguous { reason, .. } => (true, Some(reason)),
            };
            record_runtime_broadcast(
                Some(&preview),
                preview.wallet_mode.into(),
                &signed.txid,
                &signed.raw_hex,
                preview.recipient_total_sats,
                signed.fee_sats,
                ambiguous,
                false,
            );
            project_with_caches(&snapshot, None, None, true);
            Ok(BtcBroadcastSummary {
                txid: signed.txid,
                ambiguous,
                ambiguous_reason,
                fee_sats: signed.fee_sats,
                vbytes: signed.vbytes,
                effective_fee_rate: signed.effective_fee_rate,
                recipient_total_sats: preview.recipient_total_sats,
                uses_silent_payment: preview.uses_silent_payment,
            })
        }
        other => Err(format!("Unexpected broadcast response: {other:?}")),
    }
}

/// Import a signed BIP-174 PSBT (Base64 or Hex), run zero-trust verification + finalization,
/// and broadcast to the configured Esplora endpoint.
pub async fn import_and_broadcast_signed_psbt(
    psbt_input: String,
    sign_locally: bool,
    max_fee_sats: Option<u64>,
) -> Result<BtcBroadcastSummary, String> {
    let trimmed = psbt_input.trim().to_string();
    if trimmed.is_empty() {
        return Err("Paste a signed BIP-174 PSBT (Base64 or Hex) first.".to_string());
    }
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex().ok_or("Sign in to broadcast a signed PSBT.")?;

    if !is_wallet_ready() {
        init_wallet_engine(true).await?;
        ensure_btc_session_matches(session_gen, &expected_pk)?;
    }

    let custom_esplora_url = configured_custom_esplora_url();
    let resp = call_btc_engine(WireBtcWorkerRequest::FinalizeAndBroadcastPsbt {
        psbt_input: trimmed,
        sign_locally,
        expected_unsigned_psbt: None,
        replaces_txid: None,
        custom_esplora_url,
        max_fee_sats,
        max_fee_rate_sat_vb: None,
    })
    .await?;
    ensure_btc_session_matches(session_gen, &expected_pk)?;

    match resp {
        WireBtcWorkerResponse::BroadcastResult {
            signed,
            outcome,
            snapshot,
        } => {
            let (ambiguous, ambiguous_reason) = match outcome {
                WireBroadcastOutcome::ConfirmedBroadcast { .. } => (false, None),
                WireBroadcastOutcome::Ambiguous { reason, .. } => (true, Some(reason)),
            };
            record_runtime_broadcast(
                None,
                active_mode_peek(),
                &signed.txid,
                &signed.raw_hex,
                0,
                signed.fee_sats,
                ambiguous,
                false,
            );
            project_with_caches(&snapshot, None, None, true);
            Ok(BtcBroadcastSummary {
                txid: signed.txid,
                ambiguous,
                ambiguous_reason,
                fee_sats: signed.fee_sats,
                vbytes: signed.vbytes,
                effective_fee_rate: signed.effective_fee_rate,
                recipient_total_sats: 0,
                uses_silent_payment: false,
            })
        }
        other => Err(format!("Unexpected PSBT broadcast response: {other:?}")),
    }
}

/// Build a 1-click sweep preview draining all spendable NIP-BC Taproot UTXOs into a fresh
/// Funding Key BIP-84 Native SegWit (`bc1q…`) receive address.
pub async fn preview_sweep_nipbc_to_funding(
    fee_rate_sat_vb: f64,
) -> Result<WireSendPlanPreview, String> {
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex().ok_or("Sign in to sweep NIP-BC Taproot funds.")?;

    if !is_wallet_ready() {
        sync_wallet_inner(true).await?;
        ensure_btc_session_matches(session_gen, &expected_pk)?;
    }

    let resp = call_btc_engine(WireBtcWorkerRequest::PreviewSweepNipbcToFunding {
        fee_rate_sat_vb,
    })
    .await?;
    ensure_btc_session_matches(session_gen, &expected_pk)?;

    match resp {
        WireBtcWorkerResponse::Preview { preview } => Ok(*preview),
        other => Err(format!("Unexpected sweep preview response: {other:?}")),
    }
}

/// Execute an approved NIP-BC Taproot -> Funding Key SegWit sweep (supporting both LocalKey
/// Schnorr signing and External NIP-55 PSBT signing).
pub async fn execute_sweep_nipbc_to_funding(
    preview: WireSendPlanPreview,
) -> Result<BtcBroadcastSummary, String> {
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex().ok_or("Sign in to execute NIP-BC sweep.")?;
    let custom_esplora_url = configured_custom_esplora_url();
    let max_fee = Some(preview.fee_sats);

    let resp = match signer::psbt_signing_capability() {
        PsbtSigningCapability::LocalKey => {
            call_btc_engine(WireBtcWorkerRequest::ExecuteSweepNipbcToFunding {
                preview: Box::new(preview.clone()),
                custom_esplora_url,
                max_fee_sats: max_fee,
                max_fee_rate_sat_vb: None,
            })
            .await?
        }
        PsbtSigningCapability::ExternalNip55 => {
            let signed_psbt =
                signer::sign_psbt_via_external_signer(&preview.unsigned_psbt_base64).await?;
            ensure_btc_session_matches(session_gen, &expected_pk)?;
            call_btc_engine(WireBtcWorkerRequest::FinalizeAndBroadcastPsbt {
                psbt_input: signed_psbt,
                sign_locally: false,
                expected_unsigned_psbt: Some(preview.unsigned_psbt_base64.clone()),
                replaces_txid: None,
                custom_esplora_url,
                max_fee_sats: max_fee,
                max_fee_rate_sat_vb: None,
            })
            .await?
        }
        PsbtSigningCapability::WatchOnly => {
            return Err(
                "Active Nostr signer is watch-only for NIP-BC Taproot. Copy the unsigned sweep PSBT, sign it externally, and paste the signed PSBT in the Send tab to broadcast."
                    .to_string(),
            );
        }
    };
    ensure_btc_session_matches(session_gen, &expected_pk)?;

    match resp {
        WireBtcWorkerResponse::BroadcastResult {
            signed,
            outcome,
            snapshot,
        } => {
            let (ambiguous, ambiguous_reason) = match outcome {
                WireBroadcastOutcome::ConfirmedBroadcast { .. } => (false, None),
                WireBroadcastOutcome::Ambiguous { reason, .. } => (true, Some(reason)),
            };
            record_runtime_broadcast(
                Some(&preview),
                OnchainBtcWalletMode::NipBc,
                &signed.txid,
                &signed.raw_hex,
                preview.recipient_total_sats,
                signed.fee_sats,
                ambiguous,
                true,
            );
            project_with_caches(&snapshot, None, None, true);
            Ok(BtcBroadcastSummary {
                txid: signed.txid,
                ambiguous,
                ambiguous_reason,
                fee_sats: signed.fee_sats,
                vbytes: signed.vbytes,
                effective_fee_rate: signed.effective_fee_rate,
                recipient_total_sats: preview.recipient_total_sats,
                uses_silent_payment: false,
            })
        }
        other => Err(format!("Unexpected sweep broadcast response: {other:?}")),
    }
}

/// Toggle UTXO freeze status (frozen coins are excluded from coin selection).
pub async fn set_utxo_frozen(outpoint: String, frozen: bool) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex().ok_or("Not authenticated")?;
    let resp = call_btc_engine(WireBtcWorkerRequest::SetUtxoFrozen { outpoint, frozen }).await?;
    ensure_btc_session_matches(session_gen, &expected_pk)?;
    if let WireBtcWorkerResponse::State { snapshot, .. } = resp {
        project_with_caches(&snapshot, None, None, false);
    }
    Ok(())
}

/// Save or clear a custom UTXO coin-control label inside the encrypted BTC vault.
pub async fn set_utxo_label(outpoint: String, label: Option<String>) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex().ok_or("Not authenticated")?;
    let resp = call_btc_engine(WireBtcWorkerRequest::SetUtxoLabel { outpoint, label }).await?;
    ensure_btc_session_matches(session_gen, &expected_pk)?;
    if let WireBtcWorkerResponse::State { snapshot, .. } = resp {
        project_with_caches(&snapshot, None, None, false);
    }
    Ok(())
}

/// Whether `txid` has cached local raw-tx/input metadata enabling 1-click BIP-125 RBF fee bumping.
pub fn can_rbf_tx(txid: &str) -> bool {
    let norm = txid.trim().to_ascii_lowercase();
    let caches = RUNTIME_CACHES.lock().unwrap_or_else(|e| e.into_inner());
    caches.rbf_meta.contains_key(&norm)
}

/// Build an opt-in BIP-125 RBF replacement preview for an unconfirmed outgoing RBF transaction.
pub async fn preview_rbf_bump(
    txid: &str,
    new_fee_rate_sat_vb: f64,
) -> Result<WireSendPlanPreview, String> {
    let norm = txid.trim().to_ascii_lowercase();
    let meta = {
        let caches = RUNTIME_CACHES.lock().unwrap_or_else(|e| e.into_inner());
        caches.rbf_meta.get(&norm).cloned()
    }
    .ok_or_else(|| {
        "Original RBF transaction inputs are not cached in this session (only unconfirmed RBF transactions broadcast in this session can be fee-bumped directly)."
            .to_string()
    })?;

    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex().ok_or("Not authenticated")?;
    let custom_esplora_url = configured_custom_esplora_url();

    let resp = call_btc_engine(WireBtcWorkerRequest::BumpFeeRbf {
        original_tx_hex: meta.raw_hex,
        original_inputs: meta.inputs,
        wallet_mode: meta.wallet_mode,
        new_fee_rate_sat_vb,
        change_output_index: meta.change_output_index,
        change_index: meta.change_index,
        uses_silent_payment: meta.uses_silent_payment,
        sign_and_broadcast: false,
        custom_esplora_url,
    })
    .await?;
    ensure_btc_session_matches(session_gen, &expected_pk)?;

    match resp {
        WireBtcWorkerResponse::Preview { preview } => Ok(*preview),
        other => Err(format!("Unexpected RBF preview response: {other:?}")),
    }
}

/// Sign and broadcast an approved BIP-125 RBF replacement transaction.
pub async fn execute_rbf_bump(
    original_txid: &str,
    preview: WireSendPlanPreview,
) -> Result<BtcBroadcastSummary, String> {
    let max_fee = preview.fee_sats;
    let norm_old = original_txid.trim().to_ascii_lowercase();
    let summary =
        sign_and_broadcast_preview_inner(preview, Some(max_fee), Some(norm_old.clone())).await?;
    let mut caches = RUNTIME_CACHES.lock().unwrap_or_else(|e| e.into_inner());
    caches.rbf_meta.remove(&norm_old);
    caches
        .local_txs
        .retain(|t| !t.txid.eq_ignore_ascii_case(&norm_old));
    Ok(summary)
}

/// Probe Esplora `/tx/{txid}` for HTTP 404 and explicitly release a stuck ambiguous spend lock
/// once the transaction is confirmed absent from the mempool and locked UTXOs remain unspent.
pub async fn release_ambiguous_spend_lock(txid: &str) -> Result<(), String> {
    let norm = txid.trim().to_ascii_lowercase();
    if norm.len() != 64 || !norm.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Invalid Bitcoin transaction ID.".to_string());
    }
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex().ok_or("Not authenticated")?;
    if !is_wallet_ready() {
        init_wallet_engine(true).await?;
        ensure_btc_session_matches(session_gen, &expected_pk)?;
    }
    let custom_esplora_url = configured_custom_esplora_url();
    let res = call_btc_engine(WireBtcWorkerRequest::ReleaseSpendLock {
        txid: norm.clone(),
        force: false,
        custom_esplora_url,
    })
    .await;
    ensure_btc_session_matches(session_gen, &expected_pk)?;

    match res {
        Ok(WireBtcWorkerResponse::State { snapshot, .. }) => {
            {
                let mut caches = RUNTIME_CACHES.lock().unwrap_or_else(|e| e.into_inner());
                caches.rbf_meta.remove(&norm);
                caches
                    .local_txs
                    .retain(|t| !(t.txid.eq_ignore_ascii_case(&norm) && !t.confirmed));
            }
            project_with_caches(&snapshot, None, None, true);
            Ok(())
        }
        Ok(other) => Err(format!("Unexpected release-lock response: {other:?}")),
        Err(e) => {
            // Refresh state in case Esplora found the tx in mempool and cleared `ambiguous = false`.
            if let Ok(WireBtcWorkerResponse::State { snapshot, .. }) =
                call_btc_engine(WireBtcWorkerRequest::GetState).await
                && ensure_btc_session_matches(session_gen, &expected_pk).is_ok()
            {
                project_with_caches(&snapshot, None, None, false);
            }
            Err(e)
        }
    }
}

/// Scan all archived superseded Funding Key phrases for spendable BIP-84 Bitcoin without broadcasting.
pub async fn scan_archived_legacy_btc_mnemonics(
    fee_rate_sat_vb: f64,
) -> Result<Vec<WireLegacyMnemonicSweepResult>, String> {
    scan_or_sweep_archived_legacy_btc(fee_rate_sat_vb, false).await
}

/// Scan and sweep all archived superseded Funding Key phrases into a fresh active BIP-84 SegWit address.
pub async fn sweep_archived_legacy_btc_mnemonics(
    fee_rate_sat_vb: f64,
) -> Result<Vec<WireLegacyMnemonicSweepResult>, String> {
    scan_or_sweep_archived_legacy_btc(fee_rate_sat_vb, true).await
}

async fn scan_or_sweep_archived_legacy_btc(
    fee_rate_sat_vb: f64,
    execute: bool,
) -> Result<Vec<WireLegacyMnemonicSweepResult>, String> {
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex().ok_or("Not authenticated")?;
    let archived = onboarding::try_load_legacy_btc_mnemonics()?;
    if archived.is_empty() {
        return Ok(Vec::new());
    }
    if !is_wallet_ready() {
        init_wallet_engine(true).await?;
        ensure_btc_session_matches(session_gen, &expected_pk)?;
    }
    let active_phrase = onboarding::load_funds_mnemonic();
    let custom_esplora_url = configured_custom_esplora_url();
    let mut results = Vec::new();
    let mut latest_snapshot: Option<WireWorkerStateSnapshot> = None;
    let mut fatal_err: Option<String> = None;

    for phrase in archived {
        ensure_btc_session_matches(session_gen, &expected_pk)?;
        if active_phrase
            .as_ref()
            .is_some_and(|cur| cur.0.trim() == phrase.0.trim())
        {
            continue;
        }
        match call_btc_engine(WireBtcWorkerRequest::ScanAndSweepLegacyMnemonic {
            mnemonic: phrase.0.clone(),
            fee_rate_sat_vb,
            execute,
            gap_limit: None,
            custom_esplora_url: custom_esplora_url.clone(),
            max_fee_sats: None,
        })
        .await
        {
            Ok(WireBtcWorkerResponse::LegacySweepResult { result, snapshot }) => {
                latest_snapshot = Some(*snapshot);
                results.push(*result);
            }
            Ok(other) => {
                fatal_err = Some(format!("Unexpected legacy sweep response: {other:?}"));
            }
            Err(e) => {
                fatal_err = Some(e);
            }
        }
    }

    ensure_btc_session_matches(session_gen, &expected_pk)?;
    if let Some(snapshot) = latest_snapshot {
        project_with_caches(&snapshot, None, None, execute);
    }
    if let Some(err) = fatal_err {
        if results.is_empty() {
            return Err(err);
        }
        if dioxus::core::Runtime::try_current().is_some() {
            BTC_ONCHAIN_WALLET.resolve().last_error().set(Some(format!(
                "Some archived Funding Key phrase(s) could not be scanned/swept: {err}"
            )));
        }
    }
    Ok(results)
}

/// Publish a Bitcoin on-chain address into the user's NIP-A3 `kind:10133` payment targets.
///
/// Callers MUST display an explicit static-address privacy warning before calling this with
/// a Funding Key `bc1q…` address!
pub async fn publish_btc_address_to_nipa3(address: &str) -> Result<(), String> {
    let clean = address.trim();
    if !is_valid_mainnet_btc_address(clean) {
        return Err("Only valid mainnet Bitcoin addresses can be published to NIP-A3.".to_string());
    }
    nostrblue_core::utils::nips::nipa3::upsert_payment_target("btc", clean).await?;
    Ok(())
}

/// Preview an on-chain Bitcoin send for `lifecycle::BtcOnChainPort` (used by `ZapModal`).
pub async fn preview_send_for_port(
    mode: OnchainBtcWalletMode,
    outputs: Vec<(String, u64)>,
    fee_rate_sat_vb: f64,
) -> Result<BtcOnChainSendPreview, String> {
    let preview = preview_send(mode, outputs.clone(), fee_rate_sat_vb, true).await?;
    let plan_id = uuid::Uuid::new_v4().to_string();
    {
        let mut caches = RUNTIME_CACHES.lock().unwrap_or_else(|e| e.into_inner());
        caches.port_previews.retain(|c| !(c.mode == mode && c.outputs == outputs));
        caches.port_previews.push(CachedPortPreview {
            mode,
            outputs,
            preview: preview.clone(),
        });
        if caches.port_previews.len() > 8 {
            caches.port_previews.remove(0);
        }
    }
    Ok(BtcOnChainSendPreview {
        plan_id,
        mode,
        total_input_sats: preview.total_input_sats,
        recipient_total_sats: preview.recipient_total_sats,
        change_sats: preview.change_sats,
        fee_sats: preview.fee_sats,
        vbytes: preview.vbytes as u64,
        effective_fee_rate: preview.effective_fee_rate,
        absorbed_dust_sats: preview.absorbed_dust_sats,
        uses_silent_payment: preview.uses_silent_payment,
        unsigned_psbt_base64: Some(preview.unsigned_psbt_base64),
    })
}

/// Execute an on-chain Bitcoin send for `lifecycle::BtcOnChainPort` (used by `ZapModal`),
/// strictly enforcing `approved_max_fee_sats` (`FEE_ABOVE_PREVIEW`).
pub async fn execute_send_for_port(
    mode: OnchainBtcWalletMode,
    outputs: Vec<(String, u64)>,
    fee_rate_sat_vb: f64,
    approved_max_fee_sats: u64,
) -> Result<BtcOnChainSendOutcome, String> {
    let cached_preview = {
        let mut caches = RUNTIME_CACHES.lock().unwrap_or_else(|e| e.into_inner());
        let pos = caches
            .port_previews
            .iter()
            .position(|c| c.mode == mode && c.outputs == outputs);
        pos.map(|idx| caches.port_previews.remove(idx).preview)
    };
    let preview = match cached_preview {
        Some(p) => p,
        None => preview_send(mode, outputs, fee_rate_sat_vb, true).await?,
    };
    verify_fee_within_approved_preview(preview.fee_sats, Some(approved_max_fee_sats))?;
    let summary = sign_and_broadcast_preview(preview, Some(approved_max_fee_sats)).await?;
    Ok(BtcOnChainSendOutcome {
        txid: summary.txid,
        ambiguous: summary.ambiguous,
        fee_sats: summary.fee_sats,
        recipient_total_sats: summary.recipient_total_sats,
        uses_silent_payment: summary.uses_silent_payment,
    })
}

/// Pure-memory reset invoked on logout, account switch, or vault lock.
/// Terminates any active `/btc-worker.js` instance (Web) or zeroes in-memory keys (Native),
/// clears session RBF/preview caches, and resets `BTC_ONCHAIN_WALLET`.
pub fn reset_btc_wallet_memory() {
    shutdown_sync();
    {
        let mut caches = RUNTIME_CACHES.lock().unwrap_or_else(|e| e.into_inner());
        *caches = BtcSessionRuntimeCaches::default();
    }
    reset_btc_signals();
}

/// Tear down and re-initialize an active Funding-Key BTC L1 engine whenever the
/// Unified Funding Key is upgraded or replaced (`W1-P1-06`).
pub async fn rekey_on_funds_key_change() {
    let was_ready = is_wallet_ready();
    let mode = active_mode_peek();
    if !was_ready || mode != OnchainBtcWalletMode::FundingKey {
        return;
    }
    let session_gen = nostrblue_core::stores::auth_store::session_generation();
    reset_btc_wallet_memory();
    if !nostrblue_core::stores::auth_store::session_current(session_gen) {
        return;
    }
    if let Err(e) = init_and_sync_wallet().await {
        log::warn!("Failed to re-key BTC L1 engine after Funding Key rotation: {e}");
    }
}

/// Permanently purge encrypted BTC vault blobs belonging to `pubkey_hex` (account deletion).
pub async fn purge_account_blobs(pubkey_hex: &str) {
    let pk = pubkey_hex.trim().to_ascii_lowercase();
    if pk.is_empty() {
        return;
    }
    let funding_prefix = format!("btc_wallet_{pk}");
    let nipbc_key = format!("btc_nipbc_{pk}");
    #[cfg(feature = "btc_native")]
    {
        let _ = super::native::delete_prefix_native(&funding_prefix).await;
        let _ = super::native::delete_prefix_native(&nipbc_key).await;
    }
    #[cfg(all(not(feature = "btc_native"), target_arch = "wasm32"))]
    {
        let _ = call_btc_engine(WireBtcWorkerRequest::WipeVault {
            storage_key: Some(nipbc_key),
            storage_prefix: Some(funding_prefix),
        })
        .await;
    }
    #[cfg(all(not(feature = "btc_native"), not(target_arch = "wasm32")))]
    {
        let _ = (funding_prefix, nipbc_key);
    }
}

// ─── BIP-352 Silent Payment & BIP-321 On-Chain Input Parser ──────────────────

/// Validate a mainnet BIP-352 Silent Payment address (`sp1…`, version 0, 2 valid compressed
/// secp256k1 public keys). Strictly distinguishes BIP-352 from Spark `sp1…` protobuf addresses.
pub fn is_valid_mainnet_silent_payment_address(raw: &str) -> bool {
    parse_silent_payment_address(raw).is_ok()
}

fn percent_decode_simple(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(byte) = u8::from_str_radix(hex_str, 16)
        {
            out.push(byte);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parse a user-entered Bitcoin on-chain destination:
/// - Standard mainnet address (`bc1q…`, `bc1p…`, `1…`, `3…`)
/// - Mainnet BIP-352 Silent Payment address (`sp1…`)
/// - BIP-321 `bitcoin:` URI (`bitcoin:<addr>?amount=…&sp=sp1…&label=…&message=…`)
pub fn parse_btc_onchain_send_input(raw: &str) -> Result<ParsedBtcOnchainTarget, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter a Bitcoin address, Silent Payment (sp1…), or bitcoin: URI.".to_string());
    }

    if let Some(rest) = strip_ascii_prefix_ci(trimmed, "bitcoin:") {
        let rest = rest.strip_prefix("//").unwrap_or(rest);
        let rest = rest.split_once('#').map_or(rest, |(before, _)| before);
        let (addr_part, query_part) = match rest.split_once('?') {
            Some((a, q)) => (a.trim(), Some(q)),
            None => (rest.trim(), None),
        };

        let mut path_addr: Option<(String, bool)> = None;
        if !addr_part.is_empty() {
            if is_valid_mainnet_silent_payment_address(addr_part) {
                path_addr = Some((addr_part.to_ascii_lowercase(), true));
            } else if is_valid_mainnet_btc_address(addr_part) {
                path_addr = Some((addr_part.to_string(), false));
            } else {
                return Err(format!("Invalid mainnet Bitcoin address in URI: {addr_part}"));
            }
        }

        let mut amount_sats: Option<u64> = None;
        let mut saw_amount = false;
        let mut sp_param: Option<String> = None;
        let mut label: Option<String> = None;
        let mut message: Option<String> = None;

        if let Some(q) = query_part {
            for pair in q.split('&') {
                if pair.is_empty() {
                    continue;
                }
                let (raw_k, raw_v) = match pair.split_once('=') {
                    Some((k, v)) => (k, v),
                    None => (pair, ""),
                };
                let k = percent_decode_simple(raw_k).trim().to_ascii_lowercase();
                if k.starts_with("req-") {
                    return Err(format!("Unsupported mandatory BIP-321 parameter: {k}"));
                }
                match k.as_str() {
                    "amount" => {
                        if saw_amount {
                            return Err("Duplicate amount parameter in bitcoin: URI".to_string());
                        }
                        saw_amount = true;
                        let val = percent_decode_simple(raw_v);
                        let sats = parse_btc_decimal_to_sats(val.trim()).ok_or_else(|| {
                            format!("Invalid BTC amount in bitcoin: URI: {}", val.trim())
                        })?;
                        amount_sats = Some(sats);
                    }
                    "sp" => {
                        let val = percent_decode_simple(raw_v);
                        let clean = val.trim();
                        if !clean.is_empty() {
                            if !is_valid_mainnet_silent_payment_address(clean) {
                                return Err(
                                    "Invalid BIP-352 Silent Payment address in `sp=` parameter"
                                        .to_string(),
                                );
                            }
                            sp_param = Some(clean.to_ascii_lowercase());
                        }
                    }
                    "label" => {
                        let v: String = url::form_urlencoded::parse(format!("v={raw_v}").as_bytes())
                            .next()
                            .map(|(_, v)| v.into_owned())
                            .unwrap_or_else(|| percent_decode_simple(raw_v));
                        let clean = v.trim();
                        if !clean.is_empty() {
                            label = Some(clean.to_string());
                        }
                    }
                    "message" => {
                        let v: String = url::form_urlencoded::parse(format!("v={raw_v}").as_bytes())
                            .next()
                            .map(|(_, v)| v.into_owned())
                            .unwrap_or_else(|| percent_decode_simple(raw_v));
                        let clean = v.trim();
                        if !clean.is_empty() {
                            message = Some(clean.to_string());
                        }
                    }
                    _ => {}
                }
            }
        }

        // Prefer BIP-352 Silent Payment (`sp=`) for privacy when present in a BIP-321 URI.
        let (address, is_silent_payment) = if let Some(sp) = sp_param {
            (sp, true)
        } else if let Some((addr, is_sp)) = path_addr {
            (addr, is_sp)
        } else {
            return Err(
                "BIP-321 URI does not contain an on-chain Bitcoin or Silent Payment address."
                    .to_string(),
            );
        };

        return Ok(ParsedBtcOnchainTarget {
            address,
            amount_sats,
            label,
            message,
            is_silent_payment,
            from_bip321_uri: true,
        });
    }

    if is_valid_mainnet_silent_payment_address(trimmed) {
        return Ok(ParsedBtcOnchainTarget {
            address: trimmed.to_ascii_lowercase(),
            amount_sats: None,
            label: None,
            message: None,
            is_silent_payment: true,
            from_bip321_uri: false,
        });
    }

    if is_valid_mainnet_btc_address(trimmed) {
        return Ok(ParsedBtcOnchainTarget {
            address: trimmed.to_string(),
            amount_sats: None,
            label: None,
            message: None,
            is_silent_payment: false,
            from_bip321_uri: false,
        });
    }

    Err(
        "Enter a valid mainnet Bitcoin address (bc1q…, bc1p…, 1…, 3…), Silent Payment (sp1…), or bitcoin: URI."
            .to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stores::btc::signals::{
        build_utxo_views, merge_tx_history_views, BtcOnChainStoreState,
    };
    use crate::stores::btc::worker::{
        WireBip84Chain, WireBtcTxDirection, WireBtcTxHistoryEntry, WireBtcVaultState,
        WireSpendLockEntry, WireUtxoDerivation,
    };

    const OFFICIAL_BIP352_SP: &str = "sp1qqgste7k9hx0qftg6qmwlkqtwuy6cycyavzmzj85c6qdfhjdpdjtdgqjuexzk6murw56suy3e0rd2cgqvycxttddwsvgxe2usfpxumr70xc9pkqwv";

    #[test]
    fn parses_standard_addresses_bip352_and_bip321_uris_accurately() {
        // 1. Standard SegWit & Taproot addresses
        let segwit = parse_btc_onchain_send_input("bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4")
            .expect("valid P2WPKH");
        assert!(!segwit.is_silent_payment);
        assert!(!segwit.from_bip321_uri);
        assert_eq!(segwit.amount_sats, None);

        let taproot = parse_btc_onchain_send_input(
            "bc1p5d7rjq7g6rdk2yhzks9smlaqtedr4dekq08ge8ztwac72sfr9rusxg3297",
        )
        .expect("valid P2TR");
        assert!(!taproot.is_silent_payment);

        // 2. Bare BIP-352 Silent Payment address
        let sp = parse_btc_onchain_send_input(OFFICIAL_BIP352_SP).expect("valid BIP-352 sp1");
        assert!(sp.is_silent_payment);
        assert!(!sp.from_bip321_uri);
        assert_eq!(sp.address, OFFICIAL_BIP352_SP);

        // 3. BIP-321 URI with standard address + amount + label
        let uri_std = parse_btc_onchain_send_input(
            "bitcoin:bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4?amount=0.0005&label=Coffee",
        )
        .expect("valid BIP-321");
        assert!(uri_std.from_bip321_uri);
        assert!(!uri_std.is_silent_payment);
        assert_eq!(uri_std.amount_sats, Some(50_000));
        assert_eq!(uri_std.label.as_deref(), Some("Coffee"));

        // 4. BIP-321 URI with address-less Silent Payment `sp=` param
        let uri_sp = parse_btc_onchain_send_input(&format!(
            "bitcoin:?sp={OFFICIAL_BIP352_SP}&amount=0.001"
        ))
        .expect("valid address-less BIP-321 sp=");
        assert!(uri_sp.from_bip321_uri);
        assert!(uri_sp.is_silent_payment);
        assert_eq!(uri_sp.address, OFFICIAL_BIP352_SP);
        assert_eq!(uri_sp.amount_sats, Some(100_000));

        // 5. BIP-321 URI with both fallback bc1q and sp= prefers Silent Payment for privacy
        let uri_dual = parse_btc_onchain_send_input(&format!(
            "bitcoin:bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4?sp={OFFICIAL_BIP352_SP}&amount=0.00021"
        ))
        .expect("valid dual BIP-321");
        assert!(uri_dual.is_silent_payment);
        assert_eq!(uri_dual.address, OFFICIAL_BIP352_SP);
        assert_eq!(uri_dual.amount_sats, Some(21_000));

        // 6. Rejects duplicate amount, unknown req-*, and malformed Silent Payment
        assert!(parse_btc_onchain_send_input(
            "bitcoin:bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4?amount=0.01&amount=0.02"
        )
        .is_err());
        assert!(parse_btc_onchain_send_input(
            "bitcoin:bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4?req-future=1"
        )
        .is_err());
        assert!(parse_btc_onchain_send_input("sp1invalidnotbip352").is_err());
    }

    #[test]
    fn fee_above_preview_guard_and_session_guard_enforce_invariants() {
        assert!(verify_fee_within_approved_preview(1_200, Some(1_200)).is_ok());
        assert!(verify_fee_within_approved_preview(900, Some(1_200)).is_ok());
        let err = verify_fee_within_approved_preview(1_201, Some(1_200))
            .expect_err("fee above preview must be rejected");
        assert!(err.contains("FEE_ABOVE_PREVIEW"));

        assert!(check_btc_session_matches(true, Some("aa".repeat(32).as_str()), &"aa".repeat(32)).is_ok());
        assert!(check_btc_session_matches(false, Some("aa".repeat(32).as_str()), &"aa".repeat(32)).is_err());
        assert!(check_btc_session_matches(true, Some("bb".repeat(32).as_str()), &"aa".repeat(32)).is_err());
    }

    #[test]
    fn default_store_state_uses_funding_key_segwit_and_projects_utxos_and_history() {
        let state = BtcOnChainStoreState::default();
        assert_eq!(state.mode, OnchainBtcWalletMode::FundingKey);
        assert_eq!(state.nipbc_signer_capability, CAP_WATCH_ONLY);
        assert!(!state.initialized);
        assert!(!state.terms_accepted);

        let mut vault = WireBtcVaultState::default();
        let txid1 = "11".repeat(32);
        let txid2 = "22".repeat(32);
        vault.funding_utxos.push(WireBtcUtxo {
            txid: txid1.clone(),
            vout: 0,
            value_sats: 50_000,
            script_pubkey_hex: "0014".to_string(),
            address: "bc1qtest".to_string(),
            confirmed: true,
            block_height: Some(890_000),
            derivation: WireUtxoDerivation::Bip84 {
                chain: WireBip84Chain::External,
                index: 0,
            },
            frozen: false,
            label: None,
        });
        vault.nipbc_utxos.push(WireBtcUtxo {
            txid: txid2.clone(),
            vout: 1,
            value_sats: 12_000,
            script_pubkey_hex: "5120".to_string(),
            address: "bc1ptest".to_string(),
            confirmed: false,
            block_height: None,
            derivation: WireUtxoDerivation::NipBcTaproot,
            frozen: true,
            label: Some("Zap".to_string()),
        });
        vault.spend_locks.entries.insert(
            txid2.clone(),
            WireSpendLockEntry {
                txid: txid2.clone(),
                outpoints: vec![format!("{txid1}:0")],
                locked_at_secs: 1_700_000_000,
                ambiguous: true,
            },
        );
        vault.tx_history.push(WireBtcTxHistoryEntry {
            txid: txid1.clone(),
            wallet_mode: WireWalletMode::FundingKeySegwit,
            direction: WireBtcTxDirection::Incoming,
            net_sats: 50_000,
            fee_sats: 300,
            confirmed: true,
            block_height: Some(890_000),
            block_time: Some(1_700_000_000),
            memo: None,
        });

        let snap = WireWorkerStateSnapshot {
            funding_initialized: true,
            nipbc_initialized: true,
            funding_confirmed_sats: 50_000,
            nipbc_unconfirmed_sats: 12_000,
            vault,
            ..WireWorkerStateSnapshot::default()
        };

        let views = build_utxo_views(&snap);
        assert_eq!(views.len(), 2);
        assert_eq!(views[0].mode, OnchainBtcWalletMode::FundingKey);
        assert!(views[0].locked);
        assert_eq!(views[1].mode, OnchainBtcWalletMode::NipBc);
        assert!(views[1].frozen);
        assert_eq!(views[1].label.as_deref(), Some("Zap"));

        let local_rbf = vec![BtcTxView {
            txid: txid2.clone(),
            mode: OnchainBtcWalletMode::NipBc,
            direction: "outgoing".to_string(),
            amount_sats: 10_000,
            fee_sats: 500,
            confirmed: false,
            block_height: None,
            timestamp: Some(1_700_000_100),
            is_rbf: true,
            ambiguous: false,
        }];
        let mut rbf_set = HashSet::new();
        rbf_set.insert(txid2.clone());
        let merged = merge_tx_history_views(&snap, &local_rbf, &rbf_set);
        assert_eq!(merged.len(), 2);
        // Unconfirmed sorts first; ambiguous flag is propagated from spend_locks.
        assert_eq!(merged[0].txid, txid2);
        assert!(merged[0].is_rbf);
        assert!(merged[0].ambiguous);
        assert_eq!(merged[1].txid, txid1);
        assert!(merged[1].confirmed);

        // Fee estimate map normalization maintains monotonic slow <= normal <= fast >= 1.0
        let mut fee_map = BTreeMap::new();
        fee_map.insert("1".to_string(), 14.0);
        fee_map.insert("3".to_string(), 7.5);
        fee_map.insert("6".to_string(), 3.0);
        let tiers = normalize_fee_estimates_map(&fee_map);
        assert_eq!(tiers.slow_sat_vb, 3.0);
        assert_eq!(tiers.normal_sat_vb, 7.5);
        assert_eq!(tiers.fast_sat_vb, 14.0);
    }

    #[test]
    fn pending_rbf_tx_meta_persists_uses_silent_payment_with_serde_default() {
        let legacy_json = r#"{
            "raw_hex": "02000000",
            "inputs": [],
            "wallet_mode": "funding_key_segwit",
            "change_output_index": 1,
            "change_index": 0
        }"#;
        let decoded: PendingRbfTxMeta =
            serde_json::from_str(legacy_json).expect("legacy PendingRbfTxMeta must deserialize");
        assert!(!decoded.uses_silent_payment);

        let sp_meta = PendingRbfTxMeta {
            raw_hex: "02000000".to_string(),
            inputs: Vec::new(),
            wallet_mode: WireWalletMode::FundingKeySegwit,
            change_output_index: Some(1),
            change_index: Some(2),
            uses_silent_payment: true,
        };
        let encoded = serde_json::to_string(&sp_meta).expect("serialize");
        let roundtrip: PendingRbfTxMeta = serde_json::from_str(&encoded).expect("deserialize");
        assert!(roundtrip.uses_silent_payment);
        assert_eq!(roundtrip.change_output_index, Some(1));
        assert_eq!(roundtrip.change_index, Some(2));
    }
}
