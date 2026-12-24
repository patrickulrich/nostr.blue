//! Scruple dual-layer wallet lifecycle, engine holder, and high-level actions
//! (SIP-0002 eCash + L1 On-Chain HD/Electrum + Bridge).

use std::sync::{Arc, LazyLock};

use dioxus::prelude::*;
use nostrblue_protocol::zeroize_string::ZeroizeString;
use nostrblue_scruple::bridge::{
    deposit_l1_to_ecash, withdraw_ecash_to_l1, BridgeDepositResult, BridgeWithdrawResult,
};
use nostrblue_scruple::ecash::{
    EcashNote, RecoverySummary, RestoreSummary, ScrupleEcashEngine, SendResult,
};
use nostrblue_scruple::onchain::{L1FeeEstimate, OnChainSendResult, ScrupleOnChainEngine};
use nostrblue_scruple::{
    Hash32, MeltSpeed, MintQuote, Network, ScrupleError, DEFAULT_FEDERATION_URL, PK_LEN,
};
use tokio::sync::Mutex;

use super::operation_gate::acquire_operation;
use super::prover::PlatformStarkProver;
use super::signals::{
    ScruplePrefsData, ScrupleWalletStatus, ScrupleWalletStoreStoreExt, SCRUPLE_WALLET,
};
use super::storage::PlatformScrupleStorage;
use super::transport::{PlatformScrupleClock, PlatformScrupleTransport};
use crate::stores::{auth_store, onboarding, user_prefs};

pub(crate) type EcashEngine = ScrupleEcashEngine<
    PlatformScrupleTransport,
    PlatformScrupleStorage,
    PlatformStarkProver,
    PlatformScrupleClock,
>;
pub(crate) type OnChainEngine = ScrupleOnChainEngine<
    PlatformScrupleTransport,
    PlatformScrupleStorage,
    PlatformScrupleClock,
>;

pub(crate) struct ScrupleEnginePair {
    pub owner_pubkey: String,
    pub ecash: EcashEngine,
    pub onchain: OnChainEngine,
}

pub(crate) static SCRUPLE_ENGINES: LazyLock<Mutex<Option<ScrupleEnginePair>>> =
    LazyLock::new(|| Mutex::new(None));

/// Drop in-memory Scruple engines immediately (called synchronously on logout / lock).
pub fn clear_engines() {
    if let Ok(mut guard) = SCRUPLE_ENGINES.try_lock() {
        *guard = None;
    } else {
        crate::platform::spawn::spawn_forever_catch_unwind("scruple_clear_engines", async {
            let mut guard = SCRUPLE_ENGINES.lock().await;
            *guard = None;
        });
    }
}

fn active_pubkey_hex() -> Option<String> {
    auth_store::get_pubkey().map(|s| s.trim().to_ascii_lowercase())
}

fn terms_storage_key(pubkey: &str) -> String {
    format!("scruple_terms_accepted/{pubkey}")
}

/// Check whether the active account has accepted the Scruple experimental wallet terms.
pub fn check_terms_accepted() -> bool {
    if SCRUPLE_WALLET.resolve().terms_accepted().peek().unwrap_or(false) {
        return true;
    }
    let Some(pk) = active_pubkey_hex() else {
        return false;
    };
    let accepted = crate::platform::storage::get::<bool>(&terms_storage_key(&pk)).unwrap_or(false);
    if accepted {
        SCRUPLE_WALLET.resolve().terms_accepted().set(Some(true));
    }
    accepted
}

/// Persist Scruple wallet terms acceptance locally and sync to encrypted `UserPrefsBlob`.
pub async fn accept_terms() -> Result<(), String> {
    if let Some(pk) = active_pubkey_hex() {
        let _ = crate::platform::storage::set(&terms_storage_key(&pk), &true);
    }
    SCRUPLE_WALLET.resolve().terms_accepted().set(Some(true));
    if auth_store::is_authenticated()
        && let Err(e) = user_prefs::sidecar::publish_main_now().await
    {
        log::warn!("scruple::accept_terms: main blob publish deferred ({e})");
    }
    Ok(())
}

/// Apply synced terms version from `UserPrefsBlob`.
pub fn apply_scruple_terms(version: u32) {
    if version >= 1 {
        if let Some(pk) = active_pubkey_hex() {
            let _ = crate::platform::storage::set(&terms_storage_key(&pk), &true);
        }
        SCRUPLE_WALLET.resolve().terms_accepted().set(Some(true));
    }
}

