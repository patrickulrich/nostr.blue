//! Cashu wallet global signals
//!
//! All Dioxus GlobalSignal definitions for wallet state management.
use super::types::*;
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use dioxus::prelude::*;
use dioxus_stores::GlobalStore;
use nostrblue_protocol::cashu_types::{
    cashu_unit_sort_key, is_auth_unit, normalize_cashu_unit, CashuMintInfoDto,
};
use nostrblue_protocol::CompactSortExt;
use std::collections::{BTreeMap, HashMap, HashSet};

/// Cached per-mint unit & NUT capability summary populated from `FetchMintInfo`
/// (NUT-04 mint methods, NUT-05 melt methods, NUT-15 MPP methods).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MintCapabilities {
    pub supported_units: Vec<String>,
    pub mint_methods: Vec<(String, String)>,
    pub melt_methods: Vec<(String, String)>,
    pub mpp_methods: Vec<(String, String)>,
    pub fetched_at: u64,
}

impl MintCapabilities {
    pub fn from_mint_info_dto(info: &CashuMintInfoDto) -> Self {
        Self {
            supported_units: info.supported_units.clone(),
            mint_methods: info.mint_methods.clone(),
            melt_methods: info.melt_methods.clone(),
            mpp_methods: info.mpp_methods.clone(),
            fetched_at: crate::platform::timestamp::now_secs(),
        }
    }
}

/// O(1) per-mint reactive cache of mint unit/method capabilities keyed by
/// normalized mint URL. Cleared on logout in `reset_wallet_state()`.
pub static MINT_CAPABILITIES: GlobalEntityStore<String, MintCapabilities> =
    Global::new(|| EntityMap::new(128));

/// Record fresh mint capabilities into `MINT_CAPABILITIES` (no-op if unchanged
/// besides `fetched_at` — wait: stamps latest `fetched_at` when data changes).
pub fn set_mint_capabilities(mint_url: &str, info: &CashuMintInfoDto) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let key = super::utils::normalize_mint_url(mint_url);
    let next = MintCapabilities::from_mint_info_dto(info);
    if let Some(prev) = MINT_CAPABILITIES.resolve().peek_entry(&key)
        && prev.supported_units == next.supported_units
        && prev.mint_methods == next.mint_methods
        && prev.melt_methods == next.melt_methods
        && prev.mpp_methods == next.mpp_methods
    {
        return;
    }
    MINT_CAPABILITIES.resolve().insert_entry(key, next);
}

/// Reactively read cached capabilities for `mint_url` (O(1) per-mint subscription).
pub fn get_mint_capabilities(mint_url: &str) -> Option<MintCapabilities> {
    dioxus::core::Runtime::try_current()?;
    let key = super::utils::normalize_mint_url(mint_url);
    MINT_CAPABILITIES.resolve().get_tracked(&key)
}

/// Non-reactively peek cached capabilities for `mint_url` (for async store paths).
pub fn peek_mint_capabilities(mint_url: &str) -> Option<MintCapabilities> {
    dioxus::core::Runtime::try_current()?;
    let key = super::utils::normalize_mint_url(mint_url);
    MINT_CAPABILITIES.resolve().peek_entry(&key)
}
/// Global signal for wallet state (privkey, mints list)
pub static WALLET_STATE: GlobalSignal<Option<WalletState>> = Signal::global(|| None);
/// Global store for tokens (NIP-60 token events)
pub static WALLET_TOKENS: GlobalStore<WalletTokensStore> =
    Global::new(WalletTokensStore::default);
/// Global store for transaction history
pub static WALLET_HISTORY: GlobalStore<WalletHistoryStore> =
    Global::new(WalletHistoryStore::default);
/// Global signal for wallet status (loading state)
pub static WALLET_STATUS: GlobalSignal<WalletStatus> =
    Signal::global(|| WalletStatus::Uninitialized);
/// Whether a detached NUT-09 seed recovery scan is currently running
pub static SEED_RECOVERY_IN_PROGRESS: GlobalSignal<bool> = Signal::global(|| false);
/// Latest human-readable status message from NUT-09 seed proof recovery
pub static SEED_RECOVERY_STATUS: GlobalSignal<Option<String>> = Signal::global(|| None);
/// Global signal for terms acceptance status
/// None = not yet checked, Some(true) = accepted, Some(false) = not accepted
pub static TERMS_ACCEPTED: GlobalSignal<Option<bool>> = Signal::global(|| None);
/// Operation lock to prevent concurrent wallet operations on the same mint
/// Uses GlobalSignal with HashSet to track mints currently being operated on
pub static MINT_OPERATION_LOCK: GlobalSignal<HashSet<String>> = Signal::global(HashSet::new);
/// Proof-to-EventId mapping for fast lookup of which Nostr event contains each proof
/// Key: proof secret, Value: event_id of the token event containing this proof
/// This enables correct deletion events when spending proofs
pub static PROOF_EVENT_MAP: std::sync::LazyLock<std::sync::RwLock<HashMap<String, String>>> =
    std::sync::LazyLock::new(|| std::sync::RwLock::new(HashMap::new()));
