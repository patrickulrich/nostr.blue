//! Bitcoin Cash (`/bchwallet`) wallet lifecycle, engine bridge, and high-level operations.

use std::sync::{LazyLock, Mutex as StdMutex};

use dioxus::prelude::*;
use nostr::event::{EventBuilder, Kind};
use nostr::filter::Filter;
use nostr::key::PublicKey;
use nostrblue_protocol::bch_tips::{
    is_legacy_wallet_event_tombstoned, LEGACY_BCH_WALLET_D_TAG, LEGACY_WALLET_DELETED_ALT,
    LEGACY_WALLET_DELETED_SENTINEL,
};
use nostrblue_protocol::bch_types::{
    BchDerivationScheme, BchError, BchFeeEstimate, BchHeaderSyncStatus, BchOutputRecipient,
    BchPaymentVerification, BchProjectedSnapshot, BchSendResult, BchSigScheme, BchSweepRemainder,
    BchWorkerRequest, BchWorkerResponse, StrandedTipReceipt,
};
use nostrblue_protocol::bch_uri::validate_mainnet_wif;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::engine_client::{call_bch_engine, shutdown_sync};
use super::monitors::{ensure_background_monitors_started, stop_background_monitors};
use super::operation_gate::acquire_operation;
use super::signals::{
    project_snapshot_granular, BchPrefsData, BchWalletStatus, BchWalletStoreStoreExt, BCH_WALLET,
};
use super::storage::{bch_wallet_storage_key, legacy_bch_wallet_storage_key};
use crate::stores::nostr_client::{self, FetchProfile, FetchTarget};
use crate::stores::publish_queue::{self, types::QueueEventType};
use crate::stores::{auth_store, onboarding};

static ACTIVE_BCH_SEED_FP: LazyLock<StdMutex<Option<(String, String)>>> =
    LazyLock::new(|| StdMutex::new(None));

fn bch_seed_fingerprint_8hex(mnemonic: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"nostrblue-bch-seed-fp-v1:");
    hasher.update(mnemonic.trim().as_bytes());
    let digest = hasher.finalize();
    hex::encode(&digest[..4])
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

pub(crate) fn check_bch_session_matches(
    session_current: bool,
    active_pk: Option<&str>,
    expected_pk_hex: &str,
) -> Result<(), String> {
    if !session_current {
        return Err("Session changed; aborting Bitcoin Cash operation.".to_string());
    }
    let expected = expected_pk_hex.trim();
    if expected.is_empty()
        || !active_pk.is_some_and(|cur| cur.trim().eq_ignore_ascii_case(expected))
    {
        return Err("Active account changed; aborting Bitcoin Cash operation.".to_string());
    }
    Ok(())
}

pub(crate) fn ensure_bch_session_matches(
    session_gen: u64,
    expected_pk_hex: &str,
) -> Result<(), String> {
    let active_pk = active_pubkey_hex();
    check_bch_session_matches(
        auth_store::session_current(session_gen),
        active_pk.as_deref(),
        expected_pk_hex,
    )
}

fn ensure_bch_session_current(session_gen: u64, expected_pk: Option<&str>) -> Result<(), String> {
    if let Some(pk) = expected_pk {
        ensure_bch_session_matches(session_gen, pk)
    } else if !auth_store::session_current(session_gen) {
        Err("Session changed; aborting Bitcoin Cash operation.".to_string())
    } else {
        Ok(())
    }
}

fn terms_storage_key(pubkey: &str) -> String {
    format!("bch_terms_accepted/{pubkey}")
}

/// Check whether the active account has accepted Bitcoin Cash wallet terms
/// (satisfied automatically if unified app-wide terms are accepted).
pub fn check_terms_accepted() -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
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
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex();
    if let Some(ref pk) = expected_pk {
        let _ = crate::platform::storage::set(&terms_storage_key(pk), &true);
    }
    if auth_store::is_authenticated()
        && let Err(e) = crate::lifecycle::run_prefs_publish_now_hook().await
    {
        log::warn!("bch::accept_terms: main blob publish deferred ({e})");
    }
    if ensure_bch_session_current(session_gen, expected_pk.as_deref()).is_ok()
        && dioxus::core::Runtime::try_current().is_some()
    {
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
        if dioxus::core::Runtime::try_current().is_some() {
            BCH_WALLET.resolve().terms_accepted().set(Some(true));
        }
    }
}

/// Apply synced non-secret BCH preferences from `UserPrefsBlob`.
pub fn apply_bch_prefs(prefs: BchPrefsData) {
    if dioxus::core::Runtime::try_current().is_some() {
        BCH_WALLET.resolve().prefs().set(prefs);
    }
}

/// Update and persist synced BCH preferences.
pub fn update_bch_prefs<F: FnOnce(&mut BchPrefsData)>(f: F) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let mut prefs = BCH_WALLET.resolve().prefs().peek().clone();
    f(&mut prefs);
    BCH_WALLET.resolve().prefs().set(prefs);
    crate::platform::spawn::spawn_forever_catch_unwind(
        "bch_prefs_enqueue",
        crate::lifecycle::run_prefs_enqueue_main_hooks(),
    );
}

/// Returns `true` when the active account's BCH wallet engine is initialized and ready.
pub fn is_wallet_ready() -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    *BCH_WALLET.resolve().status().peek() == BchWalletStatus::Ready
}

