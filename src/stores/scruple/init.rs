//! Scruple dual-layer wallet lifecycle, engine holder, and high-level actions
//! (SIP-0002 eCash + L1 On-Chain HD/Electrum + Bridge).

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
    pending_mint_quotes.sort_by_key(|a| std::cmp::Reverse(a.created_at));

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
    pending_melts.sort_by_key(|a| std::cmp::Reverse(a.created_at));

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
    outgoing_tokens.sort_by_key(|a| std::cmp::Reverse(a.created_at));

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
        .cloned()
        .collect();
    let l1_dsproofs = pair.onchain.state().dsproofs.clone();
    let l1_net_dsproof_count = pair.onchain.state().network_dsproof_count;
    let l1_fee_presets = pair.onchain.state().fee_presets;
    let l1_utxo_labels = pair.onchain.state().utxo_labels.clone();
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
    store.l1_chain_height().set(l1_height);
    store.l1_history().set(l1_history);
    store.tip_sqisign_pk().set(Some(tip_pk));
    store.last_sync_secs().set(last_sync);
    store.status().set(ScrupleWalletStatus::Ready);
}

/// Recover pending eCash ops while respecting `BlockedMintQuoteTracker` (`HTTP 401 / code 1007`
/// & legacy unbound quotes) and active-watch windows (`active_only = true` in periodic background ticks).
pub(crate) async fn recover_ecash_with_block_tracking(
    pair: &mut ScrupleEnginePair,
    active_only: bool,
) -> RecoverySummary {
    let mut summary = RecoverySummary::default();
    let now_secs = crate::platform::timestamp::now_secs();
    let mut blocked_tracker = BlockedMintQuoteTracker::load(&pair.owner_pubkey);
    let paid_tracker = PaidDepositTracker::load(&pair.owner_pubkey);
    let mut blocked_dirty = false;

    // 1. Resume pending sends.
    let send_ids: Vec<String> = pair.ecash.state().pending_sends.keys().cloned().collect();
    for req_id in send_ids {
        match pair.ecash.resume_pending_send(&req_id).await {
            Ok(res) => summary.recovered_sends.push(res),
            Err(e) => summary.errors.push(format!("send {req_id}: {e}")),
        }
    }

    // 2. Poll & claim pending mint quotes (skipping terminal owner-auth blocked quotes,
    // and skipping passive expired quotes during fast 15s ticks).
    let mint_items: Vec<(Hash32, String, MintQuote, bool)> = pair
        .ecash
        .state()
        .pending_mint_quotes
        .values()
        .map(|pq| {
            (
                pq.fed_id,
                pq.quote.quote_id.clone(),
                pq.quote.clone(),
                pq.allocated_counter.is_some(),
            )
        })
        .collect();
    for (fed_id, qid, cached_quote, had_allocated_counter) in mint_items {
        let is_blocked = blocked_tracker.is_blocked(&qid);
        let is_locally_paid = paid_tracker
            .existing_txid(&qid, &cached_quote.address)
            .is_some();
        if is_blocked {
            continue;
        }
        if active_only
            && !is_mint_quote_actively_watchable(&cached_quote, now_secs, is_locally_paid, false)
        {
            continue;
        }
        match pair.ecash.poll_mint_quote(&fed_id, &qid).await {
            Ok(q) if q.state == MintQuoteState::Paid => {
                match pair.ecash.claim_mint_quote(&fed_id, &qid).await {
                    Ok(_) => summary.recovered_mints.push(qid),
                    Err(e) => {
                        if blocked_tracker.record_if_terminal(
                            &qid,
                            &hex::encode(fed_id),
                            &e,
                            now_secs,
                        ) {
                            blocked_dirty = true;
                        }
                        summary.errors.push(format!("mint {qid}: {e}"));
                    }
                }
            }
            Ok(q) if q.state == MintQuoteState::Issued => {
                if had_allocated_counter {
                    match pair.ecash.claim_mint_quote(&fed_id, &qid).await {
                        Ok(_) => summary.recovered_mints.push(qid),
                        Err(e) => {
                            if blocked_tracker.record_if_terminal(
                                &qid,
                                &hex::encode(fed_id),
                                &e,
                                now_secs,
                            ) {
                                blocked_dirty = true;
                            }
                            summary.errors.push(format!("mint reissue {qid}: {e}"));
                        }
                    }
                } else {
                    let _ = pair.ecash.dismiss_pending_mint_quote(&qid).await;
                }
            }
            Ok(q) if q.state == MintQuoteState::Expired => {
                if q.monitor_until_unix == 0 || now_secs > q.monitor_until_unix {
                    let _ = pair.ecash.dismiss_pending_mint_quote(&qid).await;
                }
            }
            Ok(q) if q.state == MintQuoteState::DoubleSpendDetected => {
                let _ = pair.ecash.dismiss_pending_mint_quote(&qid).await;
            }
            Ok(_) => {}
            Err(e) => summary.errors.push(format!("mint poll {qid}: {e}")),
        }
    }

    // 3. Pending receives & pending melts via engine recover_pending on non-mint work.
    let rx_items: Vec<(String, String)> = pair
        .ecash
        .state()
        .pending_receives
        .iter()
        .filter(|(_, r)| !r.token_str.is_empty())
        .map(|(k, r)| (k.clone(), r.token_str.clone()))
        .collect();
    for (key, tok) in rx_items {
        match pair.ecash.receive_token(&tok).await {
            Ok((note, _)) => summary.recovered_receives.push(note.id),
            Err(e) => summary.errors.push(format!("receive {key}: {e}")),
        }
    }

    let melt_items: Vec<(Hash32, String, bool)> = pair
        .ecash
        .state()
        .pending_melts
        .values()
        .map(|m| (m.fed_id, m.quote_id.clone(), m.submitted))
        .collect();
    for (fed_id, qid, submitted) in melt_items {
        if !submitted
            && let Err(e) = pair.ecash.execute_pending_melt(&qid).await
        {
            summary.errors.push(format!("melt submit {qid}: {e}"));
            continue;
        }
        match pair.ecash.poll_melt(&fed_id, &qid).await {
            Ok(q)
                if matches!(
                    q.state,
                    nostrblue_scruple::MeltState::Confirmed
                        | nostrblue_scruple::MeltState::Refunded
                        | nostrblue_scruple::MeltState::Expired
                ) =>
            {
                summary.recovered_melts.push(qid);
            }
            Ok(_) => {}
            Err(e) => summary.errors.push(format!("melt poll {qid}: {e}")),
        }
    }

    if blocked_dirty {
        blocked_tracker.save(&pair.owner_pubkey);
    }
    let _ = pair.ecash.save().await;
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

    // Auto-join default mainnet federation ("The Nostr Mint") on first initialization
    // unless the user previously dismissed it (non-fatal if offline/CORS-blocked).
    if ecash.state().federations.is_empty() && !prefs.default_mint_dismissed {
        let default_proxy = prefs.cors_proxies.get("default").cloned();
        if let Err(e) = ecash
            .join_federation(&[DEFAULT_FEDERATION_URL.to_string()], default_proxy)
            .await
        {
            log::warn!("Scruple default federation join deferred: {e}");
            let _ = record_scruple_error(&e);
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
    // Run crash-safe write-ahead recovery with terminal owner-auth block tracking (non-fatal).
    let recovery = recover_ecash_with_block_tracking(&mut pair, false).await;
    if !recovery.errors.is_empty() {
        log::warn!("Scruple pending recovery warnings: {:?}", recovery.errors);
    }
    sync_signals_from_engines(&mut pair);

    let owner_pk_for_post = pair.owner_pubkey.clone();
    super::verifier::load_persisted_verified_commitments(&owner_pk_for_post);
    super::tips::load_unsent_tips_into_store(&owner_pk_for_post);

    {
        let mut guard = SCRUPLE_ENGINES.lock().await;
        *guard = Some(pair);
    }

    // Start background pending-quote / Electrum / incoming-tip monitors.
    super::monitors::ensure_background_monitors_started();

    // Hydrate our own `kind:10022` tip config and attach live `kind:9322` subscription
    // without blocking wallet startup.
    crate::platform::spawn::spawn_forever_catch_unwind(
        "scruple_post_init_tips",
        async move {
            super::tips::hydrate_my_tip_config_and_start_live_sub(owner_pk_for_post).await;
        },
    );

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
    let summary = recover_ecash_with_block_tracking(pair, false).await;
    sync_signals_from_engines(pair);
    drop(guard);
    // Release WALLET_OP_LOCK before fetching & claiming incoming tips so tip claiming
    // cannot deadlock on the non-reentrant operation gate.
    drop(_op);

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
    let allow_onion = crate::platform::http::is_proxy_active();
    let canonical = nostrblue_scruple::ecash::validate_untrusted_gateway_url(
        gateway_url,
        nostrblue_scruple::ecash::GatewayUrlPolicy::strict_mainnet(allow_onion),
    )
    .map_err(|e| record_scruple_error(&e))?;
    super::transport::verify_untrusted_gateway_dns(&canonical).await?;

    let _op = acquire_operation("Joining federation…").await;
    clear_error_banners();
    let mut guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;

    let rec = pair
        .ecash
        .join_federation(
            std::slice::from_ref(&canonical),
            cors_proxy_url.map(str::to_string),
        )
        .await
        .map_err(|e| record_scruple_error(&e))?;
    let fed_hex = hex::encode(rec.federation_id);
    sync_signals_from_engines(pair);
    drop(guard);

    let is_default = canonical.eq_ignore_ascii_case(DEFAULT_FEDERATION_URL);
    let proxy_owned = cors_proxy_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if is_default || proxy_owned.is_some() {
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
}

/// Remove a zero-balance federation from the wallet.
pub async fn remove_federation(fed_id_hex: &str) -> Result<(), String> {
    let _op = acquire_operation("Removing federation…").await;
    let fed_id = parse_fed_id_hex(fed_id_hex)?;
    let mut guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;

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
    sync_signals_from_engines(pair);
    drop(guard);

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
    Ok(())
}

/// Update soft balance cap for one joined federation.
pub async fn set_soft_balance_cap(fed_id_hex: &str, cap_grains: u64) -> Result<(), String> {
    let _op = acquire_operation("Saving balance limit…").await;
    let fed_id = parse_fed_id_hex(fed_id_hex)?;
    let mut guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    pair.ecash
        .set_soft_balance_cap(&fed_id, cap_grains)
        .await
        .map_err(|e| record_scruple_error(&e))?;
    sync_signals_from_engines(pair);
    Ok(())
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
    super::electrum_ws::start_electrum_ws();
    Ok(())
}

/// Set or clear a human-readable label on an individual L1 UTXO outpoint.
pub async fn set_utxo_label(op_key: &str, label: &str) -> Result<(), String> {
    let _op = acquire_operation("Updating UTXO label…").await;
    let mut guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    pair.onchain
        .set_utxo_label(op_key, label)
        .await
        .map_err(|e| record_scruple_error(&e))?;
    sync_signals_from_engines(pair);
    Ok(())
}

/// Clear a stale/evicted pending outgoing L1 transaction locally and unlock its UTXOs.
pub async fn clear_stale_l1_pending(txid: &str) -> Result<bool, String> {
    let _op = acquire_operation("Clearing stale pending transaction…").await;
    let mut guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    let removed = pair
        .onchain
        .clear_stale_pending(txid)
        .await
        .map_err(|e| record_scruple_error(&e))?;
    if removed {
        let mut paid = PaidDepositTracker::load(&pair.owner_pubkey);
        paid.clear_for_txid(txid);
        paid.save(&pair.owner_pubkey);
    }
    sync_signals_from_engines(pair);
    Ok(removed)
}

/// Send Scruple L1 with explicit `fast_fluff` instant-0-conf option.
pub async fn send_l1_with_options(
    recipient_address: &str,
    amount_grains: u64,
    fee_rate_override: Option<u64>,
    fast_fluff: bool,
) -> Result<OnChainSendResult, String> {
    let _op = acquire_operation("Signing & broadcasting L1 transaction…").await;
    clear_error_banners();
    let mut guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    let res = pair
        .onchain
        .send_with_options(recipient_address, amount_grains, fee_rate_override, fast_fluff)
        .await
        .map_err(|e| record_scruple_error(&e))?;
    sync_signals_from_engines(pair);
    Ok(res)
}

/// Multi-recipient Scruple L1 batch send (up to 64 outputs).
pub async fn send_l1_batch(
    recipients: &[(String, u64)],
    fee_rate_override: Option<u64>,
    fast_fluff: bool,
) -> Result<OnChainSendResult, String> {
    let _op = acquire_operation("Signing & broadcasting batch L1 transaction…").await;
    clear_error_banners();
    let mut guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    let res = pair
        .onchain
        .send_batch(recipients, fee_rate_override, fast_fluff)
        .await
        .map_err(|e| record_scruple_error(&e))?;
    sync_signals_from_engines(pair);
    Ok(res)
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
    let mut paid_tracker = PaidDepositTracker::load(&pair.owner_pubkey);
    paid_tracker.record_paid(&res.quote_id, &res.vault_address, &res.l1_send.txid);
    paid_tracker.save(&pair.owner_pubkey);
    sync_signals_from_engines(pair);
    Ok(res)
}

/// Pay an existing pending mint quote from the internal Scruple L1 Saving wallet,
/// strictly guarded by `PaidDepositTracker` against accidental double-deposits.
pub async fn pay_mint_quote_from_l1(
    quote_id: &str,
    fee_rate_override: Option<u64>,
) -> Result<OnChainSendResult, String> {
    let _op = acquire_operation("Funding deposit from L1…").await;
    clear_error_banners();
    let mut guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    let pq = pair
        .ecash
        .state()
        .pending_mint_quotes
        .get(quote_id)
        .cloned()
        .ok_or_else(|| format!("Unknown deposit quote {quote_id}"))?;
    let mut paid_tracker = PaidDepositTracker::load(&pair.owner_pubkey);
    if let Some(existing_tx) = paid_tracker.existing_txid(quote_id, &pq.quote.address) {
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
    paid_tracker.record_paid(quote_id, &pq.quote.address, &res.txid);
    paid_tracker.save(&pair.owner_pubkey);
    sync_signals_from_engines(pair);
    Ok(res)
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
    let _op = acquire_operation("Consolidating eCash notes…").await;
    clear_error_banners();
    let mut guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    let fed_id = resolve_target_fed_id(pair, fed_id_hex)?;
    let swaps = pair
        .ecash
        .consolidate_notes(&fed_id)
        .await
        .map_err(|e| record_scruple_error(&e))?;
    sync_signals_from_engines(pair);
    Ok(swaps)
}

/// 1-click cancel & reclaim an unclaimed outgoing bearer `scashA...` token back to Spending.
pub async fn reclaim_outgoing_token(outgoing_id: &str) -> Result<EcashNote, String> {
    let _op = acquire_operation("Proving STARK & reclaiming token…").await;
    clear_error_banners();
    let mut guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    let res = pair.ecash.reclaim_outgoing(outgoing_id).await;
    sync_signals_from_engines(pair);
    res.map(|(note, _)| note)
        .map_err(|e| record_scruple_error(&e))
}

/// Reclaim an expired P2PK-locked token using `P2pkWitness::Refund` after locktime elapses.
pub async fn reclaim_expired_p2pk_token(raw_token: &str) -> Result<EcashNote, String> {
    let _op = acquire_operation("Proving STARK & reclaiming expired P2PK…").await;
    clear_error_banners();
    let mut guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    let (note, _) = pair
        .ecash
        .reclaim_expired_p2pk(raw_token)
        .await
        .map_err(|e| record_scruple_error(&e))?;
    sync_signals_from_engines(pair);
    Ok(note)
}

/// Rotate the wallet's deterministic SQIsign tip-receiving lock key while preserving all
/// previous keys in `pubkey_prev` so in-flight tips remain spendable, then republish `kind:10022`.
pub async fn rotate_tip_lock_key() -> Result<String, String> {
    let _op = acquire_operation("Rotating SQIsign tip key…").await;
    clear_error_banners();
    let (new_pk, prev_pks) = {
        let mut guard = SCRUPLE_ENGINES.lock().await;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
        let rotated = pair
            .ecash
            .rotate_tip_lock_key()
            .await
            .map_err(|e| record_scruple_error(&e))?;
        sync_signals_from_engines(pair);
        rotated
    };
    let prev_clone = prev_pks.clone();
    update_scruple_prefs(move |prefs| {
        for pk in prev_clone {
            if !prefs.prev_tip_pks.iter().any(|p| p.eq_ignore_ascii_case(&pk)) {
                prefs.prev_tip_pks.push(pk);
            }
        }
    });
    drop(_op);

    if SCRUPLE_WALLET.resolve().prefs().peek().tips_enabled {
        let _ = super::tips::publish_my_tip_config(None).await;
    }
    Ok(new_pk)
}

/// Manually poll a single pending L1 -> eCash deposit quote.
pub async fn poll_mint_quote_now(fed_id_hex: &str, quote_id: &str) -> Result<MintQuote, String> {
    let _op = acquire_operation("Checking deposit status…").await;
    let fed_id = parse_fed_id_hex(fed_id_hex)?;
    let mut guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    let quote = pair
        .ecash
        .poll_mint_quote(&fed_id, quote_id)
        .await
        .map_err(|e| record_scruple_error(&e))?;
    sync_signals_from_engines(pair);
    Ok(quote)
}

/// Manually claim a paid L1 -> eCash deposit quote (clears/re-evaluates owner-auth block state).
pub async fn claim_mint_quote_now(fed_id_hex: &str, quote_id: &str) -> Result<EcashNote, String> {
    let _op = acquire_operation("Claiming eCash deposit…").await;
    clear_error_banners();
    let fed_id = parse_fed_id_hex(fed_id_hex)?;
    let mut guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    let now_secs = crate::platform::timestamp::now_secs();
    let mut blocked = BlockedMintQuoteTracker::load(&pair.owner_pubkey);
    match pair.ecash.claim_mint_quote(&fed_id, quote_id).await {
        Ok((note, _)) => {
            blocked.remove(quote_id);
            blocked.save(&pair.owner_pubkey);
            sync_signals_from_engines(pair);
            Ok(note)
        }
        Err(e) => {
            if blocked.record_if_terminal(quote_id, fed_id_hex, &e, now_secs) {
                blocked.save(&pair.owner_pubkey);
            }
            sync_signals_from_engines(pair);
            Err(record_scruple_error(&e))
        }
    }
}

/// Dismiss an unfunded `Unpaid` deposit quote cleanly.
pub async fn dismiss_unpaid_mint_quote(quote_id: &str) -> Result<(), String> {
    let _op = acquire_operation("Dismissing unpaid deposit quote…").await;
    let mut guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    let Some(pq) = pair.ecash.state().pending_mint_quotes.get(quote_id).cloned() else {
        return Ok(());
    };
    let mut paid_tracker = PaidDepositTracker::load(&pair.owner_pubkey);
    if pq.quote.state != MintQuoteState::Unpaid
        || paid_tracker
            .existing_txid(quote_id, &pq.quote.address)
            .is_some()
    {
        return Err(
            "Cannot dismiss a funded deposit quote; use Abandon Orphaned Deposit if unrecoverable."
                .to_string(),
        );
    }
    paid_tracker.dismiss_unpaid(quote_id);
    paid_tracker.save(&pair.owner_pubkey);
    let _ = pair.ecash.dismiss_pending_mint_quote(quote_id).await;
    sync_signals_from_engines(pair);
    Ok(())
}

/// Permanently remove an unrecoverable/orphaned pending deposit quote after explicit confirmation.
pub async fn abandon_orphaned_deposit(quote_id: &str) -> Result<(), String> {
    let _op = acquire_operation("Removing orphaned deposit quote…").await;
    let mut guard = SCRUPLE_ENGINES.lock().await;
    let pair = guard
        .as_mut()
        .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;
    let mut blocked = BlockedMintQuoteTracker::load(&pair.owner_pubkey);
    blocked.remove(quote_id);
    blocked.save(&pair.owner_pubkey);
    let _ = pair.ecash.dismiss_pending_mint_quote(quote_id).await;
    sync_signals_from_engines(pair);
    Ok(())
}

/// Run a full 24-word Scruple wallet restore across discovered mints (`kind:10022`, default
/// mainnet mint, already-joined mints, plus `extra_mint_urls`), L1 Electrum, and incoming tips.
pub async fn full_wallet_restore(
    extra_mint_urls: Vec<String>,
) -> Result<ScrupleRestoreReport, String> {
    let _op = acquire_operation("Restoring Scruple wallet from 24-word key…").await;
    clear_error_banners();

    let owner_pk = active_pubkey_hex()
        .ok_or_else(|| "Sign in before restoring your Scruple wallet".to_string())?;

    // Discover mint URLs from user's own `kind:10022` config before taking the engine lock.
    let mut candidate_urls: Vec<String> = Vec::new();
    if let Ok(Some(cfg)) = super::tips::fetch_tip_config(&owner_pk, true).await {
        for m in cfg.mints {
            candidate_urls.push(m.gateway_url);
        }
    }
    candidate_urls.push(DEFAULT_FEDERATION_URL.to_string());
    candidate_urls.extend(extra_mint_urls);

    let allow_onion = crate::platform::http::is_proxy_active();
    let mut validated_urls: Vec<String> = Vec::new();
    let mut seen_urls: BTreeSet<String> = BTreeSet::new();
    let mut mints_failed: Vec<(String, String)> = Vec::new();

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
                if seen_urls.insert(canon.clone()) {
                    if let Err(e) = super::transport::verify_untrusted_gateway_dns(&canon).await {
                        mints_failed.push((canon, e));
                    } else {
                        validated_urls.push(canon);
                    }
                }
            }
            Err(e) => mints_failed.push((trimmed.to_string(), e.to_string())),
        }
    }

    let mut report = ScrupleRestoreReport {
        completed_at: crate::platform::timestamp::now_secs(),
        mints_scanned: 0,
        mints_failed,
        ecash_notes_restored: 0,
        ecash_grains_restored: 0,
        l1_utxos_found: 0,
        l1_spendable_grains: 0,
        tips_recovered: 0,
    };

    {
        let mut guard = SCRUPLE_ENGINES.lock().await;
        let pair = guard
            .as_mut()
            .ok_or_else(|| "Scruple wallet is not initialized".to_string())?;

        // Join any candidate mints not already present.
        let existing_urls: BTreeSet<String> = pair
            .ecash
            .state()
            .federations
            .values()
            .flat_map(|f| f.guardian_urls.iter().cloned())
            .collect();
        for url in validated_urls {
            if existing_urls.contains(&url) {
                continue;
            }
            if let Err(e) = pair.ecash.join_federation(std::slice::from_ref(&url), None).await {
                report.mints_failed.push((url, e.to_string()));
            }
        }

        // Run padded gap-200 `/v1/restore` on every joined federation.
        update_operation_label("Scanning eCash mints from seed…");
        let fed_ids: Vec<(Hash32, String)> = pair
            .ecash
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
            match pair
                .ecash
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

        // Rescan L1 Electrum UTXOs & history.
        update_operation_label("Syncing Scruple L1 coins…");
        let _ = pair.onchain.sync().await;
        let l1_bal = pair.onchain.balances();
        report.l1_utxos_found = pair.onchain.state().utxos.len();
        report.l1_spendable_grains = l1_bal.spendable_grains;
        sync_signals_from_engines(pair);
    }

    drop(_op);

    // Recover and claim any unclaimed incoming `kind:9322` Nostr tips.
    if let Ok(claimed) = super::tips::fetch_and_claim_incoming_tips().await {
        report.tips_recovered = claimed;
    }

    SCRUPLE_WALLET
        .resolve()
        .restore_report()
        .set(Some(report.clone()));
    Ok(report)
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
        .restore_federation(&fed_id, DEFAULT_RESTORE_GAP_LIMIT)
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

/// Verify on-chain via `scruple-electrum` with full DSProof / confirmation / optional SPV
/// detail (used by Marketplace merchants verifying Kind-17 L1 receipts).
#[cfg(feature = "marketplace")]
pub async fn verify_l1_payment_detailed(
    txid: &str,
    expected_address: &str,
    min_amount_grains: u64,
) -> Result<Option<nostrblue_scruple::onchain::L1PaymentVerification>, String> {
    if min_amount_grains == 0 {
        return Err("Expected Scruple L1 payment amount must be greater than 0 grains".into());
    }
    let guard = SCRUPLE_ENGINES.lock().await;
    if let Some(pair) = guard.as_ref() {
        return pair
            .onchain
            .verify_payment_detailed(txid, expected_address, min_amount_grains, false)
            .await
            .map_err(|e| e.to_string());
    }
    drop(guard);

    // Fallback stateless Electrum verification including 0-conf DSProof fail-closed check.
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
    let paid_grains: u64 = tx
        .outputs
        .iter()
        .filter(|o| o.addr_version == expected_ver && o.addr_hash == expected_hash)
        .map(|o| o.amount)
        .sum();
    if paid_grains < min_amount_grains {
        return Ok(None);
    }
    let hist = client
        .get_address_history(&[hex::encode(expected_hash)], 50, 0)
        .await
        .unwrap_or_default();
    let entry = hist
        .iter()
        .find(|h| h.txid.eq_ignore_ascii_case(&actual_txid));
    let confirmed = entry.map(|h| h.confirmed).unwrap_or(false);
    let block_height = entry.and_then(|h| h.height).filter(|&bh| bh > 0);
    let confirmations = if let Some(bh) = block_height {
        client
            .get_chain_info()
            .await
            .ok()
            .map(|tip| tip.height.saturating_sub(bh).saturating_add(1))
            .unwrap_or(1)
            .min(u64::from(u32::MAX)) as u32
    } else {
        0
    };
    let double_spend_detected = if confirmed {
        false
    } else {
        client
            .get_double_spend_proofs()
            .await
            .map(|dsps| {
                dsps.iter().any(|d| {
                    d.original_txid.eq_ignore_ascii_case(&actual_txid)
                        || d.conflicting_txid
                            .as_deref()
                            .is_some_and(|c| c.eq_ignore_ascii_case(&actual_txid))
                })
            })
            .unwrap_or(false)
    };
    Ok(Some(nostrblue_scruple::onchain::L1PaymentVerification {
        txid: actual_txid,
        paid_grains,
        confirmed,
        confirmations,
        block_height,
        double_spend_detected,
        spv_merkle_verified: false,
    }))
}

/// Verify on-chain via `scruple-electrum` that `txid` pays at least `min_amount_grains`
/// to `expected_address` (used by Marketplace merchants verifying Kind-17 L1 receipts).
#[cfg(feature = "marketplace")]
pub async fn verify_l1_payment(
    txid: &str,
    expected_address: &str,
    min_amount_grains: u64,
) -> Result<Option<(u64, bool)>, String> {
    let Some(res) = verify_l1_payment_detailed(txid, expected_address, min_amount_grains).await?
    else {
        return Ok(None);
    };
    if res.double_spend_detected {
        return Err(format!(
            "DANGER: Double-spend proof detected on 0-conf transaction {} — DO NOT approve order!",
            res.txid
        ));
    }
    Ok(Some((res.paid_grains, res.confirmed)))
}