/// Global signal for active transactions (local-only tracking)
pub static ACTIVE_TRANSACTIONS: GlobalSignal<Vec<ActiveTransaction>> = Signal::global(Vec::new);
/// Proof secrets that the mint has reported as PENDING state
/// Different from local pending (is_pending flag) - this tracks proofs
/// where the mint itself says they're pending (e.g., lightning payment in-flight)
///
/// CDK best practice: Track timestamps for TTL cleanup to prevent stale entries
/// Key: proof secret, Value: timestamp when registered (seconds since epoch)
pub static PENDING_BY_MINT_SECRETS: std::sync::LazyLock<std::sync::RwLock<HashMap<String, u64>>> =
    std::sync::LazyLock::new(|| std::sync::RwLock::new(HashMap::new()));
/// In-flight melt requests for crash recovery
///
/// Persisted to IndexedDB BEFORE the melt network call to ensure we can
/// recover change proofs if the app crashes during the operation.
///
/// SAFETY: This is critical for fund safety - without this, a crash during
/// melt could lose change proofs that the mint has already issued.
///
/// DEPRECATION TRACK (native saga adoption S3): cdk 0.18's own melt sagas +
/// native `Transaction` ledger now cover this crash window durably, and
/// `recovery_union` merges both views. Once the dual-read has soaked, this
/// list (and its IndexedDB persistence) becomes an ephemeral UI projection
/// only. Do NOT add new consumers; removal is staged with S4.
pub static IN_FLIGHT_MELT_REQUESTS: GlobalSignal<Vec<InFlightMeltRequest>> =
    Signal::global(Vec::new);
/// Currently executing operations (by transaction_id)
///
/// Used to prevent timeout recovery from interfering with active operations.
/// Operations must register here before starting and unregister when done.
pub static ACTIVE_OPERATIONS: GlobalSignal<HashSet<String>> = Signal::global(HashSet::new);
/// In-flight send/swap requests for proof recovery protection
///
/// Tracks active send/swap operations to prevent proof_recovery from
/// incorrectly reclaiming proofs that are actively being used.
///
/// SAFETY: This is critical for fund safety - without this, recovery could
/// reclaim proofs from active send/swap operations, causing fund loss.
pub static IN_FLIGHT_SEND_REQUESTS: GlobalSignal<Vec<super::types::InFlightSendRequest>> =
    Signal::global(Vec::new);
