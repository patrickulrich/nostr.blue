//! Wallet initialization
//!
//! Functions for initializing the wallet, checking/accepting terms,
//! and creating new wallets.
use super::events::{
    fetch_tokens, sign_event_builder_with_signer,
};
use crate::stores::publish_queue;
use super::history::fetch_history;
use super::internal::{
    init_multi_mint_wallet, inject_nip60_proofs_to_cdk, warm_mint_capabilities_for_mints,
};
use super::recovery::{
    check_cdk_orphan_proofs, mint_all_pending_quotes, recover_cdk_sagas,
    recover_pending_operations, sync_state_with_all_mints,
};
use super::signals::{
    PENDING_NOSTR_EVENTS, TERMS_ACCEPTED, TERMS_D_TAG, WALLET_STATE, WALLET_STATUS,
};
use super::types::PendingEventType;
use super::types::{WalletState, WalletStatus};
use super::utils::normalize_mint_url;
use crate::stores::{auth_store, cashu_cdk_bridge, nostr_client};
use dioxus::prelude::*;
use nostr::prelude::{Event, Filter, Kind, PublicKey, Url};
/// The NIP-60 wallet event payload: `[["privkey", hex], ["mint", url]…]`,
/// plus an optional `["seed", hex]` — the 64-byte seed the local wallet
/// database is encrypted with.
///
/// The seed is persisted so it is the same on every device and every session.
/// Wallets created under an external signer (NIP-07/46/55) used to derive it
/// from a signed challenge instead, which is only stable if the signer's
/// signatures are deterministic — so the "backup phrase" shown to the user
/// could change between sessions and not restore the funds it describes.
/// Old events without a seed keep loading (the seed is derived as before).
struct WalletEvent {
    privkey: String,
    mints: Vec<Url>,
    seed: Option<String>,
}
impl WalletEvent {
    fn new(privkey: String, mints: Vec<Url>, seed: Option<String>) -> Self {
        Self { privkey, mints, seed }
    }
}

async fn initialize_wallet_source(
    event: &Event,
    source: &str,
    session_gen: u64,
) -> Result<(), String> {
    initialize_wallet_from_event(event, session_gen)
        .await
        .map_err(|error| format!("Failed to initialize {source} wallet snapshot: {error}"))
}

fn latest_pending_wallet_snapshot_event() -> Option<Event> {
    PENDING_NOSTR_EVENTS
        .read()
        .iter()
        .filter(|event| event.event_type == PendingEventType::WalletSnapshot)
        .filter_map(
            |event| match serde_json::from_str::<Event>(&event.builder_json) {
                Ok(parsed) => Some(parsed),
                Err(error) => {
                    log::warn!(
                        "Failed to deserialize queued wallet snapshot {}: {}",
                        event.id,
                        error
                    );
                    None
                }
            },
        )
        .max_by(|left, right| left.created_at.cmp(&right.created_at))
}