pub(crate) fn apply_projected_snapshot(snapshot: &BchProjectedSnapshot) {
    let legacy_count = onboarding::load_legacy_bch_mnemonics().len();
    project_snapshot_granular(snapshot, legacy_count);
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
    if dioxus::core::Runtime::try_current().is_some() {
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
    dioxus::core::Runtime::try_current()?;
    BCH_WALLET
        .resolve()
        .prefs()
        .peek()
        .custom_server_url
        .clone()
}

fn sig_scheme_pref() -> BchSigScheme {
    if dioxus::core::Runtime::try_current().is_some()
        && BCH_WALLET.resolve().prefs().peek().use_schnorr_signatures
    {
        BchSigScheme::Schnorr2019
    } else {
        BchSigScheme::Ecdsa
    }
}

/// Initialize the opt-in Bitcoin Cash wallet for the active account.
pub async fn init_wallet() -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let pk = active_pubkey_hex().ok_or("Sign in to initialize Bitcoin Cash Wallet")?;
    let _op = acquire_operation("Opening Bitcoin Cash wallet…").await;
    if !auth_store::session_current(session_gen) {
        return Ok(());
    }

    let Some(mnemonic) = onboarding::load_funds_mnemonic() else {
        if auth_store::session_current(session_gen)
            && dioxus::core::Runtime::try_current().is_some()
        {
            BCH_WALLET
                .resolve()
                .status()
                .set(BchWalletStatus::NeedsFundingKey);
        }
        return Ok(());
    };
    let seed_fp = bch_seed_fingerprint_8hex(&mnemonic);

    if auth_store::session_current(session_gen) && dioxus::core::Runtime::try_current().is_some() {
        let store = BCH_WALLET.resolve();
        if *store.status().peek() != BchWalletStatus::Ready {
            store.status().set(BchWalletStatus::Loading);
        }
        store.last_error().set(None);
    }

    let storage_key = bch_wallet_storage_key(&pk, &seed_fp);
    let legacy_storage_key = legacy_bch_wallet_storage_key(&pk);

    let snapshot = match call_bch_engine(BchWorkerRequest::Init {
        owner_pubkey: pk.clone(),
        seed_fingerprint: seed_fp.clone(),
        mnemonic: mnemonic.to_string(),
        storage_key,
        legacy_storage_key,
    })
    .await
    {
        Ok(BchWorkerResponse::Snapshot { snapshot }) => snapshot,
        Ok(_) => return Err("Unexpected response from BCH Init".to_string()),
        Err(msg) => {
            if !auth_store::session_current(session_gen) {
                return Ok(());
            }
            if dioxus::core::Runtime::try_current().is_some() {
                BCH_WALLET
                    .resolve()
                    .status()
                    .set(BchWalletStatus::Error(msg.clone()));
            }
            return Err(msg);
        }
    };

    if !auth_store::session_current(session_gen) {
        return Ok(());
    }

    *ACTIVE_BCH_SEED_FP
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some((pk.clone(), seed_fp));

    apply_projected_snapshot(&snapshot);
    if dioxus::core::Runtime::try_current().is_some() {
        BCH_WALLET.resolve().status().set(BchWalletStatus::Ready);
    }

    // Hydrate persisted verified BCH tip records for this account and wake any parked own-pubkey tips.
    super::verifier::load_persisted_verified_tips(&pk);
    let own_addrs = all_own_receive_addresses();
    if !own_addrs.is_empty() {
        super::verifier::drain_tip_events_for_resolved_address(&pk, &own_addrs);
    }

    // Connect lazily to Fulcrum WSS and perform an atomic initial sync.
    // `BchWalletEngine::sync` iteratively expands BIP-44 gap addresses (up to 20 rounds / 400
    // addresses) in a single pass with zero redundant RPCs, so both fresh restores (`last_sync_secs
    // == 0`) and returning sessions discover full gap chains automatically; transient outages keep
    // hydrated NBB1 balances intact and surface a non-fatal error notice.
    match call_bch_engine(BchWorkerRequest::Sync {
        custom_server: custom_server_pref(),
    })
    .await
    {
        Ok(BchWorkerResponse::Snapshot { snapshot }) => {
            if auth_store::session_current(session_gen) {
                apply_projected_snapshot(&snapshot);
                if dioxus::core::Runtime::try_current().is_some() {
                    BCH_WALLET.resolve().last_error().set(None);
                }
            }
        }
        Ok(_) => {}
        Err(e) => {
            log::warn!("BCH initial Fulcrum sync failed (cached balance preserved): {e}");
            if auth_store::session_current(session_gen)
                && dioxus::core::Runtime::try_current().is_some()
            {
                BCH_WALLET.resolve().last_error().set(Some(e));
            }
        }
    }

    if !auth_store::session_current(session_gen) {
        return Ok(());
    }
    ensure_background_monitors_started();

    // Non-intrusive metadata probe for an existing legacy NIP-44 `d = "bchnostr/tip-wallet"` event.
    crate::platform::spawn::spawn_forever_catch_unwind("bch_probe_legacy_wallet", async move {
        if ensure_bch_session_matches(session_gen, &pk).is_err() {
            return;
        }
        if let Ok(detected_event_id) = probe_legacy_tip_wallet_exists(&pk).await
            && ensure_bch_session_matches(session_gen, &pk).is_ok()
            && dioxus::core::Runtime::try_current().is_some()
        {
            let store = BCH_WALLET.resolve();
            store
                .has_legacy_tip_wallet_backup()
                .set(detected_event_id.is_some());
            store.legacy_tip_wallet_event_id().set(detected_event_id);
        }
    });

    Ok(())
}

/// Sync wallet UTXOs, history, DSProofs, and chain tip atomically against Fulcrum.
pub async fn sync_wallet() -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex();
    let _op = acquire_operation("Syncing Bitcoin Cash wallet…").await;
    ensure_bch_session_current(session_gen, expected_pk.as_deref())?;
    match call_bch_engine(BchWorkerRequest::Sync {
        custom_server: custom_server_pref(),
    })
    .await
    {
        Ok(BchWorkerResponse::Snapshot { snapshot }) => {
            if ensure_bch_session_current(session_gen, expected_pk.as_deref()).is_ok() {
                apply_projected_snapshot(&snapshot);
                if dioxus::core::Runtime::try_current().is_some() {
                    BCH_WALLET.resolve().last_error().set(None);
                }
            }
            Ok(())
        }
        Ok(_) => Err("Unexpected response from BCH Sync".to_string()),
        Err(msg) => {
            if ensure_bch_session_current(session_gen, expected_pk.as_deref()).is_ok()
                && dioxus::core::Runtime::try_current().is_some()
            {
                BCH_WALLET.resolve().last_error().set(Some(msg.clone()));
            }
            Err(msg)
        }
    }
}

/// Run a full BIP-44 gap-limit (20) discovery rescan across External & Change chains.
pub async fn full_rescan_wallet() -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex();
    let _op = acquire_operation("Rescanning BIP-44 Bitcoin Cash addresses…").await;
    ensure_bch_session_current(session_gen, expected_pk.as_deref())?;
    match call_bch_engine(BchWorkerRequest::FullRescan {
        custom_server: custom_server_pref(),
    })
    .await?
    {
        BchWorkerResponse::Snapshot { snapshot } => {
            ensure_bch_session_current(session_gen, expected_pk.as_deref())?;
            apply_projected_snapshot(&snapshot);
            if dioxus::core::Runtime::try_current().is_some() {
                BCH_WALLET.resolve().last_error().set(None);
            }
            Ok(())
        }
        _ => Err("Unexpected response from BCH FullRescan".to_string()),
    }
}

/// Advance to the next fresh HD receive address and subscribe it on Fulcrum.
pub async fn allocate_receive_address() -> Result<String, String> {
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex();
    let _op = acquire_operation("Deriving fresh CashAddr…").await;
    ensure_bch_session_current(session_gen, expected_pk.as_deref())?;
    match call_bch_engine(BchWorkerRequest::AllocateReceiveAddress).await? {
        BchWorkerResponse::AddressWithSnapshot { cashaddr, snapshot } => {
            ensure_bch_session_current(session_gen, expected_pk.as_deref())?;
            apply_projected_snapshot(&snapshot);
            Ok(cashaddr)
        }
        _ => Err("Unexpected response from BCH AllocateReceiveAddress".to_string()),
    }
}

/// Rotate the dedicated published Nostr tip address to a fresh unused external index
/// and publish it across configured discovery layers (`kind:10133` + optional legacy).
pub async fn rotate_and_publish_tip_address() -> Result<String, String> {
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex();
    let new_addr = {
        let _op = acquire_operation("Rotating BCH tip address…").await;
        ensure_bch_session_current(session_gen, expected_pk.as_deref())?;
        match call_bch_engine(BchWorkerRequest::RotatePublishedTipAddress).await? {
            BchWorkerResponse::AddressWithSnapshot { cashaddr, snapshot } => {
                ensure_bch_session_current(session_gen, expected_pk.as_deref())?;
                apply_projected_snapshot(&snapshot);
                cashaddr
            }
            _ => return Err("Unexpected response from BCH RotatePublishedTipAddress".to_string()),
        }
    };
    ensure_bch_session_current(session_gen, expected_pk.as_deref())?;
    super::tips::publish_my_bch_address(&new_addr, None).await?;
    Ok(new_addr)
}

