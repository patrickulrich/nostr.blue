//! Bitcoin Cash (`/bchwallet`) wallet lifecycle, engine holder, and high-level operations.

use std::sync::{Arc, LazyLock};

use dioxus::prelude::*;
use nostr::event::{EventBuilder, Kind};
use nostr::filter::Filter;
use nostr::key::PublicKey;
use nostrblue_bch::{
    verify_payment_to_address, BchDerivationScheme, BchError, BchFeeEstimate, BchNetwork,
    BchOutputRecipient, BchPaymentVerification, BchSendResult, BchWalletEngine, StrandedTipReceipt,
};
use nostrblue_protocol::bch_tips::{
    LEGACY_BCH_WALLET_D_TAG, LEGACY_WALLET_DELETED_SENTINEL,
};
use nostrblue_protocol::bch_uri::validate_mainnet_wif;
use tokio::sync::Mutex;

use super::fulcrum_ws::{
    disconnect_fulcrum_ws, get_or_connect_transport, stop_fulcrum_ws, try_get_active_transport,
};
use super::monitors::{ensure_background_monitors_started, stop_background_monitors};
use super::operation_gate::acquire_operation;
use super::signals::{
    project_engine_state_granular, BchPrefsData, BchWalletStatus, BchWalletStoreStoreExt,
    BCH_WALLET,
};
use super::storage::{
    bch_wallet_storage_key, legacy_bch_wallet_storage_key, PlatformBchClock, PlatformBchStorage,
};
use nostrblue_bch::BchStorage;
use sha2::{Digest, Sha256};
use crate::stores::nostr_client::{self, FetchProfile, FetchTarget};
use crate::stores::publish_queue::{self, types::QueueEventType};
use crate::stores::{auth_store, onboarding, user_prefs};

pub(crate) type BchEngine = BchWalletEngine<PlatformBchStorage, PlatformBchClock>;

pub(crate) struct BchEngineHolder {
    pub owner_pubkey: String,
    pub seed_fingerprint: String,
    pub engine: BchEngine,
}

fn bch_seed_fingerprint_8hex(mnemonic: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"nostrblue-bch-seed-fp-v1:");
    hasher.update(mnemonic.trim().as_bytes());
    let digest = hasher.finalize();
    hex::encode(&digest[..4])
}

pub(crate) static BCH_ENGINE: LazyLock<Mutex<Option<BchEngineHolder>>> =
    LazyLock::new(|| Mutex::new(None));
static BCH_ENGINE_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Drop the in-memory BCH wallet engine immediately (called on logout / account switch).
pub fn clear_engine() {
    let clear_gen = BCH_ENGINE_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    if let Ok(mut guard) = BCH_ENGINE.try_lock() {
        *guard = None;
    } else {
        crate::platform::spawn::spawn_cleanup_catch_unwind("bch_clear_engine", async move {
            let mut guard = BCH_ENGINE.lock().await;
            if BCH_ENGINE_GEN.load(std::sync::atomic::Ordering::SeqCst) == clear_gen {
                *guard = None;
            }
        });
    }
}

fn active_pubkey_hex() -> Option<String> {
    auth_store::get_pubkey().map(|s| s.trim().to_ascii_lowercase())
}

fn terms_storage_key(pubkey: &str) -> String {
    format!("bch_terms_accepted/{pubkey}")
}

/// Check whether the active account has accepted Bitcoin Cash wallet terms
/// (satisfied automatically if unified app-wide terms are accepted).
pub fn check_terms_accepted() -> bool {
    if dioxus_core::Runtime::try_current().is_none() {
        return false;
    }
    if BCH_WALLET.resolve().terms_accepted().peek().unwrap_or(false) {
        return true;
    }
    if onboarding::has_accepted_app_terms() {
        BCH_WALLET.resolve().terms_accepted().set(Some(true));
        return true;
    }
    let Some(pk) = active_pubkey_hex() else {
        return false;
    };
    let accepted = crate::platform::storage::get::<bool>(&terms_storage_key(&pk)).unwrap_or(false);
    if accepted {
        BCH_WALLET.resolve().terms_accepted().set(Some(true));
    }
    accepted
}

/// Persist BCH wallet terms acceptance locally and sync to encrypted `UserPrefsBlob`.
pub async fn accept_terms() -> Result<(), String> {
    if let Some(pk) = active_pubkey_hex() {
        let _ = crate::platform::storage::set(&terms_storage_key(&pk), &true);
    }
    if auth_store::is_authenticated()
        && let Err(e) = user_prefs::sidecar::publish_main_now().await
    {
        log::warn!("bch::accept_terms: main blob publish deferred ({e})");
    }
    if dioxus_core::Runtime::try_current().is_some() {
        BCH_WALLET.resolve().terms_accepted().set(Some(true));
    }
    Ok(())
}