async fn initialize_wallet_from_event(
    wallet_event: &Event,
    session_gen: u64,
) -> Result<(), String> {
    let wallet_data = decrypt_wallet_event(wallet_event).await?;
    if !auth_store::session_current(session_gen) {
        return Err("Session changed while decrypting wallet event".to_string());
    }
    log::info!("Wallet loaded with {} mints", wallet_data.mints.len());
    // Re-hydrate the seed from the event before the local database is
    // opened, so it is encrypted with the persisted seed rather than a
    // freshly derived one.
    if let Some(seed_hex) = &wallet_data.seed {
        match decode_seed_hex(seed_hex) {
            Ok(seed) => super::internal::remember_wallet_seed(&seed),
            Err(e) => log::warn!("Wallet event carries an unusable seed ({e}); deriving one instead"),
        }
    }
    super::nutzap_signals::reload_nutzap_auto_redeem();
    *WALLET_STATE.write() = Some(WalletState {
        privkey: Some(wallet_data.privkey.clone()),
        mints: wallet_data
            .mints
            .iter()
            .map(|u| normalize_mint_url(u.as_ref()))
            .collect(),
        initialized: true,
    });
    init_multi_mint_wallet(&wallet_data.mints).await?;
    if !auth_store::session_current(session_gen) {
        return Err("Session changed while initializing WalletRepository".to_string());
    }
    let warmup_mints: Vec<String> = wallet_data
        .mints
        .iter()
        .map(|u| normalize_mint_url(u.as_ref()))
        .collect();
    crate::platform::spawn::spawn_forever_catch_unwind(
        "cashu_warm_mint_capabilities",
        async move {
            warm_mint_capabilities_for_mints(warmup_mints).await;
        },
    );
    if let Err(e) = load_pending_events().await {
        log::warn!("Failed to load pending events after localstore init: {}", e);
    }
    if !auth_store::session_current(session_gen) {
        return Err("Session changed while loading pending events".to_string());
    }
    if let Err(e) = fetch_tokens().await {
        log::error!("Failed to fetch tokens: {}", e);
    }
    if !auth_store::session_current(session_gen) {
        return Err("Session changed while fetching wallet tokens".to_string());
    }
    if let Err(e) = inject_nip60_proofs_to_cdk().await {
        log::warn!("Failed to inject NIP-60 proofs to CDK: {}", e);
    }
    if !auth_store::session_current(session_gen) {
        return Err("Session changed while injecting NIP-60 proofs".to_string());
    }
    if let Err(e) = fetch_history().await {
        log::error!("Failed to fetch history: {}", e);
    }
    if !auth_store::session_current(session_gen) {
        return Err("Session changed while fetching wallet history".to_string());
    }
    if let Err(e) = cashu_cdk_bridge::sync_wallet_state().await {
        log::warn!("Failed to sync WalletRepository state: {}", e);
    }
    if !auth_store::session_current(session_gen) {
        return Err("Session changed while syncing wallet state".to_string());
    }
    super::signals::load_pending_secrets().await;
    super::signals::load_in_flight_melt_requests().await;
    super::recovery::load_counter_backups().await;
    if !auth_store::session_current(session_gen) {
        return Err("Session changed while loading recovery metadata".to_string());
    }
    super::offline_receive::load_pending_offline_tokens();
    super::offline_receive::start_offline_redemption_watcher();
    publish_queue::start_processor();
    *WALLET_STATUS.write() = WalletStatus::Recovering;
    // Persist the decrypted NIP-60 balance immediately so `/wallet` Portfolio
    // renders the verified balance right away and caches it for frame-0 loads.
    {
        let balances = cashu_cdk_bridge::WALLET_BALANCES.peek().clone();
        nostrblue_core::stores::wallet_balance_cache::update_cashu_balances(
            balances.available,
            super::signals::non_sat_available_map(&balances),
        );
    }
    let recovery_session_gen = session_gen;
    crate::platform::spawn::spawn_forever_catch_unwind("cashu_wallet_recovery", async move {
        crate::platform::timer::sleep_ms(500).await;
        if !auth_store::session_current(recovery_session_gen) {
            return;
        }
        super::signals::cleanup_expired_pending_secrets().await;
        if !auth_store::session_current(recovery_session_gen) {
            return;
        }
        log::info!("Starting CDK saga recovery...");
        let saga_result = recover_cdk_sagas().await;
        if !auth_store::session_current(recovery_session_gen) {
            return;
        }
        if saga_result.recovered > 0 || saga_result.compensated > 0 || saga_result.failed > 0 {
            log::info!(
                "CDK saga recovery: {} recovered, {} compensated, {} skipped, {} failed across {} wallet(s)",
                saga_result.recovered,
                saga_result.compensated,
                saga_result.skipped,
                saga_result.failed,
                saga_result.wallets_checked
            );
        }
        let (_orphan_wallets, orphan_pending_sats) = check_cdk_orphan_proofs().await;
        if !auth_store::session_current(recovery_session_gen) {
            return;
        }
        if orphan_pending_sats > 0 {
            log::info!(
                "Orphan proof cleanup: {} sats still pending after saga recovery",
                orphan_pending_sats
            );
        }
        log::info!("Starting wallet recovery - syncing with mints...");
        if let Err(e) = sync_state_with_all_mints().await {
            log::warn!("Mint sync during recovery failed: {}", e);
        }
        if !auth_store::session_current(recovery_session_gen) {
            return;
        }
        if let Err(e) = recover_pending_operations().await {
            log::warn!("Pending operation recovery failed: {}", e);
        }
        if !auth_store::session_current(recovery_session_gen) {
            return;
        }
        match super::recovery::recover_all_pending_melt_quotes_with_options(false).await {
            Ok(result) => {
                if result.quotes_paid > 0 || result.change_recovered > 0 {
                    log::info!(
                        "In-flight melt recovery: {} paid, {} sats recovered",
                        result.quotes_paid,
                        result.change_recovered
                    );
                }
                if !result.errors.is_empty() {
                    for err in result.errors {
                        log::warn!("In-flight melt recovery error: {}", err);
                    }
                }
            }
            Err(e) => {
                log::warn!("In-flight melt quote recovery failed: {}", e);
            }
        }
        if !auth_store::session_current(recovery_session_gen) {
            return;
        }
        let result = super::proof_recovery::run_proof_recovery_after_sagas().await;
        if !auth_store::session_current(recovery_session_gen) {
            return;
        }
        if result.recovered_count > 0 || result.spent_count > 0 {
            log::info!(
                "Proof recovery: {} recovered ({} sats), {} spent ({} sats)",
                result.recovered_count,
                result.recovered_value,
                result.spent_count,
                result.spent_value
            );
        }
        if !result.errors.is_empty() {
            for err in &result.errors {
                log::warn!("Proof recovery error: {}", err);
            }
        }
        let (mint_wallets, minted_sats) = mint_all_pending_quotes().await;
        if !auth_store::session_current(recovery_session_gen) {
            return;
        }
        if minted_sats > 0 {
            log::info!(
                "Minted {} sats from pending quotes across {} wallet(s)",
                minted_sats,
                mint_wallets
            );
            let _ = cashu_cdk_bridge::sync_wallet_state().await;
        }
        // Run orphan sync AFTER all CDK saga/melt/proof/quote recovery stages so
        // any newly compensated or minted proofs are swept into NIP-60.
        if !auth_store::session_current(recovery_session_gen) {
            return;
        }
        match super::recovery::sync_orphaned_cdk_proofs_to_nostr().await {
            Ok(result) => {
                if result.proofs_recovered > 0 {
                    log::info!(
                        "Orphan sync: recovered {} proofs ({} sats) from CDK to NIP-60",
                        result.proofs_recovered,
                        result.sats_recovered
                    );
                }
                if !result.errors.is_empty() {
                    for err in result.errors {
                        log::warn!("Orphan sync error: {}", err);
                    }
                }
            }
            Err(e) => {
                log::warn!("Orphan sync failed: {}", e);
            }
        }
        if !auth_store::session_current(recovery_session_gen) {
            return;
        }
        super::proof_recovery::recalculate_balance();
        log::debug!("Final balance recalculation complete");
        log::info!("Wallet recovery complete");
        *WALLET_STATUS.write() = WalletStatus::Ready;
        {
            let balances = cashu_cdk_bridge::WALLET_BALANCES.peek().clone();
            nostrblue_core::stores::wallet_balance_cache::update_cashu_balances(
                balances.available,
                super::signals::non_sat_available_map(&balances),
            );
        }
    });
    // Rehydrate nutzap receiving state from the user's published kind:10019.
    // Without this, MY_NUTZAP_INFO/NUTZAP_ENABLED stay unset after any reload
    // or restart and receiving silently dies: the live 9321 subscription
    // never starts, delivered nutzaps are rejected, and pending backfill
    // returns early (funds sit unclaimed). Fire-and-forget so wallet load
    // isn't delayed by the 10019 fetch; idempotent (no-ops when already
    // restored, e.g. the user published this session).
    let nutzap_session_gen = session_gen;
    crate::platform::spawn::spawn_forever_catch_unwind("restore_nutzap_state", async move {
        if !auth_store::session_current(nutzap_session_gen) {
            return;
        }
        super::nutzap::restore_nutzap_state().await;
    });
    Ok(())
}
/// Check whether the user has accepted the Cashu wallet terms.
///
/// Three sources, in order of authority
/// (`user_prefs::migration::resolve_terms_acceptance`): the per-pubkey
/// localStorage cache; the main preference blob (`cashu_terms_accepted`),
/// whose load is waited for — answering before it settles is how a user who
/// accepted on another device got prompted again; and, only when the blob
/// did not settle it, the standalone `nostr.blue/cashu/terms` event, which
/// is no longer written.
pub async fn check_terms_accepted() -> Result<bool, String> {
    if crate::stores::onboarding::has_accepted_app_terms() {
        *TERMS_ACCEPTED.write() = Some(true);
        return Ok(true);
    }
    let pubkey_str = auth_store::get_pubkey().ok_or("Not authenticated")?;
    let cache_key = format!("cashu_terms_accepted/{pubkey_str}");
    // Instant UI: whatever the cache knows is on the signal before the
    // first await, so a restart does not show the spinner.
    let cached = crate::platform::storage::get::<bool>(&cache_key);
    if let Ok(known) = cached.clone() {
        *TERMS_ACCEPTED.write() = Some(known);
    }
    let accepted = crate::lifecycle::resolve_terms_acceptance(
        cached.unwrap_or(false),
        // The blob's answer, as `UserPrefsBlob::apply` recorded it.
        || *TERMS_ACCEPTED.peek() == Some(true),
        Box::pin(async move { read_legacy_acceptance(&pubkey_str).await }),
    )
    .await?;
    if accepted {
        *TERMS_ACCEPTED.write() = Some(true);
    } else {
        // Not over an acceptance that landed meanwhile (the blob may have
        // settled while the legacy event was being read).
        let mut signal = TERMS_ACCEPTED.write();
        if *signal != Some(true) {
            *signal = Some(false);
        }
    }
    // Persist so a restart does not re-prompt before the check completes.
    let _ = crate::platform::storage::set(&cache_key, &accepted);
    Ok(accepted)
}

