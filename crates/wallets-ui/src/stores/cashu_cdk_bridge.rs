//! Cashu Engine Bridge Module
//!
//! Bridges the platform Cashu CDK engine (in-process `nostrblue-cashu-engine`
//! on native Desktop/Android, lazy `/cashu-worker.js` WASM sidecar on Web) with
//! Dioxus reactive signals for UI reactivity.

use std::collections::{BTreeMap, HashMap, HashSet};

use dioxus::prelude::*;
use nostrblue_protocol::cashu_types::{
    normalize_cashu_unit, CashuWorkerRequest, CashuWorkerResponse,
};
use zeroize::Zeroize;

use super::cashu::engine_client;
use super::cashu::proofs::proof_info_dto_to_proof_data;
use super::cashu::{
    ProofData, TokenData, WalletStatus, WalletTokensStoreStoreExt, WALLET_STATE, WALLET_STATUS,
    WALLET_TOKENS,
};

#[cfg_attr(feature = "cashu_native", allow(dead_code))]
const LEGACY_CLAIMED_GLOBAL_MARKER: &str = "nostr.blue/cashu_db_legacy_claimed_v1";
#[cfg_attr(feature = "cashu_native", allow(dead_code))]
const LEGACY_IMPORT_MARKER: &str = "nostr.blue/cashu_db_imported/";

/// Whether the Cashu CDK engine (native host or Web Worker) is initialized.
pub static WALLET_ENGINE_READY: GlobalSignal<bool> = Signal::global(|| false);

/// Non-reactive check for whether the Cashu engine is initialized and ready.
pub fn is_wallet_engine_ready() -> bool {
    *WALLET_ENGINE_READY.peek()
}

/// Per-unit Cashu balance breakdown (amounts are in minor units of [`Self::unit`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UnitBalance {
    /// Canonical lowercase currency unit (`"sat"`, `"msat"`, `"usd"`, `"eur"`, ...).
    pub unit: String,
    pub total: u64,
    pub available: u64,
    pub pending: u64,
}

/// Balance breakdown for UI display.
///
/// Top-level `total` / `available` / `pending` are strictly `"sat"` so Bitcoin
/// totals, FX conversion, and payment routing can never be polluted by fiat or
/// custom mint units. All non-`auth` unit balances (including `"sat"` when non-zero)
/// appear in [`Self::by_unit`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WalletBalances {
    pub total: u64,
    pub available: u64,
    pub pending: u64,
    pub by_unit: Vec<UnitBalance>,
}

impl WalletBalances {
    /// Look up the balance entry for a specific unit (case-insensitive).
    pub fn unit_balance(&self, unit: &str) -> Option<&UnitBalance> {
        let norm = normalize_cashu_unit(unit);
        self.by_unit.iter().find(|b| b.unit == norm)
    }

    /// Spendable minor units for `unit` (`0` if absent).
    pub fn available_for_unit(&self, unit: &str) -> u64 {
        self.unit_balance(unit).map(|b| b.available).unwrap_or(0)
    }

    /// Iterator over non-sat unit balances with a non-zero total.
    pub fn non_sat_units(&self) -> impl Iterator<Item = &UnitBalance> {
        self.by_unit
            .iter()
            .filter(|b| b.unit != "sat" && b.total > 0)
    }
}

/// Global signal for balance breakdown.
pub static WALLET_BALANCES: GlobalSignal<WalletBalances> = Signal::global(WalletBalances::default);