/// Add an in-flight melt request to tracking
pub fn add_in_flight_melt_request(request: InFlightMeltRequest) {
    let tx_id = request.transaction_id.clone();
    {
        let mut requests = IN_FLIGHT_MELT_REQUESTS.write();
        if requests.iter().any(|r| r.transaction_id == tx_id) {
            log::debug!("In-flight request {} already exists, skipping", tx_id);
            return;
        }
        requests.push(request);
    }
    ACTIVE_OPERATIONS.write().insert(tx_id.clone());
    log::debug!("Added in-flight melt request: {}", tx_id);
}
/// Remove an in-flight melt request from tracking
pub fn remove_in_flight_melt_request(transaction_id: &str) {
    IN_FLIGHT_MELT_REQUESTS
        .write()
        .retain(|r| r.transaction_id != transaction_id);
    ACTIVE_OPERATIONS.write().remove(transaction_id);
    log::debug!("Removed in-flight melt request: {}", transaction_id);
}
/// Add an in-flight send/swap request to tracking (also adds to ACTIVE_OPERATIONS)
///
/// SAFETY: Must be called BEFORE the send/swap operation to ensure proofs are
/// protected from timeout recovery during the operation.
pub fn add_in_flight_send_request(request: super::types::InFlightSendRequest) {
    let tx_id = request.transaction_id.clone();
    {
        let mut requests = IN_FLIGHT_SEND_REQUESTS.write();
        if requests.iter().any(|r| r.transaction_id == tx_id) {
            log::debug!("In-flight send request {} already exists, skipping", tx_id);
            return;
        }
        requests.push(request);
    }
    ACTIVE_OPERATIONS.write().insert(tx_id.clone());
    log::debug!("Added in-flight send request: {}", tx_id);
}
/// Remove an in-flight send/swap request from tracking
///
/// SAFETY: Must be called AFTER the send/swap operation completes (success or error)
/// to allow proofs to be recovered if needed.
pub fn remove_in_flight_send_request(transaction_id: &str) {
    IN_FLIGHT_SEND_REQUESTS
        .write()
        .retain(|r| r.transaction_id != transaction_id);
    ACTIVE_OPERATIONS.write().remove(transaction_id);
    log::debug!("Removed in-flight send request: {}", transaction_id);
}
/// Persist in-flight melt requests to IndexedDB
///
/// CRITICAL: This MUST be awaited and verified before proceeding with melt.
/// If persistence fails, the melt operation should be aborted to prevent
/// potential fund loss from crash recovery inability.
pub async fn persist_in_flight_melt_requests() -> Result<(), String> {
    if !crate::stores::cashu_cdk_bridge::is_initialized() {
        return Err("Cashu engine not initialized".to_string());
    }
    let requests = IN_FLIGHT_MELT_REQUESTS.read().clone();
    super::engine_client::save_extra_json("in_flight_melt_requests", &requests)
        .await
        .map_err(|e| format!("Failed to persist in-flight melt requests: {}", e))?;
    log::debug!(
        "Persisted {} in-flight melt requests to Cashu localstore",
        requests.len()
    );
    Ok(())
}
/// Persist a single in-flight melt request atomically
///
/// SAFETY: Uses Dioxus pattern - update in-memory signal first (instant, non-async),
/// then persist to localstore. This prevents race conditions in the load-append-save
/// pattern by making the in-memory signal the source of truth during execution.
/// On crash/reload, localstore provides the persistent copy for recovery.
pub async fn persist_single_in_flight_request(
    request: &super::types::InFlightMeltRequest,
) -> Result<(), String> {
    {
        let mut requests = IN_FLIGHT_MELT_REQUESTS.write();
        if requests
            .iter()
            .any(|r| r.transaction_id == request.transaction_id)
        {
            log::debug!(
                "In-flight request {} already exists, skipping",
                request.transaction_id
            );
            return Ok(());
        }
        requests.push(request.clone());
    }
    ACTIVE_OPERATIONS
        .write()
        .insert(request.transaction_id.clone());
    if !crate::stores::cashu_cdk_bridge::is_initialized() {
        let mut requests = IN_FLIGHT_MELT_REQUESTS.write();
        requests.retain(|r| r.transaction_id != request.transaction_id);
        ACTIVE_OPERATIONS.write().remove(&request.transaction_id);
        return Err("Cashu engine not initialized".to_string());
    }
    let requests = IN_FLIGHT_MELT_REQUESTS.read().clone();
    if let Err(e) = super::engine_client::save_extra_json("in_flight_melt_requests", &requests).await
    {
        {
            let mut requests = IN_FLIGHT_MELT_REQUESTS.write();
            requests.retain(|r| r.transaction_id != request.transaction_id);
        }
        ACTIVE_OPERATIONS.write().remove(&request.transaction_id);
        log::warn!(
            "Rolled back in-memory state after persist failure for {}",
            request.transaction_id
        );
        return Err(format!("Failed to save in-flight request: {}", e));
    }
    log::debug!(
        "Persisted in-flight melt request {}",
        request.transaction_id
    );
    Ok(())
}
/// Compute `(available, pending)` satoshi balances from wallet token events.
///
/// Strictly filters to satoshi tokens (`token.unit.eq_ignore_ascii_case("sat")`) so multi-unit
/// mint tokens (e.g. `msat`, `usd`) never inflate satoshi balances, and uses saturating addition.
#[cfg(test)]
pub(crate) fn compute_sat_balances(tokens: &[super::types::TokenData]) -> (u64, u64) {
    tokens
        .iter()
        .filter(|t| normalize_cashu_unit(&t.unit) == "sat")
        .flat_map(|t| &t.proofs)
        .fold((0u64, 0u64), |(avail, pend), proof| {
            if proof.state.is_spendable() {
                (avail.saturating_add(proof.amount), pend)
            } else if proof.state.is_pending() {
                (avail, pend.saturating_add(proof.amount))
            } else {
                (avail, pend)
            }
        })
}

/// Compute full multi-unit `WalletBalances` from wallet token events.
///
/// Top-level `total` / `available` / `pending` are strictly `"sat"`. Every non-`auth`
/// currency unit with a non-zero total is recorded in `by_unit`, deterministically
/// ordered by `cashu_unit_sort_key`.
pub(crate) fn compute_all_unit_balances(
    tokens: &[super::types::TokenData],
) -> crate::stores::cashu_cdk_bridge::WalletBalances {
    let mut totals: HashMap<String, (u64, u64)> = HashMap::new();
    for token in tokens {
        let unit = normalize_cashu_unit(&token.unit);
        if is_auth_unit(&unit) {
            continue;
        }
        let entry = totals.entry(unit).or_insert((0, 0));
        for proof in &token.proofs {
            if proof.state.is_spendable() {
                entry.0 = entry.0.saturating_add(proof.amount);
            } else if proof.state.is_pending() {
                entry.1 = entry.1.saturating_add(proof.amount);
            }
        }
    }
    let (sat_avail, sat_pend) = totals.get("sat").copied().unwrap_or((0, 0));
    let mut by_unit: Vec<crate::stores::cashu_cdk_bridge::UnitBalance> = totals
        .into_iter()
        .filter_map(|(unit, (available, pending))| {
            let total = available.saturating_add(pending);
            if total == 0 {
                return None;
            }
            Some(crate::stores::cashu_cdk_bridge::UnitBalance {
                unit,
                total,
                available,
                pending,
            })
        })
        .collect();
    by_unit.sort_compact_by_key(|b| cashu_unit_sort_key(&b.unit));
    crate::stores::cashu_cdk_bridge::WalletBalances {
        total: sat_avail.saturating_add(sat_pend),
        available: sat_avail,
        pending: sat_pend,
        by_unit,
    }
}

