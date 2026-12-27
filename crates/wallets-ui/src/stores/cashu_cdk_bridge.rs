//! CDK Bridge Module
//!
//! This module bridges CDK's WalletRepository with Dioxus reactive signals.
//! It provides synchronization between CDK's internal state and Dioxus GlobalSignals
//! for UI reactivity.
use super::cashu::{
    DleqData, ProofData, ProofState, TokenData, WalletStatus, WalletTokensStoreStoreExt,
    WALLET_STATE, WALLET_STATUS, WALLET_TOKENS,
};
use cdk::nuts::{CurrencyUnit, State};
use cdk::wallet::{WalletRepository, WalletRepositoryBuilder};
use cdk_common::database::WalletDatabase;
use dioxus::prelude::*;
use std::collections::BTreeMap;
use std::sync::Arc;
/// Global WalletRepository instance
/// Replaces the previous WALLET_CACHE HashMap approach
pub static MULTI_WALLET: GlobalSignal<Option<Arc<WalletRepository>>> = Signal::global(|| None);
/// Balance breakdown for UI display
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WalletBalances {
    pub total: u64,
    pub available: u64,
    pub pending: u64,
}
/// Global signal for balance breakdown
pub static WALLET_BALANCES: GlobalSignal<WalletBalances> = Signal::global(WalletBalances::default);
/// Build per-mint `WalletConfig`.
///
/// On `wasm32`, `cdk-common 0.18.8`'s persisted `TokenBucket::ensure_started()`
/// spawns a background writer via `tokio::task::spawn_local` (even when rate
/// limiting is disabled), which panics under Dioxus WASM's
/// `wasm_bindgen_futures` executor (`spawn_local called from outside of a
/// task::LocalSet`). Supplying plain `HttpClient` / `AuthHttpClient` connectors
/// bypasses `RateLimitedTransport` completely so no Tokio `LocalSet` is needed.
fn wallet_config_for_mint(mint_url: &cdk::mint_url::MintUrl) -> cdk::wallet::WalletConfig {
    let config = cdk::wallet::WalletConfig::new()
        .with_target_proof_count(5)
        .with_metadata_cache_ttl(Some(std::time::Duration::from_secs(3600)));
    #[cfg(target_arch = "wasm32")]
    let config = config
        .with_mint_connector(Arc::new(cdk::wallet::HttpClient::new(
            mint_url.clone(),
            None,
        )))
        .with_auth_connector(Arc::new(cdk::wallet::AuthHttpClient::new(
            mint_url.clone(),
            None,
        )));
    #[cfg(not(target_arch = "wasm32"))]
    let _ = mint_url;
    config
}

