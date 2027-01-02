//! Internal helper functions for cashu wallet operations
//!
//! These are shared by multiple cashu submodules but not exported publicly.
//! The module provides:
//! - Cashu engine IPC helpers (seed derivation, proof injection, cleanup)
//! - Error detection helpers
//! - Proof validation and NIP-09 deletion safety partitioning
//! - P2PK key collection
use super::engine_client;
use super::proofs::{dto_to_proof_data, proof_data_to_dto, proof_info_dto_to_proof_data};
use super::signals::{WALLET_STATE, WALLET_TOKENS};
use super::types::{ProofData, ProofState, WalletTokensStoreStoreExt};
use super::utils::{mint_matches, normalize_mint_url};
use crate::stores::{auth_store, cashu_cdk_bridge};
use crate::utils::format::safe_slice;
use dioxus::prelude::*;
use lru::LruCache;
use nostr::event::EventId;
use nostrblue_protocol::cashu_types::{
    cashu_secret_to_y_hex, cashu_unit_sort_key, is_auth_unit, normalize_cashu_unit,
    parse_cashu_p2pk_pubkey_hex, CashuCurrencyUnit, CashuNonSpentPartitionDto, CashuProofDto,
    CashuProofInfoDto, CashuProofState, CashuWorkerRequest, CashuWorkerResponse,
};
use nostrblue_protocol::CompactSortExt;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use zeroize::Zeroize;

struct ZeroizedSeed([u8; 64]);

impl Drop for ZeroizedSeed {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl std::ops::Deref for ZeroizedSeed {
    type Target = [u8; 64];
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

struct OwnedSeed {
    owner_pubkey_hex: Option<String>,
    seed: ZeroizedSeed,
}

static CACHED_SEED: OnceLock<Mutex<Option<OwnedSeed>>> = OnceLock::new();

fn active_owner_pubkey_hex() -> Option<String> {
    auth_store::mirrored_pubkey().and_then(|pk| {
        crate::utils::nips::nip19::normalize_pubkey(&pk)
            .ok()
            .or_else(|| {
                let t = pk.trim();
                if t.is_empty() {
                    None
                } else {
                    Some(t.to_ascii_lowercase())
                }
            })
    })
}

fn get_seed_cache() -> &'static Mutex<Option<OwnedSeed>> {
    CACHED_SEED.get_or_init(|| Mutex::new(None))
}

/// Seed the cache with a seed persisted in the wallet event, so the local
/// database key and the backup phrase derive from it instead of a
/// per-session challenge (see `init::WalletEvent`).
pub(crate) fn remember_wallet_seed(seed: &[u8; 64]) {
    let owner = active_owner_pubkey_hex();
    let mut guard = get_seed_cache().lock().unwrap_or_else(|e| e.into_inner());
    if guard
        .as_ref()
        .map(|cached| cached.owner_pubkey_hex != owner || cached.seed.0 != *seed)
        .unwrap_or(true)
    {
        log::info!("Using wallet seed persisted in the wallet event");
    }
    *guard = Some(OwnedSeed {
        owner_pubkey_hex: owner,
        seed: ZeroizedSeed(*seed),
    });
}

/// Return a copy of the cached 64-byte Cashu wallet seed (from `kind:17375`), if loaded
/// and stamped for the currently active account.
pub(crate) fn cached_wallet_seed() -> Option<zeroize::Zeroizing<[u8; 64]>> {
    let active_owner = active_owner_pubkey_hex();
    let mut guard = get_seed_cache().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(cached) = guard.as_ref() {
        if cached.owner_pubkey_hex == active_owner {
            return Some(zeroize::Zeroizing::new(cached.seed.0));
        }
        log::warn!("Evicting stale Cashu cached wallet seed after account mismatch");
        *guard = None;
    }
    None
}

pub fn clear_seed_cache() {
    let cache = get_seed_cache();
    let mut guard = cache
        .lock()
        .unwrap_or_else(|e: std::sync::PoisonError<std::sync::MutexGuard<Option<OwnedSeed>>>| {
            e.into_inner()
        });
    *guard = None;
}

const MAX_NIP44_DECRYPT_CACHE_SIZE: usize = 500;

static NIP44_DECRYPT_CACHE: OnceLock<Mutex<LruCache<EventId, String>>> = OnceLock::new();

fn get_nip44_decrypt_cache() -> &'static Mutex<LruCache<EventId, String>> {
    NIP44_DECRYPT_CACHE.get_or_init(|| {
        Mutex::new(LruCache::new(
            NonZeroUsize::new(MAX_NIP44_DECRYPT_CACHE_SIZE).unwrap(),
        ))
    })
}

pub fn clear_nip44_decrypt_cache() {
    get_nip44_decrypt_cache()
        .lock()
        .unwrap_or_else(|e: std::sync::PoisonError<std::sync::MutexGuard<LruCache<EventId, String>>>| {
            e.into_inner()
        })
        .clear();
}

pub(crate) async fn nip44_decrypt_cached(
    signer: Arc<dyn crate::stores::signer::BlueSigner>,
    event_id: EventId,
    pubkey: nostr::key::PublicKey,
    ciphertext: String,
) -> Result<String, String> {
    let cache = get_nip44_decrypt_cache();
    {
        let mut guard = cache
            .lock()
            .unwrap_or_else(|e: std::sync::PoisonError<std::sync::MutexGuard<LruCache<EventId, String>>>| {
                e.into_inner()
            });
        if let Some(cached) = guard.get(&event_id) {
            return Ok(cached.clone());
        }
    }
    match signer.nip44_decrypt(&pubkey, &ciphertext).await {
        Ok(decrypted) => {
            {
                let mut guard = cache
                    .lock()
                    .unwrap_or_else(|e: std::sync::PoisonError<std::sync::MutexGuard<LruCache<EventId, String>>>| {
                        e.into_inner()
                    });
                guard.put(event_id, decrypted.clone());
            }
            Ok(decrypted)
        }
        Err(e) => Err(format!("Failed to decrypt: {}", e)),
    }
}

/// Seed-scoping tag (8 lowercase hex chars) for v2/v3 unified-phrase wallets so
/// a freshly converted wallet opens a clean DB (`counter = 0`) side-by-side
/// without disturbing the pre-conversion legacy DB.
pub(crate) fn active_seed_db_tag() -> Option<String> {
    if *crate::stores::onboarding::FUNDS_SCHEMA_VERSION.peek()
        < crate::stores::onboarding::FUNDS_SCHEMA_V2
    {
        return None;
    }
    let unified_seed = crate::stores::onboarding::load_funds_mnemonic()
        .and_then(|m| crate::stores::onboarding::derive_cashu_nut13_seed(&m).ok())
        .map(zeroize::Zeroizing::new);
    if let Some(cached) = cached_wallet_seed() {
        if let Some(ref unified) = unified_seed
            && *cached != **unified
        {
            return None;
        }
        return Some(crate::stores::onboarding::seed_fingerprint_8hex(&cached));
    }
    unified_seed.map(|seed| crate::stores::onboarding::seed_fingerprint_8hex(&seed))
}