/// Initialize the Cashu engine with the given 64-byte seed and initial mint list.
pub async fn init_multi_wallet(
    mut seed: [u8; 64],
    initial_mints: Vec<String>,
) -> Result<(), String> {
    let session_gen = crate::stores::auth_store::session_generation();
    log::info!(
        "Initializing Cashu engine with {} initial mint(s)",
        initial_mints.len()
    );
    let seed_hex = hex::encode(seed);
    seed.zeroize();

    let account_pubkey_hex = crate::stores::auth_store::get_pubkey()
        .and_then(|pubkey| crate::utils::nips::nip19::normalize_pubkey(&pubkey).ok());
    let seed_tag = super::cashu::internal::active_seed_db_tag();

    #[cfg(not(target_arch = "wasm32"))]
    let proxy_url = crate::stores::ui::settings_store::get_proxy_url();
    #[cfg(target_arch = "wasm32")]
    let proxy_url = None;

    #[cfg(feature = "cashu_native")]
    let data_dir = Some(
        crate::platform::storage::data_dir()
            .to_string_lossy()
            .into_owned(),
    );
    #[cfg(not(feature = "cashu_native"))]
    let data_dir = None;

    let prefix_opt = account_pubkey_hex
        .as_deref()
        .and_then(|h| h.get(..16))
        .map(str::to_string);
    #[cfg(not(feature = "cashu_native"))]
    let legacy_claimed_on_host =
        crate::platform::storage::get::<String>(LEGACY_CLAIMED_GLOBAL_MARKER).is_ok();
    #[cfg(feature = "cashu_native")]
    let legacy_claimed_on_host = false;

    #[cfg(not(feature = "cashu_native"))]
    let legacy_per_account_claimed_on_host = prefix_opt
        .as_deref()
        .is_some_and(|p| {
            crate::platform::storage::get::<String>(&format!("{LEGACY_IMPORT_MARKER}{p}")).is_ok()
        });
    #[cfg(feature = "cashu_native")]
    let legacy_per_account_claimed_on_host = false;

    let resp = engine_client::call_cashu_engine_str(CashuWorkerRequest::Init {
        seed_hex,
        account_pubkey_hex,
        seed_tag,
        initial_mints,
        proxy_url,
        data_dir,
        legacy_claimed_on_host,
        legacy_per_account_claimed_on_host,
    })
    .await?;

    if !crate::stores::auth_store::session_current(session_gen) {
        engine_client::shutdown_sync();
        return Err("Session changed during Cashu engine initialization".to_string());
    }

    #[cfg(not(feature = "cashu_native"))]
    if let CashuWorkerResponse::InitOutcome {
        legacy_claim_stamp: Some(stamp),
    } = resp
    {
        let _ = crate::platform::storage::set(LEGACY_CLAIMED_GLOBAL_MARKER, &stamp);
        if let Some(ref prefix) = prefix_opt {
            let _ = crate::platform::storage::set(&format!("{LEGACY_IMPORT_MARKER}{prefix}"), &stamp);
        }
    }
    #[cfg(feature = "cashu_native")]
    let _ = (resp, prefix_opt);

    *WALLET_ENGINE_READY.write() = true;
    log::info!("Cashu engine initialized successfully");
    Ok(())
}

/// Rebuild the active native `WalletRepository` so a newly changed proxy URL
/// takes effect immediately on all mint connections.
#[cfg(not(target_arch = "wasm32"))]
pub async fn reapply_proxy() -> Result<(), String> {
    let session_gen = crate::stores::auth_store::session_generation();
    if !*WALLET_ENGINE_READY.peek() {
        return Ok(());
    }
    let mut seen = HashSet::new();
    let mut mints: Vec<nostr::types::url::Url> = Vec::new();
    if let Some(state) = WALLET_STATE.peek().as_ref() {
        for m in &state.mints {
            if let Ok(u) = nostr::types::url::Url::parse(m)
                && seen.insert(u.as_str().trim_end_matches('/').to_ascii_lowercase())
            {
                mints.push(u);
            }
        }
    }
    for existing in list_mints().await {
        if let Ok(u) = nostr::types::url::Url::parse(&existing)
            && seen.insert(u.as_str().trim_end_matches('/').to_ascii_lowercase())
        {
            mints.push(u);
        }
    }
    if !crate::stores::auth_store::session_current(session_gen) || !*WALLET_ENGINE_READY.peek() {
        return Ok(());
    }
    super::cashu::internal::init_multi_mint_wallet(&mints).await?;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Ok(());
    }
    let _ = sync_wallet_state().await;
    Ok(())
}

/// Add a mint to the Cashu engine without triggering a full state sync.
pub async fn add_mint_without_sync(mint_url: &str) -> Result<(), String> {
    if !*WALLET_ENGINE_READY.peek() {
        return Err("WalletRepository not initialized".to_string());
    }
    let _ = engine_client::call_cashu_engine_str(CashuWorkerRequest::AddMint {
        mint_url: mint_url.to_string(),
        units: Vec::new(),
    })
    .await?;
    Ok(())
}

/// Add a mint to the Cashu engine and sync wallet state.
pub async fn add_mint(mint_url: &str) -> Result<(), String> {
    add_mint_without_sync(mint_url).await?;
    sync_wallet_state().await?;
    Ok(())
}