/// Apply synced BCH terms acceptance version from `UserPrefsBlob`.
pub fn apply_bch_terms(version: u32) {
    if version >= 1 {
        if let Some(pk) = active_pubkey_hex() {
            let _ = crate::platform::storage::set(&terms_storage_key(&pk), &true);
        }
        if dioxus_core::Runtime::try_current().is_some() {
            BCH_WALLET.resolve().terms_accepted().set(Some(true));
        }
    }
}

/// Apply synced non-secret BCH preferences from `UserPrefsBlob`.
pub fn apply_bch_prefs(prefs: BchPrefsData) {
    if dioxus_core::Runtime::try_current().is_some() {
        BCH_WALLET.resolve().prefs().set(prefs);
    }
}

/// Update and persist synced BCH preferences.
pub fn update_bch_prefs<F: FnOnce(&mut BchPrefsData)>(f: F) {
    if dioxus_core::Runtime::try_current().is_none() {
        return;
    }
    let mut prefs = BCH_WALLET.resolve().prefs().peek().clone();
    f(&mut prefs);
    BCH_WALLET.resolve().prefs().set(prefs);
    crate::platform::spawn::spawn_forever_catch_unwind(
        "bch_prefs_enqueue",
        user_prefs::sidecar::enqueue_main_from_signals(),
    );
}

/// Returns `true` when the active account's BCH wallet engine is initialized and ready.
pub fn is_wallet_ready() -> bool {
    if dioxus_core::Runtime::try_current().is_none() {
        return false;
    }
    *BCH_WALLET.resolve().status().peek() == BchWalletStatus::Ready
}

pub(crate) fn sync_signals_from_holder(holder: &BchEngineHolder) {
    let recv = holder
        .engine
        .current_receive_address()
        .ok()
        .map(|a| a.cashaddr);
    let tip = holder
        .engine
        .published_tip_address()
        .ok()
        .map(|a| a.cashaddr);
    let all_ext = holder.engine.all_external_cashaddrs();
    let xpub = holder.engine.account_xpub().ok();
    let legacy_count = onboarding::load_legacy_bch_mnemonics().len();
    project_engine_state_granular(
        holder.engine.state(),
        recv,
        tip,
        all_ext,
        xpub,
        legacy_count,
    );
}

fn subscribe_watched_if_connected(holder: &BchEngineHolder) {
    if let Some(transport) = try_get_active_transport() {
        transport.subscribe_scripthashes(holder.engine.watched_scripthashes());
    }
}

/// Return all known receive CashAddrs for the signed-in user (all derived HD external
/// addresses + published tip address + current receive address), deduplicated.
pub fn all_own_receive_addresses() -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut push = |addr: String| {
        let lower = addr.to_ascii_lowercase();
        if !lower.is_empty() && seen.insert(lower) {
            out.push(addr);
        }
    };
    if dioxus_core::Runtime::try_current().is_some() {
        let store = BCH_WALLET.resolve();
        if let Some(a) = store.published_tip_address().peek().clone() {
            push(a);
        }
        if let Some(a) = store.current_receive_address().peek().clone() {
            push(a);
        }
        for a in store.all_external_addresses().peek().iter() {
            push(a.clone());
        }
        if let Some(pk) = active_pubkey_hex()
            && let Some(info) = super::signals::peek_recipient_info(&pk)
        {
            for a in info.addresses {
                push(a);
            }
        }
    }
    out
}

fn custom_server_pref() -> Option<String> {
    dioxus_core::Runtime::try_current()?;
    BCH_WALLET
        .resolve()
        .prefs()
        .peek()
        .custom_server_url
        .clone()
}