/// Apply synced non-secret Scruple preferences from `UserPrefsBlob`.
pub fn apply_scruple_prefs(prefs: ScruplePrefsData) {
    SCRUPLE_WALLET.resolve().prefs().set(prefs);
}

/// Update and persist synced Scruple preferences.
pub fn update_scruple_prefs<F: FnOnce(&mut ScruplePrefsData)>(f: F) {
    let mut prefs = SCRUPLE_WALLET.resolve().prefs().peek().clone();
    f(&mut prefs);
    SCRUPLE_WALLET.resolve().prefs().set(prefs);
    crate::platform::spawn::spawn_forever_catch_unwind(
        "scruple_prefs_enqueue",
        user_prefs::sidecar::enqueue_main_from_signals(),
    );
}

/// Resolve the 24-word BIP-39 phrase powering the Scruple wallet:
/// 1. Unified 24-word Funds Recovery Phrase (`onboarding::load_funds_mnemonic()`), OR
/// 2. Optional standalone 24-word Scruple phrase (`onboarding::load_standalone_scruple_mnemonic()`).
///
/// Returns `Ok(None)` when the user has a legacy 12-word phrase and no standalone 24-word
/// phrase yet (triggering `ScrupleWalletStatus::Needs24WordUpgrade`).
pub fn resolve_scruple_mnemonic() -> Result<Option<ZeroizeString>, String> {
    if let Some(funds) = onboarding::load_funds_mnemonic() {
        if onboarding::is_24_word_phrase(&funds) {
            return Ok(Some(funds));
        }
        if let Some(standalone) = onboarding::load_standalone_scruple_mnemonic()
            && onboarding::is_24_word_phrase(&standalone)
        {
            return Ok(Some(standalone));
        }
        return Ok(None);
    }
    if let Some(standalone) = onboarding::load_standalone_scruple_mnemonic()
        && onboarding::is_24_word_phrase(&standalone)
    {
        return Ok(Some(standalone));
    }
    // No unified 24-word phrase yet: decouple Scruple phrase creation from
    // Cashu's legacy v1 DB routing (`D3`). If a legacy Cashu wallet exists on
    // schema v1, persist the new 24-word phrase in the standalone Scruple slot
    // without bumping `FUNDS_SCHEMA_VERSION` so Cashu's legacy DB stays intact.
    #[cfg(feature = "cashu")]
    let has_legacy_cashu = *onboarding::FUNDS_SCHEMA_VERSION.peek() < onboarding::FUNDS_SCHEMA_V2
        && crate::stores::cashu::WALLET_STATE
            .peek()
            .as_ref()
            .is_some_and(|w| w.initialized);
    #[cfg(not(feature = "cashu"))]
    let has_legacy_cashu = false;

    let fresh = onboarding::generate_funds_mnemonic()?;
    if has_legacy_cashu {
        onboarding::store_standalone_scruple_mnemonic(&fresh)?;
    } else {
        onboarding::store_funds_mnemonic(&fresh)?;
        onboarding::set_funds_schema_version(onboarding::FUNDS_SCHEMA_V3);
    }
    // Flush the encrypted Web vault to IndexedDB immediately so the newly generated
    // 24-word Funding Key is durable before any Scruple wallet state is initialized.
    crate::platform::spawn::spawn_forever_catch_unwind("scruple_vault_flush", async {
        if let Err(e) = crate::platform::secure_storage::flush_web_vault().await {
            log::warn!("Failed to flush Web vault after Scruple mnemonic creation: {e}");
        }
    });
    crate::platform::spawn::spawn_forever_catch_unwind(
        "scruple_funds_v3_enqueue",
        user_prefs::sidecar::enqueue_main_from_signals(),
    );
    Ok(Some(fresh))
}

/// Record CORS warning or generic error cleanly onto `SCRUPLE_WALLET` signals.
pub(crate) fn record_scruple_error(err: &ScrupleError) -> String {
    let msg = err.to_string();
    match err {
        ScrupleError::CorsBlocked { .. } => {
            SCRUPLE_WALLET.resolve().cors_warning().set(Some(msg.clone()));
            SCRUPLE_WALLET.resolve().last_error().set(Some(msg.clone()));
        }
        _ => {
            SCRUPLE_WALLET.resolve().last_error().set(Some(msg.clone()));
        }
    }
    msg
}