/// Check if a mint exists in the Cashu engine.
pub async fn has_mint(mint_url: &str) -> bool {
    if !*WALLET_ENGINE_READY.peek() {
        return false;
    }
    matches!(
        engine_client::call_cashu_engine_str(CashuWorkerRequest::HasMint {
            mint_url: mint_url.to_string(),
        })
        .await,
        Ok(CashuWorkerResponse::Bool { value: true })
    )
}

/// List all mint URLs currently loaded in the Cashu engine.
pub async fn list_mints() -> Vec<String> {
    if !*WALLET_ENGINE_READY.peek() {
        return Vec::new();
    }
    match engine_client::call_cashu_engine_str(CashuWorkerRequest::ListMints).await {
        Ok(CashuWorkerResponse::Strings { values }) => values,
        _ => Vec::new(),
    }
}

fn should_skip_locked_mint(mint_norm: &str, allowed_locked_mints: &HashSet<String>) -> bool {
    !allowed_locked_mints.contains(mint_norm) && super::cashu::signals::is_mint_locked(mint_norm)
}

/// Sync Cashu engine localstore state to Dioxus signals.
pub async fn sync_wallet_state() -> Result<(), String> {
    sync_wallet_state_inner(&HashSet::new()).await
}

/// Sync Cashu engine state while reconciling `mint_url` even though the caller
/// currently holds its `MintOperationGuard`.
pub async fn sync_wallet_state_for_mint(mint_url: &str) -> Result<(), String> {
    let mut allowed = HashSet::with_capacity(1);
    allowed.insert(super::cashu::normalize_mint_url(mint_url));
    sync_wallet_state_inner(&allowed).await
}

/// Sync Cashu engine state while reconciling all `mint_urls` whose locks are
/// held by the caller.
pub async fn sync_wallet_state_for_mints(mint_urls: &[String]) -> Result<(), String> {
    let allowed: HashSet<String> = mint_urls
        .iter()
        .map(|m| super::cashu::normalize_mint_url(m))
        .collect();
    sync_wallet_state_inner(&allowed).await
}