/// Freeze or unfreeze an individual UTXO outpoint (`"<txid>:<vout>"`) for coin control.
pub async fn set_utxo_frozen(outpoint: &str, frozen: bool) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex();
    let _op = acquire_operation("Updating coin control…").await;
    ensure_bch_session_current(session_gen, expected_pk.as_deref())?;
    match call_bch_engine(BchWorkerRequest::SetUtxoFrozen {
        outpoint: outpoint.to_string(),
        frozen,
    })
    .await?
    {
        BchWorkerResponse::Snapshot { snapshot } => {
            ensure_bch_session_current(session_gen, expected_pk.as_deref())?;
            apply_projected_snapshot(&snapshot);
            Ok(())
        }
        _ => Err("Unexpected response from BCH SetUtxoFrozen".to_string()),
    }
}

/// Save a strictly local encrypted label on a UTXO outpoint.
pub async fn set_utxo_label(outpoint: &str, label: Option<String>) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex();
    let _op = acquire_operation("Saving UTXO label…").await;
    ensure_bch_session_current(session_gen, expected_pk.as_deref())?;
    match call_bch_engine(BchWorkerRequest::SetUtxoLabel {
        outpoint: outpoint.to_string(),
        label,
    })
    .await?
    {
        BchWorkerResponse::Snapshot { snapshot } => {
            ensure_bch_session_current(session_gen, expected_pk.as_deref())?;
            apply_projected_snapshot(&snapshot);
            Ok(())
        }
        _ => Err("Unexpected response from BCH SetUtxoLabel".to_string()),
    }
}

/// Save a strictly local encrypted memo on a transaction (NEVER broadcast on Nostr).
pub async fn set_tx_memo(txid: &str, memo: Option<String>) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex();
    let _op = acquire_operation("Saving local note…").await;
    ensure_bch_session_current(session_gen, expected_pk.as_deref())?;
    match call_bch_engine(BchWorkerRequest::SetTxMemo {
        txid: txid.to_string(),
        memo,
    })
    .await?
    {
        BchWorkerResponse::Snapshot { snapshot } => {
            ensure_bch_session_current(session_gen, expected_pk.as_deref())?;
            apply_projected_snapshot(&snapshot);
            Ok(())
        }
        _ => Err("Unexpected response from BCH SetTxMemo".to_string()),
    }
}

/// Update the custom Fulcrum WSS server preference, reconnect, and sync.
pub async fn set_custom_server_url(server_url: Option<String>) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex();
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
    let _ = call_bch_engine(BchWorkerRequest::DisconnectFulcrum).await;
    ensure_bch_session_current(session_gen, expected_pk.as_deref())?;
    if is_wallet_ready() {
        sync_wallet().await?;
    }
    Ok(())
}

/// Run a forward ASERT SPV header-chain sync step now and schedule background catch-up
/// if additional batches remain.
pub async fn sync_headers_now() -> Result<BchHeaderSyncStatus, String> {
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex();
    match call_bch_engine(BchWorkerRequest::SyncHeaders {
        custom_server: custom_server_pref(),
        max_batches: Some(8),
    })
    .await?
    {
        BchWorkerResponse::HeaderSyncStatus { status } => {
            ensure_bch_session_current(session_gen, expected_pk.as_deref())?;
            super::monitors::update_header_sync_signals(
                status.verified_height,
                status.target_height,
                status.synced,
            );
            if status.reorg_fork_height.is_some() {
                super::monitors::trigger_debounced_sync();
            }
            if !status.synced {
                super::monitors::trigger_header_sync_catchup();
            }
            Ok(status)
        }
        _ => Err("Unexpected response from BCH SyncHeaders".to_string()),
    }
}

/// Clear the local unencrypted SPV header cache so the next sync re-verifies from the anchor.
pub async fn reset_header_cache() -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex();
    match call_bch_engine(BchWorkerRequest::ResetHeaders).await? {
        BchWorkerResponse::Ok => {
            ensure_bch_session_current(session_gen, expected_pk.as_deref())?;
            super::monitors::update_header_sync_signals(0, 0, false);
            if is_wallet_ready() {
                super::monitors::trigger_header_sync_catchup();
            }
            Ok(())
        }
        _ => Err("Unexpected response from BCH ResetHeaders".to_string()),
    }
}

/// Estimate exact multi-input fee against the wallet's actual spendable UTXOs.
pub async fn estimate_send_fee(
    recipient_cashaddr: &str,
    amount_sats: u64,
    op_return_data: Option<&[u8]>,
    fee_rate_override: Option<u64>,
) -> Result<BchFeeEstimate, String> {
    match call_bch_engine(BchWorkerRequest::EstimateSendFee {
        recipient_cashaddr: recipient_cashaddr.to_string(),
        amount_sats,
        op_return_data: op_return_data.map(|b| b.to_vec()),
        fee_rate_override,
        sig_scheme: sig_scheme_pref(),
    })
    .await?
    {
        BchWorkerResponse::FeeEstimate { estimate } => Ok(estimate),
        _ => Err("Unexpected response from BCH EstimateSendFee".to_string()),
    }
}

/// Estimate exact multi-input `Send Max` against the wallet's actual spendable UTXOs.
pub async fn estimate_send_max_fee(
    recipient_cashaddr: &str,
    fee_rate_override: Option<u64>,
) -> Result<BchFeeEstimate, String> {
    match call_bch_engine(BchWorkerRequest::EstimateSendMaxFee {
        recipient_cashaddr: recipient_cashaddr.to_string(),
        fee_rate_override,
        sig_scheme: sig_scheme_pref(),
    })
    .await?
    {
        BchWorkerResponse::FeeEstimate { estimate } => Ok(estimate),
        _ => Err("Unexpected response from BCH EstimateSendMaxFee".to_string()),
    }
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
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex();
    let _op = acquire_operation("Broadcasting Bitcoin Cash transaction…").await;
    ensure_bch_session_current(session_gen, expected_pk.as_deref()).map_err(BchError::InvalidTx)?;
    match call_bch_engine(BchWorkerRequest::Send {
        custom_server: custom_server_pref(),
        recipient_cashaddr: recipient_cashaddr.to_string(),
        amount_sats,
        op_return_data: op_return_data.map(|b| b.to_vec()),
        local_memo,
        fee_rate_override,
        sig_scheme: sig_scheme_pref(),
    })
    .await
    {
        Ok(BchWorkerResponse::SendResult { result, snapshot }) => {
            if let Some(snap) = snapshot
                && ensure_bch_session_current(session_gen, expected_pk.as_deref()).is_ok()
            {
                apply_projected_snapshot(&snap);
            }
            result
        }
        Ok(_) => Err(BchError::Transport("Unexpected response from BCH Send".into())),
        Err(e) => Err(BchError::Transport(e)),
    }
}

/// Send to multiple BCH recipients in one transaction (e.g., tip splits or multi-merchant settlement).
#[allow(dead_code)]
pub async fn send_bch_many(
    recipients: &[BchOutputRecipient],
    op_return_data: Option<&[u8]>,
    local_memo: Option<String>,
    fee_rate_override: Option<u64>,
) -> Result<BchSendResult, BchError> {
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex();
    let _op = acquire_operation("Broadcasting multi-output BCH transaction…").await;
    ensure_bch_session_current(session_gen, expected_pk.as_deref()).map_err(BchError::InvalidTx)?;
    match call_bch_engine(BchWorkerRequest::SendMany {
        custom_server: custom_server_pref(),
        recipients: recipients.to_vec(),
        op_return_data: op_return_data.map(|b| b.to_vec()),
        local_memo,
        fee_rate_override,
        sig_scheme: sig_scheme_pref(),
    })
    .await
    {
        Ok(BchWorkerResponse::SendResult { result, snapshot }) => {
            if let Some(snap) = snapshot
                && ensure_bch_session_current(session_gen, expected_pk.as_deref()).is_ok()
            {
                apply_projected_snapshot(&snap);
            }
            result
        }
        Ok(_) => Err(BchError::Transport(
            "Unexpected response from BCH SendMany".into(),
        )),
        Err(e) => Err(BchError::Transport(e)),
    }
}

