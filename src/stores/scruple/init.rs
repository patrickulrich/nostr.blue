//! Scruple dual-layer wallet lifecycle, engine holder, and high-level actions
//! (SIP-0002 eCash + L1 On-Chain HD/Electrum + Bridge).

use nostrblue_protocol::CompactSortExt;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, LazyLock};

use dioxus::prelude::*;
use nostrblue_protocol::zeroize_string::ZeroizeString;
use nostrblue_scruple::bridge::{
    deposit_l1_to_ecash, withdraw_ecash_to_l1, BridgeDepositResult, BridgeWithdrawResult,
};
use nostrblue_scruple::ecash::{
    EcashNote, RecoverySummary, RestoreSummary, ScrupleEcashEngine, SendResult,
    DEFAULT_RESTORE_GAP_LIMIT,
};
use nostrblue_scruple::onchain::{L1FeeEstimate, OnChainSendResult, ScrupleOnChainEngine};
use nostrblue_scruple::{
    Hash32, MeltSpeed, MintQuote, MintQuoteState, Network, ScrupleError, DEFAULT_FEDERATION_URL,
    PK_LEN,
};
use tokio::sync::Mutex;

use super::operation_gate::{acquire_operation, update_operation_label};
use super::pending_monitor::{
    is_mint_quote_actively_watchable, BlockedMintQuoteTracker, PaidDepositTracker,
};
use super::prover::PlatformStarkProver;
use super::signals::{
    FedMaxQuotes, OutgoingTokenSummary, PendingMeltSummary, PendingMintQuoteSummary,
    PendingSendSummary, ScruplePrefsData, ScrupleRestoreReport, ScrupleWalletStatus,
    ScrupleWalletStoreStoreExt, SCRUPLE_WALLET,
};
use super::storage::{PlatformScrupleStorage, VaultLockHandle};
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
    pub(crate) _vault_lock: VaultLockHandle,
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

/// Reload both encrypted engines from storage on Web WASM if a sibling browser tab
/// bumped the IndexedDB vault revision while this tab was idle.
pub(crate) async fn ensure_engines_fresh_before_mutation(
    pair: &mut ScrupleEnginePair,
) -> Result<(), String> {
    if super::storage::has_external_vault_revision_bump(&pair.owner_pubkey).await {
        log::info!("Scruple vault revision bumped by another tab; reloading before mutation");
        if let Err(e) = pair.ecash.reload_from_storage().await {
            return Err(format!("Failed to reload eCash vault after sibling-tab update: {e}"));
        }
        if let Err(e) = pair.onchain.reload_from_storage().await {
            return Err(format!("Failed to reload L1 vault after sibling-tab update: {e}"));
        }
    }
    Ok(())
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
    if auth_store::is_authenticated()
        && let Err(e) = user_prefs::sidecar::publish_main_now().await
    {
        log::warn!("scruple::accept_terms: main blob publish deferred ({e})");
    }
    // Set reactive signal AFTER awaiting publish so `TermsAcceptanceModal` stays mounted
    // while saving and delivers `on_accept` cleanly before unmounting.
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
    let policy = nostrblue_scruple::ecash::GatewayUrlPolicy::strict_mainnet(
        crate::platform::http::is_proxy_active(),
    );
    nostrblue_scruple::ecash::validate_untrusted_gateway_url(trimmed, policy).ok()
}

/// Monotonic field-level merge of synced NIP-78 `ScruplePrefsData` with local state:
/// - `max(local, remote)` on every eCash / mint-claim / L1 counter high-water mark
/// - case-insensitive `union(local, remote)` on `prev_tip_pks` (never drops rotated keys)
/// - strict URL validation on `electrum_url`, `default_cors_proxy_url`, and `cors_proxies`
pub(crate) fn merge_scruple_prefs(
    local: &ScruplePrefsData,
    remote: ScruplePrefsData,
) -> ScruplePrefsData {
    let mut merged = remote;

    if nostrblue_scruple::onchain::validate_electrum_url(&merged.electrum_url, Network::Mainnet)
        .is_err()
    {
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

    // Union rotated SQIsign pubkeys so neither device drops a historical `pubkey_prev`.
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

    // Monotonic max merge for all HD derivation counter HWMs.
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

    // Best-effort live counter HWM advancement if engines are already initialized.
    if dioxus::core::Runtime::try_current().is_some()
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
                let Some(_op) = super::operation_gate::try_acquire_operation("Syncing preferences…")
                else {
                    return;
                };
                let mut guard = SCRUPLE_ENGINES.lock().await;
                if !auth_store::session_current(session_gen) {
                    return;
                }
                if let Some(pair) = guard.as_mut() {
                    let _ = pair.ecash.set_default_cors_proxy(global_proxy);
                    let _ = pair.ecash.apply_counter_hwms(&ecash_hwm, &mint_hwm).await;
                    let _ = pair.onchain.apply_index_hwms(l1_recv_hwm, l1_chg_hwm).await;
                }
            },
        );
    }
}