/// Initialize the opt-in Bitcoin Cash wallet for the active account.
///
/// Works seamlessly with BOTH 12-word (`V2`) and 24-word (`V3`) Unified Funding Keys,
/// hydrates last-known UTXOs immediately from encrypted `NBB1` storage, connects to
/// the verified Fulcrum WSS pool, and starts live push monitors.
pub async fn init_wallet() -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let pk = active_pubkey_hex().ok_or("Sign in to initialize Bitcoin Cash Wallet")?;
    let _op = acquire_operation("Opening Bitcoin Cash wallet…").await;

    let Some(mnemonic) = onboarding::load_funds_mnemonic() else {
        if dioxus_core::Runtime::try_current().is_some() {
            BCH_WALLET
                .resolve()
                .status()
                .set(BchWalletStatus::NeedsFundingKey);
        }
        return Ok(());
    };
    let seed_fp = bch_seed_fingerprint_8hex(&mnemonic);

    {
        let mut guard = BCH_ENGINE.lock().await;
        if let Some(holder) = guard.as_ref()
            && holder.owner_pubkey == pk
            && holder.seed_fingerprint == seed_fp
        {
            sync_signals_from_holder(holder);
            if dioxus_core::Runtime::try_current().is_some() {
                BCH_WALLET.resolve().status().set(BchWalletStatus::Ready);
            }
            return Ok(());
        } else if guard.is_some() {
            // Different account or rotated Funding Key (e.g. 12w -> 24w upgrade).
            *guard = None;
        }
    }

    if dioxus_core::Runtime::try_current().is_some() {
        let store = BCH_WALLET.resolve();
        store.status().set(BchWalletStatus::Loading);
        store.last_error().set(None);
    }

    let storage = Arc::new(PlatformBchStorage);
    let clock = Arc::new(PlatformBchClock);
    let storage_key = bch_wallet_storage_key(&pk, &seed_fp);
    // One-time transparent migration from legacy pubkey-only `bch_wallet_{pk}` blob:
    // copy into the seed-fingerprinted key ONLY if the legacy blob decrypts cleanly under
    // the current seed. After a 12w -> 24w upgrade the legacy blob belongs to the old seed
    // and fails AEAD open — leaving it untouched prevents permanently bricking `/bchwallet`.
    if matches!(storage.load_blob(&storage_key).await, Ok(None)) {
        let legacy_key = legacy_bch_wallet_storage_key(&pk);
        if let Ok(Some(legacy_blob)) = storage.load_blob(&legacy_key).await {
            if BchEngine::load_or_create(
                &mnemonic,
                BchNetwork::Mainnet,
                legacy_key.clone(),
                storage.clone(),
                clock.clone(),
            )
            .await
            .is_ok()
            {
                let _ = storage.save_blob(&storage_key, &legacy_blob).await;
                log::info!("Migrated legacy BCH wallet blob to seed-scoped key for {pk}");
            } else {
                log::info!(
                    "Legacy BCH wallet blob for {pk} belongs to a superseded Funding Key; initializing fresh seed-scoped BCH wallet"
                );
            }
        }
    }
    let engine = BchEngine::load_or_create(&mnemonic, BchNetwork::Mainnet, storage_key, storage, clock)
        .await
        .map_err(|e| {
            let msg = e.to_string();
            if dioxus_core::Runtime::try_current().is_some() {
                BCH_WALLET
                    .resolve()
                    .status()
                    .set(BchWalletStatus::Error(msg.clone()));
            }
            msg
        })?;

    if !auth_store::session_current(session_gen) {
        return Ok(());
    }

    let watched_shs = engine.watched_scripthashes();
    {
        let mut guard = BCH_ENGINE.lock().await;
        if !auth_store::session_current(session_gen) {
            return Ok(());
        }
        BCH_ENGINE_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let holder = BchEngineHolder {
            owner_pubkey: pk.clone(),
            seed_fingerprint: seed_fp,
            engine,
        };
        sync_signals_from_holder(&holder);
        *guard = Some(holder);
    }

    if dioxus_core::Runtime::try_current().is_some() {
        BCH_WALLET.resolve().status().set(BchWalletStatus::Ready);
    }

    // Hydrate persisted verified BCH tip records for this account and wake any parked own-pubkey tips.
    super::verifier::load_persisted_verified_tips(&pk);
    let own_addrs = all_own_receive_addresses();
    if !own_addrs.is_empty() {
        super::verifier::drain_tip_events_for_resolved_address(&pk, &own_addrs);
    }

    // Connect lazily to Fulcrum WSS and perform an atomic initial sync (transient outages
    // keep hydrated NBB1 balances intact and surface a non-fatal error notice).
    match get_or_connect_transport(custom_server_pref().as_deref()).await {
        Ok(transport) => {
            transport.subscribe_scripthashes(watched_shs);
            let mut guard = BCH_ENGINE.lock().await;
            if let Some(ref mut holder) = *guard {
                match holder.engine.sync(&transport).await {
                    Ok(_) => {
                        sync_signals_from_holder(holder);
                        if dioxus_core::Runtime::try_current().is_some() {
                            BCH_WALLET.resolve().last_error().set(None);
                        }
                    }
                    Err(e) => {
                        log::warn!("BCH initial Fulcrum sync failed (cached balance preserved): {e}");
                        if dioxus_core::Runtime::try_current().is_some() {
                            BCH_WALLET.resolve().last_error().set(Some(e.to_string()));
                        }
                    }
                }
            }
        }
        Err(e) => {
            log::warn!("BCH Fulcrum connect failed (offline mode): {e}");
            if dioxus_core::Runtime::try_current().is_some() {
                BCH_WALLET.resolve().last_error().set(Some(e.to_string()));
            }
        }
    }

    if !auth_store::session_current(session_gen) {
        return Ok(());
    }
    ensure_background_monitors_started();

    // Non-intrusive metadata probe for an existing legacy NIP-44 `d = "bchnostr/tip-wallet"`
    // event (NEVER auto-decrypts; only sets a UI hint so the user can choose 1-click sweep).
    crate::platform::spawn::spawn_forever_catch_unwind("bch_probe_legacy_wallet", async move {
        if !auth_store::session_current(session_gen) {
            return;
        }
        if let Ok(exists) = probe_legacy_tip_wallet_exists(&pk).await
            && auth_store::session_current(session_gen)
            && dioxus_core::Runtime::try_current().is_some()
        {
            BCH_WALLET
                .resolve()
                .has_legacy_tip_wallet_backup()
                .set(exists);
        }
    });

    Ok(())
}