async fn sync_wallet_state_inner(allowed_locked_mints: &HashSet<String>) -> Result<(), String> {
    let session_gen = crate::stores::auth_store::session_generation();
    if !*WALLET_ENGINE_READY.peek() {
        log::debug!("sync_wallet_state: Cashu engine not initialized");
        return Ok(());
    }
    let all_non_spent =
        match engine_client::call_cashu_engine_str(CashuWorkerRequest::ListAllNonSpentProofs)
            .await?
        {
            CashuWorkerResponse::ProofInfos { proofs } => proofs,
            other => {
                return Err(format!(
                    "Unexpected ListAllNonSpentProofs response: {other:?}"
                ));
            }
        };

    // Guard against account switch or logout while awaiting the engine so stale
    // proofs from Account A can never overwrite Account B's signals or status.
    if !crate::stores::auth_store::session_current(session_gen) || !*WALLET_ENGINE_READY.peek() {
        return Ok(());
    }

    let existing_tokens = WALLET_TOKENS.resolve().data().peek().clone();
    let mut secret_to_owner: HashMap<String, (String, u64)> = HashMap::new();
    let mut tokens: Vec<TokenData> = Vec::new();
    let mut preserved_locked_mints: HashSet<String> = HashSet::new();
    for existing in &existing_tokens {
        let mint_norm = super::cashu::normalize_mint_url(&existing.mint);
        if should_skip_locked_mint(&mint_norm, allowed_locked_mints) {
            preserved_locked_mints.insert(mint_norm);
            tokens.push(existing.clone());
            continue;
        }
        if !existing.event_id.is_empty() {
            for p in &existing.proofs {
                secret_to_owner.insert(
                    p.secret.clone(),
                    (existing.event_id.clone(), existing.created_at),
                );
            }
        }
    }

    type GroupedMintProofs = BTreeMap<(String, String), BTreeMap<(String, u64), Vec<ProofData>>>;
    let mut by_mint_unit: GroupedMintProofs = BTreeMap::new();
    let mut synced_secrets: HashSet<String> = HashSet::new();
    for info in all_non_spent {
        let mint_str = super::cashu::normalize_mint_url(&info.mint_url);
        if preserved_locked_mints.contains(&mint_str)
            || should_skip_locked_mint(&mint_str, allowed_locked_mints)
        {
            continue;
        }
        let unit_str = normalize_cashu_unit(&info.unit);
        if nostrblue_protocol::cashu_types::is_auth_unit(&unit_str) {
            continue;
        }
        let proof_data = proof_info_dto_to_proof_data(&info);
        if proof_data.state == super::cashu::ProofState::Spent {
            continue;
        }
        synced_secrets.insert(proof_data.secret.clone());
        let owner = secret_to_owner
            .get(&proof_data.secret)
            .cloned()
            .unwrap_or_else(|| (String::new(), 0));
        by_mint_unit
            .entry((mint_str, unit_str))
            .or_default()
            .entry(owner)
            .or_default()
            .push(proof_data);
    }

    for ((mint_str, unit_str), grouped) in by_mint_unit {
        for ((event_id, created_at), proof_data) in grouped {
            tokens.push(TokenData {
                event_id,
                mint: mint_str.clone(),
                unit: unit_str.clone(),
                proofs: proof_data,
                created_at,
            });
        }
    }

    // Preserve any local `pending_*` entries on unlocked mints whose proofs have
    // not yet been recorded in localstore or confirmed on relays.
    for existing in &existing_tokens {
        let mint_norm = super::cashu::normalize_mint_url(&existing.mint);
        if preserved_locked_mints.contains(&mint_norm)
            || !existing.event_id.starts_with("pending_")
        {
            continue;
        }
        let missing_proofs: Vec<ProofData> = existing
            .proofs
            .iter()
            .filter(|p| !synced_secrets.contains(&p.secret))
            .cloned()
            .collect();
        if !missing_proofs.is_empty() {
            tokens.push(TokenData {
                event_id: existing.event_id.clone(),
                mint: existing.mint.clone(),
                unit: existing.unit.clone(),
                proofs: missing_proofs,
                created_at: existing.created_at,
            });
        }
    }

    *WALLET_TOKENS.resolve().data().write() = tokens;
    super::cashu::proofs::rebuild_proof_event_map();
    super::cashu::signals::update_wallet_balances();
    super::cashu::migration::prune_unswept_legacy_secrets_from_wallet();
    *WALLET_STATUS.write() = WalletStatus::Ready;
    let balance = WALLET_BALANCES.peek().available;
    log::debug!("Synced wallet state: {} sats available", balance);
    Ok(())
}

/// Clear the Cashu engine and all related UI signals (for logout).
pub fn clear_multi_wallet() {
    *WALLET_ENGINE_READY.write() = false;
    engine_client::shutdown_sync();
    *WALLET_BALANCES.write() = WalletBalances::default();
    *WALLET_TOKENS.resolve().data().write() = Vec::new();
    *WALLET_STATUS.write() = WalletStatus::Uninitialized;
    *WALLET_STATE.write() = None;
    log::info!("Cleared Cashu engine and all wallet signals");
}

/// Check if the Cashu engine is initialized.
pub fn is_initialized() -> bool {
    *WALLET_ENGINE_READY.read()
}

#[cfg(test)]
mod sync_lock_tests {
    use super::should_skip_locked_mint;
    use dioxus::prelude::*;
    use std::collections::HashSet;

    #[test]
    fn sync_reconciles_caller_locked_mint_while_skipping_other_locked_mints() {
        let dom = VirtualDom::new(VNode::empty);
        dom.in_scope(ScopeId::ROOT, || {
            let mint_a = "https://mint-a.example";
            let mint_b = "https://mint-b.example";
            let _guard_a = crate::stores::cashu::signals::try_acquire_mint_lock(mint_a)
                .expect("acquire lock on mint_a");
            let _guard_b = crate::stores::cashu::signals::try_acquire_mint_lock(mint_b)
                .expect("acquire lock on mint_b");

            let empty = HashSet::new();
            assert!(should_skip_locked_mint(mint_a, &empty));
            assert!(should_skip_locked_mint(mint_b, &empty));

            let mut allowed_a = HashSet::new();
            allowed_a.insert(mint_a.to_string());
            assert!(
                !should_skip_locked_mint(mint_a, &allowed_a),
                "caller holding mint_a's lock must reconcile mint_a"
            );
            assert!(
                should_skip_locked_mint(mint_b, &allowed_a),
                "unrelated locked mint_b must still be skipped"
            );
        });
    }
}
