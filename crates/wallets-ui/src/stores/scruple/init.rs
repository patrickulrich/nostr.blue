//! Scruple dual-layer wallet lifecycle, unified engine client orchestration,
//! and high-level actions (SIP-0002 eCash + L1 On-Chain HD/Electrum + Bridge).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex as StdMutex};

use dioxus::prelude::*;
use sha2::{Digest, Sha256};
#[cfg(feature = "marketplace")]
use nostrblue_protocol::scruple_types::{compute_nullifier, L1PaymentVerification};
use nostrblue_protocol::scruple_types::{
    inspect_sub_seed_token_offline, validate_electrum_url, validate_untrusted_gateway_url,
    BridgeDepositResult, BridgeWithdrawResult, CosignerRole, CreateVaultCosignerInput,
    CreatedHtlcInvoice, CreatedHtlcNote, EcashNote, EphemeralBackupKeySummary,
    FinalVaultQrPreview, GatewayUrlPolicy, Hash32, HtlcHashAlgorithm, L1FeeEstimate, MeltSpeed,
    MintQuote, MintQuoteState, Network, OnChainSendResult, PairingInviteSummary,
    PartialTxInspection, RecoverySummary, RestoreSummary, ScrupleCompartmentMeta,
    ScrupleCompartmentRef, ScrupleError, ScrupleProjectedSnapshot, ScrupleWorkerOutcome,
    ScrupleWorkerRequest, ScrupleWorkerResponse, SendResult, VerifiedCosignerQr,
    DEFAULT_FEDERATION_URL, PK_LEN,
};
use nostrblue_protocol::zeroize_string::ZeroizeString;
use nostrblue_protocol::CompactSortExt;
use zeroize::Zeroizing;

use super::engine_client::{call_scruple_engine, call_scruple_engine_result, shutdown_sync};
use super::operation_gate::acquire_operation;
use super::pending_monitor::{
    is_mint_quote_actively_watchable, BlockedMintQuoteTracker, PaidDepositTracker,
};
use super::signals::{
    OutgoingTokenSummary, PendingMeltSummary, PendingMintQuoteSummary, PendingSendSummary,
    ScruplePrefsData, ScrupleRestoreReport, ScrupleWalletStatus, ScrupleWalletStore,
    ScrupleWalletStoreStoreExt, UnsentScrupleTip, SCRUPLE_WALLET,
};
use crate::stores::{auth_store, onboarding};

/// Tracks whether the latest projected snapshot reported any in-flight `pending_receives`.
static HAS_PENDING_RECEIVES: AtomicBool = AtomicBool::new(false);
/// `(owner_pubkey, seed_fingerprint_8hex)` currently loaded in the live Root/Derived Scruple engine.
static ACTIVE_SCRUPLE_SEED_FP: LazyLock<StdMutex<Option<(String, String)>>> =
    LazyLock::new(|| StdMutex::new(None));

fn scruple_seed_fingerprint_8hex(mnemonic: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"nostrblue-scruple-seed-fp-v1:");
    hasher.update(mnemonic.trim().as_bytes());
    let digest = hasher.finalize();
    hex::encode(&digest[..4])
}

/// Typed variant of [`run_detached_wallet_op`] preserving `ScrupleError` (including
/// `OutcomeAmbiguous` for Payment Coordinator Safety Invariant #3).
pub async fn run_detached_wallet_op_typed<T, F>(
    name: &'static str,
    op: F,
) -> Result<T, ScrupleError>
where
    T: 'static,
    F: std::future::Future<Output = Result<T, ScrupleError>> + 'static,
{
    if dioxus::core::Runtime::try_current().is_some() {
        let (tx, rx) = tokio::sync::oneshot::channel::<Result<T, ScrupleError>>();
        crate::platform::spawn::spawn_forever_catch_unwind(name, async move {
            let res = op.await;
            let _ = tx.send(res);
        });
        rx.await.unwrap_or_else(|_| {
            Err(ScrupleError::OutcomeAmbiguous {
                detail: format!("Wallet operation '{name}' terminated unexpectedly"),
                recovery_ref: None,
            })
        })
    } else {
        op.await
    }
}