/// Rebroadcast a stored WAL raw transaction (e.g., after an ambiguous broadcast timeout).
pub async fn rebroadcast_pending_bch_tx(txid: &str) -> Result<String, String> {
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex();
    let _op = acquire_operation("Rebroadcasting pending BCH transaction…").await;
    ensure_bch_session_current(session_gen, expected_pk.as_deref())?;
    match call_bch_engine(BchWorkerRequest::RebroadcastPendingTx {
        custom_server: custom_server_pref(),
        txid: txid.to_string(),
    })
    .await?
    {
        BchWorkerResponse::StringWithSnapshot { value, snapshot } => {
            if ensure_bch_session_current(session_gen, expected_pk.as_deref()).is_ok() {
                apply_projected_snapshot(&snapshot);
            }
            Ok(value)
        }
        _ => Err("Unexpected response from BCH RebroadcastPendingTx".to_string()),
    }
}

/// Verify an ambiguous pending tx is absent from Fulcrum and safely release its spend locks.
pub async fn release_ambiguous_bch_tx(txid: &str) -> Result<bool, String> {
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex();
    let _op = acquire_operation("Checking ambiguous BCH transaction on Fulcrum…").await;
    ensure_bch_session_current(session_gen, expected_pk.as_deref())?;
    match call_bch_engine(BchWorkerRequest::ReleaseAmbiguousTx {
        custom_server: custom_server_pref(),
        txid: txid.to_string(),
    })
    .await?
    {
        BchWorkerResponse::BoolWithSnapshot { value, snapshot } => {
            if ensure_bch_session_current(session_gen, expected_pk.as_deref()).is_ok() {
                apply_projected_snapshot(&snapshot);
            }
            Ok(value)
        }
        _ => Err("Unexpected response from BCH ReleaseAmbiguousTx".to_string()),
    }
}

/// Sweep all spendable non-token BCH UTXOs (`Send Max`) to `recipient_cashaddr`.
pub async fn send_bch_max(
    recipient_cashaddr: &str,
    local_memo: Option<String>,
    fee_rate_override: Option<u64>,
) -> Result<BchSendResult, BchError> {
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex();
    let _op = acquire_operation("Sending full spendable BCH balance…").await;
    ensure_bch_session_current(session_gen, expected_pk.as_deref()).map_err(BchError::InvalidTx)?;
    match call_bch_engine(BchWorkerRequest::SendMax {
        custom_server: custom_server_pref(),
        recipient_cashaddr: recipient_cashaddr.to_string(),
        local_memo,
        fee_rate_override,
        sig_scheme: sig_scheme_pref(),
    })
    .await
    {
        Ok(BchWorkerResponse::SendResult { result, snapshot }) => {
            if let Some(snap) = snapshot
                && ensure_bch_session_current(session_gen, expected_pk.as_deref()).is_ok()
            {
                apply_projected_snapshot(&snap);
            }
            result
        }
        Ok(_) => Err(BchError::Transport(
            "Unexpected response from BCH SendMax".into(),
        )),
        Err(e) => Err(BchError::Transport(e)),
    }
}

/// Consolidate up to 100 smallest spendable UTXOs into a single clean HD change output.
pub async fn consolidate_utxos() -> Result<BchSendResult, String> {
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex();
    let _op = acquire_operation("Consolidating small BCH UTXOs…").await;
    ensure_bch_session_current(session_gen, expected_pk.as_deref())?;
    match call_bch_engine(BchWorkerRequest::ConsolidateUtxos {
        custom_server: custom_server_pref(),
        sig_scheme: sig_scheme_pref(),
    })
    .await?
    {
        BchWorkerResponse::SendResult { result, snapshot } => {
            if let Some(snap) = snapshot
                && ensure_bch_session_current(session_gen, expected_pk.as_deref()).is_ok()
            {
                apply_projected_snapshot(&snap);
            }
            result.map_err(|e| e.to_string())
        }
        _ => Err("Unexpected response from BCH ConsolidateUtxos".to_string()),
    }
}

async fn sweep_wif_typed_for_session(
    wif: &str,
    session_gen: u64,
    expected_pk: Option<&str>,
) -> Result<BchSendResult, BchError> {
    let _op = acquire_operation("Sweeping WIF paper wallet / stamp…").await;
    ensure_bch_session_current(session_gen, expected_pk).map_err(BchError::InvalidTx)?;
    match call_bch_engine(BchWorkerRequest::SweepWif {
        custom_server: custom_server_pref(),
        wif: wif.to_string(),
        sig_scheme: sig_scheme_pref(),
    })
    .await
    {
        Ok(BchWorkerResponse::SendResult { result, snapshot }) => {
            if let Some(snap) = snapshot
                && ensure_bch_session_current(session_gen, expected_pk).is_ok()
            {
                apply_projected_snapshot(&snap);
            }
            result
        }
        Ok(_) => Err(BchError::Transport(
            "Unexpected response from BCH SweepWif".to_string(),
        )),
        Err(e) => Err(BchError::Transport(e)),
    }
}

async fn sweep_wif_typed(wif: &str) -> Result<BchSendResult, BchError> {
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex();
    sweep_wif_typed_for_session(wif, session_gen, expected_pk.as_deref()).await
}

/// Sweep all clean BCH UTXOs from a compressed (`K`/`L`) or uncompressed (`5`) WIF key
/// (including local QR-scanned gift stamps) into this wallet's HD receive address.
pub async fn sweep_wif(wif: &str) -> Result<BchSendResult, String> {
    sweep_wif_typed(wif).await.map_err(|e| e.to_string())
}

async fn sweep_external_mnemonic_typed_for_session(
    external_mnemonic: &str,
    scheme: BchDerivationScheme,
    session_gen: u64,
    expected_pk: Option<&str>,
) -> Result<BchSendResult, BchError> {
    let _op = acquire_operation("Sweeping external BCH recovery phrase…").await;
    ensure_bch_session_current(session_gen, expected_pk).map_err(BchError::InvalidTx)?;
    match call_bch_engine(BchWorkerRequest::SweepExternalMnemonic {
        custom_server: custom_server_pref(),
        external_mnemonic: external_mnemonic.to_string(),
        scheme,
        sig_scheme: sig_scheme_pref(),
    })
    .await
    {
        Ok(BchWorkerResponse::SendResult { result, snapshot }) => {
            if let Some(snap) = snapshot
                && ensure_bch_session_current(session_gen, expected_pk).is_ok()
            {
                apply_projected_snapshot(&snap);
            }
            result
        }
        Ok(_) => Err(BchError::Transport(
            "Unexpected response from BCH SweepExternalMnemonic".to_string(),
        )),
        Err(e) => Err(BchError::Transport(e)),
    }
}

/// Sweep clean BCH UTXOs from an external 12/24-word BIP-39 phrase into this wallet.
pub async fn sweep_external_mnemonic(
    external_mnemonic: &str,
    scheme: BchDerivationScheme,
) -> Result<BchSendResult, String> {
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex();
    sweep_external_mnemonic_typed_for_session(
        external_mnemonic,
        scheme,
        session_gen,
        expected_pk.as_deref(),
    )
    .await
    .map_err(|e| e.to_string())
}