/// Filter fetched `kind:17375` (`Kind::CashuWallet`) events to verified events
/// authored by `expected_pubkey` and pick the newest per NIP-01 tie-break
/// (`created_at` desc, `id` asc).
fn select_newest_wallet_event(
    events: impl IntoIterator<Item = Event>,
    expected_pubkey: PublicKey,
) -> Option<Event> {
    events
        .into_iter()
        .filter(|event| {
            event.kind == Kind::CashuWallet
                && event.pubkey == expected_pubkey
                && event.verify().is_ok()
        })
        .max_by_key(|event| (event.created_at, std::cmp::Reverse(event.id)))
}

/// The migration fallback: the standalone `nostr.blue/cashu/terms` event,
/// for an account whose acceptance predates the blob carrying it.
async fn read_legacy_acceptance(pubkey_str: &str) -> Result<bool, String> {
    let generation = auth_store::session_generation();
    let pubkey = PublicKey::parse(pubkey_str).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let filter = Filter::new()
        .author(pubkey)
        .kind(Kind::ApplicationSpecificData)
        .identifier(TERMS_D_TAG)
        .limit(5);
    // Gate: ensure the user's NIP-65 outbox relays are in the pool BEFORE
    // acquiring `NOSTR_CLIENT` (R7), so a rebuild during the wait never leaves
    // this fetch on a stale client.
    crate::stores::relay::wait_for_user_relays(
        std::time::Duration::from_secs(5),
        "cashu::read_legacy_acceptance",
    )
    .await;
    if !auth_store::session_current(generation) {
        return Err("the session changed while waiting for user relays".to_string());
    }
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    nostr_client::ensure_relays_ready(&client).await;
    if !auth_store::session_current(generation) {
        return Err("the session changed while preparing relays".to_string());
    }
    let events = crate::stores::nostr_client::fetch_with_client(
        &client,
        crate::stores::nostr_client::FetchTarget::Auto(vec![filter]),
        crate::stores::nostr_client::FetchProfile::Ui,
    )
    .await?;
    if !auth_store::session_current(generation) {
        return Err("the session changed while the terms were being read".to_string());
    }
    // The record is the user's only if kind, author, d-tag, and signature all match.
    Ok(events.iter().any(|event| {
        event.kind == Kind::ApplicationSpecificData
            && event.pubkey == pubkey
            && event.tags.identifier().as_deref() == Some(TERMS_D_TAG)
            && event.verify().is_ok()
    }))
}