/// Sync wallet UTXOs, history, DSProofs, and chain tip atomically against Fulcrum.
pub async fn sync_wallet() -> Result<(), String> {
    let _op = acquire_operation("Syncing Bitcoin Cash wallet…").await;
    let transport = get_or_connect_transport(custom_server_pref().as_deref())
        .await
        .map_err(|e| e.to_string())?;
    let mut guard = BCH_ENGINE.lock().await;
    let holder = guard.as_mut().ok_or("Bitcoin Cash wallet is not initialized")?;
    holder.engine.sync(&transport).await.map_err(|e| {
        let msg = e.to_string();
        if dioxus_core::Runtime::try_current().is_some() {
            BCH_WALLET.resolve().last_error().set(Some(msg.clone()));
        }
        msg
    })?;
    transport.subscribe_scripthashes(holder.engine.watched_scripthashes());
    sync_signals_from_holder(holder);
    if dioxus_core::Runtime::try_current().is_some() {
        BCH_WALLET.resolve().last_error().set(None);
    }
    Ok(())
}

/// Run a full BIP-44 gap-limit (20) discovery rescan across External & Change chains.
pub async fn full_rescan_wallet() -> Result<(), String> {
    let _op = acquire_operation("Rescanning BIP-44 Bitcoin Cash addresses…").await;
    let transport = get_or_connect_transport(custom_server_pref().as_deref())
        .await
        .map_err(|e| e.to_string())?;
    let mut guard = BCH_ENGINE.lock().await;
    let holder = guard.as_mut().ok_or("Bitcoin Cash wallet is not initialized")?;
    holder
        .engine
        .full_rescan(&transport)
        .await
        .map_err(|e| e.to_string())?;
    transport.subscribe_scripthashes(holder.engine.watched_scripthashes());
    sync_signals_from_holder(holder);
    if dioxus_core::Runtime::try_current().is_some() {
        BCH_WALLET.resolve().last_error().set(None);
    }
    Ok(())
}

/// Advance to the next fresh HD receive address and subscribe it on Fulcrum.
pub async fn allocate_receive_address() -> Result<String, String> {
    let _op = acquire_operation("Deriving fresh CashAddr…").await;
    let mut guard = BCH_ENGINE.lock().await;
    let holder = guard.as_mut().ok_or("Bitcoin Cash wallet is not initialized")?;
    let next = holder
        .engine
        .next_fresh_receive_address()
        .await
        .map_err(|e| e.to_string())?;
    subscribe_watched_if_connected(holder);
    sync_signals_from_holder(holder);
    Ok(next.cashaddr)
}

/// Rotate the dedicated published Nostr tip address to a fresh unused external index
/// and publish it across configured discovery layers (`kind:10133` + optional legacy).
pub async fn rotate_and_publish_tip_address() -> Result<String, String> {
    let new_addr = {
        let _op = acquire_operation("Rotating BCH tip address…").await;
        let mut guard = BCH_ENGINE.lock().await;
        let holder = guard.as_mut().ok_or("Bitcoin Cash wallet is not initialized")?;
        let next = holder
            .engine
            .rotate_published_tip_address()
            .await
            .map_err(|e| e.to_string())?;
        subscribe_watched_if_connected(holder);
        sync_signals_from_holder(holder);
        next.cashaddr
    };
    super::tips::publish_my_bch_address(&new_addr, None).await?;
    Ok(new_addr)
}

/// Freeze or unfreeze an individual UTXO outpoint (`"<txid>:<vout>"`) for coin control.
pub async fn set_utxo_frozen(outpoint: &str, frozen: bool) -> Result<(), String> {
    let _op = acquire_operation("Updating coin control…").await;
    let mut guard = BCH_ENGINE.lock().await;
    let holder = guard.as_mut().ok_or("Bitcoin Cash wallet is not initialized")?;
    holder
        .engine
        .set_utxo_frozen(outpoint, frozen)
        .await
        .map_err(|e| e.to_string())?;
    sync_signals_from_holder(holder);
    Ok(())
}

/// Save a strictly local encrypted label on a UTXO outpoint.
pub async fn set_utxo_label(outpoint: &str, label: Option<String>) -> Result<(), String> {
    let _op = acquire_operation("Saving UTXO label…").await;
    let mut guard = BCH_ENGINE.lock().await;
    let holder = guard.as_mut().ok_or("Bitcoin Cash wallet is not initialized")?;
    holder
        .engine
        .set_utxo_label(outpoint, label)
        .await
        .map_err(|e| e.to_string())?;
    sync_signals_from_holder(holder);
    Ok(())
}