/// Mirror strictly increased engine HD counter HWMs back into `ScruplePrefsData` (and
/// enqueue encrypted NIP-78 sync) only when at least one HWM actually increased.
fn sync_counter_hwms_to_prefs(pair: &ScrupleEnginePair) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let ecash_hwms = pair.ecash.ecash_counter_hwms();
    let mint_hwms = pair.ecash.mint_claim_counter_hwms();
    let (l1_recv, l1_chg) = pair.onchain.l1_index_hwms();

    let cur = SCRUPLE_WALLET.resolve().prefs().peek().clone();
    let ecash_increased = ecash_hwms
        .iter()
        .any(|(k, &v)| cur.ecash_counter_hwm.get(k).copied().unwrap_or(0) < v);
    let mint_increased = mint_hwms
        .iter()
        .any(|(k, &v)| cur.mint_claim_counter_hwm.get(k).copied().unwrap_or(0) < v);
    let l1_increased = l1_recv > cur.l1_next_receive_hwm || l1_chg > cur.l1_next_change_hwm;

    if ecash_increased || mint_increased || l1_increased {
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
    ecash_history.sort_compact_by_key(|a| std::cmp::Reverse(a.timestamp));

    let mut blocked_tracker = BlockedMintQuoteTracker::load(&pair.owner_pubkey);
    let paid_tracker = PaidDepositTracker::load(&pair.owner_pubkey);
    let open_quote_ids: Vec<String> = pair
        .ecash
        .state()
        .pending_mint_quotes
        .keys()
        .cloned()
        .collect();
    let prev_blocked_len = blocked_tracker.entries.len();
    blocked_tracker.retain_open(&open_quote_ids);
    if blocked_tracker.entries.len() != prev_blocked_len {
        blocked_tracker.save(&pair.owner_pubkey);
    }

    let mut pending_mint_quotes: Vec<PendingMintQuoteSummary> = pair
        .ecash
        .state()
        .pending_mint_quotes
        .values()
        .map(|pq| {
            let qid = pq.quote.quote_id.clone();
            let locally_paid_txid = paid_tracker.existing_txid(&qid, &pq.quote.address);
            let dismissed_unpaid = pq.quote.state == MintQuoteState::Unpaid
                && locally_paid_txid.is_none()
                && paid_tracker.is_dismissed_unpaid(&qid);
            PendingMintQuoteSummary {
                quote_id: qid.clone(),
                fed_id: hex::encode(pq.fed_id),
                deposit_address: pq.quote.address.clone(),
                amount_grains: pq.quote.amount_grains,
                credited_grains: pq.quote.credited_grains,
                state: pq.quote.state,
                confirmations: pq.quote.confirmations,
                required_confirmations: pq.quote.required_confirmations,
                l1_txid: pq.quote.l1_txid.map(hex::encode),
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

    let mut pending_melts: Vec<PendingMeltSummary> = pair
        .ecash
        .state()
        .pending_melts
        .values()
        .map(|m| PendingMeltSummary {
            quote_id: m.quote_id.clone(),
            fed_id: hex::encode(m.fed_id),
            target_address: m.target_address.clone(),
            amount_grains: m.amount_grains,
            fee_reserve_grains: m.fee_reserve_grains,
            state: m.state,
            submitted: m.submitted,
            l1_txid: m.l1_txid.map(hex::encode),
            created_at: m.created_at,
        })
        .collect();
    pending_melts.sort_compact_by_key(|a| std::cmp::Reverse(a.created_at));

    let pending_sends: Vec<PendingSendSummary> = pair
        .ecash
        .state()
        .pending_sends
        .values()
        .map(|s| PendingSendSummary {
            request_id: s.request_id.clone(),
            fed_id: hex::encode(s.fed_id),
            amount_grains: if s.recipient_amount > 0 {
                s.recipient_amount
            } else {
                s.change_amount
            },
            fee_grains: s.fee_grains,
            memo: s.memo.clone(),
            is_migration: s.is_migration,
            is_consolidation: s.is_consolidation,
        })
        .collect();

    let mut outgoing_tokens: Vec<OutgoingTokenSummary> = pair
        .ecash
        .state()
        .outgoing_tokens
        .iter()
        .map(|t| OutgoingTokenSummary {
            id: t.id.clone(),
            fed_id: hex::encode(t.fed_id),
            amount_grains: t.amount_grains,
            fee_grains: t.fee_grains,
            memo: t.memo.clone(),
            created_at: t.created_at,
            status: t.status,
        })
        .collect();
    outgoing_tokens.sort_compact_by_key(|a| std::cmp::Reverse(a.created_at));

    let mut max_quotes: BTreeMap<String, FedMaxQuotes> = BTreeMap::new();
    for fed in &feds {
        if let Ok(fid) = parse_fed_id_hex(&fed.federation_id) {
            max_quotes.insert(
                fed.federation_id.clone(),
                FedMaxQuotes {
                    send_max: pair.ecash.max_sendable_quote(&fid),
                    withdraw_batched_max: pair
                        .ecash
                        .max_withdrawable_quote(&fid, MeltSpeed::Batched),
                    withdraw_immediate_max: pair
                        .ecash
                        .max_withdrawable_quote(&fid, MeltSpeed::Immediate),
                },
            );
        }
    }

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
        .filter(|p| p.status.locks_inputs())
        .cloned()
        .collect();
    let l1_dsproofs = pair.onchain.state().dsproofs.clone();
    let l1_net_dsproof_count = pair.onchain.state().network_dsproof_count;
    let l1_fee_presets = pair.onchain.state().fee_presets;
    let l1_utxo_labels = pair.onchain.state().utxo_labels.clone();
    let l1_address_labels = pair.onchain.state().address_labels.clone();
    let l1_multisig_vaults = pair.onchain.multisig_vault_summaries();
    let my_multisig_pk = pair.onchain.my_multisig_pubkey_hex(0);
    let l1_height = pair
        .onchain
        .state()
        .chain_tip
        .as_ref()
        .map(|t| t.height)
        .unwrap_or(0);
    let l1_history = pair.onchain.state().history.clone();
    let tip_pk = pair.ecash.user_lock_pubkey_hex();
    let mut all_tip_pks: Vec<String> = pair.ecash.all_user_lock_pubkeys_hex();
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
    let unsent_summaries: Vec<super::signals::UnsentScrupleTip> = pair
        .ecash
        .stored_unsent_tips()
        .iter()
        .map(super::tips::unsent_tip_to_summary)
        .collect();
    let scruplepay_connector = pair.ecash.scruplepay_merchant_connector().map(|c| {
        super::signals::ScruplePayMerchantSummary {
            base_url: c.base_url.clone(),
            store_id: c.store_id.clone(),
            store_name: c.store_name.clone(),
        }
    });
    let last_sync = pair.onchain.state().last_sync_secs;

    store.ecash_balance_grains().set(ecash_unspent);
    store.ecash_pending_grains().set(ecash_pending);
    store.federations().set(feds);
    store.pending_mint_quotes().set(pending_mint_quotes);
    store.pending_melts().set(pending_melts);
    store.pending_sends().set(pending_sends);
    store.outgoing_tokens().set(outgoing_tokens);
    store.max_quotes().set(max_quotes);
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
    store.l1_network_dsproof_count().set(l1_net_dsproof_count);
    store.l1_fee_presets().set(l1_fee_presets);
    store.l1_utxo_labels().set(l1_utxo_labels);
    store.l1_address_labels().set(l1_address_labels);
    store.l1_multisig_vaults().set(l1_multisig_vaults);
    store.my_multisig_pubkey_hex().set(Some(my_multisig_pk));
    store.l1_chain_height().set(l1_height);
    store.l1_history().set(l1_history);
    store.tip_sqisign_pk().set(Some(tip_pk));
    store.all_tip_sqisign_pks().set(all_tip_pks);
    store.unsent_tips().set(unsent_summaries);
    store.scruplepay_connector().set(scruplepay_connector);
    store.last_sync_secs().set(last_sync);
    store.status().set(ScrupleWalletStatus::Ready);

    sync_counter_hwms_to_prefs(pair);
}

/// Recover pending eCash ops via the single authoritative `ScrupleEcashEngine::recover_pending_with_options`,
/// honoring `BlockedMintQuoteTracker` (`HTTP 401 / code 1007` & legacy unbound quotes) and active-watch windows.
pub(crate) async fn recover_ecash_with_block_tracking(
    pair: &mut ScrupleEnginePair,
    active_only: bool,
) -> RecoverySummary {
    let now_secs = crate::platform::timestamp::now_secs();
    let mut blocked_tracker = BlockedMintQuoteTracker::load(&pair.owner_pubkey);
    let paid_tracker = PaidDepositTracker::load(&pair.owner_pubkey);

    let mut skip_mint_quote_ids = BTreeSet::new();
    let mut active_watch = if active_only {
        Some(BTreeSet::new())
    } else {
        None
    };

    for pq in pair.ecash.state().pending_mint_quotes.values() {
        let qid = &pq.quote.quote_id;
        if blocked_tracker.is_blocked(qid) {
            skip_mint_quote_ids.insert(qid.clone());
            continue;
        }
        if let Some(ref mut active_set) = active_watch {
            let is_locally_paid = paid_tracker
                .existing_txid(qid, &pq.quote.address)
                .is_some();
            if is_mint_quote_actively_watchable(&pq.quote, now_secs, is_locally_paid, false) {
                active_set.insert(qid.clone());
            }
        }
    }

    let opts = nostrblue_scruple::ecash::RecoveryOptions {
        skip_mint_quote_ids,
        active_watch_quote_ids: active_watch,
    };
    let summary = match pair.ecash.recover_pending_with_options(&opts).await {
        Ok(s) => s,
        Err(e) => RecoverySummary {
            errors: vec![e.to_string()],
            ..Default::default()
        },
    };

    let mut blocked_dirty = false;
    for (qid, fed_hex, err) in &summary.blocked_mint_failures {
        if blocked_tracker.record_if_terminal(qid, fed_hex, err, now_secs) {
            blocked_dirty = true;
        }
    }
    if blocked_dirty {
        blocked_tracker.save(&pair.owner_pubkey);
    }
    summary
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
    let session_gen = auth_store::session_generation();
    let _op = acquire_operation("Initializing Scruple wallet…").await;
    ensure_session_current(session_gen, "wallet initialization")?;
    let Some(owner_pubkey) = active_pubkey_hex() else {
        return Err("Sign in to initialize your Scruple wallet".to_string());
    };

    // Fast path if already initialized for the same account.
    {
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "wallet initialization")?;
        if let Some(ref mut pair) = *guard
            && pair.owner_pubkey == owner_pubkey
        {
            ensure_engines_fresh_before_mutation(pair).await?;
            sync_signals_from_engines(pair);
            return Ok(());
        }
    }

    SCRUPLE_WALLET
        .resolve()
        .status()
        .set(ScrupleWalletStatus::Loading);
    clear_error_banners();

    // Acquire exclusive OS lockfile on native Desktop/Android before opening encrypted blobs.
    let vault_lock = match super::storage::try_acquire_vault_lock(&owner_pubkey) {
        Ok(lock) => lock,
        Err(msg) => {
            if auth_store::session_current(session_gen) {
                SCRUPLE_WALLET
                    .resolve()
                    .status()
                    .set(ScrupleWalletStatus::Error(msg.clone()));
                SCRUPLE_WALLET.resolve().last_error().set(Some(msg.clone()));
            }
            return Err(msg);
        }
    };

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
    ensure_session_current(session_gen, "wallet initialization")?;

    // Request persistent browser storage on Web WASM so the OS/ITP does not silently evict vaults.
    let persisted = super::storage::request_web_persistent_storage().await;
    if auth_store::session_current(session_gen) {
        SCRUPLE_WALLET.resolve().storage_persisted().set(persisted);
    }

    // Reconcile any interrupted atomic restore staging blobs before opening vaults (`P1-6`).
    super::storage::reconcile_orphaned_restore_staging(&owner_pubkey).await;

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

    let fresh_ecash_device = !ecash.had_existing_vault();

    // One-time migration of legacy plaintext B12 unsent tips into the encrypted eCash vault (`P1-7`).
    let legacy_unsent = super::tips::peek_legacy_plaintext_unsent_tips(&owner_pubkey);
    if !legacy_unsent.is_empty() {
        match ecash.migrate_legacy_unsent_tips(legacy_unsent).await {
            Ok(_) => super::tips::delete_legacy_plaintext_unsent_tips(&owner_pubkey),
            Err(e) => log::warn!("Scruple legacy unsent-tips migration deferred: {e}"),
        }
    }

    // Advance local counters monotonically to at least the encrypted NIP-78 HWMs before
    // any derivation occurs (defeating multi-device same-seed counter collisions).
    if let Err(e) = ecash
        .apply_counter_hwms(&prefs.ecash_counter_hwm, &prefs.mint_claim_counter_hwm)
        .await
    {
        log::warn!("Scruple eCash HWM apply warning: {e}");
    }
    if let Err(e) = onchain
        .apply_index_hwms(prefs.l1_next_receive_hwm, prefs.l1_next_change_hwm)
        .await
    {
        log::warn!("Scruple L1 HWM apply warning: {e}");
    }

    // Gate `http://*.onion` federation URLs strictly on an active SOCKS5/Tor proxy (`P1-5`).
    ecash.set_allow_onion_http(crate::platform::http::is_proxy_active());

    // Apply synced Web WASM CORS proxies from UserPrefsBlob (validated strictly;
    // engine automatically ignores CORS proxies on native Desktop/Android).
    if let Some(ref global_proxy) = prefs.default_cors_proxy_url {
        let _ = ecash.set_default_cors_proxy(Some(global_proxy.clone()));
    }
    for (fed_hex, proxy_url) in &prefs.cors_proxies {
        if let Ok(fed_id) = parse_fed_id_hex(fed_hex) {
            let _ = ecash
                .set_federation_cors_proxy(&fed_id, Some(proxy_url.clone()))
                .await;
        }
    }
    if let Some(cap) = prefs.soft_balance_cap_grains {
        let fids: Vec<Hash32> = ecash
            .state()
            .federations
            .values()
            .map(|f| f.info.federation_id)
            .collect();
        for fid in fids {
            let _ = ecash.set_soft_balance_cap(&fid, cap).await;
        }
    }

    // Auto-join default mainnet federation ("The Nostr Mint") on first initialization
    // unless the user previously dismissed it (non-fatal if offline/CORS-blocked).
    if ecash.state().federations.is_empty() && !prefs.default_mint_dismissed {
        let default_proxy = prefs
            .cors_proxies
            .get("default")
            .cloned()
            .or_else(|| prefs.default_cors_proxy_url.clone());
        if let Err(e) = ecash
            .join_federation(&[DEFAULT_FEDERATION_URL.to_string()], default_proxy)
            .await
        {
            log::warn!("Scruple default federation join deferred: {e}");
            if auth_store::session_current(session_gen) {
                let _ = record_scruple_error(&e);
            }
        }
    }
    ensure_session_current(session_gen, "wallet initialization")?;

    // Mandatory fresh-device counter probe (`P0-19`): when no local eCash vault existed yet
    // for a synced 24-word Funding Key, probe joined federations via `/v1/restore` so counters
    // advance to `max(local, nip78_hwm, discovered + 1 + 16)` BEFORE enabling sends/mints.
    if fresh_ecash_device && !ecash.state().federations.is_empty() {
        update_operation_label("Probing seed counters on fresh device…");
        let fids: Vec<Hash32> = ecash
            .state()
            .federations
            .values()
            .map(|f| f.info.federation_id)
            .collect();
        for fid in fids {
            if !auth_store::session_current(session_gen) {
                return Err("Account session changed during fresh-device counter probe".into());
            }
            if let Err(e) = ecash
                .restore_federation(&fid, DEFAULT_RESTORE_GAP_LIMIT)
                .await
            {
                log::warn!("Scruple fresh-device counter probe deferred: {e}");
            }
        }
        // Re-assert NIP-78 HWMs after probe in case a mint was unreachable.
        let _ = ecash
            .apply_counter_hwms(&prefs.ecash_counter_hwm, &prefs.mint_claim_counter_hwm)
            .await;
    }

    // Best-effort initial L1 Electrum sync (non-fatal if offline).
    if let Err(e) = onchain.sync().await {
        log::warn!("Scruple initial L1 Electrum sync deferred: {e}");
        if auth_store::session_current(session_gen) {
            let _ = record_scruple_error(&e);
        }
    }
    let _ = onchain
        .apply_index_hwms(prefs.l1_next_receive_hwm, prefs.l1_next_change_hwm)
        .await;
    ensure_session_current(session_gen, "wallet initialization")?;

    let mut pair = ScrupleEnginePair {
        owner_pubkey,
        ecash,
        onchain,
        _vault_lock: vault_lock,
    };
    // Run crash-safe write-ahead recovery with terminal owner-auth block tracking (non-fatal).
    let recovery = recover_ecash_with_block_tracking(&mut pair, false).await;
    if !recovery.errors.is_empty() {
        log::warn!("Scruple pending recovery warnings: {:?}", recovery.errors);
    }
    ensure_session_current(session_gen, "wallet initialization")?;

    sync_signals_from_engines(&mut pair);

    let owner_pk_for_post = pair.owner_pubkey.clone();
    super::verifier::load_persisted_verified_commitments(&owner_pk_for_post);
    super::signals::load_persisted_claimed_commitments(&owner_pk_for_post);
    super::tips::load_pending_tips_into_store(&owner_pk_for_post);

    {
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "wallet initialization")?;
        *guard = Some(pair);
    }

    // Start background pending-quote / Electrum / incoming-tip monitors.
    super::monitors::ensure_background_monitors_started();

    // Hydrate our own `kind:10022` tip config and attach live `kind:9322` subscription
    // without blocking wallet startup.
    crate::platform::spawn::spawn_forever_catch_unwind(
        "scruple_post_init_tips",
        async move {
            if auth_store::session_current(session_gen) {
                super::tips::hydrate_my_tip_config_and_start_live_sub(owner_pk_for_post).await;
            }
        },
    );

    Ok(())
}

/// Sync both L1 Electrum UTXOs/history and SIP-0002 federation states + recover pending ops.
pub async fn sync_all() -> Result<RecoverySummary, String> {
    let session_gen = auth_store::session_generation();
    let _op = acquire_operation("Syncing Scruple wallet…").await;
    ensure_session_current(session_gen, "sync_all")?;
    clear_error_banners();
    let mut guard = SCRUPLE_ENGINES.lock().await;
    ensure_session_current(session_gen, "sync_all")?;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    ensure_engines_fresh_before_mutation(pair).await?;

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
        if let Err(e) = pair.ecash.sync_federation_and_notes(&fed_id).await {
            last_err = Some(record_scruple_error(&e));
        }
    }
    let summary = recover_ecash_with_block_tracking(pair, false).await;
    if auth_store::session_current(session_gen) {
        sync_signals_from_engines(pair);
    }
    drop(guard);
    // Release WALLET_OP_LOCK before fetching & claiming incoming tips so tip claiming
    // cannot deadlock on the non-reentrant operation gate.
    drop(_op);

    // Also pull incoming kind:9322 tips if enabled.
    if auth_store::session_current(session_gen)
        && SCRUPLE_WALLET.resolve().prefs().peek().tips_auto_claim
    {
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
    let gateway_url = gateway_url.to_string();
    let cors_proxy_url = cors_proxy_url.map(str::to_string);
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_join_federation", async move {
        let allow_onion = crate::platform::http::is_proxy_active();
        let canonical = nostrblue_scruple::ecash::validate_untrusted_gateway_url(
            &gateway_url,
            nostrblue_scruple::ecash::GatewayUrlPolicy::strict_mainnet(allow_onion),
        )
        .map_err(|e| record_scruple_error(&e))?;
        super::transport::verify_untrusted_gateway_dns(&canonical).await?;

        let _op = acquire_operation("Joining federation…").await;
        ensure_session_current(session_gen, "join_federation")?;
        clear_error_banners();
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "join_federation")?;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        ensure_engines_fresh_before_mutation(pair).await?;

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
        let rec = pair
            .ecash
            .join_federation(std::slice::from_ref(&canonical), effective_proxy)
            .await
            .map_err(|e| record_scruple_error(&e))?;
        let fed_hex = hex::encode(rec.federation_id);
        if auth_store::session_current(session_gen) {
            sync_signals_from_engines(pair);
        }
        drop(guard);

        let is_default = canonical.eq_ignore_ascii_case(DEFAULT_FEDERATION_URL);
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
        let fed_id = parse_fed_id_hex(&fed_id_hex)?;
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "remove_federation")?;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        ensure_engines_fresh_before_mutation(pair).await?;

        let leaving_default = pair
            .ecash
            .state()
            .federations
            .get(&hex::encode(fed_id))
            .is_some_and(|f| {
                f.guardian_urls
                    .iter()
                    .any(|u| u.eq_ignore_ascii_case(DEFAULT_FEDERATION_URL))
            });

        pair.ecash
            .remove_federation(&fed_id)
            .await
            .map_err(|e| record_scruple_error(&e))?;
        if auth_store::session_current(session_gen) {
            sync_signals_from_engines(pair);
        }
        drop(guard);

        if auth_store::session_current(session_gen) {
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
        let fed_id = parse_fed_id_hex(&fed_id_hex)?;
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "set_soft_balance_cap")?;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        ensure_engines_fresh_before_mutation(pair).await?;
        pair.ecash
            .set_soft_balance_cap(&fed_id, cap_grains)
            .await
            .map_err(|e| record_scruple_error(&e))?;
        if auth_store::session_current(session_gen) {
            sync_signals_from_engines(pair);
        }
        drop(guard);
        if auth_store::session_current(session_gen) {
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
    let fed_id = parse_fed_id_hex(fed_id_hex)?;
    let guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_ref()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    pair.ecash
        .get_federation_reserves(&fed_id)
        .await
        .map_err(|e| e.to_string())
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
/// Web WASM CORS proxy (`P1-8`). On native Desktop/Android, validates & saves for
/// synced Web sessions without routing native traffic through the proxy.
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
        use nostrblue_scruple::ScrupleTransport;
        let clean_gw = test_gateway_url.trim().trim_end_matches('/');
        let probe_url = format!("{validated}/{clean_gw}/v1/info");
        let transport = PlatformScrupleTransport;
        let resp = transport
            .get(&probe_url)
            .await
            .map_err(|e| format!("CORS proxy probe failed: {e}"))?;
        if resp.status < 200 || resp.status >= 300 {
            return Err(format!(
                "CORS proxy probe returned HTTP {} for {clean_gw}/v1/info",
                resp.status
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

/// Update or clear the optional Global Default Web WASM CORS proxy URL (`wasm32`-only;
/// strictly validated HTTPS-only on mainnet and ignored on native Desktop/Android).
pub async fn set_default_cors_proxy(cors_proxy_url: Option<String>) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_set_default_cors_proxy", async move {
        let _op = acquire_operation("Updating default CORS proxy…").await;
        ensure_session_current(session_gen, "set_default_cors_proxy")?;
        let cleaned = match cors_proxy_url
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty())
        {
            Some(raw) => Some(
                validate_cors_proxy_pref(&raw).ok_or_else(|| {
                    "CORS proxy URL must be a valid public HTTPS URL (no credentials or private/loopback IPs)"
                        .to_string()
                })?,
            ),
            None => None,
        };

        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "set_default_cors_proxy")?;
        if let Some(pair) = guard.as_mut() {
            pair.ecash
                .set_default_cors_proxy(cleaned.clone())
                .map_err(|e| record_scruple_error(&e))?;
        }
        drop(guard);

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
        let fed_id = parse_fed_id_hex(&fed_id_hex)?;
        let cleaned = cors_proxy_url
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty());

        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "set_federation_cors_proxy")?;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        ensure_engines_fresh_before_mutation(pair).await?;
        pair.ecash
            .set_federation_cors_proxy(&fed_id, cleaned.clone())
            .await
            .map_err(|e| record_scruple_error(&e))?;
        if auth_store::session_current(session_gen) {
            sync_signals_from_engines(pair);
        }
        drop(guard);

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
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "set_electrum_url")?;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        ensure_engines_fresh_before_mutation(pair).await?;
        pair.onchain
            .set_electrum_url(&url)
            .await
            .map_err(|e| record_scruple_error(&e))?;
        let _ = pair.onchain.sync().await;
        if auth_store::session_current(session_gen) {
            sync_signals_from_engines(pair);
        }
        drop(guard);

        if auth_store::session_current(session_gen) {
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
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "set_utxo_label")?;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        ensure_engines_fresh_before_mutation(pair).await?;
        pair.onchain
            .set_utxo_label(&op_key, &label)
            .await
            .map_err(|e| record_scruple_error(&e))?;
        if auth_store::session_current(session_gen) {
            sync_signals_from_engines(pair);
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
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "clear_stale_l1_pending")?;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        ensure_engines_fresh_before_mutation(pair).await?;
        let removed = pair
            .onchain
            .clear_stale_pending(&txid)
            .await
            .map_err(|e| record_scruple_error(&e))?;
        if removed {
            let mut paid = PaidDepositTracker::load(&pair.owner_pubkey);
            paid.clear_for_txid(&txid);
            paid.save(&pair.owner_pubkey);
        }
        if auth_store::session_current(session_gen) {
            sync_signals_from_engines(pair);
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
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "send_l1_with_options")
            .map_err(ScrupleError::InvalidArgument)?;
        let pair = guard.as_mut().ok_or_else(|| {
            ScrupleError::InvalidArgument("Scruple wallet is not initialized".to_string())
        })?;
        ensure_engines_fresh_before_mutation(pair)
            .await
            .map_err(ScrupleError::Storage)?;
        let res = pair
            .onchain
            .send_with_options(&recipient_address, amount_grains, fee_rate_override, fast_fluff)
            .await
            .inspect_err(|e| {
                let _ = record_scruple_error(e);
            })?;
        if auth_store::session_current(session_gen) {
            sync_signals_from_engines(pair);
        }
        Ok(res)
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
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "send_l1_with_coin_control")?;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        ensure_engines_fresh_before_mutation(pair).await?;
        let sel_slice = (!selected_outpoints.is_empty()).then_some(selected_outpoints.as_slice());
        let res = pair
            .onchain
            .send_with_coin_control(
                &recipient_address,
                amount_grains,
                fee_rate_override,
                fast_fluff,
                sel_slice,
            )
            .await
            .map_err(|e| record_scruple_error(&e))?;
        if auth_store::session_current(session_gen) {
            sync_signals_from_engines(pair);
        }
        Ok(res)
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
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "send_l1_batch")?;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        ensure_engines_fresh_before_mutation(pair).await?;
        let res = pair
            .onchain
            .send_batch(&recipients, fee_rate_override, fast_fluff)
            .await
            .map_err(|e| record_scruple_error(&e))?;
        if auth_store::session_current(session_gen) {
            sync_signals_from_engines(pair);
        }
        Ok(res)
    })
    .await
}