/// Record the user's acceptance of the wallet terms.
///
/// The acceptance is local at once — the signal and the per-pubkey cache —
/// and is synced by the main preference blob, which is published now rather
/// than after the debounce.
///
/// A failed publish (a dismissed signer prompt, no relay) is logged and
/// leaves the snapshot queued for the next flush; it does not undo a
/// decision the user just made, and this device is not asked again.
pub async fn accept_terms() -> Result<(), String> {
    if !auth_store::is_authenticated() {
        return Err("Not authenticated".to_string());
    }
    let pubkey_str = auth_store::get_pubkey().ok_or("Not authenticated")?;
    *TERMS_ACCEPTED.write() = Some(true);
    let _ = crate::platform::storage::set(
        &format!("cashu_terms_accepted/{pubkey_str}"),
        &true,
    );
    if let Err(e) = crate::lifecycle::run_prefs_publish_now_hook().await {
        log::warn!(
            "accept_terms: the main blob was not published ({e}); \
             the acceptance stays queued for the next flush"
        );
    }
    Ok(())
}
/// RAII guard ensuring `WALLET_STATUS` never remains stuck at `WalletStatus::Loading`
/// if `init_wallet` returns early with an error or its future is cancelled/dropped.
struct WalletLoadingGuard {
    session_gen: u64,
    disarmed: bool,
}
impl WalletLoadingGuard {
    fn new(session_gen: u64) -> Self {
        Self {
            session_gen,
            disarmed: false,
        }
    }
    fn disarm(&mut self) {
        self.disarmed = true;
    }
}
impl Drop for WalletLoadingGuard {
    fn drop(&mut self) {
        if self.disarmed {
            return;
        }
        if auth_store::session_current(self.session_gen)
            && matches!(*WALLET_STATUS.peek(), WalletStatus::Loading)
        {
            *WALLET_STATUS.write() = WalletStatus::Uninitialized;
        }
    }
}

/// Initialize wallet by fetching from relays
pub async fn init_wallet() -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    {
        let mut status = WALLET_STATUS.write();
        if matches!(
            *status,
            WalletStatus::Loading | WalletStatus::Ready | WalletStatus::Recovering
        ) {
            log::debug!("Wallet init skipped - already {:?}", *status);
            return Ok(());
        }
        *status = WalletStatus::Loading;
    }
    let mut loading_guard = WalletLoadingGuard::new(session_gen);
    let result = init_wallet_inner(session_gen).await;
    loading_guard.disarm();
    if let Err(ref err) = result
        && auth_store::session_current(session_gen)
    {
        let still_loading = matches!(*WALLET_STATUS.peek(), WalletStatus::Loading);
        if still_loading {
            *WALLET_STATUS.write() = WalletStatus::Error(err.clone());
        }
    }
    result
}