/// Save a strictly local encrypted memo on a transaction (NEVER broadcast on Nostr).
pub async fn set_tx_memo(txid: &str, memo: Option<String>) -> Result<(), String> {
    let _op = acquire_operation("Saving local note…").await;
    let mut guard = BCH_ENGINE.lock().await;
    let holder = guard.as_mut().ok_or("Bitcoin Cash wallet is not initialized")?;
    holder
        .engine
        .set_tx_memo(txid, memo)
        .await
        .map_err(|e| e.to_string())?;
    sync_signals_from_holder(holder);
    Ok(())
}

/// Update the custom Fulcrum WSS server preference, reconnect, and sync.
pub async fn set_custom_server_url(server_url: Option<String>) -> Result<(), String> {
    let cleaned = server_url
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(ref u) = cleaned
        && !u.starts_with("wss://")
        && !u.starts_with("ws://")
    {
        return Err("Custom Fulcrum server must start with wss:// or ws://".to_string());
    }
    update_bch_prefs(|p| p.custom_server_url = cleaned);
    // Disconnect only the transport so the live push monitor channel (`PUSH_EVENT_TX`)
    // remains registered for the new connection.
    disconnect_fulcrum_ws();
    if is_wallet_ready() {
        sync_wallet().await?;
    }
    Ok(())
}

/// Estimate exact multi-input fee against the wallet's actual spendable UTXOs.
pub async fn estimate_send_fee(
    recipient_cashaddr: &str,
    amount_sats: u64,
    op_return_data: Option<&[u8]>,
    fee_rate_override: Option<u64>,
) -> Result<BchFeeEstimate, String> {
    let guard = BCH_ENGINE.lock().await;
    let holder = guard.as_ref().ok_or("Bitcoin Cash wallet is not initialized")?;
    holder
        .engine
        .estimate_fee(recipient_cashaddr, amount_sats, op_return_data, fee_rate_override)
        .map_err(|e| e.to_string())
}

/// Estimate exact multi-input `Send Max` against the wallet's actual spendable UTXOs.
pub async fn estimate_send_max_fee(
    recipient_cashaddr: &str,
    fee_rate_override: Option<u64>,
) -> Result<BchFeeEstimate, String> {
    let guard = BCH_ENGINE.lock().await;
    let holder = guard.as_ref().ok_or("Bitcoin Cash wallet is not initialized")?;
    holder
        .engine
        .estimate_send_max(recipient_cashaddr, None, fee_rate_override)
        .map_err(|e| e.to_string())
}

/// Send exact `amount_sats` on Bitcoin Cash, returning typed [`BchError`] so callers can
/// distinguish `BroadcastAmbiguous` from definite pre-mempool rejections.
pub async fn send_bch(
    recipient_cashaddr: &str,
    amount_sats: u64,
    op_return_data: Option<&[u8]>,
    local_memo: Option<String>,
    fee_rate_override: Option<u64>,
) -> Result<BchSendResult, BchError> {
    let _op = acquire_operation("Broadcasting Bitcoin Cash transaction…").await;
    let transport = get_or_connect_transport(custom_server_pref().as_deref()).await?;
    let mut guard = BCH_ENGINE.lock().await;
    let holder = guard
        .as_mut()
        .ok_or_else(|| BchError::InvalidArgument("Bitcoin Cash wallet is not initialized".into()))?;
    let res = holder
        .engine
        .send(
            &transport,
            recipient_cashaddr,
            amount_sats,
            op_return_data,
            local_memo,
            fee_rate_override,
        )
        .await;
    transport.subscribe_scripthashes(holder.engine.watched_scripthashes());
    sync_signals_from_holder(holder);
    res
}

/// Send to multiple BCH recipients in one transaction (e.g., tip splits or multi-merchant settlement).
#[allow(dead_code)]
pub async fn send_bch_many(
    recipients: &[BchOutputRecipient],
    op_return_data: Option<&[u8]>,
    local_memo: Option<String>,
    fee_rate_override: Option<u64>,
) -> Result<BchSendResult, BchError> {
    let _op = acquire_operation("Broadcasting multi-output BCH transaction…").await;
    let transport = get_or_connect_transport(custom_server_pref().as_deref()).await?;
    let mut guard = BCH_ENGINE.lock().await;
    let holder = guard
        .as_mut()
        .ok_or_else(|| BchError::InvalidArgument("Bitcoin Cash wallet is not initialized".into()))?;
    let res = holder
        .engine
        .send_many(
            &transport,
            recipients,
            op_return_data,
            local_memo,
            fee_rate_override,
        )
        .await;
    transport.subscribe_scripthashes(holder.engine.watched_scripthashes());
    sync_signals_from_holder(holder);
    res
}