/// Derive deterministic wallet seed:
/// 1. Cached seed (hydrated from kind `17375` `seed` tag or unified Funds Key).
/// 2. Unified BIP-39 Funds Recovery Phrase (`mnemonic.to_seed("")` per NUT-13).
/// 3. Legacy `nsec` key derivation (backward compatibility for pre-v2 `nsec`
///    wallets whose kind `17375` event predates explicit `seed` storage).
/// 4. External signers without a kind-`17375` seed or unified Funds Phrase
///    receive a deterministic `FUNDS_KEY_REQUIRED` error.
pub(crate) async fn derive_wallet_seed() -> Result<[u8; 64], String> {
    if let Some(cached) = cached_wallet_seed() {
        log::debug!("Using cached wallet seed");
        return Ok(*cached);
    }
    use sha2::{Digest, Sha256};
    let mut seed = if let Some(funds_mnemonic) = crate::stores::onboarding::load_funds_mnemonic() {
        log::info!("Deriving Cashu NUT-13 seed from unified BIP-39 Funds Recovery Phrase");
        crate::stores::onboarding::derive_cashu_nut13_seed(&funds_mnemonic)?
    } else if let Some(keys) = auth_store::get_keys() {
        log::info!("Deriving legacy Cashu seed from private key (nsec login)");
        let secret_key = keys.secret_key();
        let mut hasher = Sha256::new();
        hasher.update(secret_key.to_secret_bytes());
        hasher.update(b"cashu-wallet-seed-v1");
        let hash = hasher.finalize();
        let mut seed = [0u8; 64];
        seed[..32].copy_from_slice(&hash);
        let mut hasher = Sha256::new();
        hasher.update(hash);
        hasher.update(b"cashu-wallet-seed-v1-ext");
        let hash2 = hasher.finalize();
        seed[32..].copy_from_slice(&hash2);
        seed
    } else {
        *crate::stores::onboarding::FUNDS_KEY_MODAL_OPEN.write() = true;
        return Err(
            "FUNDS_KEY_REQUIRED: Set up your 24-word Funds Recovery Phrase to use your Cashu wallet with an external signer."
                .to_string(),
        );
    };
    let result = seed;
    let owner = active_owner_pubkey_hex();
    {
        let mut guard = get_seed_cache().lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(OwnedSeed {
            owner_pubkey_hex: owner,
            seed: ZeroizedSeed(seed),
        });
    }
    seed.zeroize();
    Ok(result)
}

#[allow(unused_imports)]
pub(crate) use super::errors::{
    is_insufficient_funds_error_string, is_p2pk_unlock_error, is_token_already_spent_error,
    is_token_pending_error, is_token_spent_error_string,
};

/// Remove a melt quote from the engine database.
pub(crate) async fn remove_melt_quote_from_db(quote_id: &str) -> Result<(), String> {
    let _ = engine_client::call_cashu_engine_str(CashuWorkerRequest::RemoveMeltQuote {
        quote_id: quote_id.to_string(),
    })
    .await?;
    log::info!("Removed melt quote {} from database", quote_id);
    Ok(())
}

/// Remove a mint quote from the engine database.
pub(crate) async fn remove_mint_quote_from_db(quote_id: &str) -> Result<(), String> {
    let _ = engine_client::call_cashu_engine_str(CashuWorkerRequest::RemoveMintQuote {
        quote_id: quote_id.to_string(),
    })
    .await?;
    log::info!("Removed mint quote {} from database", quote_id);
    Ok(())
}

/// Ensure the Cashu engine is initialized and has a wallet entry for `mint_url`.
pub(crate) async fn ensure_mint_in_engine(mint_url: &str) -> Result<(), String> {
    if !cashu_cdk_bridge::is_initialized() {
        return Err("Wallet not initialized. Please set up wallet first.".to_string());
    }
    if !cashu_cdk_bridge::has_mint(mint_url).await {
        log::info!("Adding mint {} to Cashu engine", mint_url);
        cashu_cdk_bridge::add_mint_without_sync(mint_url).await?;
    }
    Ok(())
}

/// Inject NIP-60 proofs into the Cashu engine localstore for `(mint_url, unit)`.
pub(crate) async fn inject_proofs_to_engine(
    mint_url: &str,
    unit: &str,
    proofs: Vec<CashuProofDto>,
    validate_format: bool,
) -> Result<(), String> {
    ensure_mint_in_engine(mint_url).await?;
    if proofs.is_empty() {
        return Ok(());
    }
    let _ = engine_client::call_cashu_engine_str(CashuWorkerRequest::InjectProofs {
        mint_url: normalize_mint_url(mint_url),
        unit: unit.to_string(),
        proofs,
        validate_format,
    })
    .await?;
    Ok(())
}

/// Validate proofs with the mint before sending (NUT-07).
///
/// Checks proof states with the mint to detect stale proofs that were spent
/// elsewhere. Cleans up any spent proofs from local storage and returns fresh
/// unspent `ProofData` for `(mint_url, unit)`.
pub(crate) async fn validate_proofs_with_mint(
    mint_url: &str,
    unit: &str,
    proofs: Vec<ProofData>,
) -> Result<Vec<ProofData>, String> {
    if proofs.is_empty() {
        return Ok(proofs);
    }
    let norm_unit = normalize_cashu_unit(unit);
    log::debug!(
        "Validating {} {} proofs with mint: {}",
        proofs.len(),
        norm_unit,
        mint_url
    );
    let dtos: Vec<CashuProofDto> = proofs.iter().map(proof_data_to_dto).collect();
    inject_proofs_to_engine(mint_url, &norm_unit, dtos.clone(), true).await?;
    let states = match engine_client::call_cashu_engine_str(CashuWorkerRequest::CheckProofsSpent {
        mint_url: normalize_mint_url(mint_url),
        proofs: dtos,
        fallback_individual: false,
    })
    .await?
    {
        CashuWorkerResponse::ProofStates { states } => states,
        other => return Err(format!("Unexpected response checking proof states: {other:?}")),
    };
    let spent_count = states
        .iter()
        .filter(|s| s.state == CashuProofState::Spent)
        .count();
    if spent_count > 0 {
        log::warn!(
            "Found {} spent proofs in wallet, cleaning up...",
            spent_count
        );
        cleanup_spent_proofs_internal(mint_url).await?;
        let fresh_proofs = {
            let store = WALLET_TOKENS.resolve();
            let data = store.data();
            let tokens = data.peek();
            let mut remaining = Vec::new();
            for token in tokens
                .iter()
                .filter(|t| mint_matches(&t.mint, mint_url) && normalize_cashu_unit(&t.unit) == norm_unit)
            {
                for proof in &token.proofs {
                    if proof.state == super::types::ProofState::Unspent {
                        remaining.push(proof.clone());
                    }
                }
            }
            remaining
        };
        log::info!(
            "After cleanup: {} {} proofs remaining for mint {}",
            fresh_proofs.len(),
            norm_unit,
            mint_url
        );
        return Ok(fresh_proofs);
    }
    log::debug!("All {} proofs validated as unspent", proofs.len());
    Ok(proofs)
}