/// Clear any active error/CORS banners.
pub fn clear_error_banners() {
    SCRUPLE_WALLET.resolve().last_error().set(None);
    SCRUPLE_WALLET.resolve().cors_warning().set(None);
}

/// Project both in-memory engines into fine-grained `SCRUPLE_WALLET` reactive signals.
pub(crate) fn sync_signals_from_engines(pair: &mut ScrupleEnginePair) {
    let store = SCRUPLE_WALLET.resolve();

    let feds = pair.ecash.balances();
    let ecash_unspent: u64 = feds
        .iter()
        .fold(0u64, |acc, f| acc.saturating_add(f.unspent_grains));
    let ecash_pending: u64 = feds.iter().fold(0u64, |acc, f| {
        acc.saturating_add(f.pending_send_grains)
            .saturating_add(f.pending_melt_grains)
    });
    let mut ecash_history = pair.ecash.state().tx_history.clone();
    ecash_history.sort_by_key(|a| std::cmp::Reverse(a.timestamp));

    let l1_bal = pair.onchain.balances();
    let current_addr = pair.onchain.current_receive_address().address;
    let l1_utxos = pair.onchain.state().utxos.clone();
    let l1_frozen: Vec<String> = pair
        .onchain
        .state()
        .frozen_outpoints
        .iter()
        .cloned()
        .collect();
    let l1_pending: Vec<_> = pair
        .onchain
        .state()
        .pending_outgoing
        .values()
        .cloned()
        .collect();
    let l1_dsproofs = pair.onchain.state().dsproofs.clone();
    let l1_height = pair
        .onchain
        .state()
        .chain_tip
        .as_ref()
        .map(|t| t.height)
        .unwrap_or(0);
    let l1_history = pair.onchain.state().history.clone();
    let tip_pk = pair.ecash.user_lock_pubkey_hex();
    let last_sync = pair.onchain.state().last_sync_secs;

    store.ecash_balance_grains().set(ecash_unspent);
    store.ecash_pending_grains().set(ecash_pending);
    store.federations().set(feds);
    store.ecash_history().set(ecash_history);
    store
        .onchain_spendable_grains()
        .set(l1_bal.spendable_grains);
    store
        .onchain_immature_grains()
        .set(l1_bal.confirmed_immature_grains);
    store.onchain_frozen_grains().set(l1_bal.frozen_grains);
    store
        .onchain_pending_out_grains()
        .set(l1_bal.unconfirmed_outgoing_grains);
    store.current_l1_address().set(Some(current_addr));
    store.l1_utxos().set(l1_utxos);
    store.l1_frozen_outpoints().set(l1_frozen);
    store.l1_pending_txs().set(l1_pending);
    store.l1_dsproofs().set(l1_dsproofs);
    store.l1_chain_height().set(l1_height);
    store.l1_history().set(l1_history);
    store.tip_sqisign_pk().set(Some(tip_pk));
    store.last_sync_secs().set(last_sync);
    store.status().set(ScrupleWalletStatus::Ready);
}

pub(crate) fn parse_fed_id_hex(fed_id_hex: &str) -> Result<Hash32, String> {
    let bytes = hex::decode(fed_id_hex.trim())
        .map_err(|e| format!("Invalid federation ID hex: {e}"))?;
    bytes
        .try_into()
        .map_err(|_| "Federation ID must be 32 bytes (64 hex chars)".to_string())
}

/// Resolve the target federation ID (explicit override -> preferred default -> highest balance -> first joined).
pub(crate) fn resolve_target_fed_id(
    pair: &ScrupleEnginePair,
    explicit: Option<&str>,
) -> Result<Hash32, String> {
    if let Some(hex_id) = explicit.filter(|s| !s.trim().is_empty()) {
        return parse_fed_id_hex(hex_id);
    }
    let default_pref = SCRUPLE_WALLET
        .resolve()
        .prefs()
        .peek()
        .default_federation_id
        .clone();
    let balances = pair.ecash.balances();
    if let Some(ref pref_hex) = default_pref
        && balances.iter().any(|b| b.federation_id == *pref_hex)
    {
        return parse_fed_id_hex(pref_hex);
    }
    if let Some(best) = balances
        .iter()
        .max_by_key(|b| b.unspent_grains)
    {
        return parse_fed_id_hex(&best.federation_id);
    }
    Err("No Scruple federation joined yet. Join a federation in the eCash tab first.".to_string())
}