/// Rebroadcast a stored WAL raw transaction (e.g., after an ambiguous broadcast timeout).
pub async fn rebroadcast_pending_bch_tx(txid: &str) -> Result<String, String> {
    let _op = acquire_operation("Rebroadcasting pending BCH transaction…").await;
    let transport = get_or_connect_transport(custom_server_pref().as_deref())
        .await
        .map_err(|e| e.to_string())?;
    let mut guard = BCH_ENGINE.lock().await;
    let holder = guard.as_mut().ok_or("Bitcoin Cash wallet is not initialized")?;
    let res = holder
        .engine
        .rebroadcast_pending_tx(&transport, txid)
        .await
        .map_err(|e| e.to_string());
    sync_signals_from_holder(holder);
    res
}

/// Verify an ambiguous pending tx is absent from Fulcrum and safely release its spend locks.
/// Returns `Ok(true)` if locks were released, `Ok(false)` if the tx was actually found on-chain.
pub async fn release_ambiguous_bch_tx(txid: &str) -> Result<bool, String> {
    let _op = acquire_operation("Checking ambiguous BCH transaction on Fulcrum…").await;
    let transport = get_or_connect_transport(custom_server_pref().as_deref())
        .await
        .map_err(|e| e.to_string())?;
    let mut guard = BCH_ENGINE.lock().await;
    let holder = guard.as_mut().ok_or("Bitcoin Cash wallet is not initialized")?;
    let res = holder
        .engine
        .release_ambiguous_tx(&transport, txid)
        .await
        .map_err(|e| e.to_string());
    sync_signals_from_holder(holder);
    res
}

/// Sweep all spendable non-token BCH UTXOs (`Send Max`) to `recipient_cashaddr`.
pub async fn send_bch_max(
    recipient_cashaddr: &str,
    local_memo: Option<String>,
    fee_rate_override: Option<u64>,
) -> Result<BchSendResult, BchError> {
    let _op = acquire_operation("Sending full spendable BCH balance…").await;
    let transport = get_or_connect_transport(custom_server_pref().as_deref()).await?;
    let mut guard = BCH_ENGINE.lock().await;
    let holder = guard
        .as_mut()
        .ok_or_else(|| BchError::InvalidArgument("Bitcoin Cash wallet is not initialized".into()))?;
    let res = holder
        .engine
        .send_max(&transport, recipient_cashaddr, None, local_memo, fee_rate_override)
        .await;
    transport.subscribe_scripthashes(holder.engine.watched_scripthashes());
    sync_signals_from_holder(holder);
    res
}

/// Consolidate up to 100 smallest spendable UTXOs into a single clean HD change output.
pub async fn consolidate_utxos() -> Result<BchSendResult, String> {
    let _op = acquire_operation("Consolidating small BCH UTXOs…").await;
    let transport = get_or_connect_transport(custom_server_pref().as_deref())
        .await
        .map_err(|e| e.to_string())?;
    let mut guard = BCH_ENGINE.lock().await;
    let holder = guard.as_mut().ok_or("Bitcoin Cash wallet is not initialized")?;
    let res = holder
        .engine
        .consolidate_utxos(&transport, None)
        .await
        .map_err(|e| e.to_string())?;
    transport.subscribe_scripthashes(holder.engine.watched_scripthashes());
    sync_signals_from_holder(holder);
    Ok(res)
}

/// Sweep all clean BCH UTXOs from a compressed (`K`/`L`) or uncompressed (`5`) WIF key
/// (including local QR-scanned gift stamps) into this wallet's HD receive address.
pub async fn sweep_wif(wif: &str) -> Result<BchSendResult, String> {
    let _op = acquire_operation("Sweeping WIF paper wallet / stamp…").await;
    let transport = get_or_connect_transport(custom_server_pref().as_deref())
        .await
        .map_err(|e| e.to_string())?;
    let mut guard = BCH_ENGINE.lock().await;
    let holder = guard.as_mut().ok_or("Bitcoin Cash wallet is not initialized")?;
    let res = holder
        .engine
        .sweep_wif(&transport, wif, None)
        .await
        .map_err(|e| e.to_string())?;
    transport.subscribe_scripthashes(holder.engine.watched_scripthashes());
    sync_signals_from_holder(holder);
    Ok(res)
}

/// Sweep clean BCH UTXOs from an external 12/24-word BIP-39 phrase into this wallet.
pub async fn sweep_external_mnemonic(
    external_mnemonic: &str,
    scheme: BchDerivationScheme,
) -> Result<BchSendResult, String> {
    let _op = acquire_operation("Sweeping external BCH recovery phrase…").await;
    let transport = get_or_connect_transport(custom_server_pref().as_deref())
        .await
        .map_err(|e| e.to_string())?;
    let mut guard = BCH_ENGINE.lock().await;
    let holder = guard.as_mut().ok_or("Bitcoin Cash wallet is not initialized")?;
    let res = holder
        .engine
        .sweep_external_mnemonic(&transport, external_mnemonic, scheme, None)
        .await
        .map_err(|e| e.to_string())?;
    transport.subscribe_scripthashes(holder.engine.watched_scripthashes());
    sync_signals_from_holder(holder);
    Ok(res)
}