/// Run a fund-mutating Scruple wallet operation in a detached root task
/// (`spawn_forever_catch_unwind`) so closing a modal (`ZapModal`, checkout sheet) or
/// navigating away from `/scruplewallet` can NEVER cancel an in-flight STARK prove,
/// `/v1/swap`, L1 broadcast, or restore mid-flight.
pub async fn run_detached_wallet_op<T, F>(name: &'static str, op: F) -> Result<T, String>
where
    T: 'static,
    F: std::future::Future<Output = Result<T, String>> + 'static,
{
    if dioxus::core::Runtime::try_current().is_some() {
        let (tx, rx) = tokio::sync::oneshot::channel::<Result<T, String>>();
        crate::platform::spawn::spawn_forever_catch_unwind(name, async move {
            let res = op.await;
            let _ = tx.send(res);
        });
        rx.await.unwrap_or_else(|_| {
            Err(format!("Wallet operation '{name}' terminated unexpectedly"))
        })
    } else {
        op.await
    }
}

/// Abort signal/engine updates cleanly if the user logged out or switched accounts mid-operation.
fn ensure_session_current(session_gen: u64, op_label: &str) -> Result<(), String> {
    if !auth_store::session_current(session_gen) {
        return Err(format!(
            "Account session changed during {op_label}; aborted stale write"
        ));
    }
    Ok(())
}

fn active_storage_namespace() -> Option<String> {
    if dioxus::core::Runtime::try_current().is_some() {
        SCRUPLE_WALLET.resolve().storage_namespace().peek().clone()
    } else {
        None
    }
}

fn clear_active_compartment_display_signals() {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let mut store = SCRUPLE_WALLET.resolve();
    let cur = store.peek().clone();
    let cleared = ScrupleWalletStore {
        terms_accepted: cur.terms_accepted,
        storage_persisted: cur.storage_persisted,
        imported_compartments: cur.imported_compartments,
        prefs: cur.prefs,
        active_compartment: ScrupleCompartmentRef::Root,
        status: ScrupleWalletStatus::Uninitialized,
        ..Default::default()
    };
    store.set(cleared);
}

/// Drop in-memory Scruple engines (or terminate Web Worker) immediately (called synchronously on logout / lock).
pub fn clear_engines() {
    HAS_PENDING_RECEIVES.store(false, Ordering::SeqCst);
    *ACTIVE_SCRUPLE_SEED_FP
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
    shutdown_sync();
}

/// Decide whether an active Scruple wallet must tear down and re-initialize after a
/// Unified Funding Key rotation/upgrade (`W1-P1-06`).
///
/// Preserves standalone `scruple_mnemonic_{pk}` overrides (same resolved fingerprint)
/// and isolated SIP-0003 `Imported` sub-seed compartments.
pub(crate) fn scruple_needs_rekey(
    status: &ScrupleWalletStatus,
    active_compartment: &ScrupleCompartmentRef,
    active_owner_and_fp: Option<&(String, String)>,
    current_owner: &str,
    resolved_fp: Option<&str>,
) -> bool {
    if !matches!(status, ScrupleWalletStatus::Ready | ScrupleWalletStatus::Loading) {
        return false;
    }
    if matches!(active_compartment, ScrupleCompartmentRef::Imported { .. }) {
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
    let mut store = SCRUPLE_WALLET.resolve();
    let terms = *store.terms_accepted().peek();
    let prefs = store.prefs().peek().clone();
    let fresh = super::signals::ScrupleWalletStore {
        terms_accepted: terms,
        prefs,
        ..Default::default()
    };
    store.set(fresh);
}

/// Tear down and re-initialize an active Scruple engine when the Unified Funding Key changes,
/// preserving standalone Scruple mnemonic overrides and imported sub-seed compartments (`W1-P1-06`).
pub async fn rekey_on_funds_key_change() {
    let session_gen = auth_store::session_generation();
    let Some(owner_pubkey) = active_pubkey_hex() else {
        return;
    };
    let (status, compartment) = if dioxus::core::Runtime::try_current().is_some() {
        let store = SCRUPLE_WALLET.resolve();
        (
            store.status().peek().clone(),
            store.active_compartment().peek().clone(),
        )
    } else {
        (ScrupleWalletStatus::Uninitialized, ScrupleCompartmentRef::Root)
    };
    let active_fp = ACTIVE_SCRUPLE_SEED_FP
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let resolved_fp = resolve_scruple_mnemonic()
        .ok()
        .flatten()
        .map(|m| scruple_seed_fingerprint_8hex(&m));
    if !scruple_needs_rekey(
        &status,
        &compartment,
        active_fp.as_ref(),
        &owner_pubkey,
        resolved_fp.as_deref(),
    ) {
        return;
    }
    log::info!(
        "Scruple effective 24-word seed changed; tearing down and re-initializing active Scruple wallet"
    );
    super::monitors::stop_background_monitors();
    super::electrum_ws::stop_electrum_ws();
    clear_engines();
    clear_connected_display_state_for_rekey();
    if !auth_store::session_current(session_gen) {
        return;
    }
    if resolved_fp.is_some() {
        if let Err(e) = init_wallet_for_compartment(ScrupleCompartmentRef::Root).await {
            log::warn!("Scruple wallet re-initialization after Funding Key rotation failed: {e}");
        }
    } else if dioxus::core::Runtime::try_current().is_some() {
        SCRUPLE_WALLET
            .resolve()
            .status()
            .set(ScrupleWalletStatus::Needs24WordUpgrade);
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
    if SCRUPLE_WALLET
        .resolve()
        .terms_accepted()
        .peek()
        .unwrap_or(false)
    {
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
    if auth_store::is_authenticated()
        && let Err(e) = crate::lifecycle::run_prefs_publish_now_hook().await
    {
        log::warn!("scruple::accept_terms: main blob publish deferred ({e})");
    }
    SCRUPLE_WALLET.resolve().terms_accepted().set(Some(true));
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

/// Validate a CORS proxy URL strictly (HTTPS-only on mainnet, no credentials/private IPs).
pub(crate) fn validate_cors_proxy_pref(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let policy = GatewayUrlPolicy::strict_mainnet(crate::platform::http::is_proxy_active());
    validate_untrusted_gateway_url(trimmed, policy).ok()
}

/// Monotonic field-level merge of synced NIP-78 `ScruplePrefsData` with local state.
pub(crate) fn merge_scruple_prefs(
    local: &ScruplePrefsData,
    remote: ScruplePrefsData,
) -> ScruplePrefsData {
    let mut merged = remote;

    if validate_electrum_url(&merged.electrum_url, Network::Mainnet).is_err() {
        merged.electrum_url = local.electrum_url.clone();
    }

    merged.default_cors_proxy_url = merged
        .default_cors_proxy_url
        .as_deref()
        .and_then(validate_cors_proxy_pref)
        .or_else(|| {
            local
                .default_cors_proxy_url
                .as_deref()
                .and_then(validate_cors_proxy_pref)
        });

    let mut clean_proxies = BTreeMap::new();
    for (k, v) in &local.cors_proxies {
        if let Some(clean) = validate_cors_proxy_pref(v) {
            clean_proxies.insert(k.trim().to_ascii_lowercase(), clean);
        }
    }
    for (k, v) in &merged.cors_proxies {
        if let Some(clean) = validate_cors_proxy_pref(v) {
            clean_proxies.insert(k.trim().to_ascii_lowercase(), clean);
        }
    }
    merged.cors_proxies = clean_proxies;

    let mut seen_pks: BTreeSet<String> = merged
        .prev_tip_pks
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let mut union_pks: Vec<String> = merged
        .prev_tip_pks
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    for pk in &local.prev_tip_pks {
        let norm = pk.trim().to_ascii_lowercase();
        if !norm.is_empty() && seen_pks.insert(norm.clone()) {
            union_pks.push(norm);
        }
    }
    merged.prev_tip_pks = union_pks;

    for (k, &v) in &local.ecash_counter_hwm {
        merged
            .ecash_counter_hwm
            .entry(k.clone())
            .and_modify(|e| *e = (*e).max(v))
            .or_insert(v);
    }
    for (k, &v) in &local.mint_claim_counter_hwm {
        merged
            .mint_claim_counter_hwm
            .entry(k.clone())
            .and_modify(|e| *e = (*e).max(v))
            .or_insert(v);
    }
    let raw_recv = local.l1_next_receive_hwm.max(merged.l1_next_receive_hwm);
    merged.l1_next_receive_hwm = if raw_recv.is_multiple_of(2) {
        raw_recv
    } else {
        raw_recv.saturating_add(1)
    };
    let raw_chg = local.l1_next_change_hwm.max(merged.l1_next_change_hwm);
    merged.l1_next_change_hwm = if raw_chg == 0 {
        1
    } else if !raw_chg.is_multiple_of(2) {
        raw_chg
    } else {
        raw_chg.saturating_add(1)
    };

    // Merge secret-free SIP-0003 derived compartment labels/fingerprints strictly by `Derived { index }`.
    // Imported sub-seed entries are strictly device-local and ignored if present in remote prefs.
    let mut derived_by_idx: BTreeMap<u32, ScrupleCompartmentMeta> = BTreeMap::new();
    for item in local
        .derived_compartments
        .iter()
        .chain(merged.derived_compartments.iter())
    {
        if let ScrupleCompartmentRef::Derived { index } = item.target
            && index >= 1
        {
            derived_by_idx
                .entry(index)
                .and_modify(|existing| {
                    if !item.label.trim().is_empty() {
                        existing.label = item.label.clone();
                    }
                    if existing.fingerprint_hex.is_empty() && !item.fingerprint_hex.is_empty() {
                        existing.fingerprint_hex = item.fingerprint_hex.clone();
                    }
                    existing.created_at = existing.created_at.max(item.created_at);
                    existing.archived = item.archived;
                })
                .or_insert_with(|| item.clone());
        }
    }
    merged.derived_compartments = derived_by_idx.into_values().collect();

    merged
}

/// Apply synced non-secret Scruple preferences from `UserPrefsBlob` via monotonic merge.
pub fn apply_scruple_prefs(prefs: ScruplePrefsData) {
    let local = SCRUPLE_WALLET.resolve().prefs().peek().clone();
    let merged = merge_scruple_prefs(&local, prefs);
    let ecash_hwm = merged.ecash_counter_hwm.clone();
    let mint_hwm = merged.mint_claim_counter_hwm.clone();
    let l1_recv_hwm = merged.l1_next_receive_hwm;
    let l1_chg_hwm = merged.l1_next_change_hwm;
    let global_proxy = merged.default_cors_proxy_url.clone();
    SCRUPLE_WALLET.resolve().prefs().set(merged);

    // Only notify live engine if wallet is already Ready (never wake lazy WASM worker on login).
    if dioxus::core::Runtime::try_current().is_some()
        && is_wallet_ready()
        && (!ecash_hwm.is_empty()
            || !mint_hwm.is_empty()
            || l1_recv_hwm > 0
            || l1_chg_hwm > 1
            || global_proxy.is_some())
    {
        let session_gen = auth_store::session_generation();
        crate::platform::spawn::spawn_forever_catch_unwind(
            "scruple_apply_prefs_hwms",
            async move {
                if !auth_store::session_current(session_gen) {
                    return;
                }
                let Some(_op) =
                    super::operation_gate::try_acquire_operation("Syncing preferences…").await
                else {
                    return;
                };
                if !auth_store::session_current(session_gen) {
                    return;
                }
                let _ = call_scruple_engine(ScrupleWorkerRequest::ApplyPrefs {
                    allow_onion_http: crate::platform::http::is_proxy_active(),
                    default_cors_proxy_url: global_proxy,
                    ecash_counter_hwm: ecash_hwm,
                    mint_claim_counter_hwm: mint_hwm,
                    l1_next_receive_hwm: l1_recv_hwm,
                    l1_next_change_hwm: l1_chg_hwm,
                })
                .await;
            },
        );
    }
}

/// Mirror strictly increased engine HD counter HWMs back into `ScruplePrefsData`.
fn sync_counter_hwms_to_prefs(snap: &ScrupleProjectedSnapshot) {
    if snap.subseed_index.is_some() || snap.storage_namespace.is_some() {
        return;
    }
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let cur = SCRUPLE_WALLET.resolve().prefs().peek().clone();
    let ecash_increased = snap
        .ecash_counter_hwm
        .iter()
        .any(|(k, &v)| cur.ecash_counter_hwm.get(k).copied().unwrap_or(0) < v);
    let mint_increased = snap
        .mint_claim_counter_hwm
        .iter()
        .any(|(k, &v)| cur.mint_claim_counter_hwm.get(k).copied().unwrap_or(0) < v);
    let l1_increased = snap.l1_next_receive_hwm > cur.l1_next_receive_hwm
        || snap.l1_next_change_hwm > cur.l1_next_change_hwm;

    if ecash_increased || mint_increased || l1_increased {
        let ecash_hwms = snap.ecash_counter_hwm.clone();
        let mint_hwms = snap.mint_claim_counter_hwm.clone();
        let l1_recv = snap.l1_next_receive_hwm;
        let l1_chg = snap.l1_next_change_hwm;
        update_scruple_prefs(move |prefs| {
            for (k, v) in ecash_hwms {
                prefs
                    .ecash_counter_hwm
                    .entry(k)
                    .and_modify(|e| *e = (*e).max(v))
                    .or_insert(v);
            }
            for (k, v) in mint_hwms {
                prefs
                    .mint_claim_counter_hwm
                    .entry(k)
                    .and_modify(|e| *e = (*e).max(v))
                    .or_insert(v);
            }
            prefs.l1_next_receive_hwm = prefs.l1_next_receive_hwm.max(l1_recv);
            prefs.l1_next_change_hwm = prefs.l1_next_change_hwm.max(l1_chg);
        });
    }
}

/// Update and persist synced Scruple preferences.
pub fn update_scruple_prefs<F: FnOnce(&mut ScruplePrefsData)>(f: F) {
    let mut prefs = SCRUPLE_WALLET.resolve().prefs().peek().clone();
    f(&mut prefs);
    SCRUPLE_WALLET.resolve().prefs().set(prefs);
    crate::platform::spawn::spawn_forever_catch_unwind(
        "scruple_prefs_enqueue",
        crate::lifecycle::run_prefs_enqueue_main_hooks(),
    );
}

/// Pure precedence resolver for Scruple 24-word mnemonics (`P0-13`):
/// 1. Active standalone `scruple_mnemonic_{pk}` ALWAYS takes precedence over `funds_mnemonic_{pk}`
///    so a subsequent 12w -> 24w Funding Key upgrade never silently switches away from a funded
///    standalone Scruple wallet.
/// 2. Falls back to a 24-word unified `funds_mnemonic_{pk}` when no standalone phrase is set.
/// 3. Never silently auto-generates a key — returns `None` so the UI prompts explicit setup/upgrade.
fn resolve_scruple_mnemonic_from_sources(
    standalone: Option<ZeroizeString>,
    funds: Option<ZeroizeString>,
) -> Option<ZeroizeString> {
    if let Some(s) = standalone
        && onboarding::is_24_word_phrase(&s)
    {
        return Some(s);
    }
    if let Some(f) = funds
        && onboarding::is_24_word_phrase(&f)
    {
        return Some(f);
    }
    None
}

/// Resolve the 24-word BIP-39 phrase powering the Scruple wallet (`P0-13`).
///
/// Fails closed on secure storage backend errors and NEVER silently auto-generates a new
/// mnemonic (returns `Ok(None)` so the user explicitly chooses unified 24-word setup/upgrade
/// or standalone 24-word creation).
pub fn resolve_scruple_mnemonic() -> Result<Option<ZeroizeString>, String> {
    let standalone = onboarding::try_load_standalone_scruple_mnemonic()?;
    let funds = onboarding::try_load_funds_mnemonic()?;
    Ok(resolve_scruple_mnemonic_from_sources(standalone, funds))
}

/// Record CORS warning or generic error cleanly onto `SCRUPLE_WALLET` signals.
pub(crate) fn record_scruple_error(err: &ScrupleError) -> String {
    let msg = err.to_string();
    match err {
        ScrupleError::CorsBlocked { .. } => {
            SCRUPLE_WALLET
                .resolve()
                .cors_warning()
                .set(Some(msg.clone()));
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

/// Project a secret-free [`ScrupleProjectedSnapshot`] into fine-grained `SCRUPLE_WALLET` signals.
pub(crate) fn apply_snapshot_to_signals(snap: ScrupleProjectedSnapshot) {
    let store = SCRUPLE_WALLET.resolve();
    HAS_PENDING_RECEIVES.store(snap.has_pending_receives, Ordering::SeqCst);

    let ecash_unspent: u64 = snap
        .federations
        .iter()
        .fold(0u64, |acc, f| acc.saturating_add(f.unspent_grains));
    let ecash_pending: u64 = snap.federations.iter().fold(0u64, |acc, f| {
        acc.saturating_add(f.pending_send_grains)
            .saturating_add(f.pending_melt_grains)
    });
    let mut ecash_history = snap.ecash_history.clone();
    ecash_history.sort_compact_by_key(|a| std::cmp::Reverse(a.timestamp));

    let compartment_ns = snap.storage_namespace.as_deref();
    let mut blocked_tracker =
        BlockedMintQuoteTracker::load_for_compartment(&snap.owner_pubkey, compartment_ns);
    let paid_tracker = PaidDepositTracker::load_for_compartment(&snap.owner_pubkey, compartment_ns);
    let open_quote_ids: Vec<String> = snap
        .pending_mint_quotes
        .iter()
        .map(|pq| pq.quote.quote_id.clone())
        .collect();
    let prev_blocked_len = blocked_tracker.entries.len();
    blocked_tracker.retain_open(&open_quote_ids);
    if blocked_tracker.entries.len() != prev_blocked_len {
        blocked_tracker.save_for_compartment(&snap.owner_pubkey, compartment_ns);
    }

    let mut pending_mint_quotes: Vec<PendingMintQuoteSummary> = snap
        .pending_mint_quotes
        .iter()
        .map(|pq| {
            let qid = pq.quote.quote_id.clone();
            let locally_paid_txid = paid_tracker.existing_txid(&qid, &pq.quote.address);
            let dismissed_unpaid = pq.quote.state == MintQuoteState::Unpaid
                && locally_paid_txid.is_none()
                && paid_tracker.is_dismissed_unpaid(&qid);
            PendingMintQuoteSummary {
                quote_id: qid.clone(),
                fed_id: pq.fed_id.clone(),
                deposit_address: pq.quote.address.clone(),
                amount_grains: pq.quote.amount_grains,
                credited_grains: pq.quote.credited_grains,
                state: pq.quote.state,
                confirmations: pq.quote.confirmations,
                required_confirmations: pq.quote.required_confirmations,
                l1_txid: pq.quote.l1_txid.clone(),
                expiry_unix: pq.quote.expiry_unix,
                monitor_until_unix: pq.quote.monitor_until_unix,
                created_at: pq.created_at,
                blocked_failure: blocked_tracker.entries.get(&qid).cloned(),
                locally_paid_txid,
                dismissed_unpaid,
            }
        })
        .collect();
    pending_mint_quotes.sort_compact_by_key(|a| std::cmp::Reverse(a.created_at));

    let mut pending_melts: Vec<PendingMeltSummary> = snap
        .pending_melts
        .iter()
        .map(|m| PendingMeltSummary {
            quote_id: m.quote_id.clone(),
            fed_id: m.fed_id.clone(),
            target_address: m.target_address.clone(),
            amount_grains: m.amount_grains,
            fee_reserve_grains: m.fee_reserve_grains,
            state: m.state,
            submitted: m.submitted,
            l1_txid: m.l1_txid.clone(),
            created_at: m.created_at,
        })
        .collect();
    pending_melts.sort_compact_by_key(|a| std::cmp::Reverse(a.created_at));

    let pending_sends: Vec<PendingSendSummary> = snap
        .pending_sends
        .iter()
        .map(|s| PendingSendSummary {
            request_id: s.request_id.clone(),
            fed_id: s.fed_id.clone(),
            amount_grains: s.amount_grains,
            fee_grains: s.fee_grains,
            memo: s.memo.clone(),
            is_migration: s.is_migration,
            is_consolidation: s.is_consolidation,
        })
        .collect();

    let mut outgoing_tokens: Vec<OutgoingTokenSummary> = snap
        .outgoing_tokens
        .iter()
        .map(|t| OutgoingTokenSummary {
            id: t.id.clone(),
            fed_id: t.fed_id.clone(),
            amount_grains: t.amount_grains,
            fee_grains: t.fee_grains,
            memo: t.memo.clone(),
            created_at: t.created_at,
            status: t.status,
            has_lock_descriptor: t.has_lock_descriptor,
            htlc_hash_alg: t.htlc_hash_alg,
            locktime: t.locktime,
            htlc_digest_hex: t.htlc_digest_hex.clone(),
        })
        .collect();
    outgoing_tokens.sort_compact_by_key(|a| std::cmp::Reverse(a.created_at));

    let mut all_tip_pks = snap.all_tip_sqisign_pks.clone();
    for prev in &store.prefs().peek().prev_tip_pks {
        let norm = prev.trim().to_ascii_lowercase();
        if !norm.is_empty()
            && !all_tip_pks
                .iter()
                .any(|p| p.eq_ignore_ascii_case(&norm))
        {
            all_tip_pks.push(norm);
        }
    }
    let unsent_summaries: Vec<UnsentScrupleTip> = snap
        .unsent_tips
        .iter()
        .map(|u| UnsentScrupleTip {
            id: u.id.clone(),
            recipient_pubkey: u.recipient_pubkey.clone(),
            fed_id: u.fed_id.clone(),
            amount_grains: u.amount_grains,
            comment: u.comment.clone(),
            locktime: u.locktime,
            created_at: u.created_at,
            last_error: u.last_error.clone(),
            target_event_id: u.target_event_id.clone(),
            target_coordinate: u.target_coordinate.clone(),
            target_kind: u.target_kind,
        })
        .collect();

    sync_counter_hwms_to_prefs(&snap);

    store.ecash_balance_grains().set(ecash_unspent);
    store.ecash_pending_grains().set(ecash_pending);
    store.federations().set(snap.federations);
    store.pending_mint_quotes().set(pending_mint_quotes);
    store.pending_melts().set(pending_melts);
    store.pending_sends().set(pending_sends);
    store.outgoing_tokens().set(outgoing_tokens);
    store.max_quotes().set(snap.max_quotes);
    store.ecash_history().set(ecash_history);
    let is_root_compartment = snap.subseed_index.is_none() && snap.storage_namespace.is_none();
    store
        .onchain_spendable_grains()
        .set(snap.l1_balance.spendable_grains);
    if is_root_compartment {
        nostrblue_core::stores::wallet_balance_cache::update_scruple_ecash_grains(ecash_unspent);
        nostrblue_core::stores::wallet_balance_cache::update_scruple_l1_grains(
            snap.l1_balance.spendable_grains,
        );
    }
    store
        .onchain_immature_grains()
        .set(snap.l1_balance.confirmed_immature_grains);
    store
        .onchain_frozen_grains()
        .set(snap.l1_balance.frozen_grains);
    store
        .onchain_pending_out_grains()
        .set(snap.l1_balance.unconfirmed_outgoing_grains);
    store.current_l1_address().set(Some(snap.current_l1_address));
    store.l1_utxos().set(snap.l1_utxos);
    store.l1_frozen_outpoints().set(snap.l1_frozen_outpoints);
    store.l1_pending_txs().set(snap.l1_pending_txs);
    store.l1_dsproofs().set(snap.l1_dsproofs);
    store
        .l1_network_dsproof_count()
        .set(snap.l1_network_dsproof_count);
    store.l1_fee_presets().set(snap.l1_fee_presets);
    store.l1_utxo_labels().set(snap.l1_utxo_labels);
    store.l1_address_labels().set(snap.l1_address_labels);
    store.l1_multisig_vaults().set(snap.l1_multisig_vaults);
    store
        .my_multisig_pubkey_hex()
        .set(Some(snap.my_multisig_pubkey_hex));
    store.l1_chain_height().set(snap.l1_chain_height);
    store.l1_history().set(snap.l1_history);
    store.tip_sqisign_pk().set(Some(snap.tip_sqisign_pk));
    store.all_tip_sqisign_pks().set(all_tip_pks);
    store.unsent_tips().set(unsent_summaries);
    store.scruplepay_connector().set(snap.scruplepay_connector);
    store.last_sync_secs().set(snap.last_sync_secs);
    let active_compartment = if is_root_compartment {
        ScrupleCompartmentRef::Root
    } else if snap.is_imported_subseed
        || snap
            .storage_namespace
            .as_deref()
            .is_some_and(|ns| ns.starts_with("imp_"))
    {
        let cid = snap
            .storage_namespace
            .as_deref()
            .and_then(|ns| ns.strip_prefix("imp_"))
            .unwrap_or("imported")
            .to_string();
        ScrupleCompartmentRef::Imported {
            compartment_id: cid,
            subseed_index: snap.subseed_index.unwrap_or(1),
        }
    } else {
        ScrupleCompartmentRef::Derived {
            index: snap.subseed_index.unwrap_or(1),
        }
    };
    store.subseed_index().set(snap.subseed_index);
    store.storage_namespace().set(snap.storage_namespace);
    store.active_compartment().set(active_compartment);
    store.is_imported_subseed().set(snap.is_imported_subseed);
    store
        .next_subseed_index()
        .set(snap.next_subseed_index.max(1));
    store
        .subseed_index_needs_confirmation()
        .set(snap.subseed_index_needs_confirmation);
    store.htlc_invoices().set(snap.htlc_invoices);
    store.status().set(ScrupleWalletStatus::Ready);
}

/// Build `(skip_mint_quote_ids, active_watch_quote_ids)` from current reactive pending quotes + local trackers.
pub(crate) fn build_active_recovery_inputs(
    owner_pubkey: &str,
    active_only: bool,
) -> (Vec<String>, Option<Vec<String>>) {
    let now_secs = crate::platform::timestamp::now_secs();
    let ns = active_storage_namespace();
    let blocked = BlockedMintQuoteTracker::load_for_compartment(owner_pubkey, ns.as_deref());
    let paid = PaidDepositTracker::load_for_compartment(owner_pubkey, ns.as_deref());
    let skip_ids: Vec<String> = blocked.entries.keys().cloned().collect();
    if !active_only {
        return (skip_ids, None);
    }
    let pending = SCRUPLE_WALLET.resolve().pending_mint_quotes().peek().clone();
    let mut active_ids = Vec::new();
    for pq in &pending {
        if blocked.is_blocked(&pq.quote_id) {
            continue;
        }
        let is_paid = paid
            .existing_txid(&pq.quote_id, &pq.deposit_address)
            .is_some();
        let quote_view = MintQuote {
            quote_id: pq.quote_id.clone(),
            address: pq.deposit_address.clone(),
            amount_grains: pq.amount_grains,
            credited_grains: pq.credited_grains,
            confirmations: pq.confirmations,
            required_confirmations: pq.required_confirmations,
            state: pq.state,
            expiry_unix: pq.expiry_unix,
            monitor_until_unix: pq.monitor_until_unix,
            l1_txid: pq.l1_txid.clone(),
        };
        if is_mint_quote_actively_watchable(&quote_view, now_secs, is_paid, false) {
            active_ids.push(pq.quote_id.clone());
        }
    }
    (skip_ids, Some(active_ids))
}

/// Returns `true` when there is at least one actively watchable pending mint quote, melt, send, or receive.
pub(crate) fn has_active_pending_ecash_ops(owner_pubkey: &str) -> bool {
    let store = SCRUPLE_WALLET.resolve();
    if HAS_PENDING_RECEIVES.load(Ordering::SeqCst)
        || !store.pending_melts().peek().is_empty()
        || !store.pending_sends().peek().is_empty()
    {
        return true;
    }
    let (_, active_watch) = build_active_recovery_inputs(owner_pubkey, true);
    active_watch.is_some_and(|v| !v.is_empty())
}

/// Persist any terminal owner-auth failures (`HTTP 401 / code 1007` or legacy unbound quotes) from recovery.
pub(crate) fn record_blocked_mint_failures_from_recovery(
    owner_pubkey: &str,
    summary: &RecoverySummary,
) {
    if summary.blocked_mint_failures.is_empty() {
        return;
    }
    let now_secs = crate::platform::timestamp::now_secs();
    let ns = active_storage_namespace();
    let mut blocked_tracker =
        BlockedMintQuoteTracker::load_for_compartment(owner_pubkey, ns.as_deref());
    let mut dirty = false;
    for (qid, fed_hex, err) in &summary.blocked_mint_failures {
        if blocked_tracker.record_if_terminal(qid, fed_hex, err, now_secs) {
            dirty = true;
        }
    }
    if dirty {
        blocked_tracker.save_for_compartment(owner_pubkey, ns.as_deref());
    }
}

/// Returns `true` when the Scruple dual-layer wallet is initialized and ready for payments.
pub fn is_wallet_ready() -> bool {
    *SCRUPLE_WALLET.resolve().status().peek() == ScrupleWalletStatus::Ready
}

/// Returns `true` when the active account already has a stored 24-word Root Funding Key
/// (either unified or standalone Scruple 24-word mnemonic).
pub fn has_root_24word_key() -> bool {
    onboarding::load_funds_mnemonic()
        .as_deref()
        .is_some_and(onboarding::is_24_word_phrase)
        || onboarding::load_standalone_scruple_mnemonic()
            .as_deref()
            .is_some_and(onboarding::is_24_word_phrase)
}

/// Initialize (or re-verify) both SIP-0002 eCash and L1 On-Chain engines for the active account
/// on its currently active compartment (`Root` on cold start).
pub async fn init_wallet() -> Result<(), String> {
    let target = SCRUPLE_WALLET.resolve().active_compartment().peek().clone();
    init_wallet_for_compartment(target).await
}

/// Switch the live Scruple wallet session to `target` (`Root`, `Derived { index }`, or
/// `Imported { compartment_id, subseed_index }`), enforcing isolated vault namespaces,
/// pausing root-only Nostr tips on sub-seeds, and restarting Electrum WS for the new addresses.
pub async fn switch_compartment(target: ScrupleCompartmentRef) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_switch_compartment", async move {
        ensure_session_current(session_gen, "switch_compartment")?;
        init_wallet_for_compartment(target).await
    })
    .await
}

/// Initialize both SIP-0002 eCash and L1 On-Chain engines for a specific SIP-0003 compartment.
pub async fn init_wallet_for_compartment(target: ScrupleCompartmentRef) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let op_label = match &target {
        ScrupleCompartmentRef::Root => "Initializing Scruple wallet…",
        ScrupleCompartmentRef::Derived { .. } => "Opening SIP-0003 sub-seed compartment…",
        ScrupleCompartmentRef::Imported { .. } => "Opening imported sub-seed compartment…",
    };
    let _op = acquire_operation(op_label).await;
    ensure_session_current(session_gen, "wallet initialization")?;
    let Some(owner_pubkey) = active_pubkey_hex() else {
        return Err("Sign in to initialize your Scruple wallet".to_string());
    };

    // Always hydrate local non-secret imported-compartment metadata for this account.
    let imported_metas = super::storage::load_imported_compartments(&owner_pubkey);
    SCRUPLE_WALLET
        .resolve()
        .imported_compartments()
        .set(imported_metas);

    let desired_ns = target.storage_namespace();
    let desired_sub_idx = target.subseed_index();

    // Fast path ONLY when already initialized for the same account AND the exact same compartment!
    if is_wallet_ready()
        && let ScrupleWorkerOutcome::Ok {
            response: ScrupleWorkerResponse::SnapshotOpt { snapshot: Some(snap) },
        } = call_scruple_engine(ScrupleWorkerRequest::EnsureFreshAndSnapshot {
            owner_pubkey: owner_pubkey.clone(),
        })
        .await
        && snap.storage_namespace == desired_ns
        && snap.subseed_index == desired_sub_idx
    {
        ensure_session_current(session_gen, "wallet initialization")?;
        apply_snapshot_to_signals(*snap);
        return Ok(());
    }

    SCRUPLE_WALLET
        .resolve()
        .status()
        .set(ScrupleWalletStatus::Loading);
    clear_error_banners();

    let (mnemonic_str, req_subseed_index, req_subseed_token, resolved_seed_fp) = match &target {
        ScrupleCompartmentRef::Imported { compartment_id, .. } => {
            let tok_res = onboarding::load_imported_scruple_subseed(&owner_pubkey, compartment_id)
                .and_then(|opt| {
                    opt.ok_or_else(|| {
                        "Imported SIP-0003 sub-seed secret was not found in secure storage on this device."
                            .to_string()
                    })
                });
            let tok = match tok_res {
                Ok(t) => t,
                Err(e) => {
                    if auth_store::session_current(session_gen) {
                        let store = SCRUPLE_WALLET.resolve();
                        store.last_error().set(Some(e.clone()));
                        store.status().set(ScrupleWalletStatus::Error(e.clone()));
                    }
                    return Err(e);
                }
            };
            (String::new(), None, Some(tok.to_string()), None)
        }
        ScrupleCompartmentRef::Root | ScrupleCompartmentRef::Derived { .. } => {
            let m = match resolve_scruple_mnemonic() {
                Ok(Some(m)) => {
                    if let Err(e) = crate::platform::secure_storage::flush_web_vault().await {
                        log::warn!("Web vault flush before Scruple init failed: {e}");
                    }
                    m
                }
                Ok(None) => {
                    if auth_store::session_current(session_gen) {
                        SCRUPLE_WALLET
                            .resolve()
                            .status()
                            .set(ScrupleWalletStatus::Needs24WordUpgrade);
                    }
                    return Err(
                        "Scruple requires a 24-word post-quantum BIP-39 Funding Key (upgrade from 12 words or set a standalone 24-word phrase)"
                            .to_string(),
                    );
                }
                Err(e) => {
                    if auth_store::session_current(session_gen) {
                        SCRUPLE_WALLET
                            .resolve()
                            .status()
                            .set(ScrupleWalletStatus::Error(e.clone()));
                    }
                    return Err(e);
                }
            };
            let fp = scruple_seed_fingerprint_8hex(&m);
            (m.to_string(), target.subseed_index(), None, Some(fp))
        }
    };
    ensure_session_current(session_gen, "wallet initialization")?;

    let persisted = super::storage::request_web_persistent_storage().await;
    if auth_store::session_current(session_gen) {
        SCRUPLE_WALLET.resolve().storage_persisted().set(persisted);
    }

    let prefs = SCRUPLE_WALLET.resolve().prefs().peek().clone();
    let is_root = target.is_root();
    let legacy_unsent_tips = if is_root {
        super::tips::peek_legacy_plaintext_unsent_tips(&owner_pubkey)
    } else {
        Vec::new()
    };
    let skip_mint_quote_ids: Vec<String> =
        BlockedMintQuoteTracker::load_for_compartment(&owner_pubkey, desired_ns.as_deref())
            .entries
            .keys()
            .cloned()
            .collect();

    let resp = call_scruple_engine_result(
        ScrupleWorkerRequest::Init {
            owner_pubkey: owner_pubkey.clone(),
            mnemonic: mnemonic_str,
            electrum_url: prefs.electrum_url.clone(),
            default_cors_proxy_url: prefs.default_cors_proxy_url.clone(),
            cors_proxies: prefs.cors_proxies.clone(),
            soft_balance_cap_grains: prefs.soft_balance_cap_grains,
            default_mint_dismissed: prefs.default_mint_dismissed,
            allow_onion_http: crate::platform::http::is_proxy_active(),
            ecash_counter_hwm: if is_root {
                prefs.ecash_counter_hwm.clone()
            } else {
                BTreeMap::new()
            },
            mint_claim_counter_hwm: if is_root {
                prefs.mint_claim_counter_hwm.clone()
            } else {
                BTreeMap::new()
            },
            l1_next_receive_hwm: if is_root { prefs.l1_next_receive_hwm } else { 0 },
            l1_next_change_hwm: if is_root { prefs.l1_next_change_hwm } else { 1 },
            legacy_unsent_tips,
            skip_mint_quote_ids,
            subseed_index: req_subseed_index,
            subseed_token: req_subseed_token,
            storage_namespace: desired_ns,
        },
        |_| {},
    )
    .await
    .map_err(|e| {
        if auth_store::session_current(session_gen) {
            let m = record_scruple_error(&e);
            SCRUPLE_WALLET
                .resolve()
                .status()
                .set(ScrupleWalletStatus::Error(m.clone()));
            m
        } else {
            e.to_string()
        }
    })?;
    ensure_session_current(session_gen, "wallet initialization")?;

    let ScrupleWorkerResponse::InitResult {
        snapshot,
        migrated_legacy_unsent_tips,
        recovery,
        startup_warning,
    } = resp
    else {
        return Err("Unexpected response from Scruple wallet initialization".to_string());
    };

    if is_root && migrated_legacy_unsent_tips {
        super::tips::delete_legacy_plaintext_unsent_tips(&owner_pubkey);
    }
    *ACTIVE_SCRUPLE_SEED_FP
        .lock()
        .unwrap_or_else(|e| e.into_inner()) =
        resolved_seed_fp.map(|fp| (owner_pubkey.clone(), fp));
    if let Some(ref warn) = startup_warning {
        let _ = record_scruple_error(warn);
    }
    record_blocked_mint_failures_from_recovery(&owner_pubkey, &recovery);
    if !recovery.errors.is_empty() {
        log::warn!("Scruple pending recovery warnings: {:?}", recovery.errors);
    }

    apply_snapshot_to_signals(*snapshot);
    super::verifier::load_persisted_verified_commitments(&owner_pubkey);
    super::signals::load_persisted_claimed_commitments(&owner_pubkey);
    if is_root {
        super::tips::load_pending_tips_into_store(&owner_pubkey);
    } else {
        // Sub-seed compartments are isolated from root Nostr tip auto-claiming.
        super::tips::clear_tip_session_caches();
        SCRUPLE_WALLET.resolve().pending_tips().set(Vec::new());
    }

    super::monitors::ensure_background_monitors_started();
    super::electrum_ws::start_electrum_ws();

    if is_root {
        let owner_pk_for_post = owner_pubkey;
        crate::platform::spawn::spawn_forever_catch_unwind("scruple_post_init_tips", async move {
            if auth_store::session_current(session_gen) {
                super::tips::hydrate_my_tip_config_and_start_live_sub(owner_pk_for_post).await;
            }
        });
    }

    Ok(())
}

/// Sync both L1 Electrum UTXOs/history and SIP-0002 federation states + recover pending ops.
pub async fn sync_all() -> Result<RecoverySummary, String> {
    let session_gen = auth_store::session_generation();
    let _op = acquire_operation("Syncing Scruple wallet…").await;
    ensure_session_current(session_gen, "sync_all")?;
    clear_error_banners();
    let owner_pk = active_pubkey_hex()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    let (skip_ids, _) = build_active_recovery_inputs(&owner_pk, false);

    let resp = call_scruple_engine_result(
        ScrupleWorkerRequest::SyncAll {
            skip_mint_quote_ids: skip_ids,
        },
        |snap| {
            if auth_store::session_current(session_gen) {
                apply_snapshot_to_signals(snap);
            }
        },
    )
    .await
    .map_err(|e| record_scruple_error(&e))?;

    let ScrupleWorkerResponse::RecoveryWithSnapshot {
        summary,
        snapshot,
        last_warning,
    } = resp
    else {
        return Err("Unexpected response from Scruple sync_all".to_string());
    };

    record_blocked_mint_failures_from_recovery(&owner_pk, &summary);
    if let Some(ref w) = last_warning {
        let msg = record_scruple_error(w);
        log::warn!("Scruple sync_all completed with warning: {msg}");
    }
    if auth_store::session_current(session_gen) {
        apply_snapshot_to_signals(*snapshot);
    }
    drop(_op);

    if auth_store::session_current(session_gen)
        && !super::tips::active_compartment_is_sub_seed()
        && SCRUPLE_WALLET.resolve().prefs().peek().tips_auto_claim
    {
        let _ = super::tips::fetch_and_claim_incoming_tips().await;
    }

    Ok(summary)
}

/// Join a SIP-0002 federation by gateway URL with optional Web CORS proxy URL.
pub async fn join_federation(
    gateway_url: &str,
    cors_proxy_url: Option<&str>,
) -> Result<String, String> {
    join_federation_pinned(&[gateway_url.to_string()], cors_proxy_url, None).await
}

/// Join a SIP-0002 federation from one or more bootstrap guardian URLs with optional
/// `expected_fed_id_hex` pinning (`SCR-10`). Verifies the derived `federation_id` inside
/// the engine BEFORE mutating wallet state or persisting to the encrypted vault.
pub async fn join_federation_pinned(
    gateway_urls: &[String],
    cors_proxy_url: Option<&str>,
    expected_fed_id_hex: Option<&str>,
) -> Result<String, String> {
    let raw_urls: Vec<String> = gateway_urls.to_vec();
    let cors_proxy_url = cors_proxy_url.map(str::to_string);
    let expected_fed_id = expected_fed_id_hex
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase());
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_join_federation", async move {
        if let Some(ref exp) = expected_fed_id
            && (exp.len() != 64 || !exp.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err("Expected federation ID must be a 64-character hex string".to_string());
        }
        let allow_onion = crate::platform::http::is_proxy_active();
        let mut canonical_urls: Vec<String> = Vec::new();
        let mut first_err: Option<String> = None;
        for raw in &raw_urls {
            match validate_untrusted_gateway_url(raw, GatewayUrlPolicy::strict_mainnet(allow_onion))
            {
                Ok(canonical) => {
                    if canonical_urls.iter().any(|u| u.eq_ignore_ascii_case(&canonical)) {
                        continue;
                    }
                    match super::transport::verify_untrusted_gateway_dns(&canonical).await {
                        Ok(()) => canonical_urls.push(canonical),
                        Err(e) => {
                            if first_err.is_none() {
                                first_err = Some(e);
                            }
                        }
                    }
                }
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(record_scruple_error(&e));
                    }
                }
            }
        }
        let Some((first_canonical, rest_canonical)) = canonical_urls.split_first() else {
            return Err(first_err.unwrap_or_else(|| {
                "At least one valid HTTPS guardian URL is required".to_string()
            }));
        };
        let is_default = canonical_urls
            .iter()
            .any(|u| u.eq_ignore_ascii_case(DEFAULT_FEDERATION_URL));

        let _op = acquire_operation("Joining federation…").await;
        ensure_session_current(session_gen, "join_federation")?;
        clear_error_banners();

        let effective_proxy = cors_proxy_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                SCRUPLE_WALLET
                    .resolve()
                    .prefs()
                    .peek()
                    .default_cors_proxy_url
                    .clone()
            });
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::JoinFederation {
                canonical_url: first_canonical.clone(),
                additional_urls: rest_canonical.to_vec(),
                effective_cors_proxy: effective_proxy,
                expected_fed_id_hex: expected_fed_id,
            },
            |_| {},
        )
        .await
        .map_err(|e| record_scruple_error(&e))?;

        let ScrupleWorkerResponse::StringWithSnapshot {
            value: fed_hex,
            snapshot,
        } = resp
        else {
            return Err("Unexpected response joining federation".to_string());
        };
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
        }

        let proxy_owned = cors_proxy_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if auth_store::session_current(session_gen) && (is_default || proxy_owned.is_some()) {
            let fh = fed_hex.clone();
            update_scruple_prefs(move |prefs| {
                if is_default {
                    prefs.default_mint_dismissed = false;
                }
                if let Some(p) = proxy_owned {
                    prefs.cors_proxies.insert(fh, p);
                }
            });
        }
        Ok(fed_hex)
    })
    .await
}