/// Allocate and persist a fresh L1 even HD receive address (`xsl1p...`).
pub async fn allocate_receive_address() -> Result<String, String> {
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_allocate_receive_addr", async move {
        let _op = acquire_operation("Generating Scruple L1 address…").await;
        ensure_session_current(session_gen, "allocate_receive_address")?;
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "allocate_receive_address")?;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        ensure_engines_fresh_before_mutation(pair).await?;
        let addr = pair
            .onchain
            .allocate_receive_address()
            .await
            .map_err(|e| record_scruple_error(&e))?;
        // Dynamically subscribe the fresh receive address on the live Electrum WS (`P1-2`).
        super::electrum_ws::subscribe_address_if_live(addr.addr_hash_hex.clone());
        if auth_store::session_current(session_gen) {
            sync_signals_from_engines(pair);
        }
        Ok(addr.address)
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
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "set_utxo_frozen")?;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        ensure_engines_fresh_before_mutation(pair).await?;
        pair.onchain
            .set_utxo_frozen(&op_key, frozen)
            .await
            .map_err(|e| record_scruple_error(&e))?;
        if auth_store::session_current(session_gen) {
            sync_signals_from_engines(pair);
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
    let guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_ref()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    pair.onchain
        .estimate_send_fee_with_control(amount_grains, fee_rate_override, selected_outpoints)
        .await
        .map_err(|e| record_scruple_error(&e))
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
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "send_l1_max_fitting")?;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        ensure_engines_fresh_before_mutation(pair).await?;
        let sel_slice = (!selected_outpoints.is_empty()).then_some(selected_outpoints.as_slice());
        let res = pair
            .onchain
            .send_max_fitting(&recipient_address, fee_rate_override, sel_slice, fast_fluff)
            .await
            .map_err(|e| record_scruple_error(&e))?;
        if auth_store::session_current(session_gen) {
            sync_signals_from_engines(pair);
        }
        Ok(res)
    })
    .await
}