/// Returns `true` if a sweep remainder contains any remaining clean, CashTokens,
/// immature coinbase, or sub-dust / uneconomical UTXOs that should be surfaced to the user.
pub fn has_any_sweep_remainder(rem: &BchSweepRemainder) -> bool {
    rem.has_unrecovered_funds() || rem.skipped_uneconomical_utxos > 0
}

pub fn format_sweep_remainder_notice(context: &str, rem: &BchSweepRemainder) -> String {
    let mut parts = Vec::new();
    if rem.remaining_clean_utxos > 0 {
        parts.push(format!(
            "{} clean UTXO(s) still remain — run another sweep pass to finish recovering them",
            rem.remaining_clean_utxos
        ));
    }
    if rem.skipped_cashtokens_utxos > 0 {
        parts.push(format!(
            "{} CashTokens UTXO(s) were skipped to prevent token burn",
            rem.skipped_cashtokens_utxos
        ));
    }
    if rem.skipped_immature_coinbase_utxos > 0 {
        parts.push(format!(
            "{} immature coinbase UTXO(s) awaiting 100 confirmations were skipped",
            rem.skipped_immature_coinbase_utxos
        ));
    }
    if rem.skipped_uneconomical_utxos > 0 {
        parts.push(format!(
            "{} sub-dust / uneconomical UTXO(s) were skipped (spend fee exceeds output value)",
            rem.skipped_uneconomical_utxos
        ));
    }
    let tail = if rem.has_unrecovered_funds() {
        "Backup/key was NOT dismissed — do NOT discard it yet."
    } else {
        "Only sub-dust uneconomical outputs remain on the source key."
    };
    format!(
        "Partial sweep ({context}): {}. {tail}",
        parts.join("; ")
    )
}

/// Sweep any BCH left on prior Funding Keys archived during a 12-word -> 24-word upgrade.
pub async fn sweep_archived_legacy_bch_mnemonics() -> Result<Vec<BchSendResult>, String> {
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex().ok_or("Not authenticated")?;
    let archived = onboarding::load_legacy_bch_mnemonics();
    if archived.is_empty() {
        return Ok(Vec::new());
    }
    let mut results = Vec::new();
    let mut fatal_err = None;
    for phrase in archived {
        ensure_bch_session_matches(session_gen, &expected_pk)?;
        match sweep_external_mnemonic_typed_for_session(
            &phrase,
            BchDerivationScheme::StandardBip44Coin145,
            session_gen,
            Some(&expected_pk),
        )
        .await
        {
            Ok(res) => results.push(res),
            Err(err) if classify_legacy_sweep_empty_error(&err).is_some() => {}
            Err(err) => fatal_err = Some(err.to_string()),
        }
    }
    ensure_bch_session_matches(session_gen, &expected_pk)?;
    if results.is_empty() {
        if let Some(err) = fatal_err {
            Err(err)
        } else {
            Ok(Vec::new())
        }
    } else {
        let mut agg = BchSweepRemainder::default();
        for r in &results {
            if let Some(ref rem) = r.sweep_remainder {
                agg.remaining_clean_utxos = agg
                    .remaining_clean_utxos
                    .saturating_add(rem.remaining_clean_utxos);
                agg.skipped_cashtokens_utxos = agg
                    .skipped_cashtokens_utxos
                    .saturating_add(rem.skipped_cashtokens_utxos);
                agg.skipped_immature_coinbase_utxos = agg
                    .skipped_immature_coinbase_utxos
                    .saturating_add(rem.skipped_immature_coinbase_utxos);
                agg.skipped_uneconomical_utxos = agg
                    .skipped_uneconomical_utxos
                    .saturating_add(rem.skipped_uneconomical_utxos);
            }
        }
        if agg.has_unrecovered_funds() {
            let mut notice = format_sweep_remainder_notice("archived Funding Key(s)", &agg);
            if let Some(err) = fatal_err {
                notice.push_str(&format!(" Additional sweep error: {err}"));
            }
            if dioxus::core::Runtime::try_current().is_some() {
                BCH_WALLET.resolve().last_error().set(Some(notice));
            }
        } else if let Some(err) = fatal_err
            && dioxus::core::Runtime::try_current().is_some()
        {
            BCH_WALLET.resolve().last_error().set(Some(format!(
                "Some archived Funding Key(s) could not be fully swept: {err}"
            )));
        }
        Ok(results)
    }
}

/// Dismiss the archived legacy Funding Keys sweep banner after verifying keys are empty.
pub fn dismiss_archived_legacy_bch_mnemonics() {
    let count = onboarding::load_legacy_bch_mnemonics().len();
    update_bch_prefs(|p| p.dismissed_legacy_mnemonics_count = count);
}

/// Outcome of decrypting and checking/sweeping a legacy encrypted Nostr BCH tip-wallet backup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LegacyTipWalletSweepOutcome {
    /// Broadcast a sweep transaction moving spendable BCH into the active HD wallet.
    Swept {
        result: BchSendResult,
        tombstoned_on_relays: bool,
        tombstone_warning: Option<String>,
    },
    /// Confirmed 0 spendable BCH (and 0 CashTokens / 0 immature coinbase UTXOs) on the legacy key.
    /// The warning banner is dismissed; if the user opted in via `tombstone_after_sweep`, the
    /// `kind:30078` backup was also tombstoned on relays.
    Empty {
        had_unspendable_dust: bool,
        tombstoned_on_relays: bool,
        tombstone_warning: Option<String>,
    },
    /// The `kind:30078` backup was already tombstoned (`__DELETED__` or empty); banner cleared.
    AlreadyRemoved,
}

/// Classify a `sweep_wif_typed` error for legacy tip-wallet cleanup.
///
/// Returns:
/// - `Some(false)` when Fulcrum verified 0 spendable BCH (and 0 CashTokens / immature coinbase).
/// - `Some(true)` when Fulcrum verified only unspendable sub-dust BCH (< dust floor after fees,
///   and 0 CashTokens / immature coinbase).
/// - `None` for every other error (CashTokens protection, immature coinbase, network/Fulcrum/
///   checkpoint/broadcast errors), which MUST fail closed without tombstoning or dismissing.
fn classify_legacy_sweep_empty_error(err: &BchError) -> Option<bool> {
    match err {
        BchError::InsufficientFunds { available: 0, .. } => Some(false),
        BchError::DustOutput { .. } => Some(true),
        _ => None,
    }
}

/// Dismiss the detected legacy encrypted Nostr BCH tip-wallet banner locally
/// without decrypting or modifying relay backups.
pub fn dismiss_legacy_nostr_tip_wallet() {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let store = BCH_WALLET.resolve();
    let detected_id = store.legacy_tip_wallet_event_id().peek().clone();
    if let Some(event_id) = detected_id {
        update_bch_prefs(|p| p.dismissed_legacy_wallet_event_id = Some(event_id));
    }
    store.has_legacy_tip_wallet_backup().set(false);
    store.legacy_tip_wallet_event_id().set(None);
}