/// Remove a zero-balance federation from the wallet.
pub async fn remove_federation(fed_id_hex: &str) -> Result<(), String> {
    let fed_id_hex = fed_id_hex.to_string();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_remove_federation", async move {
        let _op = acquire_operation("Removing federation…").await;
        ensure_session_current(session_gen, "remove_federation")?;
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::RemoveFederation {
                fed_id_hex: fed_id_hex.clone(),
            },
            |_| {},
        )
        .await
        .map_err(|e| record_scruple_error(&e))?;

        let ScrupleWorkerResponse::BoolWithSnapshot {
            value: leaving_default,
            snapshot,
        } = resp
        else {
            return Err("Unexpected response removing federation".to_string());
        };
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
            let fh = fed_id_hex.trim().to_ascii_lowercase();
            update_scruple_prefs(move |prefs| {
                if leaving_default {
                    prefs.default_mint_dismissed = true;
                }
                prefs.cors_proxies.remove(&fh);
                if prefs.default_federation_id.as_deref() == Some(fh.as_str()) {
                    prefs.default_federation_id = None;
                }
            });
        }
        Ok(())
    })
    .await
}

/// Update soft balance cap for one joined federation (and persist preference to NIP-78).
pub async fn set_soft_balance_cap(fed_id_hex: &str, cap_grains: u64) -> Result<(), String> {
    let fed_id_hex = fed_id_hex.to_string();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_set_soft_balance_cap", async move {
        let _op = acquire_operation("Saving balance limit…").await;
        ensure_session_current(session_gen, "set_soft_balance_cap")?;
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::SetSoftBalanceCap {
                fed_id_hex,
                cap_grains,
            },
            |_| {},
        )
        .await
        .map_err(|e| record_scruple_error(&e))?;
        if let ScrupleWorkerResponse::Snapshot { snapshot } = resp
            && auth_store::session_current(session_gen)
        {
            apply_snapshot_to_signals(*snapshot);
            update_scruple_prefs(move |prefs| {
                prefs.soft_balance_cap_grains = Some(cap_grains);
            });
        }
        Ok(())
    })
    .await
}

/// Fetch live `/v1/reserves` proof-of-reserves JSON snapshot for one federation.
pub async fn get_federation_reserves(fed_id_hex: &str) -> Result<serde_json::Value, String> {
    let resp = call_scruple_engine_result(
        ScrupleWorkerRequest::GetFederationReserves {
            fed_id_hex: fed_id_hex.to_string(),
        },
        |_| {},
    )
    .await
    .map_err(|e| e.to_string())?;
    match resp {
        ScrupleWorkerResponse::JsonValue { value } => Ok(value),
        _ => Err("Unexpected response fetching federation reserves".to_string()),
    }
}

/// Resolve the effective Web WASM CORS proxy: per-federation override first, then
/// global default from `ScruplePrefsData` (validated strictly HTTPS-only on mainnet).
pub fn resolve_effective_cors_proxy_for_wasm(
    per_fed_proxy: Option<&str>,
    global_default_proxy: Option<&str>,
) -> Option<String> {
    per_fed_proxy
        .and_then(validate_cors_proxy_pref)
        .or_else(|| global_default_proxy.and_then(validate_cors_proxy_pref))
}

/// Validate, probe against `<test_gateway_url>/v1/info`, and save the Global Default
/// Web WASM CORS proxy (`P1-8`).
pub async fn test_and_save_default_cors_proxy(
    proxy_url: &str,
    test_gateway_url: &str,
) -> Result<String, String> {
    let validated = validate_cors_proxy_pref(proxy_url).ok_or_else(|| {
        "CORS proxy URL must be a valid public HTTPS URL (no credentials or private/loopback IPs)"
            .to_string()
    })?;

    #[cfg(target_arch = "wasm32")]
    {
        let clean_gw = test_gateway_url.trim().trim_end_matches('/');
        let probe_url = format!("{validated}/{clean_gw}/v1/info");
        let (status, _, _) = crate::platform::http::send_no_redirect_wasm(
            "GET",
            &probe_url,
            None,
            crate::platform::http::SCRUPLE_REQUEST_TIMEOUT,
            8 * 1024 * 1024,
        )
        .await
        .map_err(|e| format!("CORS proxy probe failed: {e}"))?;
        if !(200..300).contains(&status) {
            return Err(format!(
                "CORS proxy probe returned HTTP {status} for {clean_gw}/v1/info"
            ));
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    let _ = test_gateway_url;

    set_default_cors_proxy(Some(validated.clone())).await?;
    #[cfg(target_arch = "wasm32")]
    {
        let _ = sync_all().await;
        Ok(format!("Verified & saved global Web CORS proxy ({validated})!"))
    }
    #[cfg(not(target_arch = "wasm32"))]
    Ok(format!(
        "Saved global Web CORS proxy ({validated}) for synced browser sessions (native connects directly)."
    ))
}

/// Update or clear the optional Global Default Web WASM CORS proxy URL.
pub async fn set_default_cors_proxy(cors_proxy_url: Option<String>) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_set_default_cors_proxy", async move {
        let _op = acquire_operation("Updating default CORS proxy…").await;
        ensure_session_current(session_gen, "set_default_cors_proxy")?;
        let cleaned = match cors_proxy_url
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty())
        {
            Some(raw) => Some(validate_cors_proxy_pref(&raw).ok_or_else(|| {
                "CORS proxy URL must be a valid public HTTPS URL (no credentials or private/loopback IPs)"
                    .to_string()
            })?),
            None => None,
        };

        if is_wallet_ready() {
            let _ = call_scruple_engine_result(
                ScrupleWorkerRequest::SetDefaultCorsProxy {
                    cors_proxy_url: cleaned.clone(),
                },
                |_| {},
            )
            .await
            .map_err(|e| record_scruple_error(&e))?;
        }

        if auth_store::session_current(session_gen) {
            update_scruple_prefs(move |prefs| {
                prefs.default_cors_proxy_url = cleaned;
            });
            clear_error_banners();
        }
        Ok(())
    })
    .await
}

/// Update or clear the optional per-federation CORS proxy URL (Web WASM workaround).
pub async fn set_federation_cors_proxy(
    fed_id_hex: &str,
    cors_proxy_url: Option<String>,
) -> Result<(), String> {
    let fed_id_hex = fed_id_hex.to_string();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_set_fed_cors_proxy", async move {
        let _op = acquire_operation("Updating federation proxy…").await;
        ensure_session_current(session_gen, "set_federation_cors_proxy")?;
        let cleaned = cors_proxy_url
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty());

        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::SetFederationCorsProxy {
                fed_id_hex: fed_id_hex.clone(),
                cors_proxy_url: cleaned.clone(),
            },
            |_| {},
        )
        .await
        .map_err(|e| record_scruple_error(&e))?;

        if let ScrupleWorkerResponse::Snapshot { snapshot } = resp
            && auth_store::session_current(session_gen)
        {
            apply_snapshot_to_signals(*snapshot);
        }

        if auth_store::session_current(session_gen) {
            let fh = fed_id_hex.trim().to_ascii_lowercase();
            update_scruple_prefs(move |prefs| {
                if let Some(url) = cleaned {
                    prefs.cors_proxies.insert(fh, url);
                } else {
                    prefs.cors_proxies.remove(&fh);
                }
            });
            clear_error_banners();
        }
        Ok(())
    })
    .await
}

/// Update the configured `scruple-electrum` HTTP JSON-RPC endpoint URL and re-sync L1.
pub async fn set_electrum_url(url: &str) -> Result<(), String> {
    let url = url.to_string();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_set_electrum_url", async move {
        let _op = acquire_operation("Updating Electrum endpoint…").await;
        ensure_session_current(session_gen, "set_electrum_url")?;
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::SetElectrumUrl { url: url.clone() },
            |_| {},
        )
        .await
        .map_err(|e| record_scruple_error(&e))?;

        if let ScrupleWorkerResponse::Snapshot { snapshot } = resp
            && auth_store::session_current(session_gen)
        {
            apply_snapshot_to_signals(*snapshot);
            let norm = url.trim().trim_end_matches('/').to_string();
            update_scruple_prefs(move |prefs| {
                prefs.electrum_url = norm;
            });
            super::electrum_ws::start_electrum_ws();
        }
        Ok(())
    })
    .await
}

/// Set or clear a human-readable label on an individual L1 UTXO outpoint.
pub async fn set_utxo_label(op_key: &str, label: &str) -> Result<(), String> {
    let op_key = op_key.to_string();
    let label = label.to_string();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_set_utxo_label", async move {
        let _op = acquire_operation("Updating UTXO label…").await;
        ensure_session_current(session_gen, "set_utxo_label")?;
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::SetUtxoLabel { op_key, label },
            |_| {},
        )
        .await
        .map_err(|e| record_scruple_error(&e))?;
        if let ScrupleWorkerResponse::Snapshot { snapshot } = resp
            && auth_store::session_current(session_gen)
        {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok(())
    })
    .await
}

/// Clear a stale/evicted pending outgoing L1 transaction locally and unlock its UTXOs.
pub async fn clear_stale_l1_pending(txid: &str) -> Result<bool, String> {
    let txid = txid.to_string();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_clear_stale_l1_pending", async move {
        let _op = acquire_operation("Clearing stale pending transaction…").await;
        ensure_session_current(session_gen, "clear_stale_l1_pending")?;
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::ClearStaleL1Pending { txid: txid.clone() },
            |_| {},
        )
        .await
        .map_err(|e| record_scruple_error(&e))?;
        let ScrupleWorkerResponse::BoolWithSnapshot {
            value: removed,
            snapshot,
        } = resp
        else {
            return Err("Unexpected response clearing stale pending tx".to_string());
        };
        if removed {
            let ns = snapshot.storage_namespace.as_deref();
            let mut paid = PaidDepositTracker::load_for_compartment(&snapshot.owner_pubkey, ns);
            paid.clear_for_txid(&txid);
            paid.save_for_compartment(&snapshot.owner_pubkey, ns);
        }
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok(removed)
    })
    .await
}

/// Send Scruple L1 with explicit `fast_fluff` instant-0-conf option, preserving typed
/// `ScrupleError::OutcomeAmbiguous` for Payment Coordinator Safety Invariant #3.
pub async fn send_l1_with_options_typed(
    recipient_address: &str,
    amount_grains: u64,
    fee_rate_override: Option<u64>,
    fast_fluff: bool,
) -> Result<OnChainSendResult, ScrupleError> {
    let recipient_address = recipient_address.to_string();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op_typed("scruple_send_l1", async move {
        let _op = acquire_operation("Signing & broadcasting L1 transaction…").await;
        ensure_session_current(session_gen, "send_l1_with_options")
            .map_err(ScrupleError::InvalidArgument)?;
        clear_error_banners();
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::SendL1 {
                recipient_address,
                amount_grains,
                fee_rate_override,
                fast_fluff,
                selected_outpoints: None,
            },
            |snap| {
                if auth_store::session_current(session_gen) {
                    apply_snapshot_to_signals(snap);
                }
            },
        )
        .await
        .inspect_err(|e| {
            let _ = record_scruple_error(e);
        })?;
        let ScrupleWorkerResponse::OnChainSendWithSnapshot { result, snapshot } = resp else {
            return Err(ScrupleError::InvalidResponse(
                "Unexpected response sending Scruple L1".into(),
            ));
        };
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok(result)
    })
    .await
}