/// Escape hatch: release ALL locally stuck unconfirmed pending L1 UTXO locks (`P1-3`).
pub async fn clear_all_stale_l1_pending() -> Result<usize, String> {
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_clear_all_stale_l1_pending", async move {
        let _op = acquire_operation("Releasing stuck L1 pending locks…").await;
        ensure_session_current(session_gen, "clear_all_stale_l1_pending")?;
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "clear_all_stale_l1_pending")?;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        ensure_engines_fresh_before_mutation(pair).await?;
        let count = pair
            .onchain
            .clear_all_stale_pending()
            .await
            .map_err(|e| record_scruple_error(&e))?;
        if auth_store::session_current(session_gen) {
            sync_signals_from_engines(pair);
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
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "bump_l1_tx_fee")?;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        ensure_engines_fresh_before_mutation(pair).await?;
        let res = pair
            .onchain
            .bump_tx_fee(&old_txid, additional_fee_grains)
            .await
            .map_err(|e| record_scruple_error(&e))?;
        if auth_store::session_current(session_gen) {
            sync_signals_from_engines(pair);
        }
        Ok(res)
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
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op_typed("scruple_send_ecash_bearer", async move {
        let _op = acquire_operation("Proving STARK & creating eCash token…").await;
        ensure_session_current(session_gen, "send_ecash_bearer")
            .map_err(ScrupleError::InvalidArgument)?;
        clear_error_banners();
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "send_ecash_bearer")
            .map_err(ScrupleError::InvalidArgument)?;
        let pair = guard.as_mut().ok_or_else(|| {
            ScrupleError::InvalidArgument("Scruple wallet is not initialized".to_string())
        })?;
        ensure_engines_fresh_before_mutation(pair)
            .await
            .map_err(ScrupleError::Storage)?;
        let fed_id = resolve_target_fed_id(pair, fed_id_hex.as_deref())
            .map_err(ScrupleError::InvalidArgument)?;
        let res = pair
            .ecash
            .send_bearer(&fed_id, amount_grains, &memo)
            .await
            .inspect_err(|e| {
                let _ = record_scruple_error(e);
            })?;
        if auth_store::session_current(session_gen) {
            sync_signals_from_engines(pair);
        }
        Ok(res)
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
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op_typed("scruple_send_ecash_p2pk", async move {
        let _op = acquire_operation("Proving STARK & locking P2PK eCash…").await;
        ensure_session_current(session_gen, "send_ecash_p2pk")
            .map_err(ScrupleError::InvalidArgument)?;
        clear_error_banners();
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "send_ecash_p2pk")
            .map_err(ScrupleError::InvalidArgument)?;
        let pair = guard.as_mut().ok_or_else(|| {
            ScrupleError::InvalidArgument("Scruple wallet is not initialized".to_string())
        })?;
        ensure_engines_fresh_before_mutation(pair)
            .await
            .map_err(ScrupleError::Storage)?;
        let fed_id = resolve_target_fed_id(pair, fed_id_hex.as_deref())
            .map_err(ScrupleError::InvalidArgument)?;
        let res = pair
            .ecash
            .send_p2pk(&fed_id, amount_grains, receiver_pk, locktime, secret_override, &memo)
            .await
            .inspect_err(|e| {
                let _ = record_scruple_error(e);
            })?;
        if auth_store::session_current(session_gen) {
            sync_signals_from_engines(pair);
        }
        Ok(res)
    })
    .await
}

/// Offline pre-swap settlement validator (`P0-4` / `P0-23`): verifies federation acceptance,
/// absence of duplicate note nullifiers, cross-order anti-replay, gross amount `>= expected_grains`,
/// and P2PK lock constraints (`locktime == 0` and receiver key owned by merchant) BEFORE touching
/// the federation so an underpaid/invalid buyer token is NEVER consumed!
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
        return Err("Scruple eCash token contains no notes".into());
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
        let nf = nostrblue_scruple::compute_nullifier(&decoded.fed_id, note.tree_id, &cm, &note.secret);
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

/// Canonical merchant fee-absorption check: buyer pays exact `expected_grains`, and the
/// merchant absorbs the federation's `swap_fee_grains` receiver swap fee.
#[cfg(feature = "marketplace")]
pub fn settlement_net_amount_sufficient(
    net_grains: u64,
    expected_grains: u64,
    swap_fee_grains: u64,
) -> bool {
    expected_grains > 0 && net_grains >= expected_grains.saturating_sub(swap_fee_grains)
}

/// Extract all lowercase hex note nullifiers from a raw `scashA...` token offline (for
/// building cross-order `excluded_nullifiers` anti-replay sets).
#[cfg(feature = "marketplace")]
pub fn extract_token_nullifiers_offline(raw_token: &str) -> Vec<String> {
    let Ok(decoded) = nostrblue_protocol::scruple_tips::decode_scash_token_offline(raw_token) else {
        return Vec::new();
    };
    decoded
        .notes
        .iter()
        .filter_map(|note| {
            let cm = note.commitment(&decoded.fed_id).ok()?;
            let nf = nostrblue_scruple::compute_nullifier(
                &decoded.fed_id,
                note.tree_id,
                &cm,
                &note.secret,
            );
            Some(hex::encode(nf))
        })
        .collect()
}

/// Receive and settle a buyer's Scruple eCash token for a merchant order (`P0-4`):
/// 1. Validates federation, duplicate nullifiers, cross-order replay, gross amount `>= expected_grains`,
///    and P2PK lock constraints offline BEFORE calling the federation.
/// 2. Swaps with `bypass_soft_cap = true` and asserts `!outcome.already_claimed_previously`
///    (blocking replay of a previously claimed token across orders!).
/// 3. Accepts exact-amount payments by absorbing the federation's `swap_fee_grains`.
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
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "receive_ecash_token_for_settlement")?;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        ensure_engines_fresh_before_mutation(pair).await?;

        let owned_pks = pair.ecash.all_user_lock_pubkeys_hex();
        let (fed_hex, _gross, _) = validate_settlement_token_preswap(
            &raw_token,
            expected_grains,
            &accepted_feds,
            &excluded_nullifiers,
            &owned_pks,
        )?;
        let fed_id = parse_fed_id_hex(&fed_hex)?;
        let swap_fee_grains = pair
            .ecash
            .state()
            .federations
            .get(&fed_hex)
            .map(|f| f.info.fees.swap_fee_grains)
            .ok_or_else(|| {
                format!(
                    "Merchant wallet has not joined federation {} (token left unswapped)",
                    &fed_hex[..fed_hex.len().min(12)]
                )
            })?;
        let _ = fed_id;

        let (outcome, _) = pair
            .ecash
            .receive_token_with_outcome(&raw_token, true)
            .await
            .map_err(|e| record_scruple_error(&e))?;
        if auth_store::session_current(session_gen) {
            sync_signals_from_engines(pair);
        }
        if outcome.already_claimed_previously {
            return Err(
                "Token was already claimed previously and cannot be replayed to settle another order"
                    .to_string(),
            );
        }
        if !settlement_net_amount_sufficient(outcome.note.amount, expected_grains, swap_fee_grains) {
            return Err(format!(
                "Settled net amount ({} grains) below expected {} grains minus {} swap fee",
                outcome.note.amount, expected_grains, swap_fee_grains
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
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "receive_ecash_token")?;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        ensure_engines_fresh_before_mutation(pair).await?;
        let (note, _) = pair
            .ecash
            .receive_token(&raw_token)
            .await
            .map_err(|e| record_scruple_error(&e))?;
        if let Ok(decoded_tok) =
            nostrblue_protocol::scruple_tips::decode_scash_token_offline(&raw_token)
        {
            let (_, cms) = super::tips::extract_token_claim_keys_and_cms(&decoded_tok);
            if !cms.is_empty() {
                super::signals::record_verified_tip_commitments(&cms);
                super::signals::record_claimed_tip_commitments(Some(&pair.owner_pubkey), &cms);
            }
        }
        if auth_store::session_current(session_gen) {
            sync_signals_from_engines(pair);
        }
        Ok(note)
    })
    .await
}