async fn init_wallet_inner(session_gen: u64) -> Result<(), String> {
    let pubkey_str = auth_store::get_pubkey().ok_or("Not authenticated")?;
    let pubkey = PublicKey::parse(&pubkey_str).map_err(|e| format!("Invalid pubkey: {}", e))?;
    log::info!("Loading Cashu wallet for {}", pubkey_str);
    let filter = Filter::new()
        .author(pubkey)
        .kind(Kind::CashuWallet)
        .limit(5);
    if crate::stores::cashu_cdk_bridge::is_wallet_engine_ready()
        && let Err(e) = load_pending_events().await
    {
        log::warn!("Failed to load pending events: {}", e);
    }
    if !auth_store::session_current(session_gen) {
        return Err("Session changed during wallet initialization".to_string());
    }
    let pending_wallet_event = latest_pending_wallet_snapshot_event();
    // Gate: ensure the user's NIP-65 outbox relays are in the pool BEFORE
    // acquiring `NOSTR_CLIENT` (R7), so a login/logout rebuild during the wait
    // cannot leave this fetch on a shut-down client.
    crate::stores::relay::wait_for_user_relays(
        std::time::Duration::from_secs(5),
        "cashu::init_wallet",
    )
    .await;
    if !auth_store::session_current(session_gen) {
        return Err("Session changed while waiting for user relays".to_string());
    }
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    nostr_client::ensure_relays_ready(&client).await;
    if !auth_store::session_current(session_gen) {
        return Err("Session changed while preparing relays".to_string());
    }
    match crate::stores::nostr_client::fetch_with_client(
        &client,
        crate::stores::nostr_client::FetchTarget::Auto(vec![filter]),
        crate::stores::nostr_client::FetchProfile::Std,
    )
    .await
    {
        Ok(events) => {
            if !auth_store::session_current(session_gen) {
                return Err("Session changed while fetching wallet event".to_string());
            }
            // Kind 17375 (`Kind::CashuWallet`) is a replaceable event
            // (10000..20000); relays across the pool may return distinct
            // versions, so verify signature/author/kind first and pick newest.
            let relay_wallet_event = select_newest_wallet_event(events, pubkey);
            match (pending_wallet_event.as_ref(), relay_wallet_event.as_ref()) {
                (Some(pending), Some(relay)) => {
                    let (primary, primary_label, fallback, fallback_label) =
                        if pending.created_at >= relay.created_at {
                            (pending, "queued", relay, "relay")
                        } else {
                            (relay, "relay", pending, "queued")
                        };
                    match initialize_wallet_source(primary, primary_label, session_gen).await {
                        Ok(()) => Ok(()),
                        Err(primary_error) => {
                            if !auth_store::session_current(session_gen) {
                                return Err(primary_error);
                            }
                            log::warn!("{}", primary_error);
                            if let Err(fallback_error) =
                                initialize_wallet_source(fallback, fallback_label, session_gen)
                                    .await
                            {
                                log::error!("{}", fallback_error);
                                if auth_store::session_current(session_gen) {
                                    *WALLET_STATUS.write() =
                                        WalletStatus::Error(fallback_error.clone());
                                }
                                Err(fallback_error)
                            } else {
                                Ok(())
                            }
                        }
                    }
                }
                (Some(pending), None) => {
                    if let Err(error) =
                        initialize_wallet_source(pending, "queued", session_gen).await
                    {
                        log::error!("{}", error);
                        if auth_store::session_current(session_gen) {
                            *WALLET_STATUS.write() = WalletStatus::Error(error.clone());
                        }
                        Err(error)
                    } else {
                        Ok(())
                    }
                }
                (None, Some(relay)) => {
                    if let Err(error) =
                        initialize_wallet_source(relay, "relay", session_gen).await
                    {
                        log::error!("{}", error);
                        if auth_store::session_current(session_gen) {
                            *WALLET_STATUS.write() = WalletStatus::Error(error.clone());
                        }
                        Err(error)
                    } else {
                        Ok(())
                    }
                }
                (None, None) => {
                    log::info!("No wallet found");
                    *WALLET_STATE.write() = Some(WalletState {
                        privkey: None,
                        mints: Vec::new(),
                        initialized: false,
                    });
                    *WALLET_STATUS.write() = WalletStatus::Ready;
                    Ok(())
                }
            }
        }
        Err(e) => {
            if !auth_store::session_current(session_gen) {
                return Err("Session changed while fetching wallet event".to_string());
            }
            if let Some(wallet_event) = pending_wallet_event {
                log::warn!(
                    "Failed to fetch wallet from relays, using queued wallet snapshot: {}",
                    e
                );
                if let Err(error) =
                    initialize_wallet_source(&wallet_event, "queued", session_gen).await
                {
                    log::error!("{}", error);
                    if auth_store::session_current(session_gen) {
                        *WALLET_STATUS.write() = WalletStatus::Error(error.clone());
                    }
                    Err(error)
                } else {
                    Ok(())
                }
            } else {
                let error = format!("Failed to fetch wallet: {}", e);
                log::error!("{}", error);
                if auth_store::session_current(session_gen) {
                    *WALLET_STATUS.write() = WalletStatus::Error(error.clone());
                }
                Err(error)
            }
        }
    }
}
/// Build and sign an encrypted NIP-60 wallet snapshot event (`kind 17375`)
/// carrying `privkey`, optional 64-byte `seed`, and `mints`.
///
/// Derives the encryption/signing pubkey directly from the active signer so a
/// stale cached pubkey can never encrypt the wallet snapshot to the wrong key.
pub(crate) async fn build_wallet_snapshot_event(
    wallet_privkey: &str,
    seed_hex: Option<&str>,
    mints: &[String],
) -> Result<(Event, Vec<Url>), String> {
    let signer_type = crate::stores::signer::get_signer().ok_or("No signer available")?;
    let signer = signer_type.as_nostr_signer();
    let pubkey = signer
        .get_public_key()
        .await
        .map_err(|e| format!("Failed to get signer pubkey: {}", e))?;
    let mut mint_urls = Vec::new();
    let mut invalid_mints = Vec::new();
    for m in mints {
        match Url::parse(m) {
            Ok(url) => mint_urls.push(url),
            Err(e) => invalid_mints.push(format!("{}: {}", m, e)),
        }
    }
    if !invalid_mints.is_empty() {
        return Err(format!("Invalid mint URLs: {}", invalid_mints.join(", ")));
    }
    let wallet_event = WalletEvent::new(
        wallet_privkey.to_string(),
        mint_urls.clone(),
        seed_hex.map(str::to_string),
    );
    let json_content = wallet_event_content(&wallet_event)?;
    let encrypted_content = signer
        .nip44_encrypt(&pubkey, &json_content)
        .await
        .map_err(|e| format!("Failed to encrypt wallet data: {}", e))?;
    let builder = nostr::event::EventBuilder::new(Kind::CashuWallet, encrypted_content);
    let event = sign_event_builder_with_signer(builder, signer_type).await?;
    Ok((event, mint_urls))
}