/// Returns `true` when the Scruple dual-layer wallet is initialized and ready for payments.
pub fn is_wallet_ready() -> bool {
    *SCRUPLE_WALLET.resolve().status().peek() == ScrupleWalletStatus::Ready
}

/// Initialize (or re-verify) both SIP-0002 eCash and L1 On-Chain engines for the active account.
pub async fn init_wallet() -> Result<(), String> {
    let _op = acquire_operation("Initializing Scruple wallet…").await;
    let Some(owner_pubkey) = active_pubkey_hex() else {
        return Err("Sign in to initialize your Scruple wallet".to_string());
    };

    // Fast path if already initialized for the same account.
    {
        let mut guard = SCRUPLE_ENGINES.lock().await;
        if let Some(ref mut pair) = *guard
            && pair.owner_pubkey == owner_pubkey
        {
            sync_signals_from_engines(pair);
            return Ok(());
        }
    }

    SCRUPLE_WALLET
        .resolve()
        .status()
        .set(ScrupleWalletStatus::Loading);
    clear_error_banners();

    let mnemonic = match resolve_scruple_mnemonic() {
        Ok(Some(m)) => {
            // Ensure any newly created mnemonic is flushed durably to Web vault IndexedDB
            // before opening wallet engines and deriving addresses/notes.
            if let Err(e) = crate::platform::secure_storage::flush_web_vault().await {
                log::warn!("Web vault flush before Scruple init failed: {e}");
            }
            m
        }
        Ok(None) => {
            SCRUPLE_WALLET
                .resolve()
                .status()
                .set(ScrupleWalletStatus::Needs24WordUpgrade);
            return Err(
                "Scruple requires a 24-word post-quantum BIP-39 Funding Key (upgrade from 12 words or set a standalone 24-word phrase)"
                    .to_string(),
            );
        }
        Err(e) => {
            SCRUPLE_WALLET
                .resolve()
                .status()
                .set(ScrupleWalletStatus::Error(e.clone()));
            return Err(e);
        }
    };

    let prefs = SCRUPLE_WALLET.resolve().prefs().peek().clone();
    let transport = Arc::new(PlatformScrupleTransport);
    let storage = Arc::new(PlatformScrupleStorage);
    let prover = Arc::new(PlatformStarkProver);
    let clock = Arc::new(PlatformScrupleClock);

    let ecash_key = format!("scruple_ecash_{owner_pubkey}");
    let onchain_key = format!("scruple_onchain_{owner_pubkey}");

    let mut ecash = ScrupleEcashEngine::open_from_mnemonic(
        &mnemonic,
        Network::Mainnet,
        ecash_key,
        Arc::clone(&transport),
        Arc::clone(&storage),
        prover,
        Arc::clone(&clock),
    )
    .await
    .map_err(|e| {
        let msg = record_scruple_error(&e);
        SCRUPLE_WALLET
            .resolve()
            .status()
            .set(ScrupleWalletStatus::Error(msg.clone()));
        msg
    })?;

    let mut onchain = ScrupleOnChainEngine::open_from_mnemonic(
        &mnemonic,
        Network::Mainnet,
        onchain_key,
        Some(&prefs.electrum_url),
        transport,
        storage,
        clock,
    )
    .await
    .map_err(|e| {
        let msg = record_scruple_error(&e);
        SCRUPLE_WALLET
            .resolve()
            .status()
            .set(ScrupleWalletStatus::Error(msg.clone()));
        msg
    })?;

    // Apply any synced CORS proxies from UserPrefsBlob.
    for (fed_hex, proxy_url) in &prefs.cors_proxies {
        if let Ok(fed_id) = parse_fed_id_hex(fed_hex) {
            let _ = ecash.set_federation_cors_proxy(&fed_id, Some(proxy_url.clone()));
        }
    }

    // Auto-join default mainnet federation on first initialization (non-fatal if offline/CORS-blocked).
    if ecash.state().federations.is_empty() {
        let default_proxy = prefs.cors_proxies.get("default").cloned();
        if let Err(e) = ecash
            .join_federation(&[DEFAULT_FEDERATION_URL.to_string()], default_proxy)
            .await
        {
            log::warn!("Scruple default federation join deferred: {e}");
            let _ = record_scruple_error(&e);
        }
    }

    // Run crash-safe write-ahead recovery (non-fatal).
    match ecash.recover_pending().await {
        Ok(recovery) if !recovery.errors.is_empty() => {
            log::warn!("Scruple pending recovery warnings: {:?}", recovery.errors);
        }
        Ok(_) => {}
        Err(e) => {
            log::warn!("Scruple pending recovery deferred: {e}");
        }
    }

    // Best-effort initial L1 Electrum sync (non-fatal if offline).
    if let Err(e) = onchain.sync().await {
        log::warn!("Scruple initial L1 Electrum sync deferred: {e}");
        let _ = record_scruple_error(&e);
    }

    let mut pair = ScrupleEnginePair {
        owner_pubkey,
        ecash,
        onchain,
    };
    sync_signals_from_engines(&mut pair);

    {
        let mut guard = SCRUPLE_ENGINES.lock().await;
        *guard = Some(pair);
    }

    // Start background pending-quote / Electrum / incoming-tip monitors.
    super::monitors::ensure_background_monitors_started();

    Ok(())
}