/// Claim a post-quantum HTLC-locked `scashA...` note (`SIP-0002 §7.1`, `P2-3`) using either an
/// explicit 64-hex `preimage_hex` OR the preimage persisted in this wallet's encrypted vault.
/// Enforces all 5 C8 preimage-reveal safety gates before calling `/v1/swap`.
pub async fn claim_htlc_token(
    raw_token: &str,
    preimage_hex_opt: Option<&str>,
) -> Result<EcashNote, String> {
    let raw_token = raw_token.to_string();
    let preimage_hex_opt = preimage_hex_opt.map(|s| s.trim().to_string());
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_claim_htlc_token", async move {
        let _op = acquire_operation("Verifying C8 gates & claiming HTLC eCash…").await;
        ensure_session_current(session_gen, "claim_htlc_token")?;
        clear_error_banners();
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "claim_htlc_token")?;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        ensure_engines_fresh_before_mutation(pair).await?;

        let preimage: Hash32 = if let Some(ref phex) = preimage_hex_opt
            && !phex.is_empty()
        {
            hex::decode(phex)
                .map_err(|e| format!("Invalid HTLC preimage hex: {e}"))?
                .try_into()
                .map_err(|_| "HTLC preimage must be 32 bytes (64 hex chars)".to_string())?
        } else {
            let decoded = nostrblue_scruple::ecash::decode_token_offline(&raw_token)
                .map_err(|e| e.to_string())?;
            let digest_hex = decoded
                .notes
                .first()
                .and_then(|n| match &n.lock {
                    nostrblue_scruple::ecash::DecodedLock::Htlc { htlc_digest_hex, .. } => {
                        Some(htlc_digest_hex.clone())
                    }
                    _ => None,
                })
                .ok_or_else(|| "Token does not contain an HTLC lock".to_string())?;
            *pair
                .ecash
                .find_htlc_preimage(&digest_hex)
                .ok_or_else(|| {
                    "Preimage not stored locally — paste the 64-hex HTLC preimage to claim".to_string()
                })?
        };

        let (note, _) = pair
            .ecash
            .htlc_claim(&raw_token, preimage)
            .await
            .map_err(|e| record_scruple_error(&e))?;
        if auth_store::session_current(session_gen) {
            sync_signals_from_engines(pair);
        }
        Ok(note)
    })
    .await
}

/// Reclaim an expired HTLC-locked `scashA...` note via the refund path once attested
/// `epoch_timestamp >= locktime` (`P2-3`).
pub async fn refund_htlc_token(raw_token: &str) -> Result<EcashNote, String> {
    let raw_token = raw_token.to_string();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_refund_htlc_token", async move {
        let _op = acquire_operation("Proving STARK & refunding expired HTLC…").await;
        ensure_session_current(session_gen, "refund_htlc_token")?;
        clear_error_banners();
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "refund_htlc_token")?;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        ensure_engines_fresh_before_mutation(pair).await?;
        let (note, _) = pair
            .ecash
            .htlc_refund(&raw_token)
            .await
            .map_err(|e| record_scruple_error(&e))?;
        if auth_store::session_current(session_gen) {
            sync_signals_from_engines(pair);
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
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_request_mint_quote", async move {
        let _op = acquire_operation("Requesting deposit quote…").await;
        ensure_session_current(session_gen, "request_mint_quote")?;
        clear_error_banners();
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "request_mint_quote")?;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        ensure_engines_fresh_before_mutation(pair).await?;
        let fed_id = resolve_target_fed_id(pair, fed_id_hex.as_deref())?;
        let quote = pair
            .ecash
            .request_mint_quote(&fed_id, amount_grains)
            .await
            .map_err(|e| record_scruple_error(&e))?;
        if auth_store::session_current(session_gen) {
            sync_signals_from_engines(pair);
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
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_bridge_deposit", async move {
        let _op = acquire_operation("Bridging L1 -> eCash…").await;
        ensure_session_current(session_gen, "bridge_deposit_l1_to_ecash")?;
        clear_error_banners();
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "bridge_deposit_l1_to_ecash")?;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        ensure_engines_fresh_before_mutation(pair).await?;
        let fed_id = resolve_target_fed_id(pair, fed_id_hex.as_deref())?;
        let ScrupleEnginePair {
            ecash, onchain, ..
        } = pair;
        let res = deposit_l1_to_ecash(onchain, ecash, &fed_id, amount_grains, fee_rate_override)
            .await
            .map_err(|e| record_scruple_error(&e))?;
        let mut paid_tracker = PaidDepositTracker::load(&pair.owner_pubkey);
        paid_tracker.record_paid(&res.quote_id, &res.vault_address, &res.l1_send.txid);
        paid_tracker.save(&pair.owner_pubkey);
        if auth_store::session_current(session_gen) {
            sync_signals_from_engines(pair);
        }
        Ok(res)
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
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "pay_mint_quote_from_l1")?;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        ensure_engines_fresh_before_mutation(pair).await?;
        let pq = pair
            .ecash
            .state()
            .pending_mint_quotes
            .get(&quote_id)
            .cloned()
            .ok_or_else(|| format!("Unknown deposit quote {quote_id}"))?;
        let mut paid_tracker = PaidDepositTracker::load(&pair.owner_pubkey);
        if let Some(existing_tx) = paid_tracker.existing_txid(&quote_id, &pq.quote.address) {
            return Err(format!(
                "This deposit quote was already funded locally (txid {existing_tx}). Wait for confirmations rather than sending a duplicate deposit."
            ));
        }
        let res = pair
            .onchain
            .send_with_options(
                &pq.quote.address,
                pq.quote.amount_grains,
                fee_rate_override,
                false,
            )
            .await
            .map_err(|e| record_scruple_error(&e))?;
        paid_tracker.record_paid(&quote_id, &pq.quote.address, &res.txid);
        paid_tracker.save(&pair.owner_pubkey);
        if auth_store::session_current(session_gen) {
            sync_signals_from_engines(pair);
        }
        Ok(res)
    })
    .await
}

/// Retrieve the raw bearer `scashA...` token string for an outgoing token on demand
/// (keeps bearer secrets out of reactive `GlobalStore` state).
pub async fn get_outgoing_token_secret(outgoing_id: &str) -> Result<String, String> {
    let guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_ref()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    pair.ecash
        .state()
        .outgoing_tokens
        .iter()
        .find(|t| t.id == outgoing_id)
        .map(|t| t.token.clone())
        .ok_or_else(|| "Outgoing token not found".to_string())
}