pub(super) fn non_sat_available_map(
    balances: &crate::stores::cashu_cdk_bridge::WalletBalances,
) -> BTreeMap<String, u64> {
    balances
        .by_unit
        .iter()
        .filter(|b| b.unit != "sat" && !is_auth_unit(&b.unit) && b.available > 0)
        .map(|b| (b.unit.clone(), b.available))
        .collect()
}

/// Atomically update tokens and recalculate multi-unit balances.
///
/// Drops the `WALLET_TOKENS` write lock BEFORE updating `WALLET_BALANCES` and
/// `CACHED_WALLET_BALANCES` to prevent nested signal borrow conflicts.
///
/// Safety: Mutates a copy first; only replaces on success (no partial mutation on error).
pub fn atomic_token_update<F>(mutate_fn: F) -> Result<u64, String>
where
    F: FnOnce(&mut Vec<super::types::TokenData>) -> Result<(), String>,
{
    let next_balances = {
        let store = WALLET_TOKENS.resolve();
        let mut data = store.data();
        let mut tokens_write = data.write();
        let mut working_copy = tokens_write.clone();
        mutate_fn(&mut working_copy)?;
        *tokens_write = working_copy;
        compute_all_unit_balances(&tokens_write)
    };
    let available = next_balances.available;
    if *crate::stores::cashu_cdk_bridge::WALLET_BALANCES.peek() != next_balances {
        *crate::stores::cashu_cdk_bridge::WALLET_BALANCES.write() = next_balances.clone();
    }
    if matches!(
        *WALLET_STATUS.peek(),
        WalletStatus::Ready | WalletStatus::Recovering
    ) {
        let other_units = non_sat_available_map(&next_balances);
        nostrblue_core::stores::wallet_balance_cache::update_cashu_balances(available, other_units);
    }
    Ok(available)
}
/// Atomically replace `event_ids_to_delete` in `WALLET_TOKENS` with `tokens_to_add`.
///
/// Filters out replaced event IDs BEFORE extending `tokens_to_add` so preserved
/// non-unspent (`Reserved`/`Pending`/`PendingSpent`) `TokenData` entries reusing
/// an original NIP-60 `event_id` are never wiped immediately after insertion.
/// Because `atomic_token_update` mutates a cloned working copy and commits
/// atomically, filter-before-extend preserves crash-safety with zero lost or
/// duplicate proofs.
pub fn atomic_token_replace(
    tokens_to_add: Vec<super::types::TokenData>,
    event_ids_to_delete: &[String],
) -> Result<u64, String> {
    atomic_token_update(|tokens| {
        if !event_ids_to_delete.is_empty() {
            tokens.retain(|t| !event_ids_to_delete.contains(&t.event_id));
        }
        tokens.extend(tokens_to_add);
        Ok(())
    })
}
/// Recalculate wallet balances from WALLET_TOKENS
///
/// This performs a standalone recomputation of balances from WALLET_TOKENS.
/// Note: `atomic_token_update` also updates WALLET_BALANCES as part of atomic
/// token mutations. Use this function for explicit balance refresh; use
/// atomic_token_update/atomic_token_replace for transactional token changes.
pub fn update_wallet_balances() {
    let next_balances = {
        let store = WALLET_TOKENS.resolve();
        let data = store.data();
        let tokens = data.peek();
        compute_all_unit_balances(&tokens)
    };
    let available = next_balances.available;
    if *crate::stores::cashu_cdk_bridge::WALLET_BALANCES.peek() != next_balances {
        *crate::stores::cashu_cdk_bridge::WALLET_BALANCES.write() = next_balances.clone();
    }
    if matches!(
        *WALLET_STATUS.peek(),
        WalletStatus::Ready | WalletStatus::Recovering
    ) {
        let other_units = non_sat_available_map(&next_balances);
        nostrblue_core::stores::wallet_balance_cache::update_cashu_balances(available, other_units);
    }
}
/// Load in-flight melt requests from IndexedDB (call on startup)
///
/// Restores the in-flight melt state from the previous session for recovery.
pub async fn load_in_flight_melt_requests() {
    if !crate::stores::cashu_cdk_bridge::is_initialized() {
        log::debug!("Skipping in-flight melt load: Cashu engine not initialized");
        return;
    }
    match super::engine_client::load_extra_json::<Vec<InFlightMeltRequest>>(
        "in_flight_melt_requests",
    )
    .await
    {
        Ok(Some(requests)) => {
            if !requests.is_empty() {
                log::info!(
                    "Loaded {} in-flight melt requests from storage",
                    requests.len()
                );
                {
                    let mut active_ops = ACTIVE_OPERATIONS.write();
                    for req in &requests {
                        active_ops.insert(req.transaction_id.clone());
                    }
                }
                *IN_FLIGHT_MELT_REQUESTS.write() = requests;
            }
        }
        Ok(None) => {
            log::debug!("No in-flight melt requests found in storage");
        }
        Err(e) => {
            log::warn!("Failed to load in-flight melt requests: {}", e);
        }
    }
}
/// Schedule persistence of pending secrets to local wallet storage
/// (IndexedDB on web, cdk-redb KV on native).
///
/// This ensures pending-at-mint state survives app restarts across platforms.
pub fn schedule_persist_pending_secrets() {
    #[cfg(any(feature = "web", feature = "cashu_native"))]
    {
        crate::platform::spawn::spawn_forever_catch_unwind(
            "cashu_persist_pending_secrets",
            persist_pending_secrets_impl(),
        );
    }
    #[cfg(not(any(feature = "web", feature = "cashu_native")))]
    {
        log::debug!("schedule_persist_pending_secrets: no-op without wallet localstore");
    }
}
/// Internal implementation for persisting pending secrets
async fn persist_pending_secrets_impl() {
    if !*crate::stores::cashu_cdk_bridge::WALLET_ENGINE_READY.peek() {
        log::debug!("Skipping pending secrets persistence: Cashu engine not initialized");
        return;
    }
    let secrets = PENDING_BY_MINT_SECRETS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if let Err(e) = super::engine_client::save_extra_json("pending_mint_secrets", &secrets).await {
        log::warn!("Failed to persist pending secrets: {}", e);
    } else {
        log::debug!(
            "Persisted {} pending secrets to Cashu localstore",
            secrets.len()
        );
    }
}
/// Load pending secrets from localstore (call on startup)
///
/// Restores the pending-at-mint state from the previous session.
pub async fn load_pending_secrets() {
    if !*crate::stores::cashu_cdk_bridge::WALLET_ENGINE_READY.peek() {
        log::debug!("Skipping pending secrets load: Cashu engine not initialized");
        return;
    }
    match super::engine_client::load_extra_json::<HashMap<String, u64>>("pending_mint_secrets")
        .await
    {
        Ok(Some(secrets)) => {
            if !secrets.is_empty() {
                log::info!("Loaded {} pending mint secrets from storage", secrets.len());
                *PENDING_BY_MINT_SECRETS
                    .write()
                    .unwrap_or_else(|e| e.into_inner()) = secrets;
            }
        }
        Ok(None) => {
            log::debug!("No pending secrets found in storage");
        }
        Err(e) => {
            log::warn!("Failed to load pending secrets: {}", e);
        }
    }
}
/// Clean up expired pending secrets (older than 1 hour)
///
/// Pending proofs should resolve within a reasonable time.
/// This prevents stale entries from accumulating indefinitely.
pub async fn cleanup_expired_pending_secrets() {
    const ONE_HOUR_SECS: u64 = 60 * 60;
    let now = crate::platform::timestamp::now_secs();
    let (before_count, removed_count) = {
        let mut secrets = PENDING_BY_MINT_SECRETS
            .write()
            .unwrap_or_else(|e| e.into_inner());
        let before = secrets.len();
        secrets.retain(|_, timestamp| now.saturating_sub(*timestamp) < ONE_HOUR_SECS);
        let after = secrets.len();
        (before, before - after)
    };
    if removed_count > 0 {
        log::info!(
            "Cleaned up {} expired pending secrets ({} remaining)",
            removed_count,
            before_count - removed_count
        );
        persist_pending_secrets_impl().await;
    }
}
/// Sync state for incremental Nostr event fetching
/// Tracks last sync timestamps to avoid fetching all events every time
pub static SYNC_STATE: GlobalSignal<Option<SyncState>> = Signal::global(|| None);
/// Pending Nostr events (offline queue)
pub static PENDING_NOSTR_EVENTS: GlobalSignal<Vec<PendingNostrEvent>> = Signal::global(Vec::new);
/// Global signal for pending mint quotes (lightning receive)
///
/// DEPRECATION TRACK (native saga adoption S3): cdk 0.18's issue sagas +
/// native `Transaction` ledger durably cover unissued quotes; `recovery_union`
/// merges both views. Once the dual-read has soaked, this store becomes an
/// ephemeral UI projection only (removal staged with S4).
pub static PENDING_MINT_QUOTES: GlobalStore<PendingMintQuotesStore> =
    Global::new(PendingMintQuotesStore::default);