/// Sync both L1 Electrum UTXOs/history and SIP-0002 federation states + recover pending ops.
pub async fn sync_all() -> Result<RecoverySummary, String> {
    let _op = acquire_operation("Syncing Scruple wallet…").await;
    clear_error_banners();
    let mut guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;

    let mut last_err: Option<String> = None;
    if let Err(e) = pair.onchain.sync().await {
        last_err = Some(record_scruple_error(&e));
    }

    let fed_ids: Vec<Hash32> = pair
        .ecash
        .state()
        .federations
        .values()
        .map(|f| f.info.federation_id)
        .collect();
    for fed_id in fed_ids {
        if let Err(e) = pair.ecash.sync_federation(&fed_id).await {
            last_err = Some(record_scruple_error(&e));
        }
        if let Err(e) = pair.ecash.sync_note_states(&fed_id).await {
            last_err = Some(record_scruple_error(&e));
        }
    }
    let summary = pair
        .ecash
        .recover_pending()
        .await
        .map_err(|e| record_scruple_error(&e))?;
    sync_signals_from_engines(pair);
    drop(guard);

    // Also pull incoming kind:9322 tips if enabled.
    if SCRUPLE_WALLET.resolve().prefs().peek().tips_auto_claim {
        let _ = super::tips::fetch_and_claim_incoming_tips().await;
    }

    if let Some(err) = last_err {
        log::warn!("Scruple sync_all completed with warning: {err}");
    }
    Ok(summary)
}

/// Join a SIP-0002 federation by gateway URL with optional Web CORS proxy URL.
pub async fn join_federation(
    gateway_url: &str,
    cors_proxy_url: Option<&str>,
) -> Result<String, String> {
    let _op = acquire_operation("Joining federation…").await;
    clear_error_banners();
    let mut guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;

    let rec = pair
        .ecash
        .join_federation(
            &[gateway_url.to_string()],
            cors_proxy_url.map(str::to_string),
        )
        .await
        .map_err(|e| record_scruple_error(&e))?;
    let fed_hex = hex::encode(rec.federation_id);
    sync_signals_from_engines(pair);
    drop(guard);

    if let Some(proxy) = cors_proxy_url.map(str::trim).filter(|s| !s.is_empty()) {
        let fh = fed_hex.clone();
        let p = proxy.to_string();
        update_scruple_prefs(move |prefs| {
            prefs.cors_proxies.insert(fh, p);
        });
    }
    Ok(fed_hex)
}

/// Remove a zero-balance federation from the wallet.
pub async fn remove_federation(fed_id_hex: &str) -> Result<(), String> {
    let _op = acquire_operation("Removing federation…").await;
    let fed_id = parse_fed_id_hex(fed_id_hex)?;
    let mut guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;

    pair.ecash
        .remove_federation(&fed_id)
        .await
        .map_err(|e| record_scruple_error(&e))?;
    sync_signals_from_engines(pair);
    drop(guard);

    let fh = fed_id_hex.trim().to_ascii_lowercase();
    update_scruple_prefs(move |prefs| {
        prefs.cors_proxies.remove(&fh);
        if prefs.default_federation_id.as_deref() == Some(fh.as_str()) {
            prefs.default_federation_id = None;
        }
    });
    Ok(())
}