/// Consolidate fragmented eCash notes on a federation in 4-to-1 batches onto the active tree.
pub async fn consolidate_ecash_notes(fed_id_hex: Option<&str>) -> Result<usize, String> {
    let fed_id_hex = fed_id_hex.map(str::to_string);
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_consolidate_notes", async move {
        let _op = acquire_operation("Consolidating eCash notes…").await;
        ensure_session_current(session_gen, "consolidate_ecash_notes")?;
        clear_error_banners();
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "consolidate_ecash_notes")?;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        ensure_engines_fresh_before_mutation(pair).await?;
        let fed_id = resolve_target_fed_id(pair, fed_id_hex.as_deref())?;
        let swaps = pair
            .ecash
            .consolidate_notes(&fed_id)
            .await
            .map_err(|e| record_scruple_error(&e))?;
        if auth_store::session_current(session_gen) {
            sync_signals_from_engines(pair);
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
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "reclaim_outgoing_token")?;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        ensure_engines_fresh_before_mutation(pair).await?;
        let res = pair.ecash.reclaim_outgoing(&outgoing_id).await;
        if auth_store::session_current(session_gen) {
            sync_signals_from_engines(pair);
        }
        res.map(|(note, _)| note)
            .map_err(|e| record_scruple_error(&e))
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
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "reclaim_expired_p2pk_token")?;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        ensure_engines_fresh_before_mutation(pair).await?;
        let (note, _) = pair
            .ecash
            .reclaim_expired_p2pk(&raw_token)
            .await
            .map_err(|e| record_scruple_error(&e))?;
        if auth_store::session_current(session_gen) {
            sync_signals_from_engines(pair);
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
        let (new_pk, prev_pks) = {
            let mut guard = SCRUPLE_ENGINES.lock().await;
            ensure_session_current(session_gen, "rotate_tip_lock_key")?;
            let pair = guard
                .as_mut()
                .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
            ensure_engines_fresh_before_mutation(pair).await?;
            let rotated = pair
                .ecash
                .rotate_tip_lock_key()
                .await
                .map_err(|e| record_scruple_error(&e))?;
            if auth_store::session_current(session_gen) {
                sync_signals_from_engines(pair);
            }
            rotated
        };
        if auth_store::session_current(session_gen) {
            let prev_clone = prev_pks.clone();
            update_scruple_prefs(move |prefs| {
                for pk in prev_clone {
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
    let fed_id = parse_fed_id_hex(fed_id_hex)?;
    let mut guard = SCRUPLE_ENGINES.lock().await;
    ensure_session_current(session_gen, "poll_mint_quote_now")?;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    ensure_engines_fresh_before_mutation(pair).await?;
    let quote = pair
        .ecash
        .poll_mint_quote(&fed_id, quote_id)
        .await
        .map_err(|e| record_scruple_error(&e))?;
    if auth_store::session_current(session_gen) {
        sync_signals_from_engines(pair);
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
        let fed_id = parse_fed_id_hex(&fed_id_hex)?;
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "claim_mint_quote_now")?;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        ensure_engines_fresh_before_mutation(pair).await?;
        let now_secs = crate::platform::timestamp::now_secs();
        let mut blocked = BlockedMintQuoteTracker::load(&pair.owner_pubkey);
        match pair.ecash.claim_mint_quote(&fed_id, &quote_id).await {
            Ok((note, _)) => {
                blocked.remove(&quote_id);
                blocked.save(&pair.owner_pubkey);
                if auth_store::session_current(session_gen) {
                    sync_signals_from_engines(pair);
                }
                Ok(note)
            }
            Err(e) => {
                if blocked.record_if_terminal(&quote_id, &fed_id_hex, &e, now_secs) {
                    blocked.save(&pair.owner_pubkey);
                }
                if auth_store::session_current(session_gen) {
                    sync_signals_from_engines(pair);
                }
                Err(record_scruple_error(&e))
            }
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
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "dismiss_unpaid_mint_quote")?;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        ensure_engines_fresh_before_mutation(pair).await?;
        let Some(pq) = pair.ecash.state().pending_mint_quotes.get(&quote_id).cloned() else {
            return Ok(());
        };
        let mut paid_tracker = PaidDepositTracker::load(&pair.owner_pubkey);
        if pq.quote.state != MintQuoteState::Unpaid
            || paid_tracker
                .existing_txid(&quote_id, &pq.quote.address)
                .is_some()
        {
            return Err(
                "Cannot dismiss a funded deposit quote; use Abandon Orphaned Deposit if unrecoverable."
                    .to_string(),
            );
        }
        paid_tracker.dismiss_unpaid(&quote_id);
        paid_tracker.save(&pair.owner_pubkey);
        let _ = pair.ecash.dismiss_pending_mint_quote(&quote_id).await;
        if auth_store::session_current(session_gen) {
            sync_signals_from_engines(pair);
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
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "abandon_orphaned_deposit")?;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        ensure_engines_fresh_before_mutation(pair).await?;
        let mut blocked = BlockedMintQuoteTracker::load(&pair.owner_pubkey);
        blocked.remove(&quote_id);
        blocked.save(&pair.owner_pubkey);
        let _ = pair.ecash.dismiss_pending_mint_quote(&quote_id).await;
        if auth_store::session_current(session_gen) {
            sync_signals_from_engines(pair);
        }
        Ok(())
    })
    .await
}

/// Run a full 24-word Scruple wallet restore with atomic staging + commit-marker rollback (`P1-6`):
/// 1. Validates the 24-word mnemonic & discovers mints (`kind:10022` + default + joined + `extra_mint_urls`).
/// 2. Restores into isolated staging blobs (`scruple_*_restore_stage_{pk}`), verifies decrypt,
///    writes the commit marker, and swaps atomically into live `.enc` (preserving pre-restore `.bak`).
/// 3. Runs post-commit non-fatal sweeps (historical Nostr tip history with 120s fuzzy dedup,
///    unclaimed `kind:9322` tips ignoring cursor, `recover_pending()`, and `kind:10022` republish
///    preserving `pubkey_prev`), collecting relay/network hiccups as `report.warnings`.
pub async fn full_wallet_restore(
    extra_mint_urls: Vec<String>,
) -> Result<ScrupleRestoreReport, String> {
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_full_wallet_restore", async move {
        let _op = acquire_operation("Restoring Scruple wallet from 24-word key…").await;
        ensure_session_current(session_gen, "full_wallet_restore")?;
        clear_error_banners();

        let owner_pk = active_pubkey_hex()
            .ok_or_else(|| "Sign in before restoring your Scruple wallet".to_string())?;
        let mnemonic = resolve_scruple_mnemonic()?
            .ok_or_else(|| "Scruple requires a 24-word post-quantum BIP-39 Funding Key".to_string())?;

        // Discover mint URLs from user's own `kind:10022` config before taking the engine lock.
        let remote_tip_cfg = super::tips::fetch_tip_config(&owner_pk, true).await.ok().flatten();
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

        // Include any already-joined federation URLs so user-added mints are never dropped.
        let (
            existing_urls,
            existing_unsent_tips,
            existing_cors_proxies,
            existing_soft_cap,
            existing_scruplepay_connector,
        ) = {
            let guard = SCRUPLE_ENGINES.lock().await;
            if let Some(pair) = guard.as_ref().filter(|p| p.owner_pubkey == owner_pk) {
                let urls: Vec<String> = pair
                    .ecash
                    .state()
                    .federations
                    .values()
                    .filter_map(|f| f.guardian_urls.first().cloned())
                    .collect();
                let unsent = pair.ecash.stored_unsent_tips().to_vec();
                let proxies: BTreeMap<String, String> = pair
                    .ecash
                    .state()
                    .federations
                    .iter()
                    .filter_map(|(fid, f)| f.cors_proxy_url.clone().map(|p| (fid.clone(), p)))
                    .collect();
                let cap = SCRUPLE_WALLET
                    .resolve()
                    .prefs()
                    .peek()
                    .soft_balance_cap_grains;
                let conn = pair.ecash.scruplepay_merchant_connector().cloned();
                (urls, unsent, proxies, cap, conn)
            } else {
                (Vec::new(), Vec::new(), BTreeMap::new(), None, None)
            }
        };
        candidate_urls.extend(existing_urls);

        for raw in candidate_urls {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            match nostrblue_scruple::ecash::validate_untrusted_gateway_url(
                trimmed,
                nostrblue_scruple::ecash::GatewayUrlPolicy::strict_mainnet(allow_onion),
            ) {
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

        let mut report = ScrupleRestoreReport {
            completed_at: crate::platform::timestamp::now_secs(),
            mints_scanned: 0,
            mints_failed,
            ecash_notes_restored: 0,
            ecash_grains_restored: 0,
            l1_utxos_found: 0,
            l1_spendable_grains: 0,
            tips_recovered: 0,
            warnings: Vec::new(),
        };

        let ecash_live_key = format!("scruple_ecash_{owner_pk}");
        let onchain_live_key = format!("scruple_onchain_{owner_pk}");
        let ecash_stage_key = format!("scruple_ecash_restore_stage_{owner_pk}");
        let onchain_stage_key = format!("scruple_onchain_restore_stage_{owner_pk}");

        // Clean any leftover uncommitted staging blobs before beginning fresh staged restore.
        super::storage::cleanup_staged_restore_blobs(&owner_pk, &ecash_stage_key, &onchain_stage_key)
            .await;

        let prefs = SCRUPLE_WALLET.resolve().prefs().peek().clone();
        let transport = Arc::new(PlatformScrupleTransport);
        let storage = Arc::new(PlatformScrupleStorage);
        let prover = Arc::new(PlatformStarkProver);
        let clock = Arc::new(PlatformScrupleClock);

        // Build isolated staged engines so a mid-restore failure or session switch NEVER
        // corrupts or overwrites the live `.enc` / `.bak` vaults!
        let mut staged_ecash = ScrupleEcashEngine::open_from_mnemonic(
            &mnemonic,
            Network::Mainnet,
            ecash_stage_key.clone(),
            Arc::clone(&transport),
            Arc::clone(&storage),
            Arc::clone(&prover),
            Arc::clone(&clock),
        )
        .await
        .map_err(|e| format!("Failed to initialize staged eCash restore: {e}"))?;
        staged_ecash.set_allow_onion_http(allow_onion);
        if let Some(ref global_proxy) = prefs.default_cors_proxy_url {
            let _ = staged_ecash.set_default_cors_proxy(Some(global_proxy.clone()));
        }
        if !existing_unsent_tips.is_empty() {
            let _ = staged_ecash.migrate_legacy_unsent_tips(existing_unsent_tips).await;
        }
        if existing_scruplepay_connector.is_some() {
            let _ = staged_ecash
                .set_scruplepay_merchant_connector(existing_scruplepay_connector)
                .await;
        }

        let mut staged_onchain = ScrupleOnChainEngine::open_from_mnemonic(
            &mnemonic,
            Network::Mainnet,
            onchain_stage_key.clone(),
            Some(&prefs.electrum_url),
            Arc::clone(&transport),
            Arc::clone(&storage),
            Arc::clone(&clock),
        )
        .await
        .map_err(|e| format!("Failed to initialize staged L1 restore: {e}"))?;

        let stage_res: Result<(Vec<String>, Vec<String>), String> = async {
            ensure_session_current(session_gen, "full_wallet_restore")?;

            // Join every validated candidate federation into the staged eCash engine.
            for url in &validated_urls {
                ensure_session_current(session_gen, "full_wallet_restore")?;
                let effective_proxy = resolve_effective_cors_proxy_for_wasm(
                    None,
                    prefs.default_cors_proxy_url.as_deref(),
                );
                if let Err(e) = staged_ecash
                    .join_federation(std::slice::from_ref(url), effective_proxy)
                    .await
                {
                    report.mints_failed.push((url.clone(), e.to_string()));
                }
            }
            // Re-apply per-federation CORS proxies & soft cap.
            for (fid_hex, proxy_url) in existing_cors_proxies.into_iter().chain(prefs.cors_proxies.clone()) {
                if let Ok(fid) = parse_fed_id_hex(&fid_hex) {
                    let _ = staged_ecash
                        .set_federation_cors_proxy(&fid, Some(proxy_url))
                        .await;
                }
            }
            if let Some(cap) = existing_soft_cap {
                let fids: Vec<Hash32> = staged_ecash
                    .state()
                    .federations
                    .values()
                    .map(|f| f.info.federation_id)
                    .collect();
                for fid in fids {
                    let _ = staged_ecash.set_soft_balance_cap(&fid, cap).await;
                }
            }

            // Run padded gap-200 `/v1/restore` on every joined federation.
            update_operation_label("Scanning eCash mints from seed…");
            let fed_ids: Vec<(Hash32, String)> = staged_ecash
                .state()
                .federations
                .values()
                .map(|f| {
                    (
                        f.info.federation_id,
                        f.guardian_urls
                            .first()
                            .cloned()
                            .unwrap_or_else(|| hex::encode(f.info.federation_id)),
                    )
                })
                .collect();
            for (fed_id, label) in fed_ids {
                ensure_session_current(session_gen, "full_wallet_restore")?;
                match staged_ecash
                    .restore_federation(&fed_id, DEFAULT_RESTORE_GAP_LIMIT)
                    .await
                {
                    Ok(summary) => {
                        report.mints_scanned += 1;
                        report.ecash_notes_restored += summary.unspent_notes_restored;
                        report.ecash_grains_restored = report
                            .ecash_grains_restored
                            .saturating_add(summary.restored_balance_grains);
                    }
                    Err(e) => {
                        report.mints_failed.push((label, e.to_string()));
                    }
                }
            }

            // Re-assert monotonic NIP-78 HWMs on staged engines before persistence.
            let _ = staged_ecash
                .apply_counter_hwms(&prefs.ecash_counter_hwm, &prefs.mint_claim_counter_hwm)
                .await;

            // Rescan L1 Electrum UTXOs & history in staged engine.
            update_operation_label("Syncing Scruple L1 coins…");
            if let Err(e) = staged_onchain.sync().await {
                report
                    .warnings
                    .push(format!("L1 Electrum sync warning during restore: {e}"));
            }
            let _ = staged_onchain
                .apply_index_hwms(prefs.l1_next_receive_hwm, prefs.l1_next_change_hwm)
                .await;
            ensure_session_current(session_gen, "full_wallet_restore")?;

            // Force-persist both staged vaults and verify round-trip decrypt before promotion!
            let _ = staged_ecash.save().await;
            let _ = staged_onchain.save().await;
            let verify_ecash = ScrupleEcashEngine::open_from_mnemonic(
                &mnemonic,
                Network::Mainnet,
                ecash_stage_key.clone(),
                Arc::clone(&transport),
                Arc::clone(&storage),
                Arc::clone(&prover),
                Arc::clone(&clock),
            )
            .await
            .map_err(|e| format!("Staged eCash vault verification failed: {e}"))?;
            let verify_onchain = ScrupleOnChainEngine::open_from_mnemonic(
                &mnemonic,
                Network::Mainnet,
                onchain_stage_key.clone(),
                Some(&prefs.electrum_url),
                Arc::clone(&transport),
                Arc::clone(&storage),
                Arc::clone(&clock),
            )
            .await
            .map_err(|e| format!("Staged L1 vault verification failed: {e}"))?;

            let l1_bal = verify_onchain.balances();
            report.l1_utxos_found = verify_onchain.state().utxos.len();
            report.l1_spendable_grains = l1_bal.spendable_grains;
            let owned_sqisign_pks = verify_ecash.all_user_lock_pubkeys_hex();
            let joined_fed_ids: Vec<String> = verify_ecash
                .state()
                .federations
                .keys()
                .cloned()
                .collect();
            Ok((owned_sqisign_pks, joined_fed_ids))
        }
        .await;

        let (owned_sqisign_pks, joined_fed_ids) = match stage_res {
            Ok(v) => v,
            Err(e) => {
                super::storage::cleanup_staged_restore_blobs(
                    &owner_pk,
                    &ecash_stage_key,
                    &onchain_stage_key,
                )
                .await;
                return Err(e);
            }
        };

        // Atomic commit: serialize behind `SCRUPLE_ENGINES`, promote staged blobs into live
        // `.enc` (preserving pre-restore `.bak`), reload live engines, and sync signals.
        {
            let mut guard = SCRUPLE_ENGINES.lock().await;
            ensure_session_current(session_gen, "full_wallet_restore")?;
            super::storage::promote_staged_vault_blobs(
                &owner_pk,
                &ecash_live_key,
                &ecash_stage_key,
                &onchain_live_key,
                &onchain_stage_key,
            )
            .await?;

            if let Some(pair) = guard.as_mut().filter(|p| p.owner_pubkey == owner_pk) {
                pair.ecash
                    .reload_from_storage()
                    .await
                    .map_err(|e| format!("Failed to reload committed eCash vault: {e}"))?;
                pair.onchain
                    .reload_from_storage()
                    .await
                    .map_err(|e| format!("Failed to reload committed L1 vault: {e}"))?;
                pair.ecash.set_allow_onion_http(allow_onion);
                if let Some(ref global_proxy) = prefs.default_cors_proxy_url {
                    let _ = pair.ecash.set_default_cors_proxy(Some(global_proxy.clone()));
                }
                sync_signals_from_engines(pair);
            }
        }

        drop(_op);
        ensure_session_current(session_gen, "full_wallet_restore")?;

        // ── Post-Commit Non-Fatal Steps (warnings only; never fail an already-committed restore) ──
        // 1. Historical Nostr tip history sweep (`#p = me` + `authors = me`, zero untrusted mint auto-join).
        match super::tips::sweep_historical_tip_history(
            &owner_pk,
            &owned_sqisign_pks,
            &joined_fed_ids,
            remote_tip_cfg.as_ref(),
        )
        .await
        {
            Ok((hist_records, _seed_matched)) if !hist_records.is_empty() => {
                let mut guard = SCRUPLE_ENGINES.lock().await;
                if let Some(pair) = guard.as_mut().filter(|p| p.owner_pubkey == owner_pk) {
                    if let Err(e) = pair.ecash.merge_historical_tip_activity(hist_records).await {
                        report
                            .warnings
                            .push(format!("Could not merge historical tip activity: {e}"));
                    } else if auth_store::session_current(session_gen) {
                        sync_signals_from_engines(pair);
                    }
                }
            }
            Ok(_) => {}
            Err(e) => report
                .warnings
                .push(format!("Historical Nostr tip history sweep skipped: {e}")),
        }

        // 2. Claim any unclaimed incoming `kind:9322` Nostr tips across full history (ignoring cursor).
        match super::tips::fetch_and_claim_incoming_tips_with_options(true).await {
            Ok(claimed) => report.tips_recovered = claimed,
            Err(e) => report
                .warnings
                .push(format!("Incoming Nostr tip recovery warning: {e}")),
        }

        // 3. Run crash-safe `recover_pending()` on restored vaults.
        {
            let mut guard = SCRUPLE_ENGINES.lock().await;
            if let Some(pair) = guard.as_mut().filter(|p| p.owner_pubkey == owner_pk) {
                let rec = recover_ecash_with_block_tracking(pair, false).await;
                for err in rec.errors {
                    report
                        .warnings
                        .push(format!("Pending recovery warning: {err}"));
                }
                if auth_store::session_current(session_gen) {
                    sync_signals_from_engines(pair);
                }
            }
        }

        // 4. Re-publish `kind:10022` preserving previous SQIsign pubkey in `pubkey_prev` if enabled.
        if !joined_fed_ids.is_empty()
            && *crate::stores::nostr_client::HAS_SIGNER.peek()
            && let Err(e) = super::tips::publish_my_tip_config(None).await
        {
            report.warnings.push(format!(
                "Could not republish kind:10022 tip configuration yet: {e}"
            ));
        }

        ensure_session_current(session_gen, "full_wallet_restore")?;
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
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_bridge_withdraw", async move {
        let _op = acquire_operation("Proving STARK & bridging eCash -> L1…").await;
        ensure_session_current(session_gen, "bridge_withdraw_ecash_to_l1")?;
        clear_error_banners();
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "bridge_withdraw_ecash_to_l1")?;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        ensure_engines_fresh_before_mutation(pair).await?;
        let fed_id = resolve_target_fed_id(pair, fed_id_hex.as_deref())?;
        let ScrupleEnginePair {
            ecash, onchain, ..
        } = pair;
        let res = withdraw_ecash_to_l1(onchain, ecash, &fed_id, amount_grains, speed)
            .await
            .map_err(|e| record_scruple_error(&e))?;
        if auth_store::session_current(session_gen) {
            sync_signals_from_engines(pair);
        }
        Ok(res)
    })
    .await
}

/// Run padded SIP-0002 §3.6 `/v1/restore` recovery on a federation from the 24-word Funding Key.
pub async fn restore_ecash_federation(fed_id_hex: Option<&str>) -> Result<RestoreSummary, String> {
    let fed_id_hex = fed_id_hex.map(str::to_string);
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_restore_federation", async move {
        let _op = acquire_operation("Restoring eCash notes from seed…").await;
        ensure_session_current(session_gen, "restore_ecash_federation")?;
        clear_error_banners();
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "restore_ecash_federation")?;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        ensure_engines_fresh_before_mutation(pair).await?;
        let fed_id = resolve_target_fed_id(pair, fed_id_hex.as_deref())?;
        let summary = pair
            .ecash
            .restore_federation(&fed_id, DEFAULT_RESTORE_GAP_LIMIT)
            .await
            .map_err(|e| record_scruple_error(&e))?;
        if auth_store::session_current(session_gen) {
            sync_signals_from_engines(pair);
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
        let fed_id = parse_fed_id_hex(&fed_id_hex)?;
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "migrate_retired_ecash_notes")?;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        ensure_engines_fresh_before_mutation(pair).await?;
        let count = pair
            .ecash
            .migrate_retired_notes(&fed_id)
            .await
            .map_err(|e| record_scruple_error(&e))?;
        if auth_store::session_current(session_gen) {
            sync_signals_from_engines(pair);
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
) -> Result<Option<nostrblue_scruple::onchain::L1PaymentVerification>, String> {
    if min_amount_grains == 0 {
        return Err("Expected Scruple L1 payment amount must be greater than 0 grains".into());
    }
    let guard = SCRUPLE_ENGINES.lock().await;
    if let Some(pair) = guard.as_ref() {
        return pair
            .onchain
            .verify_payment_detailed_strict(
                txid,
                expected_address,
                min_amount_grains,
                true,
                min_timestamp_secs,
                excluded_txids,
            )
            .await
            .map_err(|e| e.to_string());
    }
    drop(guard);

    let trimmed_txid = txid.trim().to_ascii_lowercase();
    if excluded_txids
        .iter()
        .any(|seen| seen.trim().eq_ignore_ascii_case(&trimmed_txid))
    {
        return Err(format!(
            "Transaction {trimmed_txid} is already linked to another order or trade"
        ));
    }

    // Fallback stateless Electrum verification including genesis_hash pin,
    // fail-closed 0-conf DSProof check, anti-replay timestamp, and SPV Merkle + header check.
    let electrum_url = SCRUPLE_WALLET.resolve().prefs().peek().electrum_url.clone();
    let client = nostrblue_scruple::onchain::ElectrumClient::new(
        electrum_url,
        Some(Network::Mainnet),
        Arc::new(PlatformScrupleTransport),
    );
    let tip = client.get_chain_info().await.map_err(|e| e.to_string())?;
    let (expected_ver, expected_hash) =
        nostrblue_protocol::scruple_tips::parse_scruple_l1_address(expected_address)
            .map(|(_, v, h)| (v, h))?;
    let expected_hash_hex = hex::encode(expected_hash);

    let verbose_opt = client
        .get_transaction_verbose(&trimmed_txid)
        .await
        .map_err(|e| e.to_string())?;

    let (actual_txid, paid_grains, confirmed, confirmations, block_height, block_hash, tx_ts, double_spend_detected) =
        if let Some(vtx) = verbose_opt {
            let paid: u64 = vtx
                .outputs
                .iter()
                .filter(|o| {
                    (o.addr_version == 0 || o.addr_version == expected_ver)
                        && o.addr_hash.trim().eq_ignore_ascii_case(&expected_hash_hex)
                })
                .map(|o| o.amount)
                .sum();
            (
                trimmed_txid.clone(),
                paid,
                vtx.confirmations > 0,
                vtx.confirmations,
                vtx.block_height,
                vtx.block_hash,
                vtx.timestamp,
                vtx.double_spend_detected,
            )
        } else {
            let Some(raw_hex) = client
                .get_raw_transaction(&trimmed_txid)
                .await
                .map_err(|e| e.to_string())?
            else {
                return Ok(None);
            };
            let raw_bytes = hex::decode(raw_hex.trim()).map_err(|e| format!("invalid tx hex: {e}"))?;
            let tx = nostrblue_scruple::onchain::Transaction::from_bytes(&raw_bytes)?;
            let actual_txid = hex::encode(tx.txid());
            if !actual_txid.eq_ignore_ascii_case(&trimmed_txid) {
                return Err("fetched raw transaction txid does not match requested txid".into());
            }
            let paid_grains: u64 = tx
                .outputs
                .iter()
                .filter(|o| o.addr_version == expected_ver && o.addr_hash == expected_hash)
                .map(|o| o.amount)
                .sum();
            let hist = client
                .get_address_history(&[expected_hash_hex], 50, 0)
                .await
                .map_err(|e| format!("failed to fetch address history: {e}"))?;
            let entry = hist
                .iter()
                .find(|h| h.txid.eq_ignore_ascii_case(&actual_txid));
            let confirmed = entry.map(|h| h.confirmed).unwrap_or(false);
            let block_height = entry.and_then(|h| h.height).filter(|&bh| bh > 0);
            let tx_ts = entry.and_then(|h| h.timestamp).and_then(|t| i64::try_from(t).ok());
            let confirmations = if let Some(bh) = block_height {
                tip.height
                    .saturating_sub(bh)
                    .saturating_add(1)
                    .min(u64::from(u32::MAX)) as u32
            } else {
                0
            };
            // Fail CLOSED on 0-conf DSProof lookup error — never unwrap_or(false)!
            let double_spend_detected = if confirmed {
                false
            } else {
                let dsps = client
                    .get_double_spend_proofs()
                    .await
                    .map_err(|e| format!("failed to check 0-conf double-spend proofs: {e}"))?;
                dsps.iter().any(|d| {
                    d.original_txid.eq_ignore_ascii_case(&actual_txid)
                        || d.conflicting_txid
                            .as_deref()
                            .is_some_and(|c| c.eq_ignore_ascii_case(&actual_txid))
                })
            };
            (
                actual_txid,
                paid_grains,
                confirmed,
                confirmations,
                block_height,
                None,
                tx_ts,
                double_spend_detected,
            )
        };

    if let (Some(min_ts), Some(ts)) = (min_timestamp_secs, tx_ts)
        && min_ts > 0
        && ts > 0
        && ts < min_ts.saturating_sub(600)
    {
        return Err(format!(
            "Transaction {actual_txid} predates order creation timestamp (replay rejected)"
        ));
    }

    if paid_grains < min_amount_grains {
        return Ok(None);
    }

    let mut spv_merkle_verified = false;
    if confirmed && let Some(bh) = block_height {
        let proof = client
            .get_transaction_merkle(&actual_txid, bh)
            .await
            .map_err(|e| format!("SPV Merkle proof fetch failed: {e}"))?;
        let header = client
            .get_block_header(bh)
            .await
            .map_err(|e| format!("SPV block header fetch failed: {e}"))?;
        header
            .verify_integrity()
            .map_err(|e| format!("SPV block header integrity check failed: {e}"))?;
        if let Some(ref expected_bh) = block_hash
            && !expected_bh.trim().is_empty()
            && !header.hash.eq_ignore_ascii_case(expected_bh.trim())
        {
            return Err(format!("SPV header hash mismatch at height {bh}"));
        }
        if bh > 0 {
            let parent = client
                .get_block_header(bh - 1)
                .await
                .map_err(|e| format!("SPV parent header fetch failed: {e}"))?;
            parent
                .verify_integrity()
                .map_err(|e| format!("SPV parent header integrity check failed: {e}"))?;
            if !header.prev_hash.eq_ignore_ascii_case(parent.hash.trim()) {
                return Err(format!(
                    "SPV header chain linkage broken between heights {} and {bh}",
                    bh - 1
                ));
            }
        }
        if !nostrblue_scruple::onchain::verify_tx_merkle_inclusion(
            &actual_txid,
            &proof,
            &header.merkle_root,
        ) {
            return Err(format!(
                "SPV dual-root Merkle inclusion proof failed for tx {actual_txid} at height {bh}"
            ));
        }
        spv_merkle_verified = true;
    }

    Ok(Some(nostrblue_scruple::onchain::L1PaymentVerification {
        txid: actual_txid,
        paid_grains,
        confirmed,
        confirmations,
        block_height,
        double_spend_detected,
        spv_merkle_verified,
    }))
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
    let address = address.to_string();
    let label = label.to_string();
    let session_gen = auth_store::session_generation();
    let _op = acquire_operation("Saving address label…").await;
    ensure_session_current(session_gen, "set_l1_address_label")?;
    let mut guard = SCRUPLE_ENGINES.lock().await;
    ensure_session_current(session_gen, "set_l1_address_label")?;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    ensure_engines_fresh_before_mutation(pair).await?;
    pair.onchain
        .set_address_label(&address, &label)
        .await
        .map_err(|e| e.to_string())?;
    if auth_store::session_current(session_gen) {
        sync_signals_from_engines(pair);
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
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "import_multisig_vault_backup")?;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        ensure_engines_fresh_before_mutation(pair).await?;
        let vault = pair
            .onchain
            .import_multisig_vault_backup(&json)
            .await
            .map_err(|e| e.to_string())?;
        let _ = pair.onchain.sync_multisig_vault(&vault.id).await;
        if auth_store::session_current(session_gen) {
            sync_signals_from_engines(pair);
        }
        Ok(vault.id)
    })
    .await
}