/// Partitioned snapshot of all non-`Spent` proofs in the engine localstore for a mint.
///
/// Separating strictly `Unspent` proofs from in-flight non-spent proofs
/// (`Reserved`, `Pending`, `PendingSpent`) guarantees:
/// 1. Only `Unspent` proofs are ever published in new NIP-60 `kind:7375`
///    replacement events (preventing remote devices from seeing pending/sent
///    proofs as spendable).
/// 2. Local `WALLET_TOKENS` preserves every non-unspent proof's true `ProofState`.
/// 3. Prior NIP-60 events holding `protected_secrets` are never NIP-09 deleted.
pub(crate) struct MintNonSpentProofs {
    pub unspent: Vec<ProofData>,
    pub non_unspent: Vec<CashuProofInfoDto>,
    pub protected_secrets: HashSet<String>,
}

impl MintNonSpentProofs {
    pub(crate) fn from_partition(partition: CashuNonSpentPartitionDto) -> Self {
        let mut unspent = Vec::with_capacity(partition.unspent.len());
        let mut seen = HashSet::with_capacity(partition.unspent.len() + partition.non_unspent.len());
        for dto in partition.unspent {
            if seen.insert(dto.secret.clone()) {
                unspent.push(dto_to_proof_data(&dto));
            }
        }
        let mut non_unspent = Vec::with_capacity(partition.non_unspent.len());
        let mut protected_secrets: HashSet<String> = partition.protected_secrets.into_iter().collect();
        for info in partition.non_unspent {
            if info.state == CashuProofState::Spent {
                continue;
            }
            if !seen.insert(info.proof.secret.clone()) {
                continue;
            }
            if matches!(
                info.state,
                CashuProofState::Reserved | CashuProofState::Pending | CashuProofState::PendingSpent
            ) {
                protected_secrets.insert(info.proof.secret.clone());
                non_unspent.push(info);
            }
        }
        Self {
            unspent,
            non_unspent,
            protected_secrets,
        }
    }
}

/// Query ALL non-`Spent` proofs (`Unspent`, `Reserved`, `Pending`, `PendingSpent`)
/// from the Cashu engine localstore for `(mint_url, unit)`, partitioned into
/// strictly-`Unspent` proofs (safe to publish in NIP-60) and non-unspent
/// `CashuProofInfoDto`s (to retain locally with their real `ProofState`).
pub(crate) async fn get_non_spent_proofs_for_mint(
    mint_url: &str,
    unit: CashuCurrencyUnit,
) -> Result<MintNonSpentProofs, String> {
    if !cashu_cdk_bridge::is_wallet_engine_ready() {
        return Err("Cashu localstore not initialized".to_string());
    }
    match engine_client::call_cashu_engine_str(CashuWorkerRequest::GetNonSpentPartition {
        mint_url: normalize_mint_url(mint_url),
        unit: unit.as_str().to_string(),
    })
    .await?
    {
        CashuWorkerResponse::NonSpentPartition { partition } => {
            Ok(MintNonSpentProofs::from_partition(partition))
        }
        other => Err(format!(
            "Unexpected response querying non-spent proofs: {other:?}"
        )),
    }
}

/// Build local `TokenData` entries preserving protected non-unspent proofs
/// (`Reserved` / `Pending` / `PendingSpent`) under their existing NIP-60 event IDs
/// with their true `ProofState` during `atomic_token_replace`.
pub(crate) fn build_preserved_non_unspent_tokens(
    mint_url: &str,
    unit: &str,
    event_secrets: &[(String, Vec<String>)],
    non_unspent: &[CashuProofInfoDto],
    protected_secrets: &HashSet<String>,
) -> Vec<super::types::TokenData> {
    if non_unspent.is_empty() || protected_secrets.is_empty() {
        return Vec::new();
    }
    let by_secret: HashMap<String, &CashuProofInfoDto> = non_unspent
        .iter()
        .filter_map(|info| {
            protected_secrets
                .contains(&info.proof.secret)
                .then_some((info.proof.secret.clone(), info))
        })
        .collect();
    let mut emitted = HashSet::new();
    let mut preserved = Vec::new();
    for (event_id, secrets) in event_secrets {
        let mut proofs = Vec::new();
        for sec in secrets {
            if let Some(info) = by_secret.get(sec)
                && emitted.insert(sec.clone())
            {
                proofs.push(proof_info_dto_to_proof_data(info));
            }
        }
        if !proofs.is_empty() {
            preserved.push(super::types::TokenData {
                event_id: event_id.clone(),
                mint: mint_url.to_string(),
                unit: unit.to_string(),
                proofs,
                created_at: crate::platform::timestamp::now_secs(),
            });
        }
    }
    preserved
}

/// Snapshot `(event_id, proof_secrets)` for all token events currently held in
/// `WALLET_TOKENS` for `(mint_url, unit)` (normalized unit match).
pub(crate) fn snapshot_mint_event_secrets(
    mint_url: &str,
    unit: &str,
) -> Vec<(String, Vec<String>)> {
    let norm_unit = normalize_cashu_unit(unit);
    let store = WALLET_TOKENS.resolve();
    let data = store.data();
    let tokens = data.peek();
    tokens
        .iter()
        .filter(|t| mint_matches(&t.mint, mint_url) && normalize_cashu_unit(&t.unit) == norm_unit)
        .map(|t| {
            (
                t.event_id.clone(),
                t.proofs.iter().map(|p| p.secret.clone()).collect(),
            )
        })
        .collect()
}

/// Filter original token events down to those safe to NIP-09 delete after a send/melt:
/// - Never NIP-09 delete an event that still contains any `Reserved`/`Pending`/`PendingSpent`
///   proof (even if copied into a replacement event).
/// - When `replacement_published` is `false` (replacement event failed to publish or is still
///   only a local `pending_*` placeholder), also refuse to NIP-09 delete any event that still
///   holds ANY retained proof in `retained_secrets` so relays never lose the sole backup.
pub(crate) fn safe_nip09_deletion_event_ids(
    event_secrets: &[(String, Vec<String>)],
    retained_secrets: &HashSet<String>,
    protected_secrets: &HashSet<String>,
    replacement_published: bool,
) -> Vec<String> {
    event_secrets
        .iter()
        .filter(|(_, secrets)| {
            if secrets.is_empty() {
                return false;
            }
            if secrets.iter().any(|s| protected_secrets.contains(s)) {
                return false;
            }
            if !replacement_published && secrets.iter().any(|s| retained_secrets.contains(s)) {
                return false;
            }
            true
        })
        .map(|(event_id, _)| event_id.clone())
        .collect()
}

/// Atomically replace `event_ids_to_replace` in `WALLET_TOKENS` with
/// `tokens_to_add` (removing replaced event IDs before extending so preserved
/// non-unspent tokens reusing an original event ID are retained cleanly).
pub(crate) fn replace_mint_tokens_atomically(
    tokens_to_add: Vec<super::types::TokenData>,
    event_ids_to_replace: &[String],
) -> Result<u64, String> {
    super::signals::atomic_token_update(|tokens| {
        if !event_ids_to_replace.is_empty() {
            tokens.retain(|t| !event_ids_to_replace.contains(&t.event_id));
        }
        tokens.extend(tokens_to_add);
        Ok(())
    })
}

/// Partitioned cleanup output for a single `(mint_url, unit)` during
/// [`cleanup_spent_proofs_internal`].
pub(crate) struct CleanupPartition {
    /// Strictly `Unspent` proofs safe to republish in a replacement NIP-60 `kind:7375`.
    pub unspent_to_publish: Vec<ProofData>,
    /// Non-unspent (`Reserved` / `Pending` / `PendingSpent`) proof infos to preserve
    /// locally under their original NIP-60 event IDs with their true `ProofState`.
    pub non_unspent_infos: Vec<CashuProofInfoDto>,
    /// Protected secrets whose owning NIP-60 events MUST NOT appear in `del` or
    /// receive NIP-09 `kind:5` deletions.
    pub protected_secrets: HashSet<String>,
}