/// Update or clear the optional per-federation CORS proxy URL (Web WASM workaround).
pub async fn set_federation_cors_proxy(
    fed_id_hex: &str,
    cors_proxy_url: Option<String>,
) -> Result<(), String> {
    let _op = acquire_operation("Updating federation proxy…").await;
    let fed_id = parse_fed_id_hex(fed_id_hex)?;
    let cleaned = cors_proxy_url
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty());

    let mut guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    pair.ecash
        .set_federation_cors_proxy(&fed_id, cleaned.clone())
        .map_err(|e| record_scruple_error(&e))?;
    pair.ecash
        .save()
        .await
        .map_err(|e| record_scruple_error(&e))?;
    sync_signals_from_engines(pair);
    drop(guard);

    let fh = fed_id_hex.trim().to_ascii_lowercase();
    update_scruple_prefs(move |prefs| {
        if let Some(url) = cleaned {
            prefs.cors_proxies.insert(fh, url);
        } else {
            prefs.cors_proxies.remove(&fh);
        }
    });
    clear_error_banners();
    Ok(())
}

/// Update the configured `scruple-electrum` HTTP JSON-RPC endpoint URL and re-sync L1.
pub async fn set_electrum_url(url: &str) -> Result<(), String> {
    let _op = acquire_operation("Updating Electrum endpoint…").await;
    let mut guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    pair.onchain
        .set_electrum_url(url)
        .await
        .map_err(|e| record_scruple_error(&e))?;
    let _ = pair.onchain.sync().await;
    sync_signals_from_engines(pair);
    drop(guard);

    let norm = url.trim().trim_end_matches('/').to_string();
    update_scruple_prefs(move |prefs| {
        prefs.electrum_url = norm;
    });
    Ok(())
}

/// Allocate and persist a fresh L1 even HD receive address (`xsl1p...`).
pub async fn allocate_receive_address() -> Result<String, String> {
    let _op = acquire_operation("Generating Scruple L1 address…").await;
    let mut guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    let addr = pair
        .onchain
        .allocate_receive_address()
        .await
        .map_err(|e| record_scruple_error(&e))?;
    sync_signals_from_engines(pair);
    Ok(addr.address)
}

/// Freeze or unfreeze an individual L1 UTXO outpoint (`"height:tx_index:out_index"`).
pub async fn set_utxo_frozen(op_key: &str, frozen: bool) -> Result<(), String> {
    let _op = acquire_operation("Updating UTXO freeze state…").await;
    let mut guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    pair.onchain
        .set_utxo_frozen(op_key, frozen)
        .await
        .map_err(|e| record_scruple_error(&e))?;
    sync_signals_from_engines(pair);
    Ok(())
}

/// Estimate fee & byte size for an L1 send (or `None` for send-max).
pub async fn estimate_l1_fee(
    amount_grains: Option<u64>,
    fee_rate_override: Option<u64>,
) -> Result<L1FeeEstimate, String> {
    let guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_ref()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    pair.onchain
        .estimate_send_fee(amount_grains, fee_rate_override)
        .await
        .map_err(|e| record_scruple_error(&e))
}

/// Send Scruple L1 on-chain coins to a Bech32m `xsl1p...` / `xsl1z...` address.
pub async fn send_l1(
    recipient_address: &str,
    amount_grains: u64,
    fee_rate_override: Option<u64>,
) -> Result<OnChainSendResult, String> {
    let _op = acquire_operation("Signing & broadcasting L1 send…").await;
    clear_error_banners();
    let mut guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    let res = pair
        .onchain
        .send(recipient_address, amount_grains, fee_rate_override)
        .await
        .map_err(|e| record_scruple_error(&e))?;
    sync_signals_from_engines(pair);
    Ok(res)
}

/// Sweep all mature, unfrozen L1 UTXOs to `recipient_address`.
pub async fn send_l1_max(
    recipient_address: &str,
    fee_rate_override: Option<u64>,
) -> Result<OnChainSendResult, String> {
    let _op = acquire_operation("Sweeping Scruple L1 balance…").await;
    clear_error_banners();
    let mut guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    let res = pair
        .onchain
        .send_max(recipient_address, fee_rate_override)
        .await
        .map_err(|e| record_scruple_error(&e))?;
    sync_signals_from_engines(pair);
    Ok(res)
}