/// Global store for pending melt quotes (lightning send)
///
/// DEPRECATION TRACK (native saga adoption S3): see PENDING_MINT_QUOTES.
pub static PENDING_MELT_QUOTES: GlobalStore<PendingMeltQuotesStore> =
    Global::new(PendingMeltQuotesStore::default);
/// Global signal for melt progress (lightning payment progress)
pub static MELT_PROGRESS: GlobalSignal<Option<MeltProgress>> = Signal::global(|| None);
/// Global signal for transfer progress (cross-mint transfer)
pub static TRANSFER_PROGRESS: GlobalSignal<Option<TransferProgress>> = Signal::global(|| None);
/// Global signal for payment request progress (NUT-18)
pub static PAYMENT_REQUEST_PROGRESS: GlobalSignal<Option<PaymentRequestProgress>> =
    Signal::global(|| None);
/// Pending payment requests waiting for payment
pub static PENDING_PAYMENT_REQUESTS: std::sync::LazyLock<
    std::sync::Mutex<HashMap<String, NostrPaymentWaitInfo>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));
/// Counter backups for mint removal/re-addition
/// When a mint is removed, its proof counters are backed up here
/// When the same mint is re-added, counters are restored
pub static COUNTER_BACKUPS: GlobalSignal<Vec<CounterBackup>> = Signal::global(Vec::new);
/// NIP-78 d-tag identifier for Cashu wallet terms agreement
pub const TERMS_D_TAG: &str = "nostr.blue/cashu/terms";
/// Maximum number of proofs to sync at once (NUT-07 state check)
pub const MAX_SYNC_INPUT_SIZE: usize = 200;
/// RAII guard for in-flight send/swap tracking cleanup
/// Follows CDK pattern: decrement on all exit paths (success, error, panic)
pub struct InFlightGuard {
    tx_id: Option<String>,
}
impl InFlightGuard {
    pub fn new(tx_id: String) -> Self {
        Self { tx_id: Some(tx_id) }
    }
    /// Dismiss guard - call on success when manual cleanup is done
    pub fn dismiss(&mut self) {
        self.tx_id = None;
    }
}
impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if let Some(ref tx_id) = self.tx_id {
            remove_in_flight_send_request(tx_id);
            log::debug!("In-flight guard auto-cleaned tx_id: {}", tx_id);
        }
    }
}
/// Guard that releases the mint lock when dropped (RAII pattern)
pub struct MintOperationGuard {
    mint_url: String,
}
impl MintOperationGuard {
    /// `mint_url` is stored in its normalized lock-key form so that `Drop`
    /// always releases exactly the key `try_acquire_mint_lock` inserted,
    /// whatever spelling of the URL the caller hands in.
    pub fn new(mint_url: String) -> Self {
        Self {
            mint_url: mint_lock_key(&mint_url),
        }
    }
}
impl Drop for MintOperationGuard {
    fn drop(&mut self) {
        MINT_OPERATION_LOCK.write().remove(&self.mint_url);
        log::debug!("Released operation lock for mint: {}", self.mint_url);
    }
}
/// Canonical lock key for a mint.
///
/// Raw mint URL strings are not canonical: `https://mint.example` and
/// `https://mint.example/` (or a bare `mint.example`) name the same mint, so
/// keying the lock by the raw string would hand out two different locks for
/// one mint and let two operations on it run at the same time. Every lock is
/// therefore keyed by the normalized URL, which is the same canonical form
/// `mint_matches` compares by. Idempotent.
fn mint_lock_key(mint_url: &str) -> String {
    super::utils::normalize_mint_url(mint_url)
}
/// Whether an operation lock is currently held for `mint_url`.
pub fn is_mint_locked(mint_url: &str) -> bool {
    let key = mint_lock_key(mint_url);
    MINT_OPERATION_LOCK.peek().contains(&key)
}
/// Try to acquire an operation lock for a mint
/// Returns None if the mint is already being operated on
pub fn try_acquire_mint_lock(mint_url: &str) -> Option<MintOperationGuard> {
    let key = mint_lock_key(mint_url);
    let mut locks = MINT_OPERATION_LOCK.write();
    if locks.contains(&key) {
        log::warn!("Operation already in progress for mint: {}", mint_url);
        None
    } else {
        locks.insert(key);
        log::debug!("Acquired operation lock for mint: {}", mint_url);
        Some(MintOperationGuard::new(mint_url.to_string()))
    }
}
/// Clear shared Cashu engine connection (e.g., on logout)
pub fn clear_shared_localstore() {
    *crate::stores::cashu_cdk_bridge::WALLET_ENGINE_READY.write() = false;
    super::engine_client::shutdown_sync();
    log::info!("Cleared Cashu engine state");
}
/// Reset all wallet state (for logout or wallet reset)
pub fn reset_wallet_state() {
    *WALLET_STATE.write() = None;
    {
        let store = WALLET_TOKENS.resolve();
        let mut data = store.data();
        data.write().clear();
    }
    {
        let store = WALLET_HISTORY.resolve();
        let mut data = store.data();
        data.write().clear();
    }
    *WALLET_STATUS.write() = WalletStatus::Uninitialized;
    *SEED_RECOVERY_IN_PROGRESS.write() = false;
    *SEED_RECOVERY_STATUS.write() = None;
    *crate::stores::cashu_cdk_bridge::WALLET_BALANCES.write() =
        crate::stores::cashu_cdk_bridge::WalletBalances::default();
    *TERMS_ACCEPTED.write() = None;
    MINT_CAPABILITIES.resolve().clear_entries();
    MINT_OPERATION_LOCK.write().clear();
    PROOF_EVENT_MAP
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    // The proof counters of the mints this wallet removed. They belong to the
    // wallet being wiped: left here, a wallet created after the next login
    // that adds one of those mints starts from the previous wallet's counter.
    COUNTER_BACKUPS.write().clear();
    ACTIVE_TRANSACTIONS.write().clear();
    PENDING_BY_MINT_SECRETS
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    IN_FLIGHT_MELT_REQUESTS.write().clear();
    IN_FLIGHT_SEND_REQUESTS.write().clear();
    ACTIVE_OPERATIONS.write().clear();
    *SYNC_STATE.write() = None;
    clear_shared_localstore();
    PENDING_NOSTR_EVENTS.write().clear();
    *MELT_PROGRESS.write() = None;
    *TRANSFER_PROGRESS.write() = None;
    *PAYMENT_REQUEST_PROGRESS.write() = None;
    PENDING_PAYMENT_REQUESTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    super::ws::close_all_connections();
    {
        let store = PENDING_MINT_QUOTES.resolve();
        let mut data = store.data();
        data.write().clear();
    }
    {
        let store = PENDING_MELT_QUOTES.resolve();
        let mut data = store.data();
        data.write().clear();
    }
    super::nutzap_signals::clear_nutzap_state();
    super::internal::clear_mint_recovery_state();
    super::mpp::clear_mpp_cache();
    log::info!("Reset all wallet state");
}