/// Sweep any BCH left on prior Funding Keys archived during a 12-word -> 24-word upgrade.
/// Returns `Ok(Vec::new())` (not an error) when archived keys are already empty.
pub async fn sweep_archived_legacy_bch_mnemonics() -> Result<Vec<BchSendResult>, String> {
    let archived = onboarding::load_legacy_bch_mnemonics();
    if archived.is_empty() {
        return Ok(Vec::new());
    }
    let mut results = Vec::new();
    let mut fatal_err = None;
    for phrase in archived {
        match sweep_external_mnemonic(&phrase, BchDerivationScheme::StandardBip44Coin145).await {
            Ok(res) => results.push(res),
            Err(e)
                if e.to_ascii_lowercase().contains("insufficient")
                    || e.to_ascii_lowercase().contains("dust") => {}
            Err(e) => fatal_err = Some(e),
        }
    }
    if results.is_empty() {
        if let Some(err) = fatal_err {
            Err(err)
        } else {
            Ok(Vec::new())
        }
    } else {
        Ok(results)
    }
}

/// Dismiss the archived legacy Funding Keys sweep banner after verifying keys are empty.
pub fn dismiss_archived_legacy_bch_mnemonics() {
    let count = onboarding::load_legacy_bch_mnemonics().len();
    update_bch_prefs(|p| p.dismissed_legacy_mnemonics_count = count);
}

/// Non-intrusive metadata-only check whether the signed-in user has an encrypted legacy
/// `kind:30078` (`d = "bchnostr/tip-wallet"`) event on relays or local DB.
/// NEVER calls `nip44_decrypt` automatically so external signers are never popped on login.
async fn probe_legacy_tip_wallet_exists(pubkey_hex: &str) -> Result<bool, String> {
    let pk = PublicKey::parse(pubkey_hex).map_err(|e| e.to_string())?;
    let filter = Filter::new()
        .author(pk)
        .kind(Kind::ApplicationSpecificData)
        .identifier(LEGACY_BCH_WALLET_D_TAG)
        .limit(1);
    let events = nostr_client::fetch(FetchTarget::Auto(vec![filter]), FetchProfile::Discovery)
        .await
        .map_err(|e| e.to_string())?;
    let Some(newest) = events.into_iter().max_by_key(|e| e.created_at) else {
        return Ok(false);
    };
    if newest.content.trim().is_empty() {
        return Ok(false);
    }
    // Respect non-secret tombstone marker tag so swept & tombstoned backups never re-trigger.
    let is_tombstoned_tag = newest.tags.iter().any(|t| {
        let s = t.as_slice();
        s.len() >= 2 && s[0] == "status" && s[1].eq_ignore_ascii_case("tombstoned")
    });
    if is_tombstoned_tag {
        return Ok(false);
    }
    let newest_id = newest.id.to_hex();
    let dismissed = dioxus_core::Runtime::try_current().is_some()
        && BCH_WALLET
            .resolve()
            .prefs()
            .peek()
            .dismissed_legacy_wallet_event_id
            .as_deref()
            .is_some_and(|id| id.eq_ignore_ascii_case(&newest_id));
    Ok(!dismissed)
}