/// Partition surviving proofs after NUT-07 spent detection using both CDK
/// localstore state (`engine_non_spent`) and local `WALLET_TOKENS` state so
/// `PendingSpent` / `Reserved` / `Pending` proofs are NEVER leaked into a
/// replacement unspent NIP-60 `kind:7375` event.
pub(crate) fn partition_cleanup_proofs(
    mint_url: &str,
    token_unit: &str,
    all_mint_proofs: Vec<ProofData>,
    unavailable_secrets: &HashSet<String>,
    mint_pending_secrets: &HashSet<String>,
    engine_non_spent: MintNonSpentProofs,
) -> CleanupPartition {
    let mut protected_secrets: HashSet<String> = engine_non_spent
        .protected_secrets
        .into_iter()
        .filter(|s| !unavailable_secrets.contains(s))
        .collect();
    let mut non_unspent_by_secret: HashMap<String, CashuProofInfoDto> = engine_non_spent
        .non_unspent
        .into_iter()
        .filter(|info| {
            info.state != CashuProofState::Spent
                && !unavailable_secrets.contains(&info.proof.secret)
        })
        .map(|info| (info.proof.secret.clone(), info))
        .collect();

    let mut unspent_to_publish = Vec::new();
    let mut seen_unspent = HashSet::new();
    for proof in all_mint_proofs {
        if unavailable_secrets.contains(&proof.secret) {
            continue;
        }
        let is_pending_at_mint = mint_pending_secrets.contains(&proof.secret);
        let is_protected = protected_secrets.contains(&proof.secret)
            || is_pending_at_mint
            || !proof.state.is_spendable();
        if is_protected {
            if proof.state == ProofState::Spent {
                continue;
            }
            protected_secrets.insert(proof.secret.clone());
            non_unspent_by_secret
                .entry(proof.secret.clone())
                .or_insert_with(|| {
                    let dto_state = if is_pending_at_mint && proof.state.is_spendable() {
                        CashuProofState::Pending
                    } else {
                        match proof.state {
                            ProofState::Reserved => CashuProofState::Reserved,
                            ProofState::Pending => CashuProofState::Pending,
                            ProofState::PendingSpent => CashuProofState::PendingSpent,
                            ProofState::Unspent => CashuProofState::Pending,
                            ProofState::Spent => CashuProofState::Spent,
                        }
                    };
                    CashuProofInfoDto {
                        proof: proof_data_to_dto(&proof),
                        y_hex: cashu_secret_to_y_hex(&proof.secret).unwrap_or_default(),
                        mint_url: mint_url.to_string(),
                        unit: token_unit.to_string(),
                        state: dto_state,
                        used_by_operation: None,
                        has_spending_condition: false,
                    }
                });
        } else if seen_unspent.insert(proof.secret.clone()) {
            unspent_to_publish.push(proof);
        }
    }

    CleanupPartition {
        unspent_to_publish,
        non_unspent_infos: non_unspent_by_secret.into_values().collect(),
        protected_secrets,
    }
}

/// Internal spent proofs cleanup returning `(cleaned_count, cleaned_sats)`.
///
/// `cleaned_sats` is strictly the `"sat"` total (never mixes foreign units).
/// Caller MUST already hold `try_acquire_mint_lock(mint_url)`.
pub(crate) async fn cleanup_spent_proofs_internal(mint_url: &str) -> Result<(usize, u64), String> {
    let (count, sats, _by_unit) = cleanup_spent_proofs_detailed(mint_url).await?;
    Ok((count, sats))
}