/// Send Scruple L1 with explicit `fast_fluff` instant-0-conf option.
pub async fn send_l1_with_options(
    recipient_address: &str,
    amount_grains: u64,
    fee_rate_override: Option<u64>,
    fast_fluff: bool,
) -> Result<OnChainSendResult, String> {
    send_l1_with_options_typed(recipient_address, amount_grains, fee_rate_override, fast_fluff)
        .await
        .map_err(|e| e.to_string())
}

/// Send Scruple L1 with explicit manual coin control (`selected_outpoints`, `P1-4`).
pub async fn send_l1_with_coin_control(
    recipient_address: &str,
    amount_grains: u64,
    fee_rate_override: Option<u64>,
    fast_fluff: bool,
    selected_outpoints: Vec<String>,
) -> Result<OnChainSendResult, String> {
    let recipient_address = recipient_address.to_string();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_send_l1_coin_control", async move {
        let _op = acquire_operation("Signing & broadcasting L1 transaction…").await;
        ensure_session_current(session_gen, "send_l1_with_coin_control")?;
        clear_error_banners();
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::SendL1 {
                recipient_address,
                amount_grains,
                fee_rate_override,
                fast_fluff,
                selected_outpoints: (!selected_outpoints.is_empty()).then_some(selected_outpoints),
            },
            |snap| {
                if auth_store::session_current(session_gen) {
                    apply_snapshot_to_signals(snap);
                }
            },
        )
        .await
        .map_err(|e| record_scruple_error(&e))?;
        let ScrupleWorkerResponse::OnChainSendWithSnapshot { result, snapshot } = resp else {
            return Err("Unexpected response sending Scruple L1".to_string());
        };
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok(result)
    })
    .await
}

/// Multi-recipient Scruple L1 batch send (up to 64 outputs).
pub async fn send_l1_batch(
    recipients: &[(String, u64)],
    fee_rate_override: Option<u64>,
    fast_fluff: bool,
) -> Result<OnChainSendResult, String> {
    let recipients = recipients.to_vec();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_send_l1_batch", async move {
        let _op = acquire_operation("Signing & broadcasting batch L1 transaction…").await;
        ensure_session_current(session_gen, "send_l1_batch")?;
        clear_error_banners();
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::SendL1Batch {
                recipients,
                fee_rate_override,
                fast_fluff,
            },
            |snap| {
                if auth_store::session_current(session_gen) {
                    apply_snapshot_to_signals(snap);
                }
            },
        )
        .await
        .map_err(|e| record_scruple_error(&e))?;
        let ScrupleWorkerResponse::OnChainSendWithSnapshot { result, snapshot } = resp else {
            return Err("Unexpected response sending batch L1".to_string());
        };
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok(result)
    })
    .await
}

/// Allocate and persist a fresh L1 even HD receive address (`xsl1p...`).
pub async fn allocate_receive_address() -> Result<String, String> {
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_allocate_receive_addr", async move {
        let _op = acquire_operation("Generating Scruple L1 address…").await;
        ensure_session_current(session_gen, "allocate_receive_address")?;
        let resp = call_scruple_engine_result(ScrupleWorkerRequest::AllocateReceiveAddress, |_| {})
            .await
            .map_err(|e| record_scruple_error(&e))?;
        let ScrupleWorkerResponse::AllocateAddressResult {
            address,
            addr_hash_hex,
            snapshot,
        } = resp
        else {
            return Err("Unexpected response allocating L1 address".to_string());
        };
        super::electrum_ws::subscribe_address_if_live(addr_hash_hex);
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok(address)
    })
    .await
}

/// Freeze or unfreeze an individual L1 UTXO outpoint (`"height:tx_index:out_index"`).
pub async fn set_utxo_frozen(op_key: &str, frozen: bool) -> Result<(), String> {
    let op_key = op_key.to_string();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_set_utxo_frozen", async move {
        let _op = acquire_operation("Updating UTXO freeze state…").await;
        ensure_session_current(session_gen, "set_utxo_frozen")?;
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::SetUtxoFrozen { op_key, frozen },
            |_| {},
        )
        .await
        .map_err(|e| record_scruple_error(&e))?;
        if let ScrupleWorkerResponse::Snapshot { snapshot } = resp
            && auth_store::session_current(session_gen)
        {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok(())
    })
    .await
}

/// Estimate fee & byte size for an L1 send with optional manual coin control (`P1-4`).
pub async fn estimate_l1_fee_with_control(
    amount_grains: Option<u64>,
    fee_rate_override: Option<u64>,
    selected_outpoints: Option<&[String]>,
) -> Result<L1FeeEstimate, String> {
    let resp = call_scruple_engine_result(
        ScrupleWorkerRequest::EstimateL1Fee {
            amount_grains,
            fee_rate_override,
            selected_outpoints: selected_outpoints.map(|s| s.to_vec()),
        },
        |_| {},
    )
    .await
    .map_err(|e| record_scruple_error(&e))?;
    match resp {
        ScrupleWorkerResponse::L1FeeEstimate { estimate } => Ok(estimate),
        _ => Err("Unexpected response estimating L1 fee".to_string()),
    }
}

/// Partial Send Max (`--fit-max`) with optional coin control, returning `(send_result, skipped_utxo_count)`.
pub async fn send_l1_max_fitting(
    recipient_address: &str,
    fee_rate_override: Option<u64>,
    selected_outpoints: Vec<String>,
    fast_fluff: bool,
) -> Result<(OnChainSendResult, usize), String> {
    let recipient_address = recipient_address.to_string();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_send_l1_max_fitting", async move {
        let _op = acquire_operation("Sweeping Scruple L1 balance…").await;
        ensure_session_current(session_gen, "send_l1_max_fitting")?;
        clear_error_banners();
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::SendL1MaxFitting {
                recipient_address,
                fee_rate_override,
                selected_outpoints: (!selected_outpoints.is_empty()).then_some(selected_outpoints),
                fast_fluff,
            },
            |snap| {
                if auth_store::session_current(session_gen) {
                    apply_snapshot_to_signals(snap);
                }
            },
        )
        .await
        .map_err(|e| record_scruple_error(&e))?;
        let ScrupleWorkerResponse::OnChainMaxFittingWithSnapshot {
            result,
            skipped_utxo_count,
            snapshot,
        } = resp
        else {
            return Err("Unexpected response sweeping Scruple L1".to_string());
        };
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok((result, skipped_utxo_count))
    })
    .await
}

/// Escape hatch: release ALL locally stuck unconfirmed pending L1 UTXO locks (`P1-3`).
pub async fn clear_all_stale_l1_pending() -> Result<usize, String> {
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_clear_all_stale_l1_pending", async move {
        let _op = acquire_operation("Releasing stuck L1 pending locks…").await;
        ensure_session_current(session_gen, "clear_all_stale_l1_pending")?;
        let resp =
            call_scruple_engine_result(ScrupleWorkerRequest::ClearAllStaleL1Pending, |_| {})
                .await
                .map_err(|e| record_scruple_error(&e))?;
        let ScrupleWorkerResponse::UsizeWithSnapshot {
            value: count,
            snapshot,
        } = resp
        else {
            return Err("Unexpected response releasing stale pending locks".to_string());
        };
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok(count)
    })
    .await
}

/// Execute an Ownership-Proven FSS-RBF fee bump on a pending outgoing L1 transaction.
pub async fn bump_l1_tx_fee(
    old_txid: &str,
    additional_fee_grains: u64,
) -> Result<OnChainSendResult, String> {
    let old_txid = old_txid.to_string();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_bump_l1_tx_fee", async move {
        let _op = acquire_operation("Bumping L1 fee (FSS-RBF)…").await;
        ensure_session_current(session_gen, "bump_l1_tx_fee")?;
        clear_error_banners();
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::BumpL1TxFee {
                old_txid,
                additional_fee_grains,
            },
            |snap| {
                if auth_store::session_current(session_gen) {
                    apply_snapshot_to_signals(snap);
                }
            },
        )
        .await
        .map_err(|e| record_scruple_error(&e))?;
        let ScrupleWorkerResponse::OnChainSendWithSnapshot { result, snapshot } = resp else {
            return Err("Unexpected response bumping L1 fee".to_string());
        };
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok(result)
    })
    .await
}

/// Send an exact bearer SIP-0002 `scashA...` eCash token, preserving typed
/// `ScrupleError::OutcomeAmbiguous` for Payment Coordinator Safety Invariant #3.
pub async fn send_ecash_bearer_typed(
    fed_id_hex: Option<&str>,
    amount_grains: u64,
    memo: &str,
) -> Result<SendResult, ScrupleError> {
    let fed_id_hex = fed_id_hex.map(str::to_string);
    let memo = memo.to_string();
    let default_fed = SCRUPLE_WALLET
        .resolve()
        .prefs()
        .peek()
        .default_federation_id
        .clone();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op_typed("scruple_send_ecash_bearer", async move {
        let _op = acquire_operation("Proving STARK & creating eCash token…").await;
        ensure_session_current(session_gen, "send_ecash_bearer")
            .map_err(ScrupleError::InvalidArgument)?;
        clear_error_banners();
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::SendEcashBearer {
                fed_id_hex,
                default_federation_id: default_fed,
                amount_grains,
                memo,
            },
            |snap| {
                if auth_store::session_current(session_gen) {
                    apply_snapshot_to_signals(snap);
                }
            },
        )
        .await
        .inspect_err(|e| {
            let _ = record_scruple_error(e);
        })?;
        let ScrupleWorkerResponse::SendResultWithSnapshot { result, snapshot } = resp else {
            return Err(ScrupleError::InvalidResponse(
                "Unexpected response sending eCash bearer".into(),
            ));
        };
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok(result)
    })
    .await
}

/// Send an exact bearer SIP-0002 `scashA...` eCash token.
pub async fn send_ecash_bearer(
    fed_id_hex: Option<&str>,
    amount_grains: u64,
    memo: &str,
) -> Result<SendResult, String> {
    send_ecash_bearer_typed(fed_id_hex, amount_grains, memo)
        .await
        .map_err(|e| e.to_string())
}

/// Send a P2PK-locked SIP-0002 `scashA...` eCash token, preserving typed
/// `ScrupleError::OutcomeAmbiguous` for Payment Coordinator Safety Invariant #3.
pub async fn send_ecash_p2pk_typed(
    fed_id_hex: Option<&str>,
    amount_grains: u64,
    receiver_pk: [u8; PK_LEN],
    locktime: u64,
    secret_override: Option<Hash32>,
    memo: &str,
) -> Result<SendResult, ScrupleError> {
    let fed_id_hex = fed_id_hex.map(str::to_string);
    let memo = memo.to_string();
    let default_fed = SCRUPLE_WALLET
        .resolve()
        .prefs()
        .peek()
        .default_federation_id
        .clone();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op_typed("scruple_send_ecash_p2pk", async move {
        let _op = acquire_operation("Proving STARK & locking P2PK eCash…").await;
        ensure_session_current(session_gen, "send_ecash_p2pk")
            .map_err(ScrupleError::InvalidArgument)?;
        clear_error_banners();
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::SendEcashP2pk {
                fed_id_hex,
                default_federation_id: default_fed,
                amount_grains,
                receiver_pk_hex: hex::encode(receiver_pk),
                locktime,
                secret_override_hex: secret_override.map(hex::encode),
                memo,
            },
            |snap| {
                if auth_store::session_current(session_gen) {
                    apply_snapshot_to_signals(snap);
                }
            },
        )
        .await
        .inspect_err(|e| {
            let _ = record_scruple_error(e);
        })?;
        let ScrupleWorkerResponse::SendResultWithSnapshot { result, snapshot } = resp else {
            return Err(ScrupleError::InvalidResponse(
                "Unexpected response sending P2PK eCash".into(),
            ));
        };
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok(result)
    })
    .await
}

/// Offline pre-swap settlement validator (`P0-4` / `P0-23`).
#[cfg(feature = "marketplace")]
pub fn validate_settlement_token_preswap(
    raw_token: &str,
    expected_grains: u64,
    accepted_feds: &[String],
    excluded_nullifiers: &[String],
    owned_lock_pks: &[String],
) -> Result<(String, u64, Vec<String>), String> {
    if expected_grains == 0 {
        return Err("Expected settlement amount must be greater than 0 grains".into());
    }
    let decoded = nostrblue_protocol::scruple_tips::decode_scash_token_offline(raw_token)
        .map_err(|e| format!("Invalid Scruple eCash token: {e}"))?;
    if decoded.notes.is_empty() {
        return Err("Scruple eCash token contains zero notes".into());
    }
    if decoded.notes.len() > 4 {
        return Err(format!(
            "Settlement token has {} notes (maximum 4 per atomic swap; consolidate before paying)",
            decoded.notes.len()
        ));
    }
    let first_tree = decoded.notes[0].tree_id;
    if decoded.notes.iter().any(|n| n.tree_id != first_tree) {
        return Err(
            "Settlement token mixes multiple Merkle trees (single-tree atomic swap required)"
                .into(),
        );
    }
    let fed_hex = decoded.fed_id_hex();
    if !accepted_feds.is_empty()
        && !accepted_feds
            .iter()
            .any(|f| f.trim().eq_ignore_ascii_case(&fed_hex))
    {
        return Err(format!(
            "Token federation {} is not accepted for this order (left unswapped)",
            &fed_hex[..fed_hex.len().min(12)]
        ));
    }

    let mut seen_nfs = BTreeSet::new();
    let mut nf_hexes = Vec::with_capacity(decoded.notes.len());
    let mut gross_total = 0u64;
    for note in &decoded.notes {
        let cm = note
            .commitment(&decoded.fed_id)
            .map_err(|e| format!("Invalid note commitment: {e}"))?;
        let nf = compute_nullifier(&decoded.fed_id, note.tree_id, &cm, &note.secret);
        let nf_hex = hex::encode(nf);
        if !seen_nfs.insert(nf_hex.clone()) {
            return Err("Token contains duplicate notes (rejected before swap)".into());
        }
        if excluded_nullifiers
            .iter()
            .any(|ex| ex.trim().eq_ignore_ascii_case(&nf_hex))
        {
            return Err(
                "Token note was already used to settle another order (cross-order replay rejected)"
                    .into(),
            );
        }
        if let Some(ref lock) = note.p2pk_lock {
            if lock.locktime > 0 {
                return Err(
                    "Sender-refundable P2PK token (locktime > 0) cannot settle merchant orders"
                        .into(),
                );
            }
            let lock_pk = lock.receiver_pk_hex();
            if !owned_lock_pks.is_empty()
                && !owned_lock_pks
                    .iter()
                    .any(|mine| mine.eq_ignore_ascii_case(&lock_pk))
            {
                return Err("P2PK token is locked to a different recipient key".into());
            }
        }
        gross_total = gross_total
            .checked_add(note.amount)
            .ok_or_else(|| "Token amount overflow".to_string())?;
        nf_hexes.push(nf_hex);
    }

    if gross_total < expected_grains {
        return Err(format!(
            "Underpaid Scruple eCash token ({gross_total} < {expected_grains} grains); token left unswapped so buyer can reclaim"
        ));
    }

    Ok((fed_hex, gross_total, nf_hexes))
}

/// Canonical merchant fee-absorption check.
#[cfg(feature = "marketplace")]
pub fn settlement_net_amount_sufficient(
    net_grains: u64,
    expected_grains: u64,
    swap_fee_grains: u64,
) -> bool {
    expected_grains > 0 && net_grains >= expected_grains.saturating_sub(swap_fee_grains)
}

/// Extract all lowercase hex note nullifiers from a raw `scashA...` token offline.
#[cfg(feature = "marketplace")]
pub fn extract_token_nullifiers_offline(raw_token: &str) -> Vec<String> {
    let Ok(decoded) = nostrblue_protocol::scruple_tips::decode_scash_token_offline(raw_token)
    else {
        return Vec::new();
    };
    decoded
        .notes
        .iter()
        .filter_map(|note| {
            let cm = note.commitment(&decoded.fed_id).ok()?;
            let nf = compute_nullifier(&decoded.fed_id, note.tree_id, &cm, &note.secret);
            Some(hex::encode(nf))
        })
        .collect()
}

/// Receive and settle a buyer's Scruple eCash token for a merchant order (`P0-4`).
#[cfg(feature = "marketplace")]
pub async fn receive_ecash_token_for_settlement(
    raw_token: &str,
    expected_grains: u64,
    accepted_feds: &[String],
    excluded_nullifiers: &[String],
) -> Result<EcashNote, String> {
    let raw_token = raw_token.to_string();
    let accepted_feds = accepted_feds.to_vec();
    let excluded_nullifiers = excluded_nullifiers.to_vec();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_settle_ecash_order", async move {
        let _op = acquire_operation("Verifying & claiming Scruple order payment…").await;
        ensure_session_current(session_gen, "receive_ecash_token_for_settlement")?;
        clear_error_banners();

        let owner_pk = active_pubkey_hex()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        let snap = match call_scruple_engine(ScrupleWorkerRequest::EnsureFreshAndSnapshot {
            owner_pubkey: owner_pk,
        })
        .await
        {
            ScrupleWorkerOutcome::Ok {
                response: ScrupleWorkerResponse::SnapshotOpt { snapshot: Some(s) },
            } => s,
            _ => return Err("Scruple wallet is not initialized".to_string()),
        };

        let (fed_hex, _gross, _) = validate_settlement_token_preswap(
            &raw_token,
            expected_grains,
            &accepted_feds,
            &excluded_nullifiers,
            &snap.all_tip_sqisign_pks,
        )?;
        let swap_fee_grains = snap
            .federations
            .iter()
            .find(|f| f.federation_id.eq_ignore_ascii_case(&fed_hex))
            .map(|f| f.swap_fee_grains)
            .ok_or_else(|| {
                format!(
                    "Merchant wallet has not joined federation {} (token left unswapped)",
                    &fed_hex[..fed_hex.len().min(12)]
                )
            })?;

        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::ReceiveEcashToken {
                raw_token,
                bypass_soft_cap: true,
            },
            |s| {
                if auth_store::session_current(session_gen) {
                    apply_snapshot_to_signals(s);
                }
            },
        )
        .await
        .map_err(|e| record_scruple_error(&e))?;

        let ScrupleWorkerResponse::ReceiveOutcomeWithSnapshot { outcome, snapshot } = resp else {
            return Err("Unexpected response settling Scruple eCash order".to_string());
        };
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
        }
        if outcome.already_claimed_previously || outcome.partial_replay_detected {
            return Err(
                "Token (or a chunk of it) was already claimed previously and cannot be replayed to settle another order"
                    .to_string(),
            );
        }
        let settled_grains = if outcome.total_received_grains > 0 {
            outcome.total_received_grains
        } else {
            outcome.note.amount
        };
        if !settlement_net_amount_sufficient(settled_grains, expected_grains, swap_fee_grains)
        {
            return Err(format!(
                "Settled net amount ({settled_grains} grains) below expected {} grains minus {} swap fee",
                expected_grains, swap_fee_grains
            ));
        }
        Ok(outcome.note)
    })
    .await
}