/// Execute an Ownership-Proven FSS-RBF fee bump on a pending outgoing L1 transaction.
pub async fn bump_l1_tx_fee(
    old_txid: &str,
    additional_fee_grains: u64,
) -> Result<OnChainSendResult, String> {
    let _op = acquire_operation("Bumping L1 fee (FSS-RBF)…").await;
    clear_error_banners();
    let mut guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    let res = pair
        .onchain
        .bump_tx_fee(old_txid, additional_fee_grains)
        .await
        .map_err(|e| record_scruple_error(&e))?;
    sync_signals_from_engines(pair);
    Ok(res)
}

/// Send an exact bearer SIP-0002 `scashA...` eCash token.
pub async fn send_ecash_bearer(
    fed_id_hex: Option<&str>,
    amount_grains: u64,
    memo: &str,
) -> Result<SendResult, String> {
    let _op = acquire_operation("Proving STARK & creating eCash token…").await;
    clear_error_banners();
    let mut guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    let fed_id = resolve_target_fed_id(pair, fed_id_hex)?;
    let res = pair
        .ecash
        .send_bearer(&fed_id, amount_grains, memo)
        .await
        .map_err(|e| record_scruple_error(&e))?;
    sync_signals_from_engines(pair);
    Ok(res)
}

/// Send a P2PK-locked SIP-0002 `scashA...` eCash token (used by tips & Marketplace).
pub async fn send_ecash_p2pk(
    fed_id_hex: Option<&str>,
    amount_grains: u64,
    receiver_pk: [u8; PK_LEN],
    locktime: u64,
    secret_override: Option<Hash32>,
    memo: &str,
) -> Result<SendResult, String> {
    let _op = acquire_operation("Proving STARK & locking P2PK eCash…").await;
    clear_error_banners();
    let mut guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    let fed_id = resolve_target_fed_id(pair, fed_id_hex)?;
    let res = pair
        .ecash
        .send_p2pk(&fed_id, amount_grains, receiver_pk, locktime, secret_override, memo)
        .await
        .map_err(|e| record_scruple_error(&e))?;
    sync_signals_from_engines(pair);
    Ok(res)
}

/// Receive and immediately swap-on-receipt a bearer or P2PK `scashA...` token into fresh HD notes.
pub async fn receive_ecash_token(raw_token: &str) -> Result<EcashNote, String> {
    let _op = acquire_operation("Proving STARK & claiming eCash token…").await;
    clear_error_banners();
    let mut guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    let (note, _) = pair
        .ecash
        .receive_token(raw_token)
        .await
        .map_err(|e| record_scruple_error(&e))?;
    sync_signals_from_engines(pair);
    Ok(note)
}

/// Request an L1 -> eCash mint quote (for depositing from an external L1 wallet).
pub async fn request_mint_quote(
    fed_id_hex: Option<&str>,
    amount_grains: u64,
) -> Result<MintQuote, String> {
    let _op = acquire_operation("Requesting deposit quote…").await;
    clear_error_banners();
    let mut guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    let fed_id = resolve_target_fed_id(pair, fed_id_hex)?;
    let quote = pair
        .ecash
        .request_mint_quote(&fed_id, amount_grains)
        .await
        .map_err(|e| record_scruple_error(&e))?;
    sync_signals_from_engines(pair);
    Ok(quote)
}

/// 1-click L1 On-Chain -> SIP-0002 eCash bridge deposit.
pub async fn bridge_deposit_l1_to_ecash(
    fed_id_hex: Option<&str>,
    amount_grains: u64,
    fee_rate_override: Option<u64>,
) -> Result<BridgeDepositResult, String> {
    let _op = acquire_operation("Bridging L1 -> eCash…").await;
    clear_error_banners();
    let mut guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    let fed_id = resolve_target_fed_id(pair, fed_id_hex)?;
    let ScrupleEnginePair {
        ecash, onchain, ..
    } = pair;
    let res = deposit_l1_to_ecash(onchain, ecash, &fed_id, amount_grains, fee_rate_override)
        .await
        .map_err(|e| record_scruple_error(&e))?;
    sync_signals_from_engines(pair);
    Ok(res)
}