/// Non-intrusive metadata-only check whether the signed-in user has an active, non-dismissed
/// legacy encrypted `kind:30078` (`d = "bchnostr/tip-wallet"`) event on relays or local DB.
/// Returns `Ok(Some(event_id_hex))` when the warning banner should be shown.
async fn probe_legacy_tip_wallet_exists(pubkey_hex: &str) -> Result<Option<String>, String> {
    let pk = PublicKey::parse(pubkey_hex).map_err(|e| e.to_string())?;
    let filter = Filter::new()
        .author(pk)
        .kind(Kind::ApplicationSpecificData)
        .identifier(LEGACY_BCH_WALLET_D_TAG)
        .limit(5);
    let events = nostr_client::fetch(FetchTarget::Auto(vec![filter]), FetchProfile::Discovery)
        .await
        .map_err(|e| e.to_string())?;
    let Some(newest) = events
        .into_iter()
        .filter(|e| {
            e.kind == Kind::ApplicationSpecificData
                && e.pubkey == pk
                && e.tags.identifier().as_deref() == Some(LEGACY_BCH_WALLET_D_TAG)
                && e.verify().is_ok()
        })
        .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
    else {
        return Ok(None);
    };
    if is_legacy_wallet_event_tombstoned(&newest) {
        return Ok(None);
    }
    let newest_id = newest.id.to_hex();
    let dismissed = dioxus::core::Runtime::try_current().is_some()
        && BCH_WALLET
            .resolve()
            .prefs()
            .peek()
            .dismissed_legacy_wallet_event_id
            .as_deref()
            .is_some_and(|id| id.eq_ignore_ascii_case(&newest_id));
    Ok((!dismissed).then_some(newest_id))
}

fn clear_legacy_tip_wallet_banner(dismissed_event_id: String) {
    update_bch_prefs(|p| p.dismissed_legacy_wallet_event_id = Some(dismissed_event_id));
    if dioxus::core::Runtime::try_current().is_some() {
        let store = BCH_WALLET.resolve();
        store.has_legacy_tip_wallet_backup().set(false);
        store.legacy_tip_wallet_event_id().set(None);
    }
}

fn build_legacy_wallet_tombstone_builder(
    encrypted_tombstone: String,
    tombstone_ts: nostr::types::Timestamp,
) -> EventBuilder {
    EventBuilder::new(Kind::ApplicationSpecificData, encrypted_tombstone)
        .custom_created_at(tombstone_ts)
        .tags(vec![
            nostr::event::Tag::identifier(LEGACY_BCH_WALLET_D_TAG),
            nostr::event::Tag::custom("status", vec!["tombstoned".to_string()]),
            nostr::event::Tag::custom("alt", vec![LEGACY_WALLET_DELETED_ALT.to_string()]),
        ])
}

async fn finalize_legacy_tip_wallet_cleanup(
    session_gen: u64,
    signer: &crate::stores::signer::SignerType,
    pk: &PublicKey,
    newest_id: String,
    newest_created_at_secs: u64,
    tombstone_on_relays: bool,
) -> (bool, Option<String>) {
    let pk_hex = pk.to_hex();
    if ensure_bch_session_matches(session_gen, &pk_hex).is_err() {
        return (
            false,
            Some("Session changed; skipped legacy BCH tip-wallet cleanup.".to_string()),
        );
    }

    let mut tombstoned = false;
    let mut tombstone_warning = None;
    let mut dismissed_id = newest_id;

    if tombstone_on_relays {
        match signer
            .as_nostr_signer()
            .nip44_encrypt(pk, LEGACY_WALLET_DELETED_SENTINEL)
            .await
        {
            Ok(encrypted_tombstone) => {
                if ensure_bch_session_matches(session_gen, &pk_hex).is_err() {
                    return (
                        false,
                        Some(
                            "Session changed before relay tombstone could be published."
                                .to_string(),
                        ),
                    );
                }
                let tombstone_ts = nostr::types::Timestamp::from(
                    crate::platform::timestamp::now_secs()
                        .max(newest_created_at_secs.saturating_add(1)),
                );
                let builder =
                    build_legacy_wallet_tombstone_builder(encrypted_tombstone, tombstone_ts);
                match publish_queue::enqueue_builder(builder, QueueEventType::Bch).await {
                    Ok(tomb_ev) => {
                        dismissed_id = tomb_ev.id.to_hex();
                        tombstoned = true;
                    }
                    Err(e) => {
                        tombstone_warning = Some(format!(
                            "Failed to publish relay tombstone ({e}); banner dismissed locally."
                        ));
                    }
                }
            }
            Err(e) => {
                tombstone_warning = Some(format!(
                    "Failed to encrypt relay tombstone ({e}); banner dismissed locally."
                ));
            }
        }
    }

    if ensure_bch_session_matches(session_gen, &pk_hex).is_ok() {
        clear_legacy_tip_wallet_banner(dismissed_id);
    }
    (tombstoned, tombstone_warning)
}