/// Receive and immediately swap-on-receipt a bearer or P2PK `scashA...` token into fresh HD notes.
pub async fn receive_ecash_token(raw_token: &str) -> Result<EcashNote, String> {
    let raw_token = raw_token.to_string();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_receive_ecash_token", async move {
        let _op = acquire_operation("Proving STARK & claiming eCash token…").await;
        ensure_session_current(session_gen, "receive_ecash_token")?;
        clear_error_banners();
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::ReceiveEcashToken {
                raw_token: raw_token.clone(),
                bypass_soft_cap: false,
            },
            |snap| {
                if auth_store::session_current(session_gen) {
                    apply_snapshot_to_signals(snap);
                }
            },
        )
        .await
        .map_err(|e| record_scruple_error(&e))?;
        let ScrupleWorkerResponse::ReceiveOutcomeWithSnapshot { outcome, snapshot } = resp else {
            return Err("Unexpected response claiming eCash token".to_string());
        };
        if let Ok(decoded_tok) =
            nostrblue_protocol::scruple_tips::decode_scash_token_offline(&raw_token)
        {
            let (_, cms) = super::tips::extract_token_claim_keys_and_cms(&decoded_tok);
            if !cms.is_empty() {
                super::signals::record_verified_tip_commitments(&cms);
                super::signals::record_claimed_tip_commitments(
                    Some(&snapshot.owner_pubkey),
                    &cms,
                );
            }
        }
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok(outcome.note)
    })
    .await
}

/// Claim a post-quantum HTLC-locked `scashA...` note (`SIP-0002 §7.1`, `P2-3`).
pub async fn claim_htlc_token(
    raw_token: &str,
    preimage_hex_opt: Option<&str>,
) -> Result<EcashNote, String> {
    let raw_token = raw_token.to_string();
    let preimage_hex = preimage_hex_opt
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_claim_htlc_token", async move {
        let _op = acquire_operation("Verifying C8 gates & claiming HTLC eCash…").await;
        ensure_session_current(session_gen, "claim_htlc_token")?;
        clear_error_banners();
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::ClaimHtlcToken {
                raw_token,
                preimage_hex,
            },
            |snap| {
                if auth_store::session_current(session_gen) {
                    apply_snapshot_to_signals(snap);
                }
            },
        )
        .await
        .map_err(|e| record_scruple_error(&e))?;
        let ScrupleWorkerResponse::NoteWithSnapshot { note, snapshot } = resp else {
            return Err("Unexpected response claiming HTLC token".to_string());
        };
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok(note)
    })
    .await
}

/// Reclaim an expired HTLC-locked `scashA...` note via the refund path.
pub async fn refund_htlc_token(raw_token: &str) -> Result<EcashNote, String> {
    let raw_token = raw_token.to_string();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_refund_htlc_token", async move {
        let _op = acquire_operation("Proving STARK & refunding expired HTLC…").await;
        ensure_session_current(session_gen, "refund_htlc_token")?;
        clear_error_banners();
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::RefundHtlcToken { raw_token },
            |snap| {
                if auth_store::session_current(session_gen) {
                    apply_snapshot_to_signals(snap);
                }
            },
        )
        .await
        .map_err(|e| record_scruple_error(&e))?;
        let ScrupleWorkerResponse::NoteWithSnapshot { note, snapshot } = resp else {
            return Err("Unexpected response refunding HTLC token".to_string());
        };
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok(note)
    })
    .await
}

/// Request an L1 -> eCash mint quote (for depositing from an external L1 wallet).
pub async fn request_mint_quote(
    fed_id_hex: Option<&str>,
    amount_grains: u64,
) -> Result<MintQuote, String> {
    let fed_id_hex = fed_id_hex.map(str::to_string);
    let default_fed = SCRUPLE_WALLET
        .resolve()
        .prefs()
        .peek()
        .default_federation_id
        .clone();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_request_mint_quote", async move {
        let _op = acquire_operation("Requesting deposit quote…").await;
        ensure_session_current(session_gen, "request_mint_quote")?;
        clear_error_banners();
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::RequestMintQuote {
                fed_id_hex,
                default_federation_id: default_fed,
                amount_grains,
            },
            |_| {},
        )
        .await
        .map_err(|e| record_scruple_error(&e))?;
        let ScrupleWorkerResponse::MintQuoteWithSnapshot { quote, snapshot } = resp else {
            return Err("Unexpected response requesting deposit quote".to_string());
        };
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok(quote)
    })
    .await
}

/// 1-click L1 On-Chain -> SIP-0002 eCash bridge deposit.
pub async fn bridge_deposit_l1_to_ecash(
    fed_id_hex: Option<&str>,
    amount_grains: u64,
    fee_rate_override: Option<u64>,
) -> Result<BridgeDepositResult, String> {
    let fed_id_hex = fed_id_hex.map(str::to_string);
    let default_fed = SCRUPLE_WALLET
        .resolve()
        .prefs()
        .peek()
        .default_federation_id
        .clone();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_bridge_deposit", async move {
        let _op = acquire_operation("Bridging L1 -> eCash…").await;
        ensure_session_current(session_gen, "bridge_deposit_l1_to_ecash")?;
        clear_error_banners();
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::BridgeDepositL1ToEcash {
                fed_id_hex,
                default_federation_id: default_fed,
                amount_grains,
                fee_rate_override,
            },
            |snap| {
                if auth_store::session_current(session_gen) {
                    apply_snapshot_to_signals(snap);
                }
            },
        )
        .await
        .map_err(|e| record_scruple_error(&e))?;
        let ScrupleWorkerResponse::BridgeDepositWithSnapshot { result, snapshot } = resp else {
            return Err("Unexpected response bridging L1 -> eCash".to_string());
        };
        let ns = snapshot.storage_namespace.as_deref();
        let mut paid_tracker = PaidDepositTracker::load_for_compartment(&snapshot.owner_pubkey, ns);
        paid_tracker.record_paid(&result.quote_id, &result.vault_address, &result.l1_send.txid);
        paid_tracker.save_for_compartment(&snapshot.owner_pubkey, ns);
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok(result)
    })
    .await
}

/// Pay an existing pending mint quote from the internal Scruple L1 Saving wallet,
/// strictly guarded by `PaidDepositTracker` against accidental double-deposits.
pub async fn pay_mint_quote_from_l1(
    quote_id: &str,
    fee_rate_override: Option<u64>,
) -> Result<OnChainSendResult, String> {
    let quote_id = quote_id.to_string();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_pay_mint_quote_l1", async move {
        let _op = acquire_operation("Funding deposit from L1…").await;
        ensure_session_current(session_gen, "pay_mint_quote_from_l1")?;
        clear_error_banners();

        let owner_pk = active_pubkey_hex()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        let pending = SCRUPLE_WALLET.resolve().pending_mint_quotes().peek().clone();
        let active_ns = active_storage_namespace();
        let mut paid_tracker =
            PaidDepositTracker::load_for_compartment(&owner_pk, active_ns.as_deref());
        if let Some(pq) = pending.iter().find(|q| q.quote_id == quote_id)
            && let Some(existing_tx) = paid_tracker.existing_txid(&quote_id, &pq.deposit_address)
        {
            return Err(format!(
                "This deposit quote was already funded locally (txid {existing_tx}). Wait for confirmations rather than sending a duplicate deposit."
            ));
        }

        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::PayMintQuoteFromL1 {
                quote_id: quote_id.clone(),
                fee_rate_override,
            },
            |snap| {
                if auth_store::session_current(session_gen) {
                    apply_snapshot_to_signals(snap);
                }
            },
        )
        .await
        .map_err(|e| record_scruple_error(&e))?;
        let ScrupleWorkerResponse::PayMintQuoteResult {
            result,
            vault_address,
            snapshot,
        } = resp
        else {
            return Err("Unexpected response funding deposit quote".to_string());
        };
        paid_tracker.record_paid(&quote_id, &vault_address, &result.txid);
        paid_tracker.save_for_compartment(
            &snapshot.owner_pubkey,
            snapshot.storage_namespace.as_deref(),
        );
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok(result)
    })
    .await
}

/// Retrieve the raw bearer `scashA...` token string for an outgoing token on demand.
pub async fn get_outgoing_token_secret(outgoing_id: &str) -> Result<String, String> {
    let resp = call_scruple_engine_result(
        ScrupleWorkerRequest::GetOutgoingTokenSecret {
            outgoing_id: outgoing_id.to_string(),
        },
        |_| {},
    )
    .await
    .map_err(|e| e.to_string())?;
    match resp {
        ScrupleWorkerResponse::StringValue { value } => Ok(value),
        _ => Err("Outgoing token not found".to_string()),
    }
}

/// Consolidate fragmented eCash notes on a federation in 4-to-1 batches onto the active tree.
pub async fn consolidate_ecash_notes(fed_id_hex: Option<&str>) -> Result<usize, String> {
    let fed_id_hex = fed_id_hex.map(str::to_string);
    let default_fed = SCRUPLE_WALLET
        .resolve()
        .prefs()
        .peek()
        .default_federation_id
        .clone();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_consolidate_notes", async move {
        let _op = acquire_operation("Consolidating eCash notes…").await;
        ensure_session_current(session_gen, "consolidate_ecash_notes")?;
        clear_error_banners();
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::ConsolidateEcashNotes {
                fed_id_hex,
                default_federation_id: default_fed,
            },
            |snap| {
                if auth_store::session_current(session_gen) {
                    apply_snapshot_to_signals(snap);
                }
            },
        )
        .await
        .map_err(|e| record_scruple_error(&e))?;
        let ScrupleWorkerResponse::UsizeWithSnapshot {
            value: swaps,
            snapshot,
        } = resp
        else {
            return Err("Unexpected response consolidating notes".to_string());
        };
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok(swaps)
    })
    .await
}

/// 1-click cancel & reclaim an unclaimed outgoing bearer `scashA...` token back to Spending.
pub async fn reclaim_outgoing_token(outgoing_id: &str) -> Result<EcashNote, String> {
    let outgoing_id = outgoing_id.to_string();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_reclaim_outgoing", async move {
        let _op = acquire_operation("Proving STARK & reclaiming token…").await;
        ensure_session_current(session_gen, "reclaim_outgoing_token")?;
        clear_error_banners();
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::ReclaimOutgoingToken { outgoing_id },
            |snap| {
                if auth_store::session_current(session_gen) {
                    apply_snapshot_to_signals(snap);
                }
            },
        )
        .await
        .map_err(|e| record_scruple_error(&e))?;
        let ScrupleWorkerResponse::NoteWithSnapshot { note, snapshot } = resp else {
            return Err("Unexpected response reclaiming outgoing token".to_string());
        };
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok(note)
    })
    .await
}

/// Safely dismiss a settled (`Claimed` or `Reclaimed`) outgoing bearer token record from Outbox
/// history. The engine strictly refuses to dismiss `Unclaimed` records (`M-4`).
pub async fn dismiss_outgoing_token(outgoing_id: &str) -> Result<bool, String> {
    let outgoing_id = outgoing_id.to_string();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_dismiss_outgoing", async move {
        let _op = acquire_operation("Dismissing outgoing token record…").await;
        ensure_session_current(session_gen, "dismiss_outgoing_token")?;
        clear_error_banners();
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::DismissOutgoingToken { outgoing_id },
            |snap| {
                if auth_store::session_current(session_gen) {
                    apply_snapshot_to_signals(snap);
                }
            },
        )
        .await
        .map_err(|e| record_scruple_error(&e))?;
        let ScrupleWorkerResponse::BoolWithSnapshot {
            value: removed,
            snapshot,
        } = resp
        else {
            return Err("Unexpected response dismissing outgoing token".to_string());
        };
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok(removed)
    })
    .await
}

/// Reclaim an expired P2PK-locked token using `P2pkWitness::Refund` after locktime elapses.
pub async fn reclaim_expired_p2pk_token(raw_token: &str) -> Result<EcashNote, String> {
    let raw_token = raw_token.to_string();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_reclaim_expired_p2pk", async move {
        let _op = acquire_operation("Proving STARK & reclaiming expired P2PK…").await;
        ensure_session_current(session_gen, "reclaim_expired_p2pk_token")?;
        clear_error_banners();
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::ReclaimExpiredP2pkToken { raw_token },
            |snap| {
                if auth_store::session_current(session_gen) {
                    apply_snapshot_to_signals(snap);
                }
            },
        )
        .await
        .map_err(|e| record_scruple_error(&e))?;
        let ScrupleWorkerResponse::NoteWithSnapshot { note, snapshot } = resp else {
            return Err("Unexpected response reclaiming expired P2PK".to_string());
        };
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok(note)
    })
    .await
}

/// Rotate the wallet's deterministic SQIsign tip-receiving lock key while preserving all
/// previous keys in `pubkey_prev` so in-flight tips remain spendable, then republish `kind:10022`.
pub async fn rotate_tip_lock_key() -> Result<String, String> {
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_rotate_tip_lock_key", async move {
        let _op = acquire_operation("Rotating SQIsign tip key…").await;
        ensure_session_current(session_gen, "rotate_tip_lock_key")?;
        clear_error_banners();
        let resp = call_scruple_engine_result(ScrupleWorkerRequest::RotateTipLockKey, |_| {})
            .await
            .map_err(|e| record_scruple_error(&e))?;
        let ScrupleWorkerResponse::RotateTipKeyResult {
            new_pk,
            prev_pks,
            snapshot,
        } = resp
        else {
            return Err("Unexpected response rotating SQIsign tip key".to_string());
        };
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
            update_scruple_prefs(move |prefs| {
                for pk in prev_pks {
                    if !prefs.prev_tip_pks.iter().any(|p| p.eq_ignore_ascii_case(&pk)) {
                        prefs.prev_tip_pks.push(pk);
                    }
                }
            });
        }
        drop(_op);

        if auth_store::session_current(session_gen)
            && SCRUPLE_WALLET.resolve().prefs().peek().tips_enabled
        {
            let _ = super::tips::publish_my_tip_config(None).await;
        }
        Ok(new_pk)
    })
    .await
}

/// Manually poll a single pending L1 -> eCash deposit quote.
pub async fn poll_mint_quote_now(fed_id_hex: &str, quote_id: &str) -> Result<MintQuote, String> {
    let session_gen = auth_store::session_generation();
    let _op = acquire_operation("Checking deposit status…").await;
    ensure_session_current(session_gen, "poll_mint_quote_now")?;
    let resp = call_scruple_engine_result(
        ScrupleWorkerRequest::PollMintQuoteNow {
            fed_id_hex: fed_id_hex.to_string(),
            quote_id: quote_id.to_string(),
        },
        |snap| {
            if auth_store::session_current(session_gen) {
                apply_snapshot_to_signals(snap);
            }
        },
    )
    .await
    .map_err(|e| record_scruple_error(&e))?;
    let ScrupleWorkerResponse::MintQuoteWithSnapshot { quote, snapshot } = resp else {
        return Err("Unexpected response polling deposit quote".to_string());
    };
    if auth_store::session_current(session_gen) {
        apply_snapshot_to_signals(*snapshot);
    }
    Ok(quote)
}

/// Manually claim a paid L1 -> eCash deposit quote (clears/re-evaluates owner-auth block state).
pub async fn claim_mint_quote_now(fed_id_hex: &str, quote_id: &str) -> Result<EcashNote, String> {
    let fed_id_hex = fed_id_hex.to_string();
    let quote_id = quote_id.to_string();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_claim_mint_quote", async move {
        let _op = acquire_operation("Claiming eCash deposit…").await;
        ensure_session_current(session_gen, "claim_mint_quote_now")?;
        clear_error_banners();
        let owner_pk = active_pubkey_hex()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        let now_secs = crate::platform::timestamp::now_secs();
        let active_ns = active_storage_namespace();
        let mut blocked =
            BlockedMintQuoteTracker::load_for_compartment(&owner_pk, active_ns.as_deref());
        match call_scruple_engine(ScrupleWorkerRequest::ClaimMintQuoteNow {
            fed_id_hex: fed_id_hex.clone(),
            quote_id: quote_id.clone(),
        })
        .await
        {
            ScrupleWorkerOutcome::Ok {
                response: ScrupleWorkerResponse::NoteWithSnapshot { note, snapshot },
            } => {
                blocked.remove(&quote_id);
                blocked.save_for_compartment(
                    &snapshot.owner_pubkey,
                    snapshot.storage_namespace.as_deref(),
                );
                if auth_store::session_current(session_gen) {
                    apply_snapshot_to_signals(*snapshot);
                }
                Ok(note)
            }
            ScrupleWorkerOutcome::Err { error, snapshot } => {
                let save_ns = snapshot
                    .as_deref()
                    .and_then(|s| s.storage_namespace.as_deref())
                    .or(active_ns.as_deref());
                if blocked.record_if_terminal(&quote_id, &fed_id_hex, &error, now_secs) {
                    blocked.save_for_compartment(&owner_pk, save_ns);
                }
                if let Some(snap) = snapshot
                    && auth_store::session_current(session_gen)
                {
                    apply_snapshot_to_signals(*snap);
                }
                Err(record_scruple_error(&error))
            }
            _ => Err("Unexpected response claiming deposit quote".to_string()),
        }
    })
    .await
}

/// Dismiss an unfunded `Unpaid` deposit quote cleanly.
pub async fn dismiss_unpaid_mint_quote(quote_id: &str) -> Result<(), String> {
    let quote_id = quote_id.to_string();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_dismiss_unpaid_quote", async move {
        let _op = acquire_operation("Dismissing unpaid deposit quote…").await;
        ensure_session_current(session_gen, "dismiss_unpaid_mint_quote")?;
        let owner_pk = active_pubkey_hex()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        let pending = SCRUPLE_WALLET.resolve().pending_mint_quotes().peek().clone();
        let Some(pq) = pending.iter().find(|q| q.quote_id == quote_id) else {
            return Ok(());
        };
        let active_ns = active_storage_namespace();
        let mut paid_tracker =
            PaidDepositTracker::load_for_compartment(&owner_pk, active_ns.as_deref());
        if pq.state != MintQuoteState::Unpaid
            || paid_tracker
                .existing_txid(&quote_id, &pq.deposit_address)
                .is_some()
        {
            return Err(
                "Cannot dismiss a funded deposit quote; use Abandon Orphaned Deposit if unrecoverable."
                    .to_string(),
            );
        }
        paid_tracker.dismiss_unpaid(&quote_id);
        paid_tracker.save_for_compartment(&owner_pk, active_ns.as_deref());
        if let ScrupleWorkerOutcome::Ok {
            response: ScrupleWorkerResponse::Snapshot { snapshot },
        } = call_scruple_engine(ScrupleWorkerRequest::DismissPendingMintQuote { quote_id }).await
            && auth_store::session_current(session_gen)
        {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok(())
    })
    .await
}

/// Permanently remove an unrecoverable/orphaned pending deposit quote after explicit confirmation.
pub async fn abandon_orphaned_deposit(quote_id: &str) -> Result<(), String> {
    let quote_id = quote_id.to_string();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_abandon_orphaned_deposit", async move {
        let _op = acquire_operation("Removing orphaned deposit quote…").await;
        ensure_session_current(session_gen, "abandon_orphaned_deposit")?;
        let owner_pk = active_pubkey_hex()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        let active_ns = active_storage_namespace();
        let mut blocked =
            BlockedMintQuoteTracker::load_for_compartment(&owner_pk, active_ns.as_deref());
        blocked.remove(&quote_id);
        blocked.save_for_compartment(&owner_pk, active_ns.as_deref());
        if let ScrupleWorkerOutcome::Ok {
            response: ScrupleWorkerResponse::Snapshot { snapshot },
        } = call_scruple_engine(ScrupleWorkerRequest::DismissPendingMintQuote { quote_id }).await
            && auth_store::session_current(session_gen)
        {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok(())
    })
    .await
}