/// 1-click SIP-0002 eCash -> L1 On-Chain bridge withdrawal to a fresh receive address.
pub async fn bridge_withdraw_ecash_to_l1(
    fed_id_hex: Option<&str>,
    amount_grains: u64,
    speed: MeltSpeed,
) -> Result<BridgeWithdrawResult, String> {
    let _op = acquire_operation("Proving STARK & bridging eCash -> L1…").await;
    clear_error_banners();
    let mut guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    let fed_id = resolve_target_fed_id(pair, fed_id_hex)?;
    let ScrupleEnginePair {
        ecash, onchain, ..
    } = pair;
    let res = withdraw_ecash_to_l1(onchain, ecash, &fed_id, amount_grains, speed)
        .await
        .map_err(|e| record_scruple_error(&e))?;
    sync_signals_from_engines(pair);
    Ok(res)
}

/// Run padded SIP-0002 §3.6 `/v1/restore` recovery on a federation from the 24-word Funding Key.
pub async fn restore_ecash_federation(fed_id_hex: Option<&str>) -> Result<RestoreSummary, String> {
    let _op = acquire_operation("Restoring eCash notes from seed…").await;
    clear_error_banners();
    let mut guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    let fed_id = resolve_target_fed_id(pair, fed_id_hex)?;
    let summary = pair
        .ecash
        .restore_federation(&fed_id, 50)
        .await
        .map_err(|e| record_scruple_error(&e))?;
    sync_signals_from_engines(pair);
    Ok(summary)
}

/// Migrate notes sitting in a retired commitment tree into the federation's active tree before sunset.
pub async fn migrate_retired_ecash_notes(fed_id_hex: &str) -> Result<usize, String> {
    let _op = acquire_operation("Proving STARK & migrating retired notes…").await;
    clear_error_banners();
    let fed_id = parse_fed_id_hex(fed_id_hex)?;
    let mut guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    let count = pair
        .ecash
        .migrate_retired_notes(&fed_id)
        .await
        .map_err(|e| record_scruple_error(&e))?;
    sync_signals_from_engines(pair);
    Ok(count)
}

/// Verify on-chain via `scruple-electrum` that `txid` pays at least `min_amount_grains`
/// to `expected_address` (used by Marketplace merchants verifying Kind-17 L1 receipts).
#[cfg(feature = "marketplace")]
pub async fn verify_l1_payment(
    txid: &str,
    expected_address: &str,
    min_amount_grains: u64,
) -> Result<Option<(u64, bool)>, String> {
    if min_amount_grains == 0 {
        return Err("Expected Scruple L1 payment amount must be greater than 0 grains".into());
    }
    let guard = SCRUPLE_ENGINES.lock().await;
    if let Some(pair) = guard.as_ref() {
        return pair
            .onchain
            .verify_payment_to_address(txid, expected_address, min_amount_grains)
            .await
            .map_err(|e| e.to_string());
    }
    drop(guard);

    // Fallback stateless Electrum verification even if the merchant's L1 wallet isn't loaded yet.
    let electrum_url = SCRUPLE_WALLET.resolve().prefs().peek().electrum_url.clone();
    let client = nostrblue_scruple::onchain::ElectrumClient::new(
        electrum_url,
        Some(Network::Mainnet),
        Arc::new(PlatformScrupleTransport),
    );
    let (expected_ver, expected_hash) =
        nostrblue_protocol::scruple_tips::parse_scruple_l1_address(expected_address)
            .map(|(_, v, h)| (v, h))?;
    let Some(raw_hex) = client
        .get_raw_transaction(txid.trim())
        .await
        .map_err(|e| e.to_string())?
    else {
        return Ok(None);
    };
    let raw_bytes = hex::decode(raw_hex.trim()).map_err(|e| format!("invalid tx hex: {e}"))?;
    let tx = nostrblue_scruple::onchain::Transaction::from_bytes(&raw_bytes)?;
    let actual_txid = hex::encode(tx.txid());
    if !actual_txid.eq_ignore_ascii_case(txid.trim()) {
        return Err("fetched raw transaction txid does not match requested txid".into());
    }
    let paid: u64 = tx
        .outputs
        .iter()
        .filter(|o| o.addr_version == expected_ver && o.addr_hash == expected_hash)
        .map(|o| o.amount)
        .sum();
    if paid < min_amount_grains {
        return Ok(None);
    }
    let hist = client
        .get_address_history(&[hex::encode(expected_hash)], 50, 0)
        .await
        .unwrap_or_default();
    let confirmed = hist
        .iter()
        .find(|h| h.txid.eq_ignore_ascii_case(&actual_txid))
        .map(|h| h.confirmed)
        .unwrap_or(false);
    Ok(Some((paid, confirmed)))
}