/// Strictly user-initiated 1-click decrypt, sweep, and optional tombstone of an existing
/// legacy NIP-44 `kind:30078` (`d = "bchnostr/tip-wallet"`) single-WIF backup.
pub async fn sweep_legacy_nostr_tip_wallet(
    tombstone_after_sweep: bool,
) -> Result<LegacyTipWalletSweepOutcome, String> {
    let session_gen = auth_store::session_generation();
    if dioxus::core::Runtime::try_current().is_some() && !*nostr_client::HAS_SIGNER.peek() {
        return Err(
            "Sign in with an active signer to decrypt and sweep a legacy BCH tip-wallet backup."
                .to_string(),
        );
    }
    let signer = crate::stores::signer::get_signer()
        .ok_or("No active signer available to decrypt legacy wallet backup.")?;
    let pk = signer
        .as_nostr_signer()
        .get_public_key()
        .await
        .map_err(|e| format!("Failed to resolve active signer public key: {e}"))?;
    let pk_hex = pk.to_hex();
    ensure_bch_session_matches(session_gen, &pk_hex)?;

    let filter = Filter::new()
        .author(pk)
        .kind(Kind::ApplicationSpecificData)
        .identifier(LEGACY_BCH_WALLET_D_TAG)
        .limit(5);
    let events = nostr_client::fetch(FetchTarget::Auto(vec![filter]), FetchProfile::Discovery)
        .await
        .map_err(|e| format!("Failed to fetch legacy tip-wallet backup: {e}"))?;
    ensure_bch_session_matches(session_gen, &pk_hex)?;
    let newest = events
        .into_iter()
        .filter(|e| {
            e.kind == Kind::ApplicationSpecificData
                && e.pubkey == pk
                && e.tags.identifier().as_deref() == Some(LEGACY_BCH_WALLET_D_TAG)
                && e.verify().is_ok()
        })
        .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
        .ok_or("No verified legacy encrypted BCH tip-wallet backup found on relays.")?;
    let newest_id = newest.id.to_hex();
    let newest_created_at_secs = newest.created_at.as_secs();

    if is_legacy_wallet_event_tombstoned(&newest) {
        ensure_bch_session_matches(session_gen, &pk_hex)?;
        clear_legacy_tip_wallet_banner(newest_id);
        return Ok(LegacyTipWalletSweepOutcome::AlreadyRemoved);
    }

    let decrypted = Zeroizing::new(
        signer
            .as_nostr_signer()
            .nip44_decrypt(&pk, newest.content.trim())
            .await
            .map_err(|e| format!("Failed to decrypt legacy BCH tip-wallet backup: {e}"))?,
    );
    ensure_bch_session_matches(session_gen, &pk_hex)?;
    let wif = {
        let trimmed = decrypted.trim();
        if trimmed.is_empty() || trimmed == LEGACY_WALLET_DELETED_SENTINEL {
            ensure_bch_session_matches(session_gen, &pk_hex)?;
            clear_legacy_tip_wallet_banner(newest_id);
            return Ok(LegacyTipWalletSweepOutcome::AlreadyRemoved);
        }

        let extracted = if validate_mainnet_wif(trimmed).is_ok() {
            trimmed.to_string()
        } else if let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) {
            ["wif", "privateKey", "private_key", "key"]
                .iter()
                .find_map(|k| val.get(*k).and_then(|v| v.as_str()))
                .map(str::trim)
                .filter(|s| validate_mainnet_wif(s).is_ok())
                .map(str::to_string)
                .ok_or(
                    "Decrypted legacy tip-wallet backup does not contain a valid mainnet WIF key.",
                )?
        } else {
            return Err(
                "Decrypted legacy tip-wallet backup does not contain a valid mainnet WIF key."
                    .to_string(),
            );
        };
        Zeroizing::new(extracted)
    };
    drop(decrypted);

    ensure_bch_session_matches(session_gen, &pk_hex)?;
    let sweep_res = sweep_wif_typed_for_session(&wif, session_gen, Some(&pk_hex)).await;
    drop(wif);
    ensure_bch_session_matches(session_gen, &pk_hex)?;

    match sweep_res {
        Ok(result) => {
            // Hard-block BOTH kind:30078 tombstoning AND banner dismissal whenever clean UTXOs
            // (#101+), CashTokens UTXOs, or immature coinbase UTXOs still remain unrecovered!
            if let Some(ref rem) = result.sweep_remainder
                && rem.has_unrecovered_funds()
            {
                let notice = format_sweep_remainder_notice(&format!("tx {}", result.txid), rem);
                if dioxus::core::Runtime::try_current().is_some() {
                    let store = BCH_WALLET.resolve();
                    store.last_error().set(Some(notice));
                    store.has_legacy_tip_wallet_backup().set(true);
                    store.legacy_tip_wallet_event_id().set(Some(newest_id));
                }
                return Ok(LegacyTipWalletSweepOutcome::Swept {
                    result,
                    tombstoned_on_relays: false,
                    tombstone_warning: None,
                });
            }

            let (tombstoned_on_relays, tombstone_warning) = finalize_legacy_tip_wallet_cleanup(
                session_gen,
                &signer,
                &pk,
                newest_id,
                newest_created_at_secs,
                tombstone_after_sweep,
            )
            .await;
            Ok(LegacyTipWalletSweepOutcome::Swept {
                result,
                tombstoned_on_relays,
                tombstone_warning,
            })
        }
        Err(err) => {
            if let Some(had_unspendable_dust) = classify_legacy_sweep_empty_error(&err) {
                let (tombstoned_on_relays, tombstone_warning) =
                    finalize_legacy_tip_wallet_cleanup(
                        session_gen,
                        &signer,
                        &pk,
                        newest_id,
                        newest_created_at_secs,
                        tombstone_after_sweep,
                    )
                    .await;
                Ok(LegacyTipWalletSweepOutcome::Empty {
                    had_unspendable_dust,
                    tombstoned_on_relays,
                    tombstone_warning,
                })
            } else {
                Err(err.to_string())
            }
        }
    }
}

/// Record a stranded tip receipt (tx broadcast on-chain, Nostr receipt publish failed).
pub(crate) async fn record_stranded_receipt(receipt: StrandedTipReceipt) {
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex();
    if let Ok(BchWorkerResponse::Snapshot { snapshot }) =
        call_bch_engine(BchWorkerRequest::RecordStrandedReceipt { receipt }).await
        && ensure_bch_session_current(session_gen, expected_pk.as_deref()).is_ok()
    {
        apply_projected_snapshot(&snapshot);
    }
}

/// Remove a stranded tip receipt after retry succeeds or user dismisses it.
pub async fn clear_stranded_receipt(txid: &str) {
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex();
    if let Ok(BchWorkerResponse::Snapshot { snapshot }) =
        call_bch_engine(BchWorkerRequest::ClearStrandedReceipt {
            txid: txid.to_string(),
        })
        .await
        && ensure_bch_session_current(session_gen, expected_pk.as_deref()).is_ok()
    {
        apply_projected_snapshot(&snapshot);
    }
}

/// Verify an on-chain BCH transaction paying any of `expected_addresses` (`>= min_sats`).
#[cfg_attr(not(feature = "marketplace"), allow(dead_code))]
pub async fn verify_bch_payment(
    txid: &str,
    expected_addresses: &[String],
    min_sats: u64,
    min_timestamp: Option<u64>,
    require_spv_if_confirmed: bool,
) -> Result<BchPaymentVerification, String> {
    verify_bch_payment_with_vout(
        txid,
        expected_addresses,
        None,
        min_sats,
        min_timestamp,
        require_spv_if_confirmed,
    )
    .await
}

/// Verify an on-chain BCH transaction paying any of `expected_addresses` (`>= min_sats`),
/// optionally pinned to a specific output index `expected_vout`.
pub async fn verify_bch_payment_with_vout(
    txid: &str,
    expected_addresses: &[String],
    expected_vout: Option<u32>,
    min_sats: u64,
    min_timestamp: Option<u64>,
    require_spv_if_confirmed: bool,
) -> Result<BchPaymentVerification, String> {
    let verification = match call_bch_engine(BchWorkerRequest::VerifyPayment {
        custom_server: custom_server_pref(),
        txid: txid.to_string(),
        expected_addresses: expected_addresses.to_vec(),
        expected_vout,
        min_sats,
        require_spv_if_confirmed,
    })
    .await?
    {
        BchWorkerResponse::Verification { verification } => verification,
        _ => return Err("Unexpected response from BCH VerifyPayment".to_string()),
    };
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
    if dioxus::core::Runtime::try_current().is_some() {
        BCH_WALLET.resolve().last_error().set(None);
    }
}

/// Decide whether an active BCH wallet must tear down and re-initialize after a
/// Unified Funding Key rotation/upgrade (`W1-P1-06`).
pub(crate) fn bch_needs_rekey(
    status: &BchWalletStatus,
    active_owner_and_fp: Option<&(String, String)>,
    current_owner: &str,
    resolved_fp: Option<&str>,
) -> bool {
    if !matches!(status, BchWalletStatus::Ready | BchWalletStatus::Loading) {
        return false;
    }
    match (active_owner_and_fp, resolved_fp) {
        (Some((owner, fp)), Some(next_fp)) => {
            !(owner.eq_ignore_ascii_case(current_owner) && fp == next_fp)
        }
        _ => true,
    }
}

fn clear_connected_display_state_for_rekey() {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let mut store = BCH_WALLET.resolve();
    let terms = *store.terms_accepted().peek();
    let prefs = store.prefs().peek().clone();
    let legacy_count = onboarding::load_legacy_bch_mnemonics().len();
    let fresh = super::signals::BchWalletStore {
        terms_accepted: terms,
        prefs,
        legacy_bch_mnemonics_count: legacy_count,
        ..Default::default()
    };
    *store.write() = fresh;
}