/// Initialize the WalletRepository with the given seed and localstore
pub async fn init_multi_wallet(
    localstore: super::wallet_database::SharedLocalstore,
    seed: [u8; 64],
) -> Result<Arc<WalletRepository>, String> {
    log::info!("Initializing WalletRepository");
    let mut builder = WalletRepositoryBuilder::new()
        .localstore(localstore.erased())
        .seed(seed);
    #[cfg(target_arch = "wasm32")]
    {
        builder = builder.with_rate_limiting_disabled();
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(proxy_spec) = crate::stores::ui::settings_store::get_proxy_url() {
        let trimmed = proxy_spec.trim();
        if !trimmed.is_empty() {
            let normalized = if let Some(rest) = trimmed.strip_prefix("onion://") {
                format!("socks5h://{rest}")
            } else if let Some(rest) = trimmed.strip_prefix("socks5://") {
                format!("socks5h://{rest}")
            } else if trimmed.contains("://") {
                trimmed.to_string()
            } else {
                format!("socks5h://{trimmed}")
            };
            let parsed_proxy = url::Url::parse(&normalized).map_err(|e| {
                format!("Invalid proxy URL '{trimmed}' for Cashu WalletRepository (failing closed): {e}")
            })?;
            if parsed_proxy.host_str().is_none() || parsed_proxy.port().is_none() {
                return Err(format!(
                    "Invalid proxy URL '{trimmed}' for Cashu WalletRepository (must include host and port)"
                ));
            }
            log::info!("Configuring Cashu WalletRepository with native proxy");
            builder = builder.proxy_url(parsed_proxy);
        }
    }
    let repo = builder
        .build()
        .await
        .map_err(|e| format!("Failed to create WalletRepository: {}", e))?;
    // `WalletRepositoryBuilder::build` pre-loads persisted mints via
    // `load_wallets()` with `config = None`, which attaches CDK's default
    // `RateLimitedHttpClient`. On WASM, re-bind every pre-loaded wallet to
    // plain `HttpClient` / `AuthHttpClient` so mint HTTP calls never invoke
    // `cdk_common::task::spawn` (`tokio::task::spawn_local`) outside a LocalSet.
    #[cfg(target_arch = "wasm32")]
    for existing in repo.get_wallets().await {
        let cfg = wallet_config_for_mint(&existing.mint_url);
        repo.set_mint_config(existing.mint_url.clone(), existing.unit.clone(), cfg)
            .await
            .map_err(|e| {
                format!(
                    "Failed to configure WASM HTTP connector for {}: {}",
                    existing.mint_url, e
                )
            })?;
    }
    let repo_arc = Arc::new(repo);
    *MULTI_WALLET.write() = Some(repo_arc.clone());
    log::info!("WalletRepository initialized successfully");
    Ok(repo_arc)
}

/// Rebuild the active `WalletRepository` so a newly changed native proxy URL
/// takes effect immediately on all mint connections (including mints added later,
/// since `WalletRepository.proxy_config` is immutable after construction in CDK 0.18).
/// No-op if the Cashu wallet has not been initialized yet.
#[cfg(not(target_arch = "wasm32"))]
pub async fn reapply_proxy() -> Result<(), String> {
    let Some(repo) = MULTI_WALLET.peek().clone() else {
        return Ok(());
    };
    let mut seen = std::collections::HashSet::new();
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
    for existing in repo.get_wallets().await {
        if let Ok(u) = nostr::types::url::Url::parse(&existing.mint_url.to_string())
            && seen.insert(u.as_str().trim_end_matches('/').to_ascii_lowercase())
        {
            mints.push(u);
        }
    }
    // Always rebuild even when `mints` is empty so future `add_mint()` calls
    // inherit the new `proxy_config` instead of an unproxied repository.
    super::cashu::internal::init_multi_mint_wallet(&mints).await?;
    let _ = sync_wallet_state().await;
    Ok(())
}
/// Add a mint to the WalletRepository without triggering a full state sync
/// (used when registering a batch of mints during startup before NIP-60 proofs
/// are fetched and injected).
pub async fn add_mint_without_sync(mint_url: &str) -> Result<(), String> {
    let repo = MULTI_WALLET
        .read()
        .as_ref()
        .ok_or("WalletRepository not initialized")?
        .clone();
    let mint_url = mint_url
        .parse()
        .map_err(|e| format!("Invalid mint URL: {}", e))?;
    let config = wallet_config_for_mint(&mint_url);
    repo.add_wallet_with_config(mint_url, Some(config))
        .await
        .map_err(|e| format!("Failed to add mint: {}", e))?;
    Ok(())
}
/// Add a mint to the WalletRepository and sync wallet state
pub async fn add_mint(mint_url: &str) -> Result<(), String> {
    add_mint_without_sync(mint_url).await?;
    sync_wallet_state().await?;
    Ok(())
}
/// Get a wallet for a specific mint
pub async fn get_wallet(mint_url: &str) -> Result<cdk::Wallet, String> {
    let repo = MULTI_WALLET
        .read()
        .as_ref()
        .ok_or("WalletRepository not initialized")?
        .clone();
    let mint_url = mint_url
        .parse()
        .map_err(|e| format!("Invalid mint URL: {}", e))?;
    repo.get_wallet(&mint_url, &CurrencyUnit::Sat)
        .await
        .map_err(|e| format!("Mint not found {}: {}", mint_url, e))
}
/// Check if a mint exists in the wallet
pub async fn has_mint(mint_url: &str) -> bool {
    let repo = match MULTI_WALLET.read().as_ref() {
        Some(w) => w.clone(),
        None => return false,
    };
    let mint_url = match mint_url.parse() {
        Ok(url) => url,
        Err(_) => return false,
    };
    repo.has_mint(&mint_url).await
}
fn should_skip_locked_mint(
    mint_norm: &str,
    allowed_locked_mints: &std::collections::HashSet<String>,
) -> bool {
    !allowed_locked_mints.contains(mint_norm) && super::cashu::signals::is_mint_locked(mint_norm)
}

/// Sync CDK state to Dioxus signals
///
/// Scopes reconciliation per unlocked mint against `SHARED_LOCALSTORE` so:
/// 1. Mints currently holding an active `MintOperationGuard` owned by ANOTHER
///    task keep their in-flight `WALLET_TOKENS` entries untouched (preventing
///    sync races from clobbering active sends/melts).
/// 2. All non-`Spent` proofs (`Unspent`, `Reserved`, `Pending`, `PendingSpent`)
///    are retained with their true `ProofState` (CDK's `WalletRepository::list_proofs()`
///    only returns `State::Unspent`).
/// 3. Local `pending_*` entries not yet confirmed on relays are preserved.
pub async fn sync_wallet_state() -> Result<(), String> {
    sync_wallet_state_inner(&std::collections::HashSet::new()).await
}

/// Sync CDK state to Dioxus signals while reconciling `mint_url` even though
/// the calling operation currently holds its `MintOperationGuard`.
pub async fn sync_wallet_state_for_mint(mint_url: &str) -> Result<(), String> {
    let mut allowed = std::collections::HashSet::with_capacity(1);
    allowed.insert(super::cashu::normalize_mint_url(mint_url));
    sync_wallet_state_inner(&allowed).await
}

/// Sync CDK state to Dioxus signals while reconciling all `mint_urls` whose
/// `MintOperationGuard`s are currently held by the caller (e.g. multi-mint MPP
/// or cross-mint transfers).
pub async fn sync_wallet_state_for_mints(mint_urls: &[String]) -> Result<(), String> {
    let allowed: std::collections::HashSet<String> = mint_urls
        .iter()
        .map(|m| super::cashu::normalize_mint_url(m))
        .collect();
    sync_wallet_state_inner(&allowed).await
}

async fn sync_wallet_state_inner(
    allowed_locked_mints: &std::collections::HashSet<String>,
) -> Result<(), String> {
    let repo = match MULTI_WALLET.read().as_ref() {
        Some(w) => w.clone(),
        None => {
            log::debug!("sync_wallet_state: WalletRepository not initialized");
            return Ok(());
        }
    };
    let localstore = match super::cashu::signals::SHARED_LOCALSTORE.read().clone() {
        Some(ls) => ls,
        None => {
            log::debug!("sync_wallet_state: SHARED_LOCALSTORE not initialized");
            return Ok(());
        }
    };
    let all_non_spent = localstore
        .get_proofs(
            None,
            None,
            Some(vec![
                State::Unspent,
                State::Reserved,
                State::Pending,
                State::PendingSpent,
            ]),
            None,
        )
        .await
        .map_err(|e| format!("Failed to list non-spent proofs from localstore: {}", e))?;

    let existing_tokens = WALLET_TOKENS.resolve().data().read().clone();
    // Preserve every TokenData entry belonging to a mint locked by another task,
    // and collect secret -> (event_id, created_at) metadata for mints we reconcile.
    let mut secret_to_owner: std::collections::HashMap<String, (String, u64)> =
        std::collections::HashMap::new();
    let mut tokens: Vec<TokenData> = Vec::new();
    let mut preserved_locked_mints: std::collections::HashSet<String> =
        std::collections::HashSet::new();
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
    // Group reconciled non-spent proofs by (mint_url, unit) -> (event_id, created_at).
    let mut by_mint_unit: GroupedMintProofs = BTreeMap::new();
    let mut synced_secrets: std::collections::HashSet<String> = std::collections::HashSet::new();
    for info in all_non_spent {
        let mint_str = super::cashu::normalize_mint_url(&info.mint_url.to_string());
        if preserved_locked_mints.contains(&mint_str)
            || should_skip_locked_mint(&mint_str, allowed_locked_mints)
        {
            continue;
        }
        let unit_str = info.unit.to_string();
        let p = &info.proof;
        let secret_str = p.secret.to_string();
        synced_secrets.insert(secret_str.clone());
        let owner = secret_to_owner
            .get(&secret_str)
            .cloned()
            .unwrap_or_else(|| (String::new(), 0));
        let proof_state = match info.state {
            State::Unspent => ProofState::Unspent,
            State::Reserved => ProofState::Reserved,
            State::Pending => ProofState::Pending,
            State::PendingSpent => ProofState::PendingSpent,
            State::Spent => continue,
        };
        by_mint_unit
            .entry((mint_str, unit_str))
            .or_default()
            .entry(owner)
            .or_default()
            .push(ProofData {
                id: p.keyset_id.to_string(),
                amount: u64::from(p.amount),
                secret: secret_str,
                c: p.c.to_string(),
                witness: p
                    .witness
                    .as_ref()
                    .and_then(|w| match serde_json::to_string(w) {
                        Ok(s) => Some(s),
                        Err(e) => {
                            log::warn!(
                                "Failed to serialize witness for proof {}: {}",
                                p.keyset_id,
                                e
                            );
                            None
                        }
                    }),
                dleq: p.dleq.as_ref().map(|d| DleqData {
                    e: d.e.to_secret_hex(),
                    s: d.s.to_secret_hex(),
                    r: d.r.to_secret_hex(),
                }),
                p2pk_e: p.p2pk_e.map(|pk| pk.to_hex()),
                state: proof_state,
                transaction_id: None,
                state_set_at: None,
            });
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

    let _ = repo;
    *WALLET_TOKENS.resolve().data().write() = tokens;
    super::cashu::proofs::rebuild_proof_event_map();
    super::cashu::signals::update_wallet_balances();
    super::cashu::migration::prune_unswept_legacy_secrets_from_wallet();
    *WALLET_STATUS.write() = WalletStatus::Ready;
    let balance = WALLET_BALANCES.read().available;
    log::debug!("Synced wallet state: {} sats available", balance);
    Ok(())
}
/// Clear the WalletRepository and all related UI signals (for logout)
pub fn clear_multi_wallet() {
    *MULTI_WALLET.write() = None;
    *WALLET_BALANCES.write() = WalletBalances::default();
    *WALLET_TOKENS.resolve().data().write() = Vec::new();
    *WALLET_STATUS.write() = WalletStatus::Uninitialized;
    *WALLET_STATE.write() = None;
    log::info!("Cleared WalletRepository and all wallet signals");
}
/// Check if WalletRepository is initialized
pub fn is_initialized() -> bool {
    MULTI_WALLET.read().is_some()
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