/// Run a full 24-word Scruple wallet restore with atomic staging + commit-marker rollback (`P1-6`).
pub async fn full_wallet_restore(
    extra_mint_urls: Vec<String>,
) -> Result<ScrupleRestoreReport, String> {
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_full_wallet_restore", async move {
        let _op = acquire_operation("Restoring Scruple wallet from 24-word key…").await;
        ensure_session_current(session_gen, "full_wallet_restore")?;
        if SCRUPLE_WALLET
            .resolve()
            .active_compartment()
            .peek()
            .is_sub_seed()
        {
            return Err(
                "Full 24-word wallet restore is only available in the Root compartment. Switch back to Root first."
                    .to_string(),
            );
        }
        clear_error_banners();

        let owner_pk = active_pubkey_hex()
            .ok_or_else(|| "Sign in before restoring your Scruple wallet".to_string())?;
        let mnemonic = resolve_scruple_mnemonic()?
            .ok_or_else(|| "Scruple requires a 24-word post-quantum BIP-39 Funding Key".to_string())?;

        let remote_tip_cfg = super::tips::fetch_tip_config(&owner_pk, true)
            .await
            .ok()
            .flatten();
        let mut candidate_urls: Vec<String> = Vec::new();
        candidate_urls.extend(extra_mint_urls);
        candidate_urls.push(DEFAULT_FEDERATION_URL.to_string());
        if let Some(ref cfg) = remote_tip_cfg {
            for m in &cfg.mints {
                candidate_urls.push(m.gateway_url.clone());
            }
        }
        ensure_session_current(session_gen, "full_wallet_restore")?;

        let allow_onion = crate::platform::http::is_proxy_active();
        let mut validated_urls: Vec<String> = Vec::new();
        let mut seen_urls: BTreeSet<String> = BTreeSet::new();
        let mut mints_failed: Vec<(String, String)> = Vec::new();

        for raw in candidate_urls {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            match validate_untrusted_gateway_url(trimmed, GatewayUrlPolicy::strict_mainnet(allow_onion))
            {
                Ok(canon) => {
                    if seen_urls.insert(canon.to_ascii_lowercase()) {
                        if let Err(e) = super::transport::verify_untrusted_gateway_dns(&canon).await
                        {
                            mints_failed.push((canon, e));
                        } else {
                            validated_urls.push(canon);
                        }
                    }
                }
                Err(e) => mints_failed.push((trimmed.to_string(), e.to_string())),
            }
        }
        ensure_session_current(session_gen, "full_wallet_restore")?;

        let prefs = SCRUPLE_WALLET.resolve().prefs().peek().clone();
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::FullWalletRestore {
                owner_pubkey: owner_pk.clone(),
                mnemonic: mnemonic.to_string(),
                validated_urls,
                electrum_url: prefs.electrum_url.clone(),
                default_cors_proxy_url: prefs.default_cors_proxy_url.clone(),
                cors_proxies: prefs.cors_proxies.clone(),
                soft_balance_cap_grains: prefs.soft_balance_cap_grains,
                allow_onion_http: allow_onion,
                ecash_counter_hwm: prefs.ecash_counter_hwm.clone(),
                mint_claim_counter_hwm: prefs.mint_claim_counter_hwm.clone(),
                l1_next_receive_hwm: prefs.l1_next_receive_hwm,
                l1_next_change_hwm: prefs.l1_next_change_hwm,
                subseed_index: None,
                subseed_token: None,
                storage_namespace: None,
            },
            |_| {},
        )
        .await
        .map_err(|e| e.to_string())?;

        let ScrupleWorkerResponse::FullRestoreResult {
            mints_scanned,
            mints_failed: engine_failed,
            ecash_notes_restored,
            ecash_grains_restored,
            l1_utxos_found,
            l1_spendable_grains,
            mut warnings,
            owned_sqisign_pks,
            joined_fed_ids,
            snapshot,
        } = resp
        else {
            return Err("Unexpected response from full wallet restore".to_string());
        };
        mints_failed.extend(engine_failed);

        if let Some(snap) = snapshot
            && auth_store::session_current(session_gen)
        {
            apply_snapshot_to_signals(*snap);
        }

        drop(_op);
        ensure_session_current(session_gen, "full_wallet_restore")?;

        // Post-commit non-fatal steps (re-guarded by session, Root compartment, and operation gate)
        match super::tips::sweep_historical_tip_history(
            &owner_pk,
            &owned_sqisign_pks,
            &joined_fed_ids,
            remote_tip_cfg.as_ref(),
        )
        .await
        {
            Ok((hist_records, _)) if !hist_records.is_empty() => {
                let _merge_op = acquire_operation("Merging historical tip activity…").await;
                if !auth_store::session_current(session_gen)
                    || SCRUPLE_WALLET
                        .resolve()
                        .active_compartment()
                        .peek()
                        .is_sub_seed()
                {
                    warnings.push(
                        "Skipped historical tip merge because session or compartment changed."
                            .to_string(),
                    );
                } else {
                    match call_scruple_engine_result(
                        ScrupleWorkerRequest::MergeHistoricalTipActivity {
                            records: hist_records,
                        },
                        |_| {},
                    )
                    .await
                    {
                        Ok(ScrupleWorkerResponse::Snapshot { snapshot }) => {
                            if auth_store::session_current(session_gen) {
                                apply_snapshot_to_signals(*snapshot);
                            }
                        }
                        Ok(_) => {}
                        Err(e) => {
                            warnings.push(format!("Could not merge historical tip activity: {e}"))
                        }
                    }
                }
            }
            Ok(_) => {}
            Err(e) => warnings.push(format!("Historical Nostr tip history sweep skipped: {e}")),
        }

        let mut tips_recovered = 0usize;
        if auth_store::session_current(session_gen)
            && !SCRUPLE_WALLET
                .resolve()
                .active_compartment()
                .peek()
                .is_sub_seed()
        {
            match super::tips::fetch_and_claim_incoming_tips_with_options(true).await {
                Ok(claimed) => tips_recovered = claimed,
                Err(e) => warnings.push(format!("Incoming Nostr tip recovery warning: {e}")),
            }
        }

        {
            let _rec_op = acquire_operation("Recovering pending Scruple operations…").await;
            if auth_store::session_current(session_gen)
                && !SCRUPLE_WALLET
                    .resolve()
                    .active_compartment()
                    .peek()
                    .is_sub_seed()
            {
                let (skip_ids, _) = build_active_recovery_inputs(&owner_pk, false);
                if let ScrupleWorkerOutcome::Ok {
                    response:
                        ScrupleWorkerResponse::RecoveryWithSnapshot {
                            summary, snapshot, ..
                        },
                } = call_scruple_engine(ScrupleWorkerRequest::RecoverPending {
                    skip_mint_quote_ids: skip_ids,
                    active_watch_quote_ids: None,
                })
                .await
                    && auth_store::session_current(session_gen)
                {
                    record_blocked_mint_failures_from_recovery(&owner_pk, &summary);
                    for err in summary.errors {
                        warnings.push(format!("Pending recovery warning: {err}"));
                    }
                    apply_snapshot_to_signals(*snapshot);
                }
            }
        }

        if !joined_fed_ids.is_empty()
            && *crate::stores::nostr_client::HAS_SIGNER.peek()
            && let Err(e) = super::tips::publish_my_tip_config(None).await
        {
            warnings.push(format!(
                "Could not republish kind:10022 tip configuration yet: {e}"
            ));
        }

        ensure_session_current(session_gen, "full_wallet_restore")?;
        let report = ScrupleRestoreReport {
            completed_at: crate::platform::timestamp::now_secs(),
            mints_scanned,
            mints_failed,
            ecash_notes_restored,
            ecash_grains_restored,
            l1_utxos_found,
            l1_spendable_grains,
            tips_recovered,
            warnings,
        };
        SCRUPLE_WALLET
            .resolve()
            .restore_report()
            .set(Some(report.clone()));
        Ok(report)
    })
    .await
}

/// Dismiss the post-restore summary banner.
pub fn clear_restore_report() {
    SCRUPLE_WALLET.resolve().restore_report().set(None);
}

/// 1-click SIP-0002 eCash -> L1 On-Chain bridge withdrawal to a fresh receive address.
pub async fn bridge_withdraw_ecash_to_l1(
    fed_id_hex: Option<&str>,
    amount_grains: u64,
    speed: MeltSpeed,
) -> Result<BridgeWithdrawResult, String> {
    let fed_id_hex = fed_id_hex.map(str::to_string);
    let default_fed = SCRUPLE_WALLET
        .resolve()
        .prefs()
        .peek()
        .default_federation_id
        .clone();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_bridge_withdraw", async move {
        let _op = acquire_operation("Proving STARK & bridging eCash -> L1…").await;
        ensure_session_current(session_gen, "bridge_withdraw_ecash_to_l1")?;
        clear_error_banners();
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::BridgeWithdrawEcashToL1 {
                fed_id_hex,
                default_federation_id: default_fed,
                amount_grains,
                speed,
            },
            |snap| {
                if auth_store::session_current(session_gen) {
                    apply_snapshot_to_signals(snap);
                }
            },
        )
        .await
        .map_err(|e| record_scruple_error(&e))?;
        let ScrupleWorkerResponse::BridgeWithdrawWithSnapshot { result, snapshot } = resp else {
            return Err("Unexpected response withdrawing eCash -> L1".to_string());
        };
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok(result)
    })
    .await
}

/// Run padded SIP-0002 §3.6 `/v1/restore` recovery on a federation from the 24-word Funding Key.
pub async fn restore_ecash_federation(fed_id_hex: Option<&str>) -> Result<RestoreSummary, String> {
    let fed_id_hex = fed_id_hex.map(str::to_string);
    let default_fed = SCRUPLE_WALLET
        .resolve()
        .prefs()
        .peek()
        .default_federation_id
        .clone();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_restore_federation", async move {
        let _op = acquire_operation("Restoring eCash notes from seed…").await;
        ensure_session_current(session_gen, "restore_ecash_federation")?;
        clear_error_banners();
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::RestoreEcashFederation {
                fed_id_hex,
                default_federation_id: default_fed,
            },
            |snap| {
                if auth_store::session_current(session_gen) {
                    apply_snapshot_to_signals(snap);
                }
            },
        )
        .await
        .map_err(|e| record_scruple_error(&e))?;
        let ScrupleWorkerResponse::RestoreWithSnapshot { summary, snapshot } = resp else {
            return Err("Unexpected response restoring federation".to_string());
        };
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok(summary)
    })
    .await
}

/// Migrate notes sitting in a retired commitment tree into the federation's active tree before sunset.
pub async fn migrate_retired_ecash_notes(fed_id_hex: &str) -> Result<usize, String> {
    let fed_id_hex = fed_id_hex.to_string();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_migrate_retired_notes", async move {
        let _op = acquire_operation("Proving STARK & migrating retired notes…").await;
        ensure_session_current(session_gen, "migrate_retired_ecash_notes")?;
        clear_error_banners();
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::MigrateRetiredEcashNotes { fed_id_hex },
            |snap| {
                if auth_store::session_current(session_gen) {
                    apply_snapshot_to_signals(snap);
                }
            },
        )
        .await
        .map_err(|e| record_scruple_error(&e))?;
        let ScrupleWorkerResponse::UsizeWithSnapshot {
            value: count,
            snapshot,
        } = resp
        else {
            return Err("Unexpected response migrating retired notes".to_string());
        };
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok(count)
    })
    .await
}

/// Verify on-chain via `scruple-electrum` with strict anti-replay (`min_timestamp_secs`,
/// `excluded_txids`), fail-closed 0-conf DSProof checks, and SPV dual-root Merkle + header
/// verification.
#[cfg(feature = "marketplace")]
pub async fn verify_l1_payment_detailed_with_constraints(
    txid: &str,
    expected_address: &str,
    min_amount_grains: u64,
    min_timestamp_secs: Option<i64>,
    excluded_txids: &[String],
) -> Result<Option<L1PaymentVerification>, String> {
    let electrum_url = SCRUPLE_WALLET.resolve().prefs().peek().electrum_url.clone();
    let resp = call_scruple_engine_result(
        ScrupleWorkerRequest::VerifyL1PaymentDetailed {
            electrum_url,
            txid: txid.to_string(),
            expected_address: expected_address.to_string(),
            min_amount_grains,
            min_timestamp_secs,
            excluded_txids: excluded_txids.to_vec(),
        },
        |_| {},
    )
    .await
    .map_err(|e| e.to_string())?;
    match resp {
        ScrupleWorkerResponse::L1PaymentVerification { verification } => Ok(verification),
        _ => Err("Unexpected response verifying Scruple L1 payment".to_string()),
    }
}

/// Verify on-chain via `scruple-electrum` with strict anti-replay constraints.
#[cfg(feature = "marketplace")]
pub async fn verify_l1_payment_with_constraints(
    txid: &str,
    expected_address: &str,
    min_amount_grains: u64,
    min_timestamp_secs: Option<i64>,
    excluded_txids: &[String],
) -> Result<Option<(u64, bool)>, String> {
    let Some(res) = verify_l1_payment_detailed_with_constraints(
        txid,
        expected_address,
        min_amount_grains,
        min_timestamp_secs,
        excluded_txids,
    )
    .await?
    else {
        return Ok(None);
    };
    if res.double_spend_detected {
        return Err(format!(
            "DANGER: Double-spend proof detected on 0-conf transaction {} — DO NOT approve order!",
            res.txid
        ));
    }
    Ok(Some((res.paid_grains, res.confirmed && res.spv_merkle_verified)))
}

/// Set or clear an inline label on a Scruple L1 receive/change address (`P3-4`).
pub async fn set_l1_address_label(address: &str, label: &str) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let _op = acquire_operation("Saving address label…").await;
    ensure_session_current(session_gen, "set_l1_address_label")?;
    let resp = call_scruple_engine_result(
        ScrupleWorkerRequest::SetAddressLabel {
            address: address.to_string(),
            label: label.to_string(),
        },
        |_| {},
    )
    .await
    .map_err(|e| e.to_string())?;
    if let ScrupleWorkerResponse::Snapshot { snapshot } = resp
        && auth_store::session_current(session_gen)
    {
        apply_snapshot_to_signals(*snapshot);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Native `xsl2:` M-of-N Multisig Vaults & Offline PartialTx Wrappers (`P2-4`)
// ---------------------------------------------------------------------------

/// Import a zero-secret `.scruple-vault.json` backup into the encrypted L1 wallet state.
pub async fn import_multisig_vault_backup(json: &str) -> Result<String, String> {
    let json = json.to_string();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_import_multisig_vault", async move {
        let _op = acquire_operation("Validating & importing multisig vault…").await;
        ensure_session_current(session_gen, "import_multisig_vault_backup")?;
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::ImportMultisigVaultBackup { json },
            |_| {},
        )
        .await
        .map_err(|e| e.to_string())?;
        let ScrupleWorkerResponse::StringWithSnapshot {
            value: vault_id,
            snapshot,
        } = resp
        else {
            return Err("Unexpected response importing multisig vault".to_string());
        };
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok(vault_id)
    })
    .await
}

/// Export a self-verifying zero-secret `.scruple-vault.json` backup for `vault_id`.
pub async fn export_multisig_vault_backup(vault_id: &str) -> Result<String, String> {
    let resp = call_scruple_engine_result(
        ScrupleWorkerRequest::ExportMultisigVaultBackup {
            vault_id: vault_id.to_string(),
        },
        |_| {},
    )
    .await
    .map_err(|e| e.to_string())?;
    match resp {
        ScrupleWorkerResponse::StringValue { value } => Ok(value),
        _ => Err("Unexpected response exporting multisig vault".to_string()),
    }
}

/// Remove a saved watch-only / cosigner multisig vault from local state.
pub async fn remove_multisig_vault(vault_id: &str) -> Result<bool, String> {
    let vault_id = vault_id.to_string();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_remove_multisig_vault", async move {
        let _op = acquire_operation("Removing multisig vault…").await;
        ensure_session_current(session_gen, "remove_multisig_vault")?;
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::RemoveMultisigVault { vault_id },
            |_| {},
        )
        .await
        .map_err(|e| e.to_string())?;
        let ScrupleWorkerResponse::BoolWithSnapshot {
            value: removed,
            snapshot,
        } = resp
        else {
            return Err("Unexpected response removing multisig vault".to_string());
        };
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok(removed)
    })
    .await
}

/// Refresh watch-only balance & UTXOs for a saved multisig vault via `scruple-electrum`.
pub async fn refresh_multisig_vault_balance(vault_id: &str) -> Result<(u64, usize), String> {
    let session_gen = auth_store::session_generation();
    let _op = acquire_operation("Syncing multisig vault balance…").await;
    ensure_session_current(session_gen, "refresh_multisig_vault_balance")?;
    let resp = call_scruple_engine_result(
        ScrupleWorkerRequest::RefreshMultisigVaultBalance {
            vault_id: vault_id.to_string(),
        },
        |_| {},
    )
    .await
    .map_err(|e| e.to_string())?;
    let ScrupleWorkerResponse::MultisigBalanceWithSnapshot {
        balance_grains,
        utxo_count,
        snapshot,
    } = resp
    else {
        return Err("Unexpected response refreshing multisig vault balance".to_string());
    };
    if auth_store::session_current(session_gen) {
        apply_snapshot_to_signals(*snapshot);
    }
    Ok((balance_grains, utxo_count))
}

/// Propose an unsigned `PartialTx` JSON spending from `vault_id`.
pub async fn propose_multisig_partial_tx(
    vault_id: &str,
    to_address: &str,
    amount_grains: u64,
    fee_rate: Option<u64>,
) -> Result<(String, PartialTxInspection), String> {
    let vault_id = vault_id.to_string();
    let to_address = to_address.to_string();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_propose_partial_tx", async move {
        let _op = acquire_operation("Proposing multisig PartialTx…").await;
        ensure_session_current(session_gen, "propose_multisig_partial_tx")?;
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::ProposeMultisigPartialTx {
                vault_id,
                to_address,
                amount_grains,
                fee_rate,
            },
            |_| {},
        )
        .await
        .map_err(|e| e.to_string())?;
        match resp {
            ScrupleWorkerResponse::ProposedPartialTx {
                json,
                inspection,
                snapshot,
            } => {
                if auth_store::session_current(session_gen) {
                    apply_snapshot_to_signals(*snapshot);
                }
                Ok((json, inspection))
            }
            _ => Err("Unexpected response proposing PartialTx".to_string()),
        }
    })
    .await
}

/// Inspect an offline `PartialTx` JSON strictly against trusted locally saved vaults.
pub async fn inspect_multisig_partial_tx(json: &str) -> Result<PartialTxInspection, String> {
    let resp = call_scruple_engine_result(
        ScrupleWorkerRequest::InspectMultisigPartialTx {
            json: json.to_string(),
        },
        |_| {},
    )
    .await
    .map_err(|e| e.to_string())?;
    match resp {
        ScrupleWorkerResponse::PartialTxInspection { inspection } => Ok(inspection),
        _ => Err("Unexpected response inspecting PartialTx".to_string()),
    }
}