/// Tear down and re-initialize an active BCH wallet cleanly whenever the Unified Funding Key
/// is replaced or upgraded (`W1-P1-06`). Leaves opted-out / uninitialized wallets untouched.
pub async fn rekey_on_funds_key_change() {
    let session_gen = auth_store::session_generation();
    if dioxus::core::Runtime::try_current().is_some() {
        BCH_WALLET
            .resolve()
            .legacy_bch_mnemonics_count()
            .set(onboarding::load_legacy_bch_mnemonics().len());
    }
    let Some(pk) = active_pubkey_hex() else {
        return;
    };
    let status = if dioxus::core::Runtime::try_current().is_some() {
        BCH_WALLET.resolve().status().peek().clone()
    } else {
        BchWalletStatus::Uninitialized
    };
    let active_fp = ACTIVE_BCH_SEED_FP
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let resolved_fp = onboarding::load_funds_mnemonic().map(|m| bch_seed_fingerprint_8hex(&m));
    if !bch_needs_rekey(&status, active_fp.as_ref(), &pk, resolved_fp.as_deref()) {
        return;
    }
    log::info!("BCH Funding Key changed; tearing down and re-initializing active BCH wallet");
    shutdown_runtime();
    clear_connected_display_state_for_rekey();
    if !auth_store::session_current(session_gen) {
        return;
    }
    if let Err(e) = init_wallet().await {
        log::warn!("BCH wallet re-initialization after Funding Key rotation failed: {e}");
    }
}

/// Stop monitors & Fulcrum WSS cleanly (used by `reset_bch_state`).
pub(crate) fn shutdown_runtime() {
    *ACTIVE_BCH_SEED_FP
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
    stop_background_monitors();
    shutdown_sync();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_sweep_empty_error_classification_fails_closed_for_protected_and_network_errors() {
        // Strictly 0 spendable sats -> safe to clear / optional user tombstone.
        assert_eq!(
            classify_legacy_sweep_empty_error(&BchError::InsufficientFunds {
                available: 0,
                required: 546,
            }),
            Some(false)
        );
        // Sub-dust after fees (already verified free of CashTokens & immature coinbase).
        assert_eq!(
            classify_legacy_sweep_empty_error(&BchError::DustOutput {
                amount: 120,
                dust_floor: 546,
            }),
            Some(true)
        );

        // Non-zero insufficient funds, CashTokens, immature coinbase, and network/broadcast
        // errors MUST fail closed so backups are never tombstoned or dismissed unsafely.
        assert_eq!(
            classify_legacy_sweep_empty_error(&BchError::InsufficientFunds {
                available: 1_000,
                required: 5_000,
            }),
            None
        );
        assert_eq!(
            classify_legacy_sweep_empty_error(&BchError::CashTokensProtected(
                "quarantined".into()
            )),
            None
        );
        assert_eq!(
            classify_legacy_sweep_empty_error(&BchError::InvalidTx(
                "immature coinbase".into()
            )),
            None
        );
        assert_eq!(
            classify_legacy_sweep_empty_error(&BchError::Transport("timeout".into())),
            None
        );
        assert_eq!(
            classify_legacy_sweep_empty_error(&BchError::BroadcastAmbiguous("uncertain".into())),
            None
        );
    }

    #[test]
    fn bch_session_guard_fails_closed_on_generation_or_account_change() {
        let pk_a = "aa".repeat(32);
        let pk_b = "bb".repeat(32);
        assert!(check_bch_session_matches(true, Some(&pk_a), &pk_a).is_ok());
        assert!(check_bch_session_matches(true, Some(&pk_a.to_uppercase()), &pk_a).is_ok());
        assert!(check_bch_session_matches(false, Some(&pk_a), &pk_a).is_err());
        assert!(check_bch_session_matches(true, Some(&pk_b), &pk_a).is_err());
        assert!(check_bch_session_matches(true, None, &pk_a).is_err());
        assert!(check_bch_session_matches(true, Some(&pk_a), "").is_err());

        // Stale session generation must fail closed even when called through the live guard.
        let stale_gen = auth_store::session_generation().wrapping_add(1);
        assert!(ensure_bch_session_matches(stale_gen, &pk_a).is_err());
    }

    #[test]
    fn legacy_wallet_tombstone_builder_emits_status_and_alt_wallet_deleted_tags() {
        use nostr::event::FinalizeEvent;
        use nostr::key::Keys;

        let keys = Keys::generate();
        let ev = build_legacy_wallet_tombstone_builder(
            "nip44-ciphertext".to_string(),
            nostr::types::Timestamp::from(1_750_000_000),
        )
        .finalize(&keys)
        .unwrap();
        assert_eq!(ev.tags.identifier().as_deref(), Some(LEGACY_BCH_WALLET_D_TAG));
        assert!(ev.tags.iter().any(|t| {
            let s = t.as_slice();
            s.len() >= 2 && s[0] == "status" && s[1] == "tombstoned"
        }));
        assert!(ev.tags.iter().any(|t| {
            let s = t.as_slice();
            s.len() >= 2 && s[0] == "alt" && s[1] == LEGACY_WALLET_DELETED_ALT
        }));
        assert!(is_legacy_wallet_event_tombstoned(&ev));
    }

    #[test]
    fn bch_needs_rekey_detects_seed_rotation_and_skips_inactive_or_unchanged() {
        let pk = "aa".repeat(32);
        let active = (pk.clone(), "11223344".to_string());

        // Inactive wallets must not be auto-initialized on Funding Key change.
        assert!(!bch_needs_rekey(
            &BchWalletStatus::Uninitialized,
            Some(&active),
            &pk,
            Some("55667788"),
        ));
        assert!(!bch_needs_rekey(
            &BchWalletStatus::NeedsFundingKey,
            None,
            &pk,
            Some("55667788"),
        ));

        // Same owner + same seed fingerprint -> no-op.
        assert!(!bch_needs_rekey(
            &BchWalletStatus::Ready,
            Some(&active),
            &pk.to_uppercase(),
            Some("11223344"),
        ));

        // Distinct seed fingerprint -> must rekey.
        assert!(bch_needs_rekey(
            &BchWalletStatus::Ready,
            Some(&active),
            &pk,
            Some("55667788"),
        ));
        // Cleared key while Ready -> must tear down.
        assert!(bch_needs_rekey(
            &BchWalletStatus::Ready,
            Some(&active),
            &pk,
            None,
        ));
    }

    #[test]
    fn sweep_remainder_notice_surfaces_cashtokens_immature_clean_and_sub_dust() {
        let empty = BchSweepRemainder::default();
        assert!(!has_any_sweep_remainder(&empty));

        let sub_dust_only = BchSweepRemainder {
            remaining_clean_utxos: 0,
            skipped_cashtokens_utxos: 0,
            skipped_immature_coinbase_utxos: 0,
            skipped_uneconomical_utxos: 3,
        };
        assert!(has_any_sweep_remainder(&sub_dust_only));
        assert!(!sub_dust_only.has_unrecovered_funds());
        let dust_msg = format_sweep_remainder_notice("paper wallet WIF", &sub_dust_only);
        assert!(dust_msg.contains("3 sub-dust / uneconomical UTXO(s)"));

        let mixed = BchSweepRemainder {
            remaining_clean_utxos: 2,
            skipped_cashtokens_utxos: 1,
            skipped_immature_coinbase_utxos: 1,
            skipped_uneconomical_utxos: 4,
        };
        assert!(has_any_sweep_remainder(&mixed));
        assert!(mixed.has_unrecovered_funds());
        let msg = format_sweep_remainder_notice("external BCH seed", &mixed);
        assert!(msg.contains("2 clean UTXO(s)"));
        assert!(msg.contains("1 CashTokens UTXO(s)"));
        assert!(msg.contains("1 immature coinbase UTXO(s)"));
        assert!(msg.contains("4 sub-dust / uneconomical UTXO(s)"));
        assert!(msg.contains("do NOT discard"));
    }
}