/// Publish (or replace) the encrypted NIP-60 wallet snapshot event (`kind 17375`).
pub(crate) async fn publish_wallet_snapshot_event(
    wallet_privkey: &str,
    seed_hex: &str,
    mints: &[String],
) -> Result<Vec<Url>, String> {
    let (event, mint_urls) =
        build_wallet_snapshot_event(wallet_privkey, Some(seed_hex), mints).await?;
    crate::stores::publish_queue::enqueue_and_await(
        event,
        crate::stores::publish_queue::types::QueueEventType::Cashu,
        None,
        std::collections::HashMap::new(),
    )
    .await
    .map_err(|e| format!("Failed to publish wallet event: {}", e))?;
    Ok(mint_urls)
}

/// Create a new wallet backed by the unified BIP-39 Funds Recovery Phrase.
///
/// If a Funds Recovery Phrase is already stored (from Step 3 Welcome or Mostro
/// promotion), derives both the NUT-13 64-byte wallet seed (`mnemonic.to_seed("")`)
/// and the deterministic NIP-60/61 P2PK key (`m/44'/1237'/17375'/0/0`) from it.
/// If none exists yet, generates a fresh 12-word BIP-39 phrase, persists it in
/// per-account `secure_storage`, and backs it up inside the NIP-44 encrypted
/// `UserPrefsBlob` so every new wallet is recoverably v2 from day one.
pub async fn create_wallet(mints: Vec<String>) -> Result<(), String> {
    if is_wallet_initialized() {
        return Err("Wallet already exists. Cannot overwrite existing wallet.".to_string());
    }
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    let _client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    let funds_mnemonic = match crate::stores::onboarding::load_funds_mnemonic() {
        Some(existing) => existing,
        None => {
            let generated = crate::stores::onboarding::generate_funds_mnemonic()?;
            crate::stores::onboarding::store_funds_mnemonic(&generated)?;
            crate::platform::secure_storage::flush_web_vault()
                .await
                .map_err(|e| format!("Failed to commit funds recovery phrase to web vault: {e}"))?;
            generated
        }
    };
    let seed = crate::stores::onboarding::derive_cashu_nut13_seed(&funds_mnemonic)?;
    let wallet_privkey = crate::stores::onboarding::derive_cashu_p2pk_privkey_hex(&funds_mnemonic)?;
    let seed_hex: String = seed.iter().map(|b| format!("{b:02x}")).collect();
    log::info!("Creating new unified BIP-39 wallet with {} mints", mints.len());
    let mint_urls = publish_wallet_snapshot_event(&wallet_privkey, &seed_hex, &mints).await?;
    log::info!("Wallet creation published to relays");
    crate::stores::onboarding::set_funds_schema_version(
        crate::stores::onboarding::schema_version_for_phrase(&funds_mnemonic),
    );
    super::internal::remember_wallet_seed(&seed);
    init_multi_mint_wallet(&mint_urls).await?;
    let warmup_mints = mints.clone();
    crate::platform::spawn::spawn_forever_catch_unwind(
        "cashu_warm_mint_capabilities_new_wallet",
        async move {
            warm_mint_capabilities_for_mints(warmup_mints).await;
        },
    );
    publish_queue::start_processor();
    if let Err(e) = cashu_cdk_bridge::sync_wallet_state().await {
        log::warn!("Failed initial wallet state sync after creation: {}", e);
    }
    *WALLET_STATE.write() = Some(WalletState {
        privkey: Some(wallet_privkey),
        mints: mints.clone(),
        initialized: true,
    });
    // Sync encrypted UserPrefsBlob with the new unified funds phrase & schema v2.
    let _ = crate::lifecycle::run_prefs_publish_now_hook().await;
    *WALLET_STATUS.write() = WalletStatus::Ready;
    Ok(())
}
/// Check if wallet is initialized
pub fn is_wallet_initialized() -> bool {
    WALLET_STATE
        .read()
        .as_ref()
        .map(|w| w.initialized)
        .unwrap_or(false)
}
/// Decrypt wallet event (kind 17375)
///
/// Parses the NIP-60 wallet event format: `[["privkey", "hex"], ["mint", "url"], ...]`
async fn decrypt_wallet_event(event: &Event) -> Result<WalletEvent, String> {
    let signer = crate::stores::signer::get_signer()
        .ok_or("No signer available")?
        .as_nostr_signer();
    let decrypted = super::internal::nip44_decrypt_cached(
        signer,
        event.id,
        event.pubkey,
        event.content.clone(),
    )
    .await
    .map_err(|e| format!("Failed to decrypt wallet event: {}", e))?;
    let pairs: Vec<Vec<String>> = serde_json::from_str(&decrypted)
        .map_err(|e| format!("Failed to parse wallet JSON: {}", e))?;
    let mut privkey = String::new();
    let mut mints = Vec::new();
    let mut seed: Option<String> = None;
    let mut found_multiple_privkeys = false;
    for pair in pairs {
        if pair.len() != 2 {
            log::warn!(
                "Skipping malformed wallet event entry with {} elements",
                pair.len()
            );
            continue;
        }
        match pair[0].as_str() {
            "privkey" => {
                if !privkey.is_empty() {
                    found_multiple_privkeys = true;
                } else {
                    privkey = pair[1].clone();
                }
            }
            "mint" => match Url::parse(&pair[1]) {
                Ok(mint_url) => mints.push(mint_url),
                Err(e) => {
                    log::warn!("Skipping invalid mint URL '{}': {}", pair[1], e);
                }
            },
            "seed" => match decode_seed_hex(&pair[1]) {
                Ok(_) => seed = Some(pair[1].to_ascii_lowercase()),
                Err(e) => log::warn!("Skipping invalid wallet seed: {e}"),
            },
            _ => {}
        }
    }
    if found_multiple_privkeys {
        return Err("Wallet event contains multiple privkeys (invalid per NIP-60)".to_string());
    }
    if privkey.is_empty() {
        return Err("Missing required field: privkey".to_string());
    }
    if mints.is_empty() {
        return Err("Missing required field: mint (at least one mint URL required)".to_string());
    }
    Ok(WalletEvent::new(privkey, mints, seed))
}