/// Export a self-verifying zero-secret `.scruple-vault.json` backup for `vault_id`.
pub async fn export_multisig_vault_backup(vault_id: &str) -> Result<String, String> {
    let guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_ref()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    pair.onchain
        .export_multisig_vault_backup(vault_id)
        .map_err(|e| e.to_string())
}

/// Remove a saved watch-only / cosigner multisig vault from local state.
pub async fn remove_multisig_vault(vault_id: &str) -> Result<bool, String> {
    let vault_id = vault_id.to_string();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_remove_multisig_vault", async move {
        let _op = acquire_operation("Removing multisig vault…").await;
        ensure_session_current(session_gen, "remove_multisig_vault")?;
        let mut guard = SCRUPLE_ENGINES.lock().await;
        ensure_session_current(session_gen, "remove_multisig_vault")?;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        ensure_engines_fresh_before_mutation(pair).await?;
        let removed = pair
            .onchain
            .remove_multisig_vault(&vault_id)
            .await
            .map_err(|e| e.to_string())?;
        if auth_store::session_current(session_gen) {
            sync_signals_from_engines(pair);
        }
        Ok(removed)
    })
    .await
}

/// Refresh watch-only balance & UTXOs for a saved multisig vault via `scruple-electrum`.
pub async fn refresh_multisig_vault_balance(vault_id: &str) -> Result<(u64, usize), String> {
    let vault_id = vault_id.to_string();
    let session_gen = auth_store::session_generation();
    let _op = acquire_operation("Syncing multisig vault balance…").await;
    ensure_session_current(session_gen, "refresh_multisig_vault_balance")?;
    let mut guard = SCRUPLE_ENGINES.lock().await;
    ensure_session_current(session_gen, "refresh_multisig_vault_balance")?;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    let (bal, utxos) = pair
        .onchain
        .sync_multisig_vault(&vault_id)
        .await
        .map_err(|e| e.to_string())?;
    if auth_store::session_current(session_gen) {
        sync_signals_from_engines(pair);
    }
    Ok((bal, utxos.len()))
}