/// Internal spent proofs cleanup returning `(cleaned_count, cleaned_sats, cleaned_by_unit)`.
///
/// Caller MUST already hold `try_acquire_mint_lock(mint_url)`.
pub(crate) async fn cleanup_spent_proofs_detailed(
    mint_url: &str,
) -> Result<(usize, u64, Vec<(String, u64)>), String> {
    if !super::signals::is_mint_locked(mint_url) {
        log::warn!(
            "cleanup_spent_proofs_detailed called without mint lock for {}",
            mint_url
        );
    }
    log::info!("Checking for spent proofs on {}", mint_url);
    // Partition token events by normalized unit so a multi-unit mint never
    // mixes foreign-unit proofs into a single replacement event or NIP-09
    // deletes unspent events of another unit.
    type UnitEventSecrets = Vec<(String, Vec<String>)>;
    let unit_groups: Vec<(String, UnitEventSecrets, Vec<ProofData>)> = {
        let store = WALLET_TOKENS.resolve();
        let data = store.data();
        let tokens = data.peek();
        let mut by_unit: std::collections::BTreeMap<String, (UnitEventSecrets, Vec<ProofData>)> =
            std::collections::BTreeMap::new();
        for t in tokens.iter().filter(|t| mint_matches(&t.mint, mint_url)) {
            let unit_key = normalize_cashu_unit(&t.unit);
            if is_auth_unit(&unit_key) {
                continue;
            }
            let entry = by_unit.entry(unit_key).or_default();
            entry.0.push((
                t.event_id.clone(),
                t.proofs.iter().map(|p| p.secret.clone()).collect(),
            ));
            entry.1.extend(t.proofs.iter().cloned());
        }
        by_unit
            .into_iter()
            .map(|(u, (ev, ps))| (u, ev, ps))
            .collect()
    };
    if unit_groups.is_empty() {
        log::info!("No proofs to check");
        return Ok((0, 0, Vec::new()));
    }
    ensure_mint_in_engine(mint_url).await?;
    let mut total_unavailable_count = 0usize;
    let mut total_unavailable_sats = 0u64;
    let mut cleaned_by_unit_map: std::collections::BTreeMap<String, u64> =
        std::collections::BTreeMap::new();
    for (token_unit, event_secrets, all_mint_proofs) in unit_groups {
        let all_event_ids: Vec<String> = event_secrets.iter().map(|(id, _)| id.clone()).collect();
        let proof_dtos: Vec<CashuProofDto> = all_mint_proofs.iter().map(proof_data_to_dto).collect();
        let states = match engine_client::call_cashu_engine_str(CashuWorkerRequest::CheckProofsSpent {
            mint_url: normalize_mint_url(mint_url),
            proofs: proof_dtos,
            fallback_individual: false,
        })
        .await?
        {
            CashuWorkerResponse::ProofStates { states } => states,
            other => return Err(format!("Unexpected response checking proof states: {other:?}")),
        };
        let mut unavailable_secrets = HashSet::new();
        let mut unavailable_amount = 0u64;
        let mut mint_pending_secrets = HashSet::new();
        let aligned = super::utils::align_proof_states_by_y(
            &all_mint_proofs,
            |p| p.secret.as_str(),
            &states,
        );
        for (local_proof, state_opt) in aligned {
            let Some(state) = state_opt else {
                continue;
            };
            match state {
                CashuProofState::Spent => {
                    unavailable_secrets.insert(local_proof.secret.clone());
                    unavailable_amount = unavailable_amount.saturating_add(local_proof.amount);
                }
                CashuProofState::Pending => {
                    mint_pending_secrets.insert(local_proof.secret.clone());
                    if !super::proofs::is_proof_pending_at_mint(&local_proof.secret) {
                        super::proofs::register_proofs_pending_at_mint(std::slice::from_ref(
                            &local_proof.secret,
                        ));
                        log::debug!(
                            "Proof {} pending at mint, kept and registered",
                            safe_slice(&local_proof.secret, 8)
                        );
                    }
                }
                CashuProofState::Reserved => {
                    if local_proof.transaction_id.is_none() {
                        log::debug!(
                            "Removing orphaned reserved proof (no transaction_id): {} {}",
                            local_proof.amount,
                            token_unit
                        );
                        unavailable_secrets.insert(local_proof.secret.clone());
                        unavailable_amount = unavailable_amount.saturating_add(local_proof.amount);
                    } else {
                        log::debug!(
                            "Preserving reserved proof with active transaction: {} {}",
                            local_proof.amount,
                            token_unit
                        );
                    }
                }
                CashuProofState::Unspent | CashuProofState::PendingSpent => {}
            }
        }
        if unavailable_secrets.is_empty() {
            continue;
        }
        let unavailable_count = unavailable_secrets.len();
        log::info!(
            "Found {} unavailable proofs worth {} {} on {}, cleaning up",
            unavailable_count,
            unavailable_amount,
            token_unit,
            mint_url
        );
        let engine_non_spent = get_non_spent_proofs_for_mint(
            mint_url,
            CashuCurrencyUnit::from_unit_str(&token_unit),
        )
        .await?;
        let CleanupPartition {
            unspent_to_publish,
            non_unspent_infos,
            protected_secrets,
        } = partition_cleanup_proofs(
            mint_url,
            &token_unit,
            all_mint_proofs,
            &unavailable_secrets,
            &mint_pending_secrets,
            engine_non_spent,
        );
        super::events::wallet_signer().await?;
        let _client = crate::stores::nostr_client::NOSTR_CLIENT
            .read()
            .as_ref()
            .ok_or("Client not initialized")?
            .clone();
        let retained_secrets: HashSet<String> =
            unspent_to_publish.iter().map(|p| p.secret.clone()).collect();
        let del_ids = safe_nip09_deletion_event_ids(
            &event_secrets,
            &retained_secrets,
            &protected_secrets,
            true,
        );
        let mut new_event_id: Option<String> = None;
        let synthetic_pending_id = (!unspent_to_publish.is_empty())
            .then(|| format!("local_pending_{}", uuid::Uuid::new_v4()));
        let mut replacement_published = unspent_to_publish.is_empty();
        if !unspent_to_publish.is_empty() {
            let real_id = super::events::publish_token_event(
                mint_url,
                &token_unit,
                &unspent_to_publish,
                del_ids,
                synthetic_pending_id.clone(),
            )
            .await?;
            replacement_published =
                !real_id.starts_with("pending_") && !real_id.starts_with("local_pending_");
            new_event_id = Some(real_id.clone());
            log::info!("Queued cleanup token event: {}", real_id);
        }
        let nip09_ids = safe_nip09_deletion_event_ids(
            &event_secrets,
            &retained_secrets,
            &protected_secrets,
            replacement_published,
        );
        let mut deletion_recorded = nip09_ids.is_empty();
        if !nip09_ids.is_empty() {
            super::events::publish_token_deletion(&nip09_ids, "Spent proofs cleanup")
                .await
                .map_err(|queue_err| {
                    format!(
                        "Failed to queue cleanup deletion event for retry: {}",
                        queue_err
                    )
                })?;
            deletion_recorded = true;
        }
        let unspent_is_empty = unspent_to_publish.is_empty();
        let mut tokens_to_add = build_preserved_non_unspent_tokens(
            mint_url,
            &token_unit,
            &event_secrets,
            &non_unspent_infos,
            &protected_secrets,
        );
        if let Some(ref event_id) = new_event_id {
            tokens_to_add.push(super::types::TokenData {
                event_id: event_id.clone(),
                mint: mint_url.to_string(),
                unit: token_unit.clone(),
                proofs: unspent_to_publish,
                created_at: crate::platform::timestamp::now_secs(),
            });
        } else if !unspent_is_empty {
            let synthetic_id = synthetic_pending_id
                .clone()
                .ok_or_else(|| "Cleanup token event was not published or queued".to_string())?;
            log::warn!(
                "Publish failed, using queued pending event_id: {}",
                synthetic_id
            );
            tokens_to_add.push(super::types::TokenData {
                event_id: synthetic_id,
                mint: mint_url.to_string(),
                unit: token_unit.clone(),
                proofs: unspent_to_publish,
                created_at: crate::platform::timestamp::now_secs(),
            });
        }
        let can_replace_locally = new_event_id.is_some()
            || !tokens_to_add.is_empty()
            || (unspent_is_empty && deletion_recorded);
        if can_replace_locally {
            if let Err(e) = replace_mint_tokens_atomically(tokens_to_add, &all_event_ids) {
                log::error!("Failed atomic token replacement during cleanup: {}", e);
            } else {
                super::proofs::rebuild_proof_event_map();
            }
        }
        total_unavailable_count += unavailable_count;
        if unavailable_amount > 0 {
            let entry = cleaned_by_unit_map.entry(token_unit.clone()).or_insert(0);
            *entry = entry.saturating_add(unavailable_amount);
            if token_unit == "sat" {
                total_unavailable_sats = total_unavailable_sats.saturating_add(unavailable_amount);
            }
        }
    }
    if total_unavailable_count == 0 {
        log::info!("No spent/reserved/pending proofs found");
        return Ok((0, 0, Vec::new()));
    }
    let mut cleaned_by_unit: Vec<(String, u64)> = cleaned_by_unit_map.into_iter().collect();
    cleaned_by_unit.sort_compact_by(|a, b| {
        cashu_unit_sort_key(&a.0)
            .cmp(&cashu_unit_sort_key(&b.0))
            .then_with(|| a.0.cmp(&b.0))
    });
    log::info!(
        "Cleanup complete: removed {} proofs ({} sats, {} unit(s)) across mint {}",
        total_unavailable_count,
        total_unavailable_sats,
        cleaned_by_unit.len(),
        mint_url
    );
    Ok((total_unavailable_count, total_unavailable_sats, cleaned_by_unit))
}

/// Best-effort background warmup of `MINT_CAPABILITIES` for wallet mints so
/// unit pickers reflect each mint's advertised NUT-04/NUT-05/NUT-15 capabilities.
pub(crate) async fn warm_mint_capabilities_for_mints(mints: Vec<String>) {
    if !cashu_cdk_bridge::is_wallet_engine_ready() {
        return;
    }
    let session_gen = auth_store::session_generation();
    #[cfg(not(target_arch = "wasm32"))]
    let proxy_url = crate::stores::ui::settings_store::get_proxy_url();
    #[cfg(target_arch = "wasm32")]
    let proxy_url: Option<String> = None;
    for mint in mints {
        if !auth_store::session_current(session_gen) {
            return;
        }
        let norm = normalize_mint_url(&mint);
        if super::signals::peek_mint_capabilities(&norm).is_some() {
            continue;
        }
        if let Ok(CashuWorkerResponse::MintInfo { info: Some(info) }) =
            engine_client::call_cashu_engine_str(CashuWorkerRequest::FetchMintInfo {
                mint_url: norm.clone(),
                read_only: true,
                proxy_url: proxy_url.clone(),
            })
            .await
        {
            if !auth_store::session_current(session_gen) {
                return;
            }
            super::signals::set_mint_capabilities(&norm, &info);
        }
    }
}