/// Serialize the wallet event payload: `[["privkey", hex], ["seed", hex],
/// ["mint", url]…]` (the seed only when one is persisted).
fn wallet_event_content(wallet_event: &WalletEvent) -> Result<String, String> {
    let mut content_array: Vec<Vec<&str>> = vec![vec!["privkey", &wallet_event.privkey]];
    if let Some(seed) = &wallet_event.seed {
        content_array.push(vec!["seed", seed]);
    }
    for mint in wallet_event.mints.iter() {
        content_array.push(vec!["mint", mint.as_str()]);
    }
    serde_json::to_string(&content_array).map_err(|e| format!("Failed to serialize wallet data: {}", e))
}

/// Decode a persisted wallet seed: exactly 64 bytes of hex.
fn decode_seed_hex(seed_hex: &str) -> Result<[u8; 64], String> {
    let bytes = hex::decode(seed_hex.trim()).map_err(|e| format!("not hex: {e}"))?;
    bytes
        .try_into()
        .map_err(|bytes: Vec<u8>| format!("expected 64 bytes, got {}", bytes.len()))
}
/// Load pending events from engine localstore on startup
async fn load_pending_events() -> Result<(), String> {
    use super::signals::PENDING_NOSTR_EVENTS;
    log::info!("Loading pending events from localstore...");
    let pending_events: Vec<super::types::PendingNostrEvent> =
        super::engine_client::load_extra_json("pending_events")
            .await
            .map_err(|e| format!("Failed to load pending events: {}", e))?
            .unwrap_or_default();
    if pending_events.is_empty() {
        log::debug!("No pending events found in localstore");
        return Ok(());
    }
    log::info!(
        "Loaded {} pending events from localstore",
        pending_events.len()
    );
    let mut events = PENDING_NOSTR_EVENTS.write();
    for event in pending_events {
        if !events.iter().any(|e| e.id == event.id) {
            events.push(event);
        }
    }
    log::info!("Pending events loaded and ready for retry processing");
    Ok(())
}