/// Strictly user-initiated 1-click decrypt, sweep, and optional tombstone of an existing
/// legacy NIP-44 `kind:30078` (`d = "bchnostr/tip-wallet"`) single-WIF backup.
pub async fn sweep_legacy_nostr_tip_wallet(tombstone_after_sweep: bool) -> Result<BchSendResult, String> {
    let pk_hex = active_pubkey_hex().ok_or("Not authenticated")?;
    let pk = PublicKey::parse(&pk_hex).map_err(|e| e.to_string())?;
    let filter = Filter::new()
        .author(pk)
        .kind(Kind::ApplicationSpecificData)
        .identifier(LEGACY_BCH_WALLET_D_TAG)
        .limit(1);
    let events = nostr_client::fetch(FetchTarget::Auto(vec![filter]), FetchProfile::Discovery)
        .await
        .map_err(|e| format!("Failed to fetch legacy tip-wallet backup: {e}"))?;
    let newest = events
        .into_iter()
        .max_by_key(|e| e.created_at)
        .ok_or("No legacy encrypted BCH tip-wallet backup found on relays.")?;
    let newest_id = newest.id.to_hex();

    let signer = crate::stores::signer::get_signer()
        .ok_or("No active signer available to decrypt legacy wallet backup.")?;
    let decrypted = signer
        .as_nostr_signer()
        .nip44_decrypt(&pk, newest.content.trim())
        .await
        .map_err(|e| format!("Failed to decrypt legacy BCH tip-wallet backup: {e}"))?;
    let trimmed = decrypted.trim();
    if trimmed.is_empty() || trimmed == LEGACY_WALLET_DELETED_SENTINEL {
        update_bch_prefs(|p| p.dismissed_legacy_wallet_event_id = Some(newest_id));
        if dioxus_core::Runtime::try_current().is_some() {
            BCH_WALLET
                .resolve()
                .has_legacy_tip_wallet_backup()
                .set(false);
        }
        return Err("Legacy BCH tip-wallet backup was already deleted (tombstoned).".to_string());
    }

    // Legacy backup content is either a bare WIF string or JSON `{ "wif": "..." }`.
    let wif = if validate_mainnet_wif(trimmed).is_ok() {
        trimmed.to_string()
    } else if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
        ["wif", "privateKey", "private_key", "key"]
            .iter()
            .find_map(|k| val.get(*k).and_then(|v| v.as_str()))
            .map(str::trim)
            .filter(|s| validate_mainnet_wif(s).is_ok())
            .map(str::to_string)
            .ok_or("Decrypted legacy tip-wallet backup does not contain a valid mainnet WIF key.")?
    } else {
        return Err("Decrypted legacy tip-wallet backup does not contain a valid mainnet WIF key.".to_string());
    };

    let result = sweep_wif(&wif).await?;

    if tombstone_after_sweep {
        let encrypted_tombstone = signer
            .as_nostr_signer()
            .nip44_encrypt(&pk, LEGACY_WALLET_DELETED_SENTINEL)
            .await
            .map_err(|e| format!("Swept funds ({}) but failed to encrypt tombstone: {e}", result.txid))?;
        let builder = EventBuilder::new(Kind::ApplicationSpecificData, encrypted_tombstone).tags(vec![
            nostr::event::Tag::custom("d", vec![LEGACY_BCH_WALLET_D_TAG.to_string()]),
            nostr::event::Tag::custom("status", vec!["tombstoned".to_string()]),
        ]);
        if let Ok(tomb_ev) = publish_queue::enqueue_builder(builder, QueueEventType::Bch).await {
            update_bch_prefs(|p| p.dismissed_legacy_wallet_event_id = Some(tomb_ev.id.to_hex()));
        } else {
            update_bch_prefs(|p| p.dismissed_legacy_wallet_event_id = Some(newest_id));
        }
        if dioxus_core::Runtime::try_current().is_some() {
            BCH_WALLET
                .resolve()
                .has_legacy_tip_wallet_backup()
                .set(false);
        }
    } else {
        update_bch_prefs(|p| p.dismissed_legacy_wallet_event_id = Some(newest_id));
        if dioxus_core::Runtime::try_current().is_some() {
            BCH_WALLET
                .resolve()
                .has_legacy_tip_wallet_backup()
                .set(false);
        }
    }

    Ok(result)
}

/// Record a stranded tip receipt (tx broadcast on-chain, Nostr receipt publish failed).
pub(crate) async fn record_stranded_receipt(receipt: StrandedTipReceipt) {
    let mut guard = BCH_ENGINE.lock().await;
    if let Some(ref mut holder) = *guard {
        let _ = holder.engine.record_stranded_receipt(receipt).await;
        sync_signals_from_holder(holder);
    }
}

/// Remove a stranded tip receipt after retry succeeds or user dismisses it.
pub async fn clear_stranded_receipt(txid: &str) {
    let mut guard = BCH_ENGINE.lock().await;
    if let Some(ref mut holder) = *guard {
        let _ = holder.engine.clear_stranded_receipt(txid).await;
        sync_signals_from_holder(holder);
    }
}

/// Verify an on-chain BCH transaction paying any of `expected_addresses` (`>= min_sats`)
/// using Fulcrum raw-tx parsing, DSProof check, optional `min_timestamp` anti-replay floor,
/// and optional SPV Merkle verification.
#[cfg_attr(not(feature = "marketplace"), allow(dead_code))]
pub async fn verify_bch_payment(
    txid: &str,
    expected_addresses: &[String],
    min_sats: u64,
    min_timestamp: Option<u64>,
    require_spv_if_confirmed: bool,
) -> Result<BchPaymentVerification, String> {
    let transport = get_or_connect_transport(custom_server_pref().as_deref())
        .await
        .map_err(|e| e.to_string())?;
    let verification = verify_payment_to_address(
        &transport,
        BchNetwork::Mainnet,
        txid,
        expected_addresses,
        min_sats,
        require_spv_if_confirmed,
    )
    .await
    .map_err(|e| e.to_string())?;
    if let Some(min_ts) = min_timestamp
        && let Some(bt) = verification.block_time
        && bt < min_ts
    {
        return Err(format!(
            "Transaction was confirmed before this order was created (block_time={bt} < min_ts={min_ts}; possible historical tx replay)"
        ));
    }
    Ok(verification)
}

/// Clear non-fatal error banner in `/bchwallet`.
pub fn clear_error_banner() {
    if dioxus_core::Runtime::try_current().is_some() {
        BCH_WALLET.resolve().last_error().set(None);
    }
}

/// Stop monitors & Fulcrum WSS cleanly (used by `reset_bch_state`).
pub(crate) fn shutdown_runtime() {
    stop_background_monitors();
    stop_fulcrum_ws();
    clear_engine();
}