/// Offline-sign a `PartialTx` JSON with this wallet's matching SQIsign key(s).
pub async fn sign_multisig_partial_tx(
    json: &str,
) -> Result<(String, usize, PartialTxInspection), String> {
    let json = json.to_string();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_sign_partial_tx", async move {
        let _op = acquire_operation("Signing multisig PartialTx (SQIsign)…").await;
        ensure_session_current(session_gen, "sign_multisig_partial_tx")?;
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::SignMultisigPartialTx { json },
            |_| {},
        )
        .await
        .map_err(|e| e.to_string())?;
        match resp {
            ScrupleWorkerResponse::SignedPartialTx {
                json,
                added_sigs,
                inspection,
            } => Ok((json, added_sigs, inspection)),
            _ => Err("Unexpected response signing PartialTx".to_string()),
        }
    })
    .await
}

/// Merge cosigner signatures from `other_json` into `base_json`.
pub async fn merge_multisig_partial_txs(
    base_json: &str,
    other_json: &str,
) -> Result<(String, usize, PartialTxInspection), String> {
    let resp = call_scruple_engine_result(
        ScrupleWorkerRequest::MergeMultisigPartialTxs {
            base_json: base_json.to_string(),
            other_json: other_json.to_string(),
        },
        |_| {},
    )
    .await
    .map_err(|e| e.to_string())?;
    match resp {
        ScrupleWorkerResponse::SignedPartialTx {
            json,
            added_sigs,
            inspection,
        } => Ok((json, added_sigs, inspection)),
        _ => Err("Unexpected response merging PartialTx".to_string()),
    }
}

/// Finalize a fully-signed `PartialTx` JSON and broadcast it via `scruple-electrum`.
pub async fn broadcast_multisig_partial_tx(
    json: &str,
    fast_fluff: bool,
) -> Result<OnChainSendResult, String> {
    let json = json.to_string();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_broadcast_partial_tx", async move {
        let _op = acquire_operation("Finalizing & broadcasting multisig tx…").await;
        ensure_session_current(session_gen, "broadcast_multisig_partial_tx")?;
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::BroadcastMultisigPartialTx { json, fast_fluff },
            |_| {},
        )
        .await
        .map_err(|e| e.to_string())?;
        match resp {
            ScrupleWorkerResponse::OnChainSendWithSnapshot { result, snapshot } => {
                if auth_store::session_current(session_gen) {
                    apply_snapshot_to_signals(*snapshot);
                }
                Ok(result)
            }
            _ => Err("Unexpected response broadcasting multisig tx".to_string()),
        }
    })
    .await
}

// ---------------------------------------------------------------------------
// SIP-0003 Sub-Seed Compartments (`4.2a`)
// ---------------------------------------------------------------------------

fn upsert_derived_compartment_meta(index: u32, label: String, fingerprint_hex: String) {
    let now = crate::platform::timestamp::now_secs();
    let clean_label = if label.trim().is_empty() {
        format!("Sub-Seed #{index}")
    } else {
        label.trim().to_string()
    };
    update_scruple_prefs(move |prefs| {
        if let Some(existing) = prefs
            .derived_compartments
            .iter_mut()
            .find(|m| m.target == ScrupleCompartmentRef::Derived { index })
        {
            existing.label = clean_label;
            if !fingerprint_hex.is_empty() {
                existing.fingerprint_hex = fingerprint_hex;
            }
            existing.archived = false;
        } else {
            prefs.derived_compartments.push(ScrupleCompartmentMeta {
                target: ScrupleCompartmentRef::Derived { index },
                label: clean_label,
                fingerprint_hex,
                created_at: now,
                archived: false,
            });
            prefs.derived_compartments.sort_compact_by_key(|m| {
                m.target.subseed_index().unwrap_or(u32::MAX)
            });
        }
    });
}

/// Derive a SIP-0003 `xslsubA...` envelope at explicit `index >= 1` from the Root wallet.
/// Never persists the token string; only records secret-free compartment metadata in prefs.
pub async fn derive_sub_seed_compartment(
    index: u32,
    label: String,
) -> Result<(u32, Zeroizing<String>), String> {
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_derive_subseed", async move {
        let _op = acquire_operation("Deriving SIP-0003 sub-seed…").await;
        ensure_session_current(session_gen, "derive_sub_seed_compartment")?;
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::DeriveSubSeedToken { index },
            |_| {},
        )
        .await
        .map_err(|e| e.to_string())?;
        let ScrupleWorkerResponse::SubSeedToken {
            index,
            token,
            snapshot,
        } = resp
        else {
            return Err("Unexpected response deriving SIP-0003 sub-seed".to_string());
        };
        let token = Zeroizing::new(token);
        let fp = inspect_sub_seed_token_offline(token.as_str())
            .map(|i| i.fingerprint_hex)
            .unwrap_or_default();
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
            upsert_derived_compartment_meta(index, label, fp);
        }
        Ok((index, token))
    })
    .await
}

/// Allocate the next sequential SIP-0003 child slot (`1, 2, ...`) from the Root wallet.
/// Honors SIP-0003 §3.5 post-restore slot confirmation gate.
pub async fn allocate_next_sub_seed_compartment(
    label: String,
) -> Result<(u32, Zeroizing<String>), String> {
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_allocate_subseed", async move {
        let _op = acquire_operation("Allocating next SIP-0003 sub-seed…").await;
        ensure_session_current(session_gen, "allocate_next_sub_seed_compartment")?;
        let resp =
            call_scruple_engine_result(ScrupleWorkerRequest::AllocateNextSubSeedToken, |_| {})
                .await
                .map_err(|e| e.to_string())?;
        let ScrupleWorkerResponse::SubSeedToken {
            index,
            token,
            snapshot,
        } = resp
        else {
            return Err("Unexpected response allocating SIP-0003 sub-seed".to_string());
        };
        let token = Zeroizing::new(token);
        let fp = inspect_sub_seed_token_offline(token.as_str())
            .map(|i| i.fingerprint_hex)
            .unwrap_or_default();
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
            upsert_derived_compartment_meta(index, label, fp);
        }
        Ok((index, token))
    })
    .await
}

/// Confirm the starting SIP-0003 slot index after a 24-word restore (SIP-0003 §3.5).
pub async fn confirm_next_subseed_index(next_index: u32) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_confirm_subseed_index", async move {
        let _op = acquire_operation("Confirming next SIP-0003 slot…").await;
        ensure_session_current(session_gen, "confirm_next_subseed_index")?;
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::ConfirmNextSubseedIndex { next_index },
            |_| {},
        )
        .await
        .map_err(|e| e.to_string())?;
        if let ScrupleWorkerResponse::Snapshot { snapshot } = resp
            && auth_store::session_current(session_gen)
        {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok(())
    })
    .await
}

/// Re-export the active sub-seed compartment's `xslsubA...` envelope (refused on Root).
pub async fn export_active_sub_seed_token() -> Result<(u32, Zeroizing<String>), String> {
    let resp = call_scruple_engine_result(ScrupleWorkerRequest::ExportActiveSubSeedToken, |_| {})
        .await
        .map_err(|e| e.to_string())?;
    match resp {
        ScrupleWorkerResponse::SubSeedToken { index, token, .. } => {
            Ok((index, Zeroizing::new(token)))
        }
        _ => Err("Unexpected response exporting active sub-seed token".to_string()),
    }
}

/// Validate and import a portable SIP-0003 `xslsubA...` token into `platform::secure_storage`
/// (usable standalone even before a 24-word Root Funding Key is created).
pub async fn import_sub_seed_compartment(
    raw_token: &str,
    label: String,
    open_immediately: bool,
) -> Result<ScrupleCompartmentMeta, String> {
    let raw_token = Zeroizing::new(raw_token.to_string());
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_import_subseed", async move {
        ensure_session_current(session_gen, "import_sub_seed_compartment")?;
        let owner_pk = active_pubkey_hex()
            .ok_or_else(|| "Sign in before importing a SIP-0003 sub-seed token".to_string())?;
        let inspected = inspect_sub_seed_token_offline(raw_token.as_str())
            .map_err(|e| format!("Invalid SIP-0003 sub-seed token: {e}"))?;
        let cid = inspected.compartment_id_hex.clone();
        onboarding::store_imported_scruple_subseed(&owner_pk, &cid, raw_token.as_str())?;
        if let Err(e) = crate::platform::secure_storage::flush_web_vault().await {
            log::warn!("Web vault flush after importing SIP-0003 sub-seed failed: {e}");
        }
        let target = ScrupleCompartmentRef::Imported {
            compartment_id: cid,
            subseed_index: inspected.subseed_index,
        };
        let clean_label = if label.trim().is_empty() {
            format!("Imported Slot #{}", inspected.subseed_index)
        } else {
            label.trim().to_string()
        };
        let meta = ScrupleCompartmentMeta {
            target: target.clone(),
            label: clean_label,
            fingerprint_hex: inspected.fingerprint_hex,
            created_at: crate::platform::timestamp::now_secs(),
            archived: false,
        };
        let mut list = super::storage::load_imported_compartments(&owner_pk);
        if let Some(existing) = list.iter_mut().find(|m| m.target == meta.target) {
            existing.label = meta.label.clone();
            existing.archived = false;
        } else {
            list.push(meta.clone());
        }
        super::storage::save_imported_compartments(&owner_pk, &list);
        if auth_store::session_current(session_gen) {
            SCRUPLE_WALLET.resolve().imported_compartments().set(list);
        }
        if open_immediately {
            init_wallet_for_compartment(target).await?;
        }
        Ok(meta)
    })
    .await
}

/// Rename a derived or imported compartment label (secret-free metadata only).
pub fn rename_compartment(target: &ScrupleCompartmentRef, new_label: String) -> Result<(), String> {
    let trimmed = new_label.trim().to_string();
    if trimmed.is_empty() {
        return Err("Compartment label cannot be empty".to_string());
    }
    match target {
        ScrupleCompartmentRef::Root => {
            Err("Primary Root Wallet cannot be renamed".to_string())
        }
        ScrupleCompartmentRef::Derived { index } => {
            let idx = *index;
            update_scruple_prefs(move |prefs| {
                if let Some(m) = prefs
                    .derived_compartments
                    .iter_mut()
                    .find(|m| m.target == ScrupleCompartmentRef::Derived { index: idx })
                {
                    m.label = trimmed;
                }
            });
            Ok(())
        }
        ScrupleCompartmentRef::Imported { .. } => {
            let Some(owner_pk) = active_pubkey_hex() else {
                return Err("Not signed in".to_string());
            };
            let mut list = super::storage::load_imported_compartments(&owner_pk);
            if let Some(m) = list.iter_mut().find(|m| &m.target == target) {
                m.label = trimmed;
                super::storage::save_imported_compartments(&owner_pk, &list);
                SCRUPLE_WALLET.resolve().imported_compartments().set(list);
            }
            Ok(())
        }
    }
}

/// Hide or restore a derived compartment in the Settings switcher (never deletes keys).
pub fn set_derived_compartment_archived(index: u32, archived: bool) {
    update_scruple_prefs(move |prefs| {
        if let Some(m) = prefs
            .derived_compartments
            .iter_mut()
            .find(|m| m.target == ScrupleCompartmentRef::Derived { index })
        {
            m.archived = archived;
        }
    });
}

/// Remove an imported SIP-0003 sub-seed token from `platform::secure_storage` and local metadata.
pub async fn remove_imported_compartment(compartment_id: &str) -> Result<(), String> {
    let cid = compartment_id.trim().to_ascii_lowercase();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_remove_imported_subseed", async move {
        let op = acquire_operation("Removing imported sub-seed compartment…").await;
        ensure_session_current(session_gen, "remove_imported_compartment")?;
        let owner_pk = active_pubkey_hex()
            .ok_or_else(|| "Not signed in".to_string())?;
        let was_active = matches!(
            SCRUPLE_WALLET.resolve().active_compartment().peek().clone(),
            ScrupleCompartmentRef::Imported { ref compartment_id, .. }
                if compartment_id.eq_ignore_ascii_case(&cid)
        );
        onboarding::delete_imported_scruple_subseed(&owner_pk, &cid);
        if let Err(e) = crate::platform::secure_storage::flush_web_vault().await {
            log::warn!("Web vault flush after removing SIP-0003 sub-seed failed: {e}");
        }
        let mut list = super::storage::load_imported_compartments(&owner_pk);
        list.retain(|m| {
            !matches!(
                &m.target,
                ScrupleCompartmentRef::Imported { compartment_id, .. }
                    if compartment_id.eq_ignore_ascii_case(&cid)
            )
        });
        super::storage::save_imported_compartments(&owner_pk, &list);
        if auth_store::session_current(session_gen) {
            SCRUPLE_WALLET.resolve().imported_compartments().set(list);
        }
        if was_active {
            if has_root_24word_key() {
                // Drop the operation lock BEFORE delegating to `init_wallet_for_compartment`
                // (which acquires its own operation lock) to prevent re-entrant deadlock.
                drop(op);
                if let Err(e) = init_wallet_for_compartment(ScrupleCompartmentRef::Root).await {
                    log::warn!(
                        "Failed to re-open Root Scruple wallet after removing active imported compartment: {e}"
                    );
                    if auth_store::session_current(session_gen) {
                        clear_engines();
                        clear_active_compartment_display_signals();
                    }
                }
            } else {
                if auth_store::session_current(session_gen) {
                    clear_engines();
                    clear_active_compartment_display_signals();
                }
                drop(op);
            }
        }
        Ok(())
    })
    .await
}

// ---------------------------------------------------------------------------
// `xslms1:` Multisig QR Ceremony & Local M-of-N Vault Wizard Wrappers (`4.2b`)
// ---------------------------------------------------------------------------

/// Outcome of creating a local M-of-N multisig vault via the Setup Wizard.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreatedFinalVaultResult {
    pub vault_id: String,
    pub security_code: String,
    pub compact_qr_raw: String,
    pub compact_qr_frames: Vec<String>,
    pub backup_json: String,
}

pub async fn export_cosigner_key_share_qr(
    role: CosignerRole,
    label: &str,
    account: u32,
    pool_size: u32,
) -> Result<(String, Vec<String>), String> {
    let resp = call_scruple_engine_result(
        ScrupleWorkerRequest::ExportCosignerKeyShareQr {
            role,
            label: label.to_string(),
            account,
            pool_size,
        },
        |_| {},
    )
    .await
    .map_err(|e| e.to_string())?;
    match resp {
        ScrupleWorkerResponse::QrPayload { raw, frames } => Ok((raw, frames)),
        _ => Err("Unexpected response exporting cosigner key share QR".to_string()),
    }
}

pub async fn create_pairing_invite_qr(
    vault_name: &str,
    threshold: u8,
    total_keys: u8,
    initiator_role: CosignerRole,
    initiator_label: &str,
    account: u32,
    pool_size: u32,
) -> Result<(String, Vec<String>, PairingInviteSummary), String> {
    let resp = call_scruple_engine_result(
        ScrupleWorkerRequest::CreatePairingInviteQr {
            vault_name: vault_name.to_string(),
            threshold,
            total_keys,
            initiator_role,
            initiator_label: initiator_label.to_string(),
            account,
            pool_size,
        },
        |_| {},
    )
    .await
    .map_err(|e| e.to_string())?;
    match resp {
        ScrupleWorkerResponse::PairingInviteCreated {
            raw,
            frames,
            summary,
        } => Ok((raw, frames, summary)),
        _ => Err("Unexpected response creating pairing invite QR".to_string()),
    }
}

pub async fn respond_to_pairing_invite_qr(
    invite_qr: &str,
    role: CosignerRole,
    label: &str,
) -> Result<(String, Vec<String>, PairingInviteSummary, String), String> {
    let resp = call_scruple_engine_result(
        ScrupleWorkerRequest::RespondToPairingInviteQr {
            invite_qr: invite_qr.to_string(),
            role,
            label: label.to_string(),
        },
        |_| {},
    )
    .await
    .map_err(|e| e.to_string())?;
    match resp {
        ScrupleWorkerResponse::PairingResponseCreated {
            raw,
            frames,
            invite,
            local_pubkey_hex,
        } => Ok((raw, frames, invite, local_pubkey_hex)),
        _ => Err("Unexpected response generating pairing response QR".to_string()),
    }
}

pub async fn verify_cosigner_qr(
    qr: &str,
    expected_session_id_hex: Option<&str>,
    expected_initiator_pk_hex: Option<&str>,
    expected_pool_size: Option<u32>,
) -> Result<VerifiedCosignerQr, String> {
    let resp = call_scruple_engine_result(
        ScrupleWorkerRequest::VerifyCosignerQr {
            qr: qr.to_string(),
            expected_session_id_hex: expected_session_id_hex.map(str::to_string),
            expected_initiator_pk_hex: expected_initiator_pk_hex.map(str::to_string),
            expected_pool_size,
        },
        |_| {},
    )
    .await
    .map_err(|e| e.to_string())?;
    match resp {
        ScrupleWorkerResponse::VerifiedCosignerQr { cosigner } => Ok(cosigner),
        _ => Err("Unexpected response verifying cosigner QR".to_string()),
    }
}

pub async fn generate_ephemeral_backup_key(
    account: u32,
    pool_size: u32,
    backup_reserve: u32,
) -> Result<EphemeralBackupKeySummary, String> {
    let resp = call_scruple_engine_result(
        ScrupleWorkerRequest::GenerateEphemeralBackupKey {
            account,
            pool_size,
            backup_reserve,
        },
        |_| {},
    )
    .await
    .map_err(|e| e.to_string())?;
    match resp {
        ScrupleWorkerResponse::EphemeralBackupKeyCreated { summary } => Ok(summary),
        _ => Err("Unexpected response generating ephemeral paper backup key".to_string()),
    }
}

pub async fn clear_ephemeral_backup_keys() -> Result<(), String> {
    let _ = call_scruple_engine(ScrupleWorkerRequest::ClearEphemeralBackupKeys).await;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn create_multisig_vault(
    name: &str,
    threshold: u8,
    account: u32,
    pool_size: u32,
    session_id_hex: Option<&str>,
    cosigners: Vec<CreateVaultCosignerInput>,
    ephemeral_backup_ids: Vec<String>,
) -> Result<CreatedFinalVaultResult, String> {
    let name = name.to_string();
    let session_id_hex = session_id_hex.map(str::to_string);
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_create_multisig_vault", async move {
        let _op = acquire_operation("Creating M-of-N multisig vault…").await;
        ensure_session_current(session_gen, "create_multisig_vault")?;
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::CreateMultisigVault {
                name,
                threshold,
                account,
                pool_size,
                session_id_hex,
                cosigners,
                ephemeral_backup_ids,
            },
            |_| {},
        )
        .await
        .map_err(|e| e.to_string())?;
        let ScrupleWorkerResponse::FinalVaultCreated {
            vault_id,
            security_code,
            compact_qr_raw,
            compact_qr_frames,
            backup_json,
            snapshot,
        } = resp
        else {
            return Err("Unexpected response creating multisig vault".to_string());
        };
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok(CreatedFinalVaultResult {
            vault_id,
            security_code,
            compact_qr_raw,
            compact_qr_frames,
            backup_json,
        })
    })
    .await
}

pub async fn export_final_vault_qr(
    vault_id: &str,
    compact: bool,
) -> Result<(String, Vec<String>), String> {
    let resp = call_scruple_engine_result(
        ScrupleWorkerRequest::ExportFinalVaultQr {
            vault_id: vault_id.to_string(),
            compact,
        },
        |_| {},
    )
    .await
    .map_err(|e| e.to_string())?;
    match resp {
        ScrupleWorkerResponse::QrPayload { raw, frames } => Ok((raw, frames)),
        _ => Err("Unexpected response exporting final vault QR".to_string()),
    }
}