/// Collect all P2PK signing keys (as lowercase 64-char hex strings) that can be
/// used to unlock tokens: wallet privkey, archived legacy Cashu P2PK keys, and
/// the Nostr identity key.
pub(crate) fn collect_p2pk_signing_keys_hex() -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut push_key = |hex_str: &str, label: &str| {
        let trimmed = hex_str.trim().to_ascii_lowercase();
        if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
            if seen.insert(trimmed.clone()) {
                log::debug!("Added {label} to P2PK signing keys");
                keys.push(trimmed);
            }
        } else {
            log::warn!("Skipping malformed {label} for P2PK (len={})", trimmed.len());
        }
    };

    if let Some(state) = WALLET_STATE.peek().as_ref()
        && let Some(ref privkey) = state.privkey
    {
        push_key(privkey, "wallet privkey");
    }
    for legacy_privkey in crate::stores::onboarding::load_legacy_cashu_p2pk_privkeys() {
        push_key(&legacy_privkey.0, "archived legacy Cashu P2PK key");
    }
    if let Some(nostr_keys) = auth_store::get_keys() {
        let mut secret_bytes = nostr_keys.secret_key().to_secret_bytes();
        let hex_str = hex::encode(secret_bytes);
        secret_bytes.zeroize();
        push_key(&hex_str, "Nostr identity key");
    }
    log::debug!(
        "Collected {} unique P2PK signing keys for token operation",
        keys.len()
    );
    keys
}

/// Parse a recipient P2PK public key in any standard Nostr or Cashu SEC1 format
/// into a canonical 66-char lowercase compressed SEC1 hex string (`02...`/`03...`).
pub fn parse_cashu_p2pk_pubkey(input: &str) -> Result<String, String> {
    parse_cashu_p2pk_pubkey_hex(input)
}

/// Initialize the Cashu engine with all mints from the wallet event.
pub(crate) async fn init_multi_mint_wallet(mints: &[nostr::types::url::Url]) -> Result<(), String> {
    log::info!("Initializing Cashu engine with {} mints", mints.len());
    let seed = derive_wallet_seed().await?;
    let initial_mints: Vec<String> = mints.iter().map(|u| u.to_string()).collect();
    cashu_cdk_bridge::init_multi_wallet(seed, initial_mints).await?;
    let loaded = cashu_cdk_bridge::list_mints().await;
    log::info!("Cashu engine initialized with {} mints", loaded.len());
    Ok(())
}

/// Inject NIP-60 proofs into the Cashu engine database.
pub(crate) async fn inject_nip60_proofs_to_cdk() -> Result<(), String> {
    if !cashu_cdk_bridge::is_wallet_engine_ready() {
        return Err("Cashu localstore not initialized".to_string());
    }
    let tokens = WALLET_TOKENS.resolve().data().peek().clone();
    if tokens.is_empty() {
        log::debug!("No NIP-60 proofs to inject into Cashu engine");
        return Ok(());
    }
    let mut total_proofs = 0usize;
    let mut failed_mints = Vec::new();
    for token in &tokens {
        if token.proofs.is_empty() {
            continue;
        }
        let norm_unit = normalize_cashu_unit(&token.unit);
        if is_auth_unit(&norm_unit) {
            continue;
        }
        let dtos: Vec<CashuProofDto> = token.proofs.iter().map(proof_data_to_dto).collect();
        let count = dtos.len();
        match engine_client::call_cashu_engine_str(CashuWorkerRequest::InjectProofs {
            mint_url: normalize_mint_url(&token.mint),
            unit: norm_unit,
            proofs: dtos,
            validate_format: false,
        })
        .await
        {
            Ok(_) => {
                total_proofs += count;
            }
            Err(e) => {
                log::warn!("Failed to inject proofs for {}: {}", token.mint, e);
                failed_mints.push(token.mint.clone());
            }
        }
    }
    if total_proofs > 0 {
        log::info!(
            "Injected {} NIP-60 proofs into Cashu engine database",
            total_proofs
        );
    }
    if !failed_mints.is_empty() {
        log::warn!(
            "Failed to inject proofs for {} mints: {:?}",
            failed_mints.len(),
            failed_mints
        );
    }
    Ok(())
}

/// Per-mint recovery state - combines lock flag and pending queue atomically.
#[derive(Default)]
struct MintRecoveryState {
    in_recovery: bool,
    pending_proofs: Vec<ProofData>,
}