/// Propose an unsigned `PartialTx` JSON spending from `vault_id`.
pub async fn propose_multisig_partial_tx(
    vault_id: &str,
    to_address: &str,
    amount_grains: u64,
    fee_rate: Option<u64>,
) -> Result<(String, nostrblue_scruple::onchain::PartialTxInspection), String> {
    let mut guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    pair.onchain
        .propose_multisig_partial_tx(vault_id, to_address, amount_grains, fee_rate)
        .await
        .map_err(|e| e.to_string())
}

/// Inspect an offline `PartialTx` JSON strictly against trusted locally saved vaults.
pub async fn inspect_multisig_partial_tx(
    json: &str,
) -> Result<nostrblue_scruple::onchain::PartialTxInspection, String> {
    let guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_ref()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    pair.onchain
        .inspect_partial_tx(json)
        .map_err(|e| e.to_string())
}

/// Offline-sign a `PartialTx` JSON with this wallet's matching SQIsign key(s).
pub async fn sign_multisig_partial_tx(
    json: &str,
) -> Result<(String, usize, nostrblue_scruple::onchain::PartialTxInspection), String> {
    let json = json.to_string();
    let session_gen = auth_store::session_generation();
    run_detached_wallet_op("scruple_sign_partial_tx", async move {
        let _op = acquire_operation("Signing multisig PartialTx (SQIsign)…").await;
        ensure_session_current(session_gen, "sign_multisig_partial_tx")?;
        let guard = SCRUPLE_ENGINES.lock().await;
        let pair = guard
            .as_ref()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        pair.onchain
            .sign_partial_tx(&json)
            .map_err(|e| e.to_string())
    })
    .await
}

/// Merge cosigner signatures from `other_json` into `base_json`.
pub async fn merge_multisig_partial_txs(
    base_json: &str,
    other_json: &str,
) -> Result<(String, usize, nostrblue_scruple::onchain::PartialTxInspection), String> {
    let guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_ref()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    pair.onchain
        .merge_partial_txs(base_json, other_json)
        .map_err(|e| e.to_string())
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
        let guard = SCRUPLE_ENGINES.lock().await;
        let pair = guard
            .as_ref()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        pair.onchain
            .finalize_and_broadcast_partial_tx(&json, fast_fluff)
            .await
            .map_err(|e| e.to_string())
    })
    .await
}

#[cfg(test)]
mod pr0c_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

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
        remote.ecash_counter_hwm.insert("aa:0".into(), 10); // stale lower
        remote.ecash_counter_hwm.insert("bb:0".into(), 23); // newer higher
        remote.ecash_counter_hwm.insert("cc:1".into(), 3); // remote only
        remote.mint_claim_counter_hwm.insert("aa".into(), 2);
        remote.mint_claim_counter_hwm.insert("bb".into(), 11);
        remote.l1_next_receive_hwm = 10; // stale lower
        remote.l1_next_change_hwm = 15; // newer higher
        remote.prev_tip_pks = vec!["bbbb".into(), "AAAA".into()];
        // Malicious/invalid URLs must be rejected by merge.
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
        // Simulating a session generation mismatch (account switch / logout mid-flight)
        // must reject before mutating SCRUPLE_ENGINES or SCRUPLE_WALLET.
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
            let _rt_guard = dioxus_core::RuntimeGuard::new(vdom.runtime());

            let (gate_tx, gate_rx) = tokio::sync::oneshot::channel::<()>();
            let outer = Box::pin(run_detached_wallet_op("test_detached_op", async move {
                let _ = gate_rx.await;
                completed_inner.store(true, Ordering::SeqCst);
                Ok::<(), String>(())
            }));

            // Poll outer once to spawn the detached root task, then DROP the caller's future
            // (simulating closing ZapModal or navigating away mid-operation).
            let mut outer = outer;
            let waker = futures::task::noop_waker();
            let mut cx = std::task::Context::from_waker(&waker);
            assert!(outer.as_mut().poll(&mut cx).is_pending());
            drop(outer);

            // Release the gate and drive the VirtualDom scheduler; the detached task MUST complete.
            let _ = gate_tx.send(());
            for _ in 0..50 {
                vdom.process_events();
                vdom.render_immediate(&mut dioxus_core::NoOpMutations);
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
        nostrblue_scruple::TokenV1 {
            version: 1,
            suite_id: 1,
            fed_id,
            gateway_url: "https://mint.example.com".to_string(),
            memo: String::new(),
            notes: notes
                .iter()
                .map(|&(tree_id, leaf_index, amount, secret)| nostrblue_scruple::CompactNote {
                    tree_id,
                    leaf_index,
                    amount,
                    secret,
                    lock_desc: None,
                })
                .collect(),
        }
        .encode_string()
        .unwrap()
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
        assert!(dup_err.contains("duplicate"), "unexpected error: {dup_err}");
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
}