pub async fn preview_final_vault_qr(qr: &str) -> Result<FinalVaultQrPreview, String> {
    let resp = call_scruple_engine_result(
        ScrupleWorkerRequest::PreviewFinalVaultQr { qr: qr.to_string() },
        |_| {},
    )
    .await
    .map_err(|e| e.to_string())?;
    match resp {
        ScrupleWorkerResponse::FinalVaultQrPreview { preview } => Ok(preview),
        _ => Err("Unexpected response previewing final vault QR".to_string()),
    }
}

pub async fn import_final_vault_qr(qr: &str) -> Result<String, String> {
    let qr = qr.to_string();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_import_final_vault_qr", async move {
        let _op = acquire_operation("Importing multisig vault QR…").await;
        ensure_session_current(session_gen, "import_final_vault_qr")?;
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::ImportFinalVaultQr { qr },
            |_| {},
        )
        .await
        .map_err(|e| e.to_string())?;
        let ScrupleWorkerResponse::StringWithSnapshot {
            value: vault_id,
            snapshot,
        } = resp
        else {
            return Err("Unexpected response importing final vault QR".to_string());
        };
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok(vault_id)
    })
    .await
}

pub async fn encode_partial_tx_qr(partial_tx_json: &str) -> Result<(String, Vec<String>), String> {
    let resp = call_scruple_engine_result(
        ScrupleWorkerRequest::EncodePartialTxQr {
            partial_tx_json: partial_tx_json.to_string(),
        },
        |_| {},
    )
    .await
    .map_err(|e| e.to_string())?;
    match resp {
        ScrupleWorkerResponse::QrPayload { raw, frames } => Ok((raw, frames)),
        _ => Err("Unexpected response encoding PartialTx QR".to_string()),
    }
}

pub async fn decode_partial_tx_qr(qr: &str) -> Result<(String, PartialTxInspection), String> {
    let resp = call_scruple_engine_result(
        ScrupleWorkerRequest::DecodePartialTxQr { qr: qr.to_string() },
        |_| {},
    )
    .await
    .map_err(|e| e.to_string())?;
    match resp {
        ScrupleWorkerResponse::DecodedPartialTxQr {
            partial_tx_json,
            inspection,
        } => Ok((partial_tx_json, inspection)),
        _ => Err("Unexpected response decoding PartialTx QR".to_string()),
    }
}

// ---------------------------------------------------------------------------
// Outgoing HTLC Creation & Invoice Wrappers (`4.2c`)
// ---------------------------------------------------------------------------

pub async fn create_htlc_invoice(
    fed_id_hex: Option<&str>,
    amount_grains: u64,
    hash_alg: HtlcHashAlgorithm,
    memo: &str,
) -> Result<CreatedHtlcInvoice, String> {
    let fed_id_hex = fed_id_hex.map(str::to_string);
    let memo = memo.to_string();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_create_htlc_invoice", async move {
        let _op = acquire_operation("Generating HTLC swap invoice…").await;
        ensure_session_current(session_gen, "create_htlc_invoice")?;
        clear_error_banners();
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::CreateHtlcInvoice {
                fed_id_hex,
                amount_grains,
                hash_alg,
                memo,
            },
            |_| {},
        )
        .await
        .map_err(|e| record_scruple_error(&e))?;
        let ScrupleWorkerResponse::HtlcInvoiceCreated { invoice, snapshot } = resp else {
            return Err("Unexpected response creating HTLC invoice".to_string());
        };
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok(invoice)
    })
    .await
}

pub async fn create_htlc_note(
    fed_id_hex: Option<&str>,
    amount_grains: u64,
    receiver_pk_hex: &str,
    htlc_digest_hex: &str,
    hash_alg: HtlcHashAlgorithm,
    locktime_offset_secs: u64,
    memo: &str,
) -> Result<CreatedHtlcNote, String> {
    let fed_id_hex = fed_id_hex.map(str::to_string);
    let receiver_pk_hex = receiver_pk_hex.to_string();
    let htlc_digest_hex = htlc_digest_hex.to_string();
    let memo = memo.to_string();
    let default_fed = SCRUPLE_WALLET
        .resolve()
        .prefs()
        .peek()
        .default_federation_id
        .clone();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_create_htlc_note", async move {
        let _op = acquire_operation("Proving STARK & creating HTLC note…").await;
        ensure_session_current(session_gen, "create_htlc_note")?;
        clear_error_banners();
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::CreateHtlcNote {
                fed_id_hex,
                default_federation_id: default_fed,
                amount_grains,
                receiver_pk_hex,
                htlc_digest_hex,
                hash_alg,
                locktime_offset_secs,
                memo,
            },
            |snap| {
                if auth_store::session_current(session_gen) {
                    apply_snapshot_to_signals(snap);
                }
            },
        )
        .await
        .map_err(|e| record_scruple_error(&e))?;
        let ScrupleWorkerResponse::HtlcNoteCreated { result, snapshot } = resp else {
            return Err("Unexpected response creating HTLC note".to_string());
        };
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok(result)
    })
    .await
}

pub async fn delete_htlc_invoice(htlc_digest_hex: &str) -> Result<bool, String> {
    let htlc_digest_hex = htlc_digest_hex.to_string();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_delete_htlc_invoice", async move {
        let _op = acquire_operation("Deleting HTLC invoice…").await;
        ensure_session_current(session_gen, "delete_htlc_invoice")?;
        let resp = call_scruple_engine_result(
            ScrupleWorkerRequest::DeleteHtlcInvoice { htlc_digest_hex },
            |_| {},
        )
        .await
        .map_err(|e| record_scruple_error(&e))?;
        let ScrupleWorkerResponse::BoolWithSnapshot {
            value: removed,
            snapshot,
        } = resp
        else {
            return Err("Unexpected response deleting HTLC invoice".to_string());
        };
        if auth_store::session_current(session_gen) {
            apply_snapshot_to_signals(*snapshot);
        }
        Ok(removed)
    })
    .await
}

#[cfg(test)]
mod pr0c_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    #[test]
    fn nip78_counter_hwm_merges_monotonically_with_max() {
        let mut local = ScruplePrefsData::default();
        local.ecash_counter_hwm.insert("aa:0".into(), 42);
        local.ecash_counter_hwm.insert("bb:0".into(), 5);
        local.mint_claim_counter_hwm.insert("aa".into(), 9);
        local.l1_next_receive_hwm = 14;
        local.l1_next_change_hwm = 7;
        local.prev_tip_pks = vec!["aaaa".into()];
        local.electrum_url = "https://electrum.scruple.money".into();

        let mut remote = ScruplePrefsData::default();
        remote.ecash_counter_hwm.insert("aa:0".into(), 10);
        remote.ecash_counter_hwm.insert("bb:0".into(), 23);
        remote.ecash_counter_hwm.insert("cc:1".into(), 3);
        remote.mint_claim_counter_hwm.insert("aa".into(), 2);
        remote.mint_claim_counter_hwm.insert("bb".into(), 11);
        remote.l1_next_receive_hwm = 10;
        remote.l1_next_change_hwm = 15;
        remote.prev_tip_pks = vec!["bbbb".into(), "AAAA".into()];
        remote.electrum_url = "http://evil.example.com".into();
        remote.default_cors_proxy_url = Some("http://127.0.0.1:8080".into());
        remote
            .cors_proxies
            .insert("aa".into(), "https://cors.good.example/".into());
        remote
            .cors_proxies
            .insert("bad".into(), "https://192.168.1.10/proxy".into());

        let merged = merge_scruple_prefs(&local, remote);
        assert_eq!(merged.ecash_counter_hwm.get("aa:0"), Some(&42));
        assert_eq!(merged.ecash_counter_hwm.get("bb:0"), Some(&23));
        assert_eq!(merged.ecash_counter_hwm.get("cc:1"), Some(&3));
        assert_eq!(merged.mint_claim_counter_hwm.get("aa"), Some(&9));
        assert_eq!(merged.mint_claim_counter_hwm.get("bb"), Some(&11));
        assert_eq!(merged.l1_next_receive_hwm, 14);
        assert_eq!(merged.l1_next_change_hwm, 15);
        assert!(merged.prev_tip_pks.contains(&"aaaa".to_string()));
        assert!(merged.prev_tip_pks.contains(&"bbbb".to_string()));
        assert_eq!(merged.prev_tip_pks.len(), 2);
        assert_eq!(merged.electrum_url, "https://electrum.scruple.money");
        assert_eq!(merged.default_cors_proxy_url, None);
        assert_eq!(
            merged.cors_proxies.get("aa").map(String::as_str),
            Some("https://cors.good.example")
        );
        assert!(!merged.cors_proxies.contains_key("bad"));
    }

    #[test]
    fn init_and_restore_abort_writes_when_session_generation_changes() {
        let initial_gen = auth_store::session_generation();
        assert!(ensure_session_current(initial_gen, "init_wallet").is_ok());
        let stale_gen = initial_gen.wrapping_sub(1);
        let err = ensure_session_current(stale_gen, "full_wallet_restore").unwrap_err();
        assert!(err.contains("Account session changed"));
    }

    #[test]
    fn resolves_effective_cors_proxy_per_fed_then_global_default() {
        assert_eq!(
            resolve_effective_cors_proxy_for_wasm(
                Some("https://per-fed.example.com/"),
                Some("https://global.example.com/")
            ),
            Some("https://per-fed.example.com".to_string())
        );
        assert_eq!(
            resolve_effective_cors_proxy_for_wasm(None, Some("https://global.example.com/")),
            Some("https://global.example.com".to_string())
        );
        assert_eq!(
            resolve_effective_cors_proxy_for_wasm(
                Some("http://insecure.example.com"),
                Some("https://global.example.com")
            ),
            Some("https://global.example.com".to_string())
        );
        assert_eq!(resolve_effective_cors_proxy_for_wasm(None, None), None);
    }

    #[test]
    fn rejects_insecure_cors_proxy_url_on_mainnet() {
        assert_eq!(validate_cors_proxy_pref("http://proxy.example.com"), None);
        assert_eq!(validate_cors_proxy_pref("https://127.0.0.1:8443"), None);
        assert_eq!(validate_cors_proxy_pref("https://192.168.1.5"), None);
        assert_eq!(
            validate_cors_proxy_pref("https://user:pass@proxy.example.com"),
            None
        );
        assert_eq!(
            validate_cors_proxy_pref("https://cors.example.com/proxy/"),
            Some("https://cors.example.com/proxy".to_string())
        );
    }

    #[test]
    fn normalizes_tolerant_bip39_mnemonic_and_blocks_nsec_paste() {
        let messy = "1. ABANDON, 2) abandon; 3.abandon\n4: ABANDON 5. abandon 6) abandon 7. abandon 8. abandon 9. abandon 10. abandon 11. abandon 12. about";
        let norm = onboarding::normalize_bip39_mnemonic_input(messy).unwrap();
        assert_eq!(
            norm,
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about"
        );
        assert!(onboarding::validate_funds_mnemonic(messy).is_ok());
        let err = onboarding::normalize_bip39_mnemonic_input(
            "nsec1vl029mgpspedva04g90vltkh6fvh240zqtv9k0t9af8935ke9laqsnlfe5",
        )
        .unwrap_err();
        assert!(err.contains("nsec1"));
    }

    #[test]
    fn detached_wallet_op_completes_after_caller_handle_dropped() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let completed = Arc::new(AtomicBool::new(false));
        let completed_inner = Arc::clone(&completed);

        rt.block_on(async move {
            let mut vdom = dioxus::prelude::VirtualDom::new(|| {
                dioxus::prelude::rsx! { div {} }
            });
            let _ = vdom.rebuild_to_vec();
            let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());

            let (gate_tx, gate_rx) = tokio::sync::oneshot::channel::<()>();
            let outer = Box::pin(run_detached_wallet_op("test_detached_op", async move {
                let _ = gate_rx.await;
                completed_inner.store(true, Ordering::SeqCst);
                Ok::<(), String>(())
            }));

            let mut outer = outer;
            let waker = futures::task::noop_waker();
            let mut cx = std::task::Context::from_waker(&waker);
            assert!(outer.as_mut().poll(&mut cx).is_pending());
            drop(outer);

            let _ = gate_tx.send(());
            for _ in 0..50 {
                vdom.process_events();
                vdom.render_immediate(&mut dioxus::core::NoOpMutations);
                if completed.load(Ordering::SeqCst) {
                    break;
                }
                crate::platform::timer::sleep_ms(5).await;
            }
            assert!(
                completed.load(Ordering::SeqCst),
                "detached wallet op MUST finish even after caller future is dropped"
            );
        });
    }

    #[cfg(feature = "marketplace")]
    fn encode_test_scash_token(fed_id: [u8; 32], notes: &[(u32, u32, u64, [u8; 32])]) -> String {
        use nostrblue_protocol::scruple_types::{encode_scash_token_v1, CompactNoteInput};
        let inputs: Vec<CompactNoteInput> = notes
            .iter()
            .map(|&(tree_id, leaf_index, amount, secret)| CompactNoteInput {
                tree_id,
                leaf_index,
                amount,
                secret,
                lock_desc: None,
            })
            .collect();
        encode_scash_token_v1(fed_id, "https://mint.example.com", "", &inputs).unwrap()
    }

    #[cfg(feature = "marketplace")]
    #[test]
    fn scruple_shop_order_rejects_underpay_without_swapping() {
        let fed = [0x33u8; 32];
        let tok = encode_test_scash_token(fed, &[(0, 1, 99_999, [0x11u8; 32])]);
        let err = validate_settlement_token_preswap(&tok, 100_000, &[hex::encode(fed)], &[], &[])
            .unwrap_err();
        assert!(
            err.contains("Underpaid") && err.contains("left unswapped"),
            "unexpected error: {err}"
        );

        let dup_tok = encode_test_scash_token(
            fed,
            &[(0, 1, 60_000, [0x22u8; 32]), (0, 1, 60_000, [0x22u8; 32])],
        );
        let dup_err =
            validate_settlement_token_preswap(&dup_tok, 100_000, &[hex::encode(fed)], &[], &[])
                .unwrap_err();
        assert!(
            dup_err.to_ascii_lowercase().contains("duplicate"),
            "unexpected error: {dup_err}"
        );
    }

    #[cfg(feature = "marketplace")]
    #[test]
    fn scruple_shop_order_accepts_exact_amount_absorbing_swap_fee() {
        let fed = [0x44u8; 32];
        let tok = encode_test_scash_token(fed, &[(0, 2, 100_000, [0x55u8; 32])]);
        let (fed_hex, gross, nfs) =
            validate_settlement_token_preswap(&tok, 100_000, &[hex::encode(fed)], &[], &[])
                .unwrap();
        assert_eq!(fed_hex, hex::encode(fed));
        assert_eq!(gross, 100_000);
        assert_eq!(nfs.len(), 1);
        assert!(settlement_net_amount_sufficient(99_999, 100_000, 1));
        assert!(!settlement_net_amount_sufficient(99_998, 100_000, 1));
    }

    #[cfg(feature = "marketplace")]
    #[test]
    fn scruple_shop_order_rejects_replayed_already_claimed_token_across_orders() {
        let fed = [0x55u8; 32];
        let tok = encode_test_scash_token(fed, &[(0, 7, 100_000, [0x66u8; 32])]);
        let nfs = super::extract_token_nullifiers_offline(&tok);
        assert_eq!(nfs.len(), 1);
        let err =
            validate_settlement_token_preswap(&tok, 100_000, &[hex::encode(fed)], &nfs, &[])
                .unwrap_err();
        assert!(
            err.contains("replay") || err.contains("another order"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn merge_scruple_prefs_merges_only_derived_compartment_metadata() {
        let mut local = ScruplePrefsData::default();
        local.derived_compartments.push(ScrupleCompartmentMeta {
            target: ScrupleCompartmentRef::Derived { index: 1 },
            label: "Travel".into(),
            fingerprint_hex: "11223344".into(),
            created_at: 100,
            archived: false,
        });
        let mut remote = ScruplePrefsData::default();
        remote.derived_compartments.push(ScrupleCompartmentMeta {
            target: ScrupleCompartmentRef::Derived { index: 2 },
            label: "Hardware".into(),
            fingerprint_hex: "55667788".into(),
            created_at: 200,
            archived: false,
        });
        // Malicious or accidental Imported entry in synced prefs MUST be dropped.
        remote.derived_compartments.push(ScrupleCompartmentMeta {
            target: ScrupleCompartmentRef::Imported {
                compartment_id: "deadbeef".into(),
                subseed_index: 1,
            },
            label: "ShouldNotSync".into(),
            fingerprint_hex: "99aabbcc".into(),
            created_at: 300,
            archived: false,
        });

        let merged = merge_scruple_prefs(&local, remote);
        assert_eq!(merged.derived_compartments.len(), 2);
        assert!(merged
            .derived_compartments
            .iter()
            .all(|m| matches!(m.target, ScrupleCompartmentRef::Derived { .. })));
    }

    #[test]
    fn p0_13_resolve_scruple_mnemonic_prefers_standalone_and_never_auto_generates() {
        let standalone_24 = ZeroizeString::from(
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon art",
        );
        let funds_24 = ZeroizeString::from(
            "zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo zoo vote",
        );
        let funds_12 = ZeroizeString::from(
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about",
        );

        // Standalone 24w phrase ALWAYS wins over unified 24w funds phrase so a 12w->24w upgrade
        // cannot silently orphan a funded standalone Scruple wallet.
        let picked = resolve_scruple_mnemonic_from_sources(
            Some(standalone_24.clone()),
            Some(funds_24.clone()),
        );
        assert_eq!(picked.as_deref(), Some(standalone_24.0.as_str()));

        // Without standalone phrase, 24w unified funds phrase is used.
        let picked_funds = resolve_scruple_mnemonic_from_sources(None, Some(funds_24.clone()));
        assert_eq!(picked_funds.as_deref(), Some(funds_24.0.as_str()));

        // 12w funds phrase alone or empty storage returns None (never silently auto-generates).
        assert!(resolve_scruple_mnemonic_from_sources(None, Some(funds_12)).is_none());
        assert!(resolve_scruple_mnemonic_from_sources(None, None).is_none());
    }

    #[test]
    fn scruple_needs_rekey_preserves_standalone_override_and_imported_compartments() {
        let pk = "aa".repeat(32);
        let standalone_fp = scruple_seed_fingerprint_8hex("standalone phrase alpha");
        let funds_fp_v2 = scruple_seed_fingerprint_8hex("unified phrase beta");
        let active = (pk.clone(), standalone_fp.clone());

        // Standalone override keeps the resolved fingerprint unchanged -> no rekey!
        assert!(!scruple_needs_rekey(
            &ScrupleWalletStatus::Ready,
            &ScrupleCompartmentRef::Root,
            Some(&active),
            &pk,
            Some(&standalone_fp),
        ));

        // When resolved fingerprint actually changes (e.g. unified 24w rotated without standalone override) -> rekey!
        assert!(scruple_needs_rekey(
            &ScrupleWalletStatus::Ready,
            &ScrupleCompartmentRef::Root,
            Some(&active),
            &pk,
            Some(&funds_fp_v2),
        ));

        // Imported SIP-0003 sub-seed compartment is independent of Funding Key -> never rekey!
        assert!(!scruple_needs_rekey(
            &ScrupleWalletStatus::Ready,
            &ScrupleCompartmentRef::Imported {
                compartment_id: "deadbeef".to_string(),
                subseed_index: 1,
            },
            None,
            &pk,
            Some(&funds_fp_v2),
        ));

        // Inactive wallets are never auto-initialized by rekey hook.
        assert!(!scruple_needs_rekey(
            &ScrupleWalletStatus::Uninitialized,
            &ScrupleCompartmentRef::Root,
            Some(&active),
            &pk,
            Some(&funds_fp_v2),
        ));
    }
}