/// Remove a specific melt quote by ID from the pending melt quotes signal
pub fn remove_melt_quote(quote_id: &str) {
    let mut data = PENDING_MELT_QUOTES.resolve().data();
    data.write().retain(|q| q.quote_id != quote_id);
}

/// Find a pending mint quote by ID
pub fn find_mint_quote(quote_id: &str) -> Option<MintQuoteInfo> {
    PENDING_MINT_QUOTES
        .resolve()
        .data()
        .peek()
        .iter()
        .find(|q| q.quote_id == quote_id)
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::{
        atomic_token_replace, compute_sat_balances, mint_lock_key, WalletTokensStoreStoreExt,
        WALLET_TOKENS,
    };
    use crate::stores::cashu::types::{ProofData, ProofState, TokenData};
    use dioxus::prelude::*;

    fn proof(amount: u64, state: ProofState) -> ProofData {
        ProofData {
            id: "00ad268c4d1f5826".to_string(),
            amount,
            secret: format!("sec-{amount}-{state:?}"),
            c: "02".to_string(),
            witness: None,
            dleq: None,
            p2pk_e: None,
            state,
            transaction_id: None,
            state_set_at: None,
        }
    }

    #[test]
    fn compute_sat_balances_filters_unit_and_proof_states() {
        let tokens = vec![
            TokenData {
                event_id: "evt-sat".to_string(),
                mint: "https://mint.example".to_string(),
                unit: "sat".to_string(),
                proofs: vec![
                    proof(100, ProofState::Unspent),
                    proof(50, ProofState::Pending),
                    proof(25, ProofState::Reserved),
                    proof(15, ProofState::PendingSpent),
                    proof(999, ProofState::Spent),
                ],
                created_at: 1,
            },
            TokenData {
                event_id: "evt-msat".to_string(),
                mint: "https://mint.example".to_string(),
                unit: "msat".to_string(),
                proofs: vec![
                    proof(50_000, ProofState::Unspent),
                    proof(10_000, ProofState::Pending),
                ],
                created_at: 2,
            },
            TokenData {
                event_id: "evt-usd".to_string(),
                mint: "https://mint.example".to_string(),
                unit: "usd".to_string(),
                proofs: vec![proof(500, ProofState::Unspent)],
                created_at: 3,
            },
        ];

        assert_eq!(compute_sat_balances(&tokens), (100, 90));

        let multi = super::compute_all_unit_balances(&tokens);
        assert_eq!(multi.available, 100);
        assert_eq!(multi.pending, 90);
        assert_eq!(multi.total, 190);
        assert_eq!(multi.by_unit.len(), 3);
        assert_eq!(multi.by_unit[0].unit, "sat");
        assert_eq!(multi.by_unit[1].unit, "msat");
        assert_eq!(multi.by_unit[1].available, 50_000);
        assert_eq!(multi.by_unit[1].pending, 10_000);
        assert_eq!(multi.by_unit[2].unit, "usd");
        assert_eq!(multi.by_unit[2].available, 500);
        assert_eq!(multi.by_unit[2].pending, 0);
    }

    #[test]
    fn mint_lock_key_treats_trailing_slash_and_bare_host_as_the_same_mint() {
        let canonical = mint_lock_key("https://mint.example");
        assert_eq!(mint_lock_key("https://mint.example/"), canonical);
        assert_eq!(mint_lock_key("https://mint.example//"), canonical);
        assert_eq!(mint_lock_key("mint.example"), canonical);
        assert_eq!(mint_lock_key("  https://mint.example/  "), canonical);
        assert_eq!(canonical, "https://mint.example");
    }

    #[test]
    fn mint_lock_key_separates_different_mints() {
        let a = mint_lock_key("https://mint.example");
        let b = mint_lock_key("https://other.example");
        let c = mint_lock_key("https://mint.example:3338");
        let d = mint_lock_key("https://mint.example/v1");
        assert_ne!(a, b, "different hosts are different mints");
        assert_ne!(a, c, "different ports are different mints");
        assert_ne!(
            a, d,
            "different paths are different mints (same rule as mint_matches)"
        );
        // The slash variants of two distinct mints must not collapse together.
        assert_ne!(
            mint_lock_key("https://mint.example/"),
            mint_lock_key("https://other.example/")
        );
    }

    #[test]
    fn mint_lock_key_is_idempotent() {
        // `MintOperationGuard::new` re-normalizes the key it is handed, so the
        // released key must equal the inserted one.
        for url in [
            "https://mint.example/",
            "mint.example",
            "https://mint.example/v1/",
        ] {
            let key = mint_lock_key(url);
            assert_eq!(
                mint_lock_key(&key),
                key,
                "key of {url} must be a fixed point"
            );
        }
    }

    #[test]
    fn atomic_token_replace_filters_before_extend_preserving_reused_event_ids() {
        let dom = VirtualDom::new(VNode::empty);
        dom.in_scope(ScopeId::ROOT, || {
            let mk_proof = |secret: &str, amount: u64, state: ProofState| ProofData {
                id: "009a1f293253e41e".to_string(),
                amount,
                secret: secret.to_string(),
                c: "02".to_string() + &"11".repeat(32),
                witness: None,
                dleq: None,
                p2pk_e: None,
                state,
                transaction_id: None,
                state_set_at: None,
            };

            *WALLET_TOKENS.resolve().data().write() = vec![TokenData {
                event_id: "ev-orig".to_string(),
                mint: "https://mint.example".to_string(),
                unit: "sat".to_string(),
                proofs: vec![
                    mk_proof("sec-old-unspent", 100, ProofState::Unspent),
                    mk_proof("sec-pending-send", 40, ProofState::PendingSpent),
                ],
                created_at: 10,
            }];

            // Preserved non-unspent proof reuses original `ev-orig` while new change uses `ev-new`.
            let preserved = TokenData {
                event_id: "ev-orig".to_string(),
                mint: "https://mint.example".to_string(),
                unit: "sat".to_string(),
                proofs: vec![mk_proof("sec-pending-send", 40, ProofState::PendingSpent)],
                created_at: 11,
            };
            let replacement = TokenData {
                event_id: "ev-new".to_string(),
                mint: "https://mint.example".to_string(),
                unit: "sat".to_string(),
                proofs: vec![mk_proof("sec-change", 60, ProofState::Unspent)],
                created_at: 12,
            };

            let avail = atomic_token_replace(vec![preserved, replacement], &["ev-orig".to_string()])
                .expect("atomic_token_replace must succeed");
            assert_eq!(avail, 60);

            let tokens = WALLET_TOKENS.resolve().data().peek().clone();
            assert_eq!(tokens.len(), 2);
            let kept_orig = tokens
                .iter()
                .find(|t| t.event_id == "ev-orig")
                .expect("preserved non-unspent token reusing ev-orig must survive");
            assert_eq!(kept_orig.proofs.len(), 1);
            assert_eq!(kept_orig.proofs[0].secret, "sec-pending-send");
            assert_eq!(kept_orig.proofs[0].state, ProofState::PendingSpent);

            let kept_new = tokens
                .iter()
                .find(|t| t.event_id == "ev-new")
                .expect("replacement token must be present");
            assert_eq!(kept_new.proofs.len(), 1);
            assert_eq!(kept_new.proofs[0].secret, "sec-change");
        });
    }
}