#[cfg(test)]
mod wallet_event_seed_tests {
    use super::*;

    #[test]
    fn seed_hex_round_trips_for_64_bytes_only() {
        let hex: String = (0u8..64).map(|b| format!("{b:02x}")).collect();
        assert_eq!(decode_seed_hex(&hex).unwrap()[0], 0);
        assert_eq!(decode_seed_hex(&hex.to_uppercase()).unwrap()[63], 63);
        assert_eq!(decode_seed_hex(&hex[..126]).unwrap_err(), "expected 64 bytes, got 63");
        assert!(decode_seed_hex("zz").is_err());
    }

    #[test]
    fn wallet_event_content_carries_the_seed_after_the_privkey() {
        let mints = vec![Url::parse("https://mint.example").unwrap()];
        let seed: String = (0u8..64).map(|b| format!("{b:02x}")).collect();
        let json = wallet_event_content(&WalletEvent::new(
            "aa".repeat(32),
            mints.clone(),
            Some(seed.clone()),
        ))
        .unwrap();
        let pairs: Vec<Vec<String>> = serde_json::from_str(&json).unwrap();
        assert_eq!(pairs[0], vec!["privkey".to_string(), "aa".repeat(32)]);
        assert_eq!(pairs[1], vec!["seed".to_string(), seed.clone()]);
        // `Url` renders the empty path as `/`.
        assert_eq!(pairs[2], vec!["mint".to_string(), "https://mint.example/".to_string()]);

        // Old wallets: no seed field at all, so old events keep parsing.
        let json = wallet_event_content(&WalletEvent::new("aa".repeat(32), mints, None)).unwrap();
        let pairs: Vec<Vec<String>> = serde_json::from_str(&json).unwrap();
        assert_eq!(pairs.len(), 2);
        assert!(pairs.iter().all(|pair| pair[0] != "seed"));
    }

    #[test]
    fn select_newest_wallet_event_filters_unverified_wrong_author_and_tie_breaks() {
        use nostr::event::{EventBuilder, FinalizeEvent};
        use nostr::key::Keys;
        use nostr::types::Timestamp;

        let owner = Keys::generate();
        let attacker = Keys::generate();

        let valid_older = EventBuilder::new(Kind::CashuWallet, "valid-cipher")
            .custom_created_at(Timestamp::from(1_000))
            .finalize(&owner)
            .unwrap();

        let mut tampered_newer = EventBuilder::new(Kind::CashuWallet, "cipher")
            .custom_created_at(Timestamp::from(2_000))
            .finalize(&owner)
            .unwrap();
        tampered_newer.content = "tampered".to_string();

        let wrong_author = EventBuilder::new(Kind::CashuWallet, "evil")
            .custom_created_at(Timestamp::from(3_000))
            .finalize(&attacker)
            .unwrap();

        let wrong_kind = EventBuilder::new(Kind::TextNote, "note")
            .custom_created_at(Timestamp::from(4_000))
            .finalize(&owner)
            .unwrap();

        let chosen = select_newest_wallet_event(
            vec![tampered_newer, wrong_author, wrong_kind, valid_older.clone()],
            owner.public_key(),
        )
        .expect("must pick valid_older");
        assert_eq!(chosen.id, valid_older.id);

        // NIP-01 tie-break: same `created_at` selects lowest event `id`.
        let tie_a = EventBuilder::new(Kind::CashuWallet, "a")
            .custom_created_at(Timestamp::from(5_000))
            .finalize(&owner)
            .unwrap();
        let tie_b = EventBuilder::new(Kind::CashuWallet, "b")
            .custom_created_at(Timestamp::from(5_000))
            .finalize(&owner)
            .unwrap();
        let expected_id = tie_a.id.min(tie_b.id);
        let chosen_tie =
            select_newest_wallet_event(vec![tie_a, tie_b], owner.public_key()).unwrap();
        assert_eq!(chosen_tie.id, expected_id);
    }
}