static MINT_RECOVERY_STATE: LazyLock<Mutex<HashMap<String, MintRecoveryState>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Clear per-mint recovery state on logout/account switch.
pub(crate) fn clear_mint_recovery_state() {
    MINT_RECOVERY_STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

struct MintRecoveryGuard {
    normalized_mint: String,
    disarmed: bool,
}
impl MintRecoveryGuard {
    fn new(normalized_mint: String) -> Self {
        Self {
            normalized_mint,
            disarmed: false,
        }
    }
    fn disarm(&mut self) {
        self.disarmed = true;
    }
}
impl Drop for MintRecoveryGuard {
    fn drop(&mut self) {
        if self.disarmed {
            return;
        }
        let mut states = MINT_RECOVERY_STATE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(state) = states.get_mut(&self.normalized_mint) {
            state.in_recovery = false;
            if state.pending_proofs.is_empty() {
                states.remove(&self.normalized_mint);
            }
        }
    }
}

const BATCH_PROOF_SIZE: usize = 100;

/// Execute an operation with automatic proof state recovery on failure.
pub(crate) async fn try_operation_or_recover<F, R>(
    mint_url: &str,
    proofs: Vec<ProofData>,
    operation: F,
) -> Result<R, String>
where
    F: std::future::Future<Output = Result<R, String>>,
{
    match operation.await {
        Ok(result) => Ok(result),
        Err(err) => {
            log::error!(
                "Operation failed with '{}', attempting to recover {} proofs for {}",
                err,
                proofs.len(),
                mint_url
            );
            let normalized_mint = normalize_mint_url(mint_url);
            let proofs_to_recover = {
                let mut states = MINT_RECOVERY_STATE.lock().unwrap_or_else(|e| e.into_inner());
                let state = states.entry(normalized_mint.clone()).or_default();
                if state.in_recovery {
                    log::debug!(
                        "Recovery in progress for {}, queuing {} proofs",
                        mint_url,
                        proofs.len()
                    );
                    state.pending_proofs.extend(proofs);
                    None
                } else {
                    state.in_recovery = true;
                    Some(proofs)
                }
            };
            if let Some(proofs) = proofs_to_recover {
                let mut recovery_guard = MintRecoveryGuard::new(normalized_mint.clone());
                log::info!("Syncing proof states with mint {} after failure", mint_url);
                for chunk in proofs.chunks(BATCH_PROOF_SIZE) {
                    if let Err(sync_err) =
                        sync_proofs_with_mint_after_failure(mint_url, chunk).await
                    {
                        log::warn!("Failed to sync proof states for {}: {}", mint_url, sync_err);
                    }
                }
                loop {
                    let (queued_proofs, should_exit) = {
                        let mut states =
                            MINT_RECOVERY_STATE.lock().unwrap_or_else(|e| e.into_inner());
                        let state = states.entry(normalized_mint.clone()).or_default();
                        let proofs = std::mem::take(&mut state.pending_proofs);
                        if proofs.is_empty() {
                            state.in_recovery = false;
                            states.remove(&normalized_mint);
                            (proofs, true)
                        } else {
                            (proofs, false)
                        }
                    };
                    if should_exit {
                        recovery_guard.disarm();
                        break;
                    }
                    log::info!(
                        "Processing {} queued proofs for {}",
                        queued_proofs.len(),
                        mint_url
                    );
                    for chunk in queued_proofs.chunks(BATCH_PROOF_SIZE) {
                        if let Err(e) = sync_proofs_with_mint_after_failure(mint_url, chunk).await {
                            log::warn!("Failed to sync queued proofs for {}: {}", mint_url, e);
                        }
                    }
                }
            }
            Err(err)
        }
    }
}

/// Sync proof states with mint after a failed operation.
async fn sync_proofs_with_mint_after_failure(
    mint_url: &str,
    proofs: &[ProofData],
) -> Result<(), String> {
    if proofs.is_empty() {
        return Ok(());
    }
    let dtos: Vec<CashuProofDto> = proofs.iter().map(proof_data_to_dto).collect();
    let states = match engine_client::call_cashu_engine_str(CashuWorkerRequest::CheckProofsSpent {
        mint_url: normalize_mint_url(mint_url),
        proofs: dtos,
        fallback_individual: false,
    })
    .await?
    {
        CashuWorkerResponse::ProofStates { states } => states,
        other => return Err(format!("Unexpected response checking proof states: {other:?}")),
    };
    let mut spent_count = 0usize;
    let mut pending_count = 0usize;
    for (proof, state_opt) in
        super::utils::align_proof_states_by_y(proofs, |p| p.secret.as_str(), &states)
    {
        let Some(state) = state_opt else {
            continue;
        };
        match state {
            CashuProofState::Spent => {
                spent_count += 1;
                super::proofs::move_proofs_to_spent(std::slice::from_ref(&proof.secret));
            }
            CashuProofState::Pending | CashuProofState::Reserved => {
                pending_count += 1;
                super::proofs::register_proofs_pending_at_mint(std::slice::from_ref(&proof.secret));
            }
            CashuProofState::Unspent => {
                if !matches!(proof.state, ProofState::PendingSpent | ProofState::Spent) {
                    super::proofs::revert_proofs_to_spendable(std::slice::from_ref(&proof.secret));
                }
            }
            CashuProofState::PendingSpent => {}
        }
    }
    if spent_count > 0 || pending_count > 0 {
        log::info!(
            "Recovery sync: {} spent, {} pending out of {} proofs",
            spent_count,
            pending_count,
            proofs.len()
        );
        let _ = cashu_cdk_bridge::sync_wallet_state_for_mint(mint_url).await;
    }
    Ok(())
}

#[cfg(test)]
mod cleanup_selection_tests {
    use super::*;

    fn mk_dto(secret: &str, amount: u64) -> CashuProofDto {
        CashuProofDto {
            id: "009a1f293253e41e".to_string(),
            amount,
            secret: secret.to_string(),
            c: format!("02{}", "11".repeat(32)),
            witness: None,
            dleq: None,
            p2pk_e: None,
            state: CashuProofState::Unspent,
        }
    }

    fn mk_info(secret: &str, amount: u64, state: CashuProofState) -> CashuProofInfoDto {
        CashuProofInfoDto {
            proof: mk_dto(secret, amount),
            y_hex: nostrblue_protocol::cashu_types::cashu_secret_to_y_hex(secret).unwrap(),
            mint_url: "https://mint.example".to_string(),
            unit: "sat".to_string(),
            state,
            used_by_operation: None,
            has_spending_condition: false,
        }
    }

    #[test]
    fn partition_non_spent_proofs_never_includes_pending_or_reserved_in_unspent() {
        let partition = CashuNonSpentPartitionDto {
            unspent: vec![mk_dto("sec-unspent", 100)],
            non_unspent: vec![
                mk_info("sec-reserved", 50, CashuProofState::Reserved),
                mk_info("sec-pending", 25, CashuProofState::Pending),
                mk_info("sec-pending-spent", 10, CashuProofState::PendingSpent),
                mk_info("sec-spent", 5, CashuProofState::Spent),
            ],
            protected_secrets: vec![
                "sec-reserved".into(),
                "sec-pending".into(),
                "sec-pending-spent".into(),
            ],
        };

        let partitioned = MintNonSpentProofs::from_partition(partition);

        assert_eq!(partitioned.unspent.len(), 1);
        assert_eq!(partitioned.unspent[0].secret, "sec-unspent");

        assert_eq!(partitioned.non_unspent.len(), 3);
        assert!(partitioned.protected_secrets.contains("sec-reserved"));
        assert!(partitioned.protected_secrets.contains("sec-pending"));
        assert!(partitioned.protected_secrets.contains("sec-pending-spent"));
        assert!(!partitioned.protected_secrets.contains("sec-unspent"));

        let events = vec![
            ("ev-unspent-only".to_string(), vec!["sec-unspent".into()]),
            (
                "ev-with-pending".to_string(),
                vec!["sec-unspent".into(), "sec-pending-spent".into()],
            ),
        ];
        let retained: HashSet<String> = ["sec-unspent".to_string()].into_iter().collect();
        let deletable = safe_nip09_deletion_event_ids(
            &events,
            &retained,
            &partitioned.protected_secrets,
            true,
        );
        assert_eq!(deletable, vec!["ev-unspent-only".to_string()]);
    }

    #[test]
    fn parse_cashu_p2pk_pubkey_accepts_sec1_02_03_xonly_and_npub() {
        use nostr::nips::nip19::ToBech32;
        use nostrblue_protocol::cashu_types::derive_cashu_compressed_pubkey_hex;

        let mut even_pk = None;
        let mut odd_pk = None;
        for i in 1u8..=64 {
            let sk_hex = format!("{:02x}{}", i, "ab".repeat(31));
            let pk = derive_cashu_compressed_pubkey_hex(&sk_hex).unwrap();
            if pk.starts_with("02") && even_pk.is_none() {
                even_pk = Some(pk);
            } else if pk.starts_with("03") && odd_pk.is_none() {
                odd_pk = Some(pk);
            }
            if even_pk.is_some() && odd_pk.is_some() {
                break;
            }
        }
        let even_pk = even_pk.expect("generated even parity key");
        let odd_pk = odd_pk.expect("generated odd parity key");

        assert_eq!(parse_cashu_p2pk_pubkey(&even_pk).expect("02 SEC1"), even_pk);
        assert_eq!(
            parse_cashu_p2pk_pubkey(&format!("  {}  ", odd_pk.to_uppercase())).expect("03 SEC1"),
            odd_pk
        );

        let nostr_keys = nostr::key::Keys::generate();
        let x_only_hex = nostr_keys.public_key().to_hex();
        let npub = nostr_keys.public_key().to_bech32().expect("npub");
        let parsed_xonly = parse_cashu_p2pk_pubkey(&x_only_hex).expect("64-char x-only");
        let parsed_npub = parse_cashu_p2pk_pubkey(&npub).expect("npub1");
        assert_eq!(parsed_xonly, parsed_npub);
        assert_eq!(parsed_xonly, format!("02{x_only_hex}"));

        assert!(parse_cashu_p2pk_pubkey("").is_err());
        assert!(parse_cashu_p2pk_pubkey("not-a-key").is_err());
        assert!(parse_cashu_p2pk_pubkey(&format!("04{}", "11".repeat(32))).is_err());
        assert!(parse_cashu_p2pk_pubkey("021234").is_err());
    }

    fn secrets(values: &[&str]) -> Vec<String> {
        values.iter().map(|s| s.to_string()).collect()
    }

    fn mk_proof(secret: &str, amount: u64, state: ProofState) -> ProofData {
        ProofData {
            id: "009a1f293253e41e".to_string(),
            amount,
            secret: secret.to_string(),
            c: format!("02{}", "11".repeat(32)),
            witness: None,
            dleq: None,
            p2pk_e: None,
            state,
            transaction_id: None,
            state_set_at: None,
        }
    }

    #[test]
    fn cleanup_partition_isolates_pending_spent_and_prevents_del_leak() {
        let mint = "https://mint.example";
        let events = vec![
            (
                "ev-mixed-unspent".to_string(),
                secrets(&["spent-1", "unspent-2"]),
            ),
            (
                "ev-mixed-pending-spent".to_string(),
                secrets(&["spent-3", "pending-spent-4"]),
            ),
            ("ev-fully-spent".to_string(), secrets(&["spent-5"])),
            ("ev-empty".to_string(), vec![]),
        ];
        let all_proofs = vec![
            mk_proof("spent-1", 10, ProofState::Unspent),
            mk_proof("unspent-2", 20, ProofState::Unspent),
            mk_proof("spent-3", 30, ProofState::Unspent),
            mk_proof("pending-spent-4", 40, ProofState::PendingSpent),
            mk_proof("spent-5", 50, ProofState::PendingSpent),
        ];
        let unavailable: HashSet<String> = secrets(&["spent-1", "spent-3", "spent-5"])
            .into_iter()
            .collect();
        let engine_non_spent = MintNonSpentProofs::from_partition(CashuNonSpentPartitionDto {
            unspent: vec![mk_dto("unspent-2", 20)],
            non_unspent: vec![
                mk_info("pending-spent-4", 40, CashuProofState::PendingSpent),
                // Even if engine still had spent-5 listed before update, unavailable_secrets removes it.
                mk_info("spent-5", 50, CashuProofState::PendingSpent),
            ],
            protected_secrets: vec!["pending-spent-4".into(), "spent-5".into()],
        });

        let part = partition_cleanup_proofs(
            mint,
            "sat",
            all_proofs,
            &unavailable,
            &HashSet::new(),
            engine_non_spent,
        );

        // Strictly Unspent proofs only — never leaks pending-spent-4 into replacement event!
        assert_eq!(part.unspent_to_publish.len(), 1);
        assert_eq!(part.unspent_to_publish[0].secret, "unspent-2");
        assert!(part.protected_secrets.contains("pending-spent-4"));
        assert!(!part.protected_secrets.contains("spent-5"));

        // Preserved local tokens retain pending-spent-4 under its original event ID and state.
        let preserved = build_preserved_non_unspent_tokens(
            mint,
            "sat",
            &events,
            &part.non_unspent_infos,
            &part.protected_secrets,
        );
        assert_eq!(preserved.len(), 1);
        assert_eq!(preserved[0].event_id, "ev-mixed-pending-spent");
        assert_eq!(preserved[0].proofs.len(), 1);
        assert_eq!(preserved[0].proofs[0].secret, "pending-spent-4");
        assert_eq!(preserved[0].proofs[0].state, ProofState::PendingSpent);

        // `del` and NIP-09 deletions when replacement published:
        // includes ev-mixed-unspent & ev-fully-spent, NEVER includes ev-mixed-pending-spent or ev-empty.
        let retained: HashSet<String> = part
            .unspent_to_publish
            .iter()
            .map(|p| p.secret.clone())
            .collect();
        let del_ids = safe_nip09_deletion_event_ids(&events, &retained, &part.protected_secrets, true);
        assert_eq!(
            del_ids,
            vec!["ev-mixed-unspent".to_string(), "ev-fully-spent".to_string()]
        );

        // If replacement publish fails, ev-mixed-unspent (holding retained unspent-2) is also kept.
        let failed_pub_ids =
            safe_nip09_deletion_event_ids(&events, &retained, &part.protected_secrets, false);
        assert_eq!(failed_pub_ids, vec!["ev-fully-spent".to_string()]);
    }

    #[test]
    fn cleanup_partition_respects_engine_reserved_even_when_local_state_is_unspent() {
        let mint = "https://mint.example";
        let events = vec![(
            "ev-1".to_string(),
            secrets(&["spent-a", "reserved-b", "unspent-c"]),
        )];
        let all_proofs = vec![
            mk_proof("spent-a", 10, ProofState::Unspent),
            // Local ProofData state is stale Unspent, while CDK engine reports Reserved.
            mk_proof("reserved-b", 20, ProofState::Unspent),
            mk_proof("unspent-c", 30, ProofState::Unspent),
        ];
        let unavailable: HashSet<String> = secrets(&["spent-a"]).into_iter().collect();
        let engine_non_spent = MintNonSpentProofs::from_partition(CashuNonSpentPartitionDto {
            unspent: vec![mk_dto("unspent-c", 30)],
            non_unspent: vec![mk_info("reserved-b", 20, CashuProofState::Reserved)],
            protected_secrets: vec!["reserved-b".into()],
        });

        let part = partition_cleanup_proofs(
            mint,
            "sat",
            all_proofs,
            &unavailable,
            &HashSet::new(),
            engine_non_spent,
        );

        assert_eq!(part.unspent_to_publish.len(), 1);
        assert_eq!(part.unspent_to_publish[0].secret, "unspent-c");
        assert!(part.protected_secrets.contains("reserved-b"));

        let retained: HashSet<String> = ["unspent-c".to_string()].into_iter().collect();
        // ev-1 holds reserved-b, so it must NEVER appear in `del` or NIP-09 deletions.
        let del_ids = safe_nip09_deletion_event_ids(&events, &retained, &part.protected_secrets, true);
        assert!(del_ids.is_empty());
    }

    #[test]
    fn cached_seed_evicts_on_owner_pubkey_mismatch() {
        let seed = [0xABu8; 64];
        {
            let mut guard = get_seed_cache().lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(OwnedSeed {
                owner_pubkey_hex: Some("aa".repeat(32)),
                seed: ZeroizedSeed(seed),
            });
        }
        // Without a matching logged-in pubkey, `cached_wallet_seed` must evict and return None.
        assert!(
            cached_wallet_seed().is_none(),
            "seed stamped for a different account must be evicted on read"
        );
        assert!(
            get_seed_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_none(),
            "stale seed must be cleared from cache after mismatch"
        );
    }
}
