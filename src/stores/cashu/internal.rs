//! Internal helper functions for cashu wallet operations
//!
//! These are shared by multiple cashu submodules but not exported publicly.
//! The module provides:
//! - Database access (shared localstore)
//! - Wallet creation and caching
//! - Seed derivation
//! - Error detection helpers
//! - Proof validation
//! - P2PK key collection
use super::proofs::proof_data_to_cdk_proof;
use super::signals::{SHARED_LOCALSTORE, WALLET_STATE, WALLET_TOKENS};
use super::types::{ProofData, WalletTokensStoreStoreExt};
use super::utils::{mint_matches, normalize_mint_url};
use crate::stores::{auth_store, cashu_cdk_bridge};
use cdk::nuts::{CurrencyUnit, State};
use cdk::Wallet;
use cdk_common::database::WalletDatabase;
use dioxus::prelude::*;
use lru::LruCache;
use nostr::event::EventId;
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex, OnceLock};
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

static CACHED_SEED: OnceLock<Mutex<Option<ZeroizedSeed>>> = OnceLock::new();

fn get_seed_cache() -> &'static Mutex<Option<ZeroizedSeed>> {
    CACHED_SEED.get_or_init(|| Mutex::new(None))
}

/// Seed the cache with a seed persisted in the wallet event, so the local
/// database key and the backup phrase derive from it instead of a
/// per-session challenge (see `init::WalletEvent`).
pub(crate) fn remember_wallet_seed(seed: &[u8; 64]) {
    let mut guard = get_seed_cache().lock().unwrap_or_else(|e| e.into_inner());
    if guard.as_ref().map(|cached| cached.0 != *seed).unwrap_or(true) {
        log::info!("Using wallet seed persisted in the wallet event");
    }
    *guard = Some(ZeroizedSeed(*seed));
}

/// Return a copy of the cached 64-byte Cashu wallet seed (from `kind:17375`), if loaded.
pub(crate) fn cached_wallet_seed() -> Option<zeroize::Zeroizing<[u8; 64]>> {
    get_seed_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .map(|cached| zeroize::Zeroizing::new(cached.0))
}

pub fn clear_seed_cache() {
    let cache = get_seed_cache();
    let mut guard = cache
        .lock()
        .unwrap_or_else(|e: std::sync::PoisonError<std::sync::MutexGuard<Option<ZeroizedSeed>>>| {
            e.into_inner()
        });
    *guard = None;
}

const MAX_NIP44_DECRYPT_CACHE_SIZE: usize = 500;

static NIP44_DECRYPT_CACHE: OnceLock<std::sync::Mutex<LruCache<EventId, String>>> = OnceLock::new();

fn get_nip44_decrypt_cache() -> &'static std::sync::Mutex<LruCache<EventId, String>> {
    NIP44_DECRYPT_CACHE.get_or_init(|| {
        std::sync::Mutex::new(LruCache::new(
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

/// Serializes localstore creation: exactly one caller holds this across the
/// `create_localstore().await`; everyone else queues on it and then finds the
/// store already published. An async mutex rather than a `OnceCell` because
/// the cell could not be reset from `clear_shared_localstore` (logout), and
/// the native store is per-account — a stale cell would hand the next
/// account the previous account's database file.
static LOCALSTORE_CREATION_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Get or create the shared wallet localstore
///
/// Double-checked single flight: the signal is read first (fast path), then
/// again under the creation lock. `SHARED_LOCALSTORE` is a Dioxus signal —
/// a `RefCell` — so its write guard is taken only for the synchronous
/// store-after-await. The previous version held that guard across
/// `create_localstore().await`, and any concurrent signal access during the
/// await (the publish-queue persistence reads it) panicked with "already
/// borrowed" — the wallet init race.
pub(crate) async fn get_shared_localstore(
) -> Result<crate::stores::wallet_database::SharedLocalstore, String> {
    get_or_create_single_flight(
        &LOCALSTORE_CREATION_LOCK,
        // Reads clone out and drop the signal guard before returning.
        || SHARED_LOCALSTORE.read().clone(),
        |store| *SHARED_LOCALSTORE.write() = Some(store.clone()),
        create_localstore,
    )
    .await
}

/// Create-once-publish with a read/publish pair instead of a concrete cell,
/// so the lock discipline can be exercised without a Dioxus runtime.
///
/// Invariants:
/// - `read_current` and `publish` are synchronous; neither borrow outlives
///   the call, so nothing is held across the `create().await`.
/// - Only the caller that acquires `creation_lock` with nothing published
///   runs `create`; concurrent callers block on the lock, then return the
///   published value from the double-check.
/// - A failed `create` publishes nothing and releases the lock, so the next
///   caller retries.
async fn get_or_create_single_flight<T, R, P, F, Fut>(
    creation_lock: &tokio::sync::Mutex<()>,
    mut read_current: R,
    publish: P,
    create: F,
) -> Result<T, String>
where
    T: Clone,
    R: FnMut() -> Option<T>,
    P: FnOnce(&T),
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<T, String>>,
{
    if let Some(existing) = read_current() {
        return Ok(existing);
    }
    let _serialized = creation_lock.lock().await;
    // Double-check: the previous lock holder may have published while we
    // waited, or the cell may have been cleared since — re-read either way.
    if let Some(existing) = read_current() {
        return Ok(existing);
    }
    let created = create().await?;
    publish(&created);
    Ok(created)
}

/// Seed-scoping tag (8 lowercase hex chars) for v2/v3 unified-phrase wallets so
/// a freshly converted wallet opens a clean DB (`counter = 0`) side-by-side
/// without disturbing the pre-conversion legacy DB.
///
/// Decoupled from Scruple phrase init (`D3`): if a legacy `kind:17375` seed is
/// loaded and does NOT match the unified Funds Recovery Phrase, return `None`
/// so the legacy v1 DB stays mounted until explicit migration completes.
pub(crate) fn active_seed_db_tag() -> Option<String> {
    if *crate::stores::onboarding::FUNDS_SCHEMA_VERSION.peek()
        < crate::stores::onboarding::FUNDS_SCHEMA_V2
    {
        return None;
    }
    let unified_seed = crate::stores::onboarding::load_funds_mnemonic()
        .and_then(|m| crate::stores::onboarding::derive_cashu_nut13_seed(&m).ok())
        .map(zeroize::Zeroizing::new);
    {
        let guard = get_seed_cache().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = guard.as_ref() {
            if let Some(ref unified) = unified_seed
                && cached.0 != **unified
            {
                return None;
            }
            return Some(crate::stores::onboarding::seed_fingerprint_8hex(&cached.0));
        }
    }
    unified_seed.map(|seed| crate::stores::onboarding::seed_fingerprint_8hex(&seed))
}

/// Construct the platform localstore: IndexedDB on wasm; cdk-redb at
/// `<data_dir>/wallet_<pk16>[_<seed8>].redb` on native. The redb backend
/// replaces the cdk-sqlite dependency (rusqlite `links = "sqlite3"` conflicts
/// with nostr-sqlite); before this wiring the native path unconditionally built
/// the IndexedDB stub, which always errors off-wasm.
async fn create_localstore() -> Result<crate::stores::wallet_database::SharedLocalstore, String> {
    #[cfg(all(
        feature = "cashu",
        not(feature = "cashu_native"),
        not(feature = "web"),
        not(target_arch = "wasm32")
    ))]
    compile_error!("cashu on a native target requires the `cashu_native` feature (cdk-redb localstore); the IndexedDB backend is wasm32-only");

    let seed_tag = active_seed_db_tag();

    #[cfg(not(feature = "cashu_native"))]
    {
        let store = crate::stores::indexeddb_database::IndexedDbDatabase::new_for_seed(
            seed_tag.as_deref(),
        )
        .await
        .map_err(|e| format!("Failed to create IndexedDB: {}", e))?;
        log::info!(
            "Created shared IndexedDB localstore (seed_scoped={})",
            seed_tag.is_some()
        );
        Ok(crate::stores::wallet_database::SharedLocalstore::from_indexeddb(
            std::sync::Arc::new(store),
        ))
    }
    #[cfg(feature = "cashu_native")]
    {
        // `data_dir()` is Android-aware (JNI getFilesDir) and falls back to
        // `dirs::data_dir()` on desktop. One database per account (and per seed
        // for v2 unified-phrase wallets), so a shared device never opens one
        // account's wallet under another and NUT-13 counters start at 0 on v2.
        let data_dir = crate::platform::storage::data_dir();
        let pubkey_hex = auth_store::get_pubkey()
            .and_then(|pubkey| crate::utils::nips::nip19::normalize_pubkey(&pubkey).ok());
        let path = account_redb_path(&data_dir, pubkey_hex.as_deref(), seed_tag.as_deref());
        let should_migrate_legacy = seed_tag.is_none();
        // Run filesystem migration, v5 backup copy, and Redb database open/migration
        // off the async Tokio executor so wallet startup never blocks UI or relays.
        let store = tokio::task::spawn_blocking(move || -> Result<cdk_redb::WalletRedbDatabase, String> {
            if should_migrate_legacy {
                migrate_legacy_redb(&data_dir, &path);
            }
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    format!(
                        "Failed to create wallet data dir {}: {}",
                        parent.display(),
                        e
                    )
                })?;
            }
            // cdk-redb 0.18 migrates the database 5 -> 6 on open (rekeying saga
            // transactions). One-time safety copy of the v5 file: a 0.17 binary
            // cannot open a v6 database, so keep `wallet.redb.v5.bak` around for
            // a manual downgrade (delete `wallet.redb` and rename the .bak back).
            // Only create the backup when upgrading a pre-v6 DB (no `.v6.ok`
            // sentinel yet), so brand-new v6 databases never create spurious
            // `.v5.bak` copies on second launch.
            let v6_sentinel = path.with_extension("redb.v6.ok");
            if path.exists() && !v6_sentinel.exists() {
                let bak = path.with_extension("redb.v5.bak");
                if !bak.exists() {
                    match std::fs::copy(&path, &bak) {
                        Ok(_) => log::info!(
                            "Created pre-migration backup of wallet database at {}",
                            bak.display()
                        ),
                        Err(e) => log::warn!(
                            "Failed to back up wallet database {} to {}: {} (continuing — \
                             NIP-60 nostr events remain the source of truth for recovery)",
                            path.display(),
                            bak.display(),
                            e
                        ),
                    }
                }
            }
            let store = cdk_redb::WalletRedbDatabase::new(&path).map_err(|e| {
                format!("Failed to create wallet database at {}: {}", path.display(), e)
            })?;
            if !v6_sentinel.exists() {
                let _ = std::fs::write(&v6_sentinel, b"6");
            }
            log::info!(
                "Created cdk-redb wallet localstore at {}",
                path.display()
            );
            Ok(store)
        })
        .await
        .map_err(|e| format!("Wallet localstore open task failed: {e}"))??;
        Ok(crate::stores::wallet_database::SharedLocalstore::from_redb(
            std::sync::Arc::new(store),
        ))
    }
}
/// Get or create a wallet for a mint via WalletRepository
///
/// Uses CDK's WalletRepository for all wallet management.
/// If the mint isn't already in the wallet, it will be added.
///
/// NB: mint validation (HTTPS + NUT-04/05) intentionally does NOT happen
/// here — `get_mint_info`'s fetch path routes through
/// `create_ephemeral_wallet` → this function, so validating here would
/// recurse infinitely. Counterparty-chosen mints (token receive) are
/// validated at the receive entry (`receive_tokens_with_options`) and
/// user-chosen mints at `mint_mgmt::add_mint`.
pub(crate) async fn get_or_create_wallet(mint_url: &str) -> Result<Arc<Wallet>, String> {
    if !cashu_cdk_bridge::is_initialized() {
        return Err("Wallet not initialized. Please set up wallet first.".to_string());
    }
    if let Ok(wallet) = cashu_cdk_bridge::get_wallet(mint_url).await {
        log::debug!("Using wallet from WalletRepository for {}", mint_url);
        return Ok(Arc::new(wallet));
    }
    log::info!("Adding mint {} to WalletRepository", mint_url);
    cashu_cdk_bridge::add_mint(mint_url).await?;
    cashu_cdk_bridge::get_wallet(mint_url)
        .await
        .map(Arc::new)
        .map_err(|e| format!("Failed to get wallet after adding mint: {}", e))
}
/// Create an ephemeral wallet and optionally inject proofs
///
/// This function bridges NIP-60 (proofs stored in Nostr events) with CDK
/// (proofs stored in its own database). When performing operations, proofs
/// from NIP-60 events need to be in the CDK database.
///
/// Architecture Note: This pattern is necessary because:
/// - NIP-60 treats Nostr events as the source of truth for proofs
/// - CDK expects to manage proofs in its internal database
/// - For operations like send/melt, we inject NIP-60 proofs into CDK's IndexedDB
///
/// Uses the cached wallet system for performance. Proofs are injected into
/// the shared IndexedDB store which all wallets share.
///
/// Duplicate Check: Proofs that already exist in CDK database are skipped
/// to prevent balance corruption from duplicate entries.
///
/// TODO(multi-unit): Currently hardcodes CurrencyUnit::Sat. To support multi-unit
/// tokens (CDK pattern), add a `unit: CurrencyUnit` parameter and derive unit from
/// proof keysets or pass explicitly from callers.
pub(crate) async fn create_ephemeral_wallet(
    mint_url: &str,
    proofs: Vec<cdk::nuts::Proof>,
) -> Result<Arc<Wallet>, String> {
    use cdk::mint_url::MintUrl as CdkMintUrl;
    use cdk::types::ProofInfo;
    let wallet = get_or_create_wallet(mint_url).await?;
    if !proofs.is_empty() {
        for (idx, proof) in proofs.iter().enumerate() {
            validate_proof_format(proof)
                .map_err(|e| format!("Invalid proof at index {}: {}", idx, e))?;
        }
        let mint_url_parsed: CdkMintUrl = mint_url
            .parse()
            .map_err(|e| format!("Invalid mint URL: {}", e))?;
        let localstore = get_shared_localstore().await?;
        let existing_proofs = localstore
            .get_proofs(Some(mint_url_parsed.clone()), None, None, None)
            .await
            .map_err(|e| format!("Failed to query existing proofs: {}", e))?;
        let existing_secrets: std::collections::HashSet<String> = existing_proofs
            .iter()
            .map(|p| p.proof.secret.to_string())
            .collect();
        let input_len = proofs.len();
        let mut seen_secrets = std::collections::HashSet::new();
        let new_proofs: Vec<_> = proofs
            .into_iter()
            .filter(|p| {
                let secret = p.secret.to_string();
                if existing_secrets.contains(&secret) {
                    return false;
                }
                seen_secrets.insert(secret)
            })
            .collect();
        if new_proofs.is_empty() {
            log::debug!(
                "All {} proofs already exist in CDK database, skipping injection",
                input_len
            );
        } else {
            let skipped_count = input_len.saturating_sub(new_proofs.len());
            if skipped_count > 0 {
                log::debug!(
                    "Skipping {} duplicate proofs, injecting {} new proofs",
                    skipped_count,
                    new_proofs.len()
                );
            }
            let proof_infos: Vec<_> = new_proofs
                .into_iter()
                .map(|p| {
                    ProofInfo::new(
                        p,
                        mint_url_parsed.clone(),
                        State::Unspent,
                        CurrencyUnit::Sat,
                    )
                })
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("Failed to create proof info: {}", e))?;
            localstore
                .update_proofs(proof_infos, vec![])
                .await
                .map_err(|e| format!("Failed to inject proofs: {}", e))?;
        }
    }
    Ok(wallet)
}
/// The redb file name for the signed-in account:
/// - v2 seed-scoped: `wallet_<pk16>_<seed8>.redb`
/// - legacy per-account: `wallet_<pk16>.redb`
/// - fallback without known pubkey: `wallet.redb`
#[cfg(feature = "cashu_native")]
fn account_redb_path(
    data_dir: &std::path::Path,
    pubkey_hex: Option<&str>,
    seed_tag: Option<&str>,
) -> std::path::PathBuf {
    match pubkey_hex.map(|hex| hex.get(..16).filter(|prefix| prefix.len() == 16)) {
        Some(Some(prefix)) => match seed_tag
            .filter(|t| t.len() == 8 && t.chars().all(|c| c.is_ascii_hexdigit()))
        {
            Some(tag) => data_dir.join(format!("wallet_{prefix}_{tag}.redb")),
            None => data_dir.join(format!("wallet_{prefix}.redb")),
        },
        _ => data_dir.join(LEGACY_REDB_NAME),
    }
}

/// File name of the pre-scoping shared wallet database.
#[cfg(feature = "cashu_native")]
const LEGACY_REDB_NAME: &str = "wallet.redb";
/// Where the legacy shared database is set aside to.
#[cfg(feature = "cashu_native")]
const LEGACY_REDB_ASIDE_NAME: &str = "wallet_legacy.redb";
#[cfg(feature = "cashu_native")]
const LEGACY_REDB_CLAIMED_NAME: &str = "wallet_legacy.claimed";

/// Bring a pre-scoping installation onto per-account wallet files.
///
/// The legacy shared `wallet.redb` is renamed aside once (`wallet_legacy.redb`,
/// retained — never deleted by this migration), and the first account to open
/// its wallet on this device claims its contents by copying the aside file to
/// the account's own path when that path does not exist yet and writing a
/// `wallet_legacy.claimed` sentinel. Later accounts see the sentinel and start
/// from an empty file, preventing cross-account wallet DB leakage.
#[cfg(feature = "cashu_native")]
fn migrate_legacy_redb(data_dir: &std::path::Path, account_path: &std::path::Path) {
    let legacy = data_dir.join(LEGACY_REDB_NAME);
    let aside = data_dir.join(LEGACY_REDB_ASIDE_NAME);
    let claimed = data_dir.join(LEGACY_REDB_CLAIMED_NAME);
    if legacy.exists() && !aside.exists() {
        if let Err(e) = std::fs::rename(&legacy, &aside) {
            log::warn!(
                "Could not set the legacy wallet database aside ({} -> {}): {e}",
                legacy.display(),
                aside.display()
            );
            return;
        }
        log::info!(
            "Legacy shared wallet database set aside at {}",
            aside.display()
        );
    }
    if aside.exists() && !claimed.exists() && !account_path.exists() && account_path != aside {
        if let Some(parent) = account_path.parent()
            && let Err(e) = std::fs::create_dir_all(parent) {
                log::warn!("Could not create wallet data dir {}: {e}", parent.display());
                return;
            }
        match std::fs::copy(&aside, account_path) {
            Ok(_) => {
                if let Err(e) = std::fs::write(
                    &claimed,
                    account_path.to_string_lossy().as_bytes(),
                ) {
                    log::warn!("Could not write legacy claim sentinel {}: {e}", claimed.display());
                }
                log::info!(
                    "Claimed the legacy wallet database for this account at {}",
                    account_path.display()
                );
            }
            Err(e) => log::warn!(
                "Could not copy the legacy wallet database to {}: {e}",
                account_path.display()
            ),
        }
    }
}

/// Derive deterministic wallet seed:
/// 1. Cached seed (hydrated from kind `17375` `seed` tag or unified Funds Key).
/// 2. Unified BIP-39 Funds Recovery Phrase (`mnemonic.to_seed("")` per NUT-13).
/// 3. Legacy `nsec` key derivation (backward compatibility for pre-v2 `nsec`
///    wallets whose kind `17375` event predates explicit `seed` storage).
/// 4. External signers without a kind-`17375` seed or unified Funds Phrase
///    receive a deterministic `FUNDS_KEY_REQUIRED` error (and open the compact
///    Funds Key setup sheet) instead of the broken non-deterministic BIP-340
///    `sign_event` challenge.
pub(crate) async fn derive_wallet_seed() -> Result<[u8; 64], String> {
    {
        let guard = get_seed_cache().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = &*guard {
            log::debug!("Using cached wallet seed");
            return Ok(cached.0);
        }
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
    {
        let mut guard = get_seed_cache().lock().unwrap_or_else(|e| e.into_inner());
        *guard = Some(ZeroizedSeed(seed));
    }
    seed.zeroize();
    Ok(result)
}
use crate::utils::format::safe_slice;

pub(crate) use super::errors::{
    is_insufficient_funds_error_string, is_p2pk_unlock_error, is_token_already_spent_error,
    is_token_pending_error, is_token_spent_error_string,
};
/// Remove a melt quote from the database
pub(crate) async fn remove_melt_quote_from_db(quote_id: &str) -> Result<(), String> {
    use cdk_common::database::WalletDatabase;
    let localstore = get_shared_localstore().await?;
    localstore
        .remove_melt_quote(quote_id)
        .await
        .map_err(|e| format!("Failed to remove melt quote: {}", e))?;
    log::info!("Removed melt quote {} from database", quote_id);
    Ok(())
}
/// Validate proof format before injection into CDK
///
/// CDK best practice: Validate proof format before injection to prevent
/// malformed proofs from causing failures during multi-step operations
/// (which could leave proofs in Reserved state).
fn validate_proof_format(proof: &cdk::nuts::Proof) -> Result<(), String> {
    let keyset_str = proof.keyset_id.to_string();
    // NUT-02 v1 keysets are 16 hex chars ("00" + 14 hex); v2 keysets are 66 hex chars ("01" + 64 hex).
    if keyset_str.len() != 16 && keyset_str.len() != 66 {
        return Err(format!(
            "Invalid keyset_id length: expected 16 or 66, got {}",
            keyset_str.len()
        ));
    }
    let secret_str = proof.secret.to_string();
    if secret_str.is_empty() {
        return Err("Empty proof secret".to_string());
    }
    let c_hex = proof.c.to_hex();
    if c_hex.len() != 66 {
        return Err(format!(
            "Invalid C point length: expected 66, got {}",
            c_hex.len()
        ));
    }
    if u64::from(proof.amount) == 0 {
        return Err("Proof amount is zero".to_string());
    }
    Ok(())
}
/// Validate proofs with the mint before sending (NUT-07)
///
/// Checks proof states with the mint to detect stale proofs that
/// were spent elsewhere. Cleans up any spent proofs from local storage.
pub(crate) async fn validate_proofs_with_mint(
    mint_url: &str,
    proofs: Vec<cdk::nuts::Proof>,
) -> Result<Vec<cdk::nuts::Proof>, String> {
    if proofs.is_empty() {
        return Ok(proofs);
    }
    log::debug!("Validating {} proofs with mint: {}", proofs.len(), mint_url);
    let wallet = create_ephemeral_wallet(mint_url, proofs.clone()).await?;
    let states = wallet
        .check_proofs_spent(proofs.clone())
        .await
        .map_err(|e| format!("Failed to check proof states: {}", e))?;
    let spent_count = states.iter().filter(|s| s.state == State::Spent).count();
    if spent_count > 0 {
        log::warn!(
            "Found {} spent proofs in wallet, cleaning up...",
            spent_count
        );
        cleanup_spent_proofs_internal(mint_url).await?;
        let fresh_proofs = {
            let store = WALLET_TOKENS.resolve();
            let data = store.data();
            let tokens = data.read();
            let mut proofs = Vec::new();
            for token in tokens
                .iter()
                .filter(|t| mint_matches(&t.mint, mint_url) && t.unit == "sat")
            {
                for proof in &token.proofs {
                    if proof.state == super::types::ProofState::Unspent {
                        proofs.push(proof_data_to_cdk_proof(proof)?);
                    }
                }
            }
            proofs
        };
        log::info!(
            "After cleanup: {} proofs remaining for mint {}",
            fresh_proofs.len(),
            mint_url
        );
        return Ok(fresh_proofs);
    }
    log::debug!("All {} proofs validated as unspent", proofs.len());
    Ok(proofs)
}
/// Partitioned snapshot of all non-`Spent` proofs in CDK's localstore for a mint.
///
/// Separating strictly `State::Unspent` proofs from in-flight non-spent proofs
/// (`Reserved`, `Pending`, `PendingSpent`) guarantees:
/// 1. Only `State::Unspent` proofs are ever published in new NIP-60 `kind:7375`
///    replacement events (preventing remote devices from seeing pending/sent
///    proofs as spendable).
/// 2. Local `WALLET_TOKENS` preserves every non-unspent proof's true `ProofState`.
/// 3. Prior NIP-60 events holding `protected_secrets` are never NIP-09 deleted.
pub(crate) struct MintNonSpentProofs {
    pub unspent: Vec<cdk::nuts::Proof>,
    pub non_unspent: Vec<cdk::types::ProofInfo>,
    pub protected_secrets: std::collections::HashSet<String>,
}

pub(crate) fn partition_non_spent_proofs(
    infos: Vec<cdk::types::ProofInfo>,
) -> MintNonSpentProofs {
    let mut unspent = Vec::new();
    let mut non_unspent = Vec::new();
    let mut seen_secrets = std::collections::HashSet::with_capacity(infos.len());
    let mut protected_secrets = std::collections::HashSet::new();
    for info in infos {
        if info.state == State::Spent {
            continue;
        }
        let secret = info.proof.secret.to_string();
        if !seen_secrets.insert(secret.clone()) {
            continue;
        }
        match info.state {
            State::Unspent => unspent.push(info.proof),
            State::Reserved | State::Pending | State::PendingSpent => {
                protected_secrets.insert(secret);
                non_unspent.push(info);
            }
            State::Spent => {}
        }
    }
    MintNonSpentProofs {
        unspent,
        non_unspent,
        protected_secrets,
    }
}

/// Query ALL non-`Spent` proofs (`Unspent`, `Reserved`, `Pending`, `PendingSpent`)
/// from the shared CDK localstore for `(mint_url, unit)`, partitioned into
/// strictly-`Unspent` proofs (safe to publish in NIP-60) and non-unspent
/// `ProofInfo`s (to retain locally with their real `ProofState`).
pub(crate) async fn get_non_spent_proofs_for_mint(
    mint_url: &str,
    unit: CurrencyUnit,
) -> Result<MintNonSpentProofs, String> {
    let localstore = SHARED_LOCALSTORE
        .read()
        .clone()
        .ok_or_else(|| "Cashu localstore not initialized".to_string())?;
    let mint_url_parsed: cdk::mint_url::MintUrl = normalize_mint_url(mint_url)
        .parse()
        .map_err(|e| format!("Invalid mint URL '{mint_url}': {e}"))?;
    let infos = localstore
        .get_proofs(
            Some(mint_url_parsed),
            Some(unit),
            Some(vec![
                State::Unspent,
                State::Reserved,
                State::Pending,
                State::PendingSpent,
            ]),
            None,
        )
        .await
        .map_err(|e| format!("Failed to query non-spent proofs from localstore: {e}"))?;
    Ok(partition_non_spent_proofs(infos))
}

/// Build local `TokenData` entries preserving protected non-unspent proofs
/// (`Reserved` / `Pending` / `PendingSpent`) under their existing NIP-60 event IDs
/// with their true `ProofState` during `atomic_token_replace`.
///
/// This guarantees that replacing a mint's `WALLET_TOKENS` after a send or melt
/// never overwrites in-flight proofs to `ProofState::Unspent` and never drops the
/// event-ID ownership metadata before `sync_wallet_state_for_mint` runs.
pub(crate) fn build_preserved_non_unspent_tokens(
    mint_url: &str,
    unit: &str,
    event_secrets: &[(String, Vec<String>)],
    non_unspent: &[cdk::types::ProofInfo],
    protected_secrets: &std::collections::HashSet<String>,
) -> Vec<super::types::TokenData> {
    if non_unspent.is_empty() || protected_secrets.is_empty() {
        return Vec::new();
    }
    let by_secret: std::collections::HashMap<String, &cdk::types::ProofInfo> = non_unspent
        .iter()
        .filter_map(|info| {
            let s = info.proof.secret.to_string();
            protected_secrets.contains(&s).then_some((s, info))
        })
        .collect();
    let mut emitted = std::collections::HashSet::new();
    let mut preserved = Vec::new();
    for (event_id, secrets) in event_secrets {
        let mut proofs = Vec::new();
        for sec in secrets {
            if let Some(info) = by_secret.get(sec)
                && emitted.insert(sec.clone())
            {
                proofs.push(super::proofs::cdk_proof_info_to_proof_data(info));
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
/// `WALLET_TOKENS` for `mint_url`.
pub(crate) fn snapshot_mint_event_secrets(mint_url: &str) -> Vec<(String, Vec<String>)> {
    let store = WALLET_TOKENS.resolve();
    let data = store.data();
    let tokens = data.read();
    tokens
        .iter()
        .filter(|t| mint_matches(&t.mint, mint_url))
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
    retained_secrets: &std::collections::HashSet<String>,
    protected_secrets: &std::collections::HashSet<String>,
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

/// Checks proof states with mint and removes spent/reserved/pending proofs.
/// Returns (count_cleaned, sats_cleaned).
/// The original token events a cleanup may ask relays to delete (NIP-09):
/// exactly those whose every proof the mint confirmed spent.
///
/// An original that still carries a live proof — kept because the mint
/// reports it pending, or merely reserved — is superseded through the new
/// token event's `del` list instead, never deleted: a deletion would ask
/// relays to drop an event whose proofs are still payable.
fn fully_spent_event_ids(
    event_secrets: &[(String, Vec<String>)],
    spent_secrets: &std::collections::HashSet<String>,
) -> Vec<String> {
    event_secrets
        .iter()
        .filter(|(_, secrets)| !secrets.is_empty() && secrets.iter().all(|secret| spent_secrets.contains(secret)))
        .map(|(event_id, _)| event_id.clone())
        .collect()
}

/// Internal spent proofs cleanup.
///
/// Caller MUST already hold `try_acquire_mint_lock(mint_url)`.
pub(crate) async fn cleanup_spent_proofs_internal(mint_url: &str) -> Result<(usize, u64), String> {
    if !super::signals::is_mint_locked(mint_url) {
        log::warn!(
            "cleanup_spent_proofs_internal called without mint lock for {}",
            mint_url
        );
    }
    log::info!("Checking for spent proofs on {}", mint_url);
    let (cdk_proofs, event_secrets, all_mint_proofs, unit) = {
        let store = WALLET_TOKENS.resolve();
        let data = store.data();
        let tokens = data.read();
        let mint_tokens: Vec<_> = tokens
            .iter()
            .filter(|t| mint_matches(&t.mint, mint_url))
            .collect();
        if mint_tokens.is_empty() {
            log::info!("No proofs to check");
            return Ok((0, 0));
        }
        // Per original token event: the secrets it carries, so the cleanup can
        // tell originals that are fully spent from ones still holding live proofs.
        let event_secrets: Vec<(String, Vec<String>)> = mint_tokens
            .iter()
            .map(|t| {
                (
                    t.event_id.clone(),
                    t.proofs.iter().map(|p| p.secret.clone()).collect(),
                )
            })
            .collect();
        let all_proofs: Vec<ProofData> = mint_tokens
            .iter()
            .flat_map(|t| &t.proofs)
            .cloned()
            .collect();
        let cdk_proofs: Result<Vec<_>, _> =
            all_proofs.iter().map(proof_data_to_cdk_proof).collect();
        let unit = mint_tokens.first().map(|t| t.unit.clone());
        (cdk_proofs?, event_secrets, all_proofs, unit)
    };
    // Every original is superseded by the new token event (its `del` list)
    // and replaced in the local store. The republished event carries the
    // tokens' own unit (one mint, one unit) rather than assuming sats.
    let all_event_ids: Vec<String> = event_secrets.iter().map(|(id, _)| id.clone()).collect();
    let token_unit: String = unit.unwrap_or_else(|| "sat".to_string());
    let wallet = create_ephemeral_wallet(mint_url, vec![]).await?;
    let states = wallet
        .check_proofs_spent(cdk_proofs.clone())
        .await
        .map_err(|e| format!("Failed to check proof states: {}", e))?;
    let mut unavailable_secrets = std::collections::HashSet::new();
    let mut unavailable_amount = 0u64;
    // Secrets the mint has confirmed spent. Only these may cost a proof its
    // place in the wallet and its original event a NIP-09 deletion.
    let mut spent_secrets = std::collections::HashSet::new();
    let aligned = super::utils::align_cdk_proof_states(&cdk_proofs, &states);
    for ((proof, state_opt), local_proof) in aligned.into_iter().zip(all_mint_proofs.iter()) {
        let Some(state) = state_opt else {
            continue;
        };
        match state {
            State::Spent => {
                spent_secrets.insert(proof.secret.to_string());
                unavailable_secrets.insert(proof.secret.to_string());
                unavailable_amount += u64::from(proof.amount);
            }
            State::Pending => {
                // In flight at the mint: the spend may still fail and the
                // proof return to spendable, so the proof is kept and tracked
                // in the registry the recovery path uses (so it is held back
                // until the mint settles). It used to be purged — and its
                // original event deleted — exactly like a spent proof, which
                // destroyed still-payable tokens whenever a payment failed.
                let secret = proof.secret.to_string();
                if !super::proofs::is_proof_pending_at_mint(&secret) {
                    super::proofs::register_proofs_pending_at_mint(std::slice::from_ref(&secret));
                    log::debug!(
                        "Proof {} pending at mint, kept and registered",
                        safe_slice(&secret, 8)
                    );
                }
            }
            State::Reserved => {
                if local_proof.transaction_id.is_none() {
                    log::debug!(
                        "Removing orphaned reserved proof (no transaction_id): {} sats",
                        u64::from(proof.amount)
                    );
                    unavailable_secrets.insert(proof.secret.to_string());
                    unavailable_amount += u64::from(proof.amount);
                } else {
                    log::debug!(
                        "Preserving reserved proof with active transaction: {} sats",
                        u64::from(proof.amount)
                    );
                }
            }
            _ => {}
        }
    }
    if unavailable_secrets.is_empty() {
        log::info!("No spent/reserved/pending proofs found");
        return Ok((0, 0));
    }
    let unavailable_count = unavailable_secrets.len();
    log::info!(
        "Found {} unavailable proofs worth {} sats, cleaning up",
        unavailable_count,
        unavailable_amount
    );
    let available_proofs: Vec<ProofData> = all_mint_proofs
        .into_iter()
        .filter(|p| !unavailable_secrets.contains(&p.secret))
        .collect();
    super::events::wallet_signer().await?;
    let _client = crate::stores::nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    let mut new_event_id: Option<String> = None;
    let synthetic_pending_id =
        (!available_proofs.is_empty()).then(|| format!("local_pending_{}", uuid::Uuid::new_v4()));
    if !available_proofs.is_empty() {
        let real_id = super::events::publish_token_event(
            mint_url,
            &token_unit,
            &available_proofs,
            all_event_ids.clone(),
            synthetic_pending_id.clone(),
        )
        .await?;
        new_event_id = Some(real_id.clone());
        log::info!("Queued cleanup token event: {}", real_id);
    }
    // A NIP-09 deletion asks relays to drop the event, so it is only correct
    // for originals whose every proof the mint confirmed spent. Originals that
    // still hold live proofs (kept or pending) are superseded through the new
    // token event's `del` list instead, which names every original.
    let event_ids_to_delete = fully_spent_event_ids(&event_secrets, &spent_secrets);
    let allow_deletion = available_proofs.is_empty() || new_event_id.is_some();
    let mut deletion_recorded = !allow_deletion || event_ids_to_delete.is_empty();
    if allow_deletion && !event_ids_to_delete.is_empty() {
        super::events::publish_token_deletion(&event_ids_to_delete, "Spent proofs cleanup")
            .await
            .map_err(|queue_err| {
                format!(
                    "Failed to queue cleanup deletion event for retry: {}",
                    queue_err
                )
            })?;
        deletion_recorded = true;
    }
    let available_proofs_is_empty = available_proofs.is_empty();
    let tokens_to_add = if let Some(ref event_id) = new_event_id {
        vec![super::types::TokenData {
            event_id: event_id.clone(),
            mint: mint_url.to_string(),
            unit: token_unit.clone(),
            proofs: available_proofs,
            created_at: crate::platform::timestamp::now_secs(),
        }]
    } else if !available_proofs.is_empty() {
        // Invariant: non-empty available_proofs should have produced a real or queued new_event_id.
        // Keep this fallback so cleanup still preserves spendable proofs if that invariant is broken.
        let synthetic_id = synthetic_pending_id
            .clone()
            .ok_or_else(|| "Cleanup token event was not published or queued".to_string())?;
        log::warn!(
            "Publish failed, using queued pending event_id: {}",
            synthetic_id
        );
        vec![super::types::TokenData {
            event_id: synthetic_id,
            mint: mint_url.to_string(),
            unit: token_unit.clone(),
            proofs: available_proofs,
            created_at: crate::platform::timestamp::now_secs(),
        }]
    } else {
        vec![]
    };
    let can_replace_locally = new_event_id.is_some()
        || !tokens_to_add.is_empty()
        || (available_proofs_is_empty && deletion_recorded);
    if can_replace_locally {
        if let Err(e) = super::signals::atomic_token_replace(tokens_to_add, &all_event_ids) {
            log::error!("Failed atomic token replacement during cleanup: {}", e);
        } else {
            super::proofs::rebuild_proof_event_map();
        }
    }
    log::info!(
        "Cleanup complete: removed {} proofs worth {} sats",
        unavailable_count,
        unavailable_amount
    );
    Ok((unavailable_count, unavailable_amount))
}
/// Collect all P2PK signing keys that can be used to unlock tokens
///
/// Includes the wallet's private key and the Nostr identity key.
pub(crate) async fn collect_p2pk_signing_keys() -> Vec<cdk::nuts::SecretKey> {
    let mut keys = Vec::new();
    if let Some(state) = WALLET_STATE.read().as_ref()
        && let Some(ref privkey) = state.privkey {
            match cdk::nuts::SecretKey::from_hex(privkey) {
                Ok(key) => {
                    log::debug!("Added wallet privkey to P2PK signing keys");
                    keys.push(key);
                }
                Err(e) => {
                    log::warn!("Failed to parse wallet privkey for P2PK: {}", e);
                }
            }
        }
    // Include archived legacy Cashu P2PK private keys so late-arriving NIP-61
    // nutzaps locked to pre-conversion P2PK pubkeys redeem transparently.
    for legacy_privkey in crate::stores::onboarding::load_legacy_cashu_p2pk_privkeys() {
        match cdk::nuts::SecretKey::from_hex(&legacy_privkey.0) {
            Ok(key) => {
                log::debug!("Added archived legacy Cashu P2PK key to signing keys");
                keys.push(key);
            }
            Err(e) => {
                log::warn!("Failed to parse archived legacy P2PK privkey: {}", e);
            }
        }
    }
    if let Some(nostr_keys) = auth_store::get_keys() {
        let mut secret_bytes = nostr_keys.secret_key().to_secret_bytes();
        match cdk::nuts::SecretKey::from_slice(&secret_bytes) {
            Ok(key) => {
                log::debug!("Added Nostr identity key to P2PK signing keys");
                keys.push(key);
            }
            Err(e) => {
                log::warn!("Failed to convert Nostr key for P2PK: {}", e);
            }
        }
        secret_bytes.zeroize();
    }
    let mut seen_keys = std::collections::HashSet::new();
    keys.retain(|key| {
        let key_hex = key.to_secret_hex();
        seen_keys.insert(key_hex)
    });
    for key in &keys {
        let xonly = key.public_key().x_only_public_key();
        log::debug!(
            "P2PK signing key x-only pubkey: {}",
            hex::encode(xonly.serialize())
        );
    }
    log::debug!(
        "Collected {} unique P2PK signing keys for token receive",
        keys.len()
    );
    keys
}
/// Parse a recipient P2PK public key in any standard Nostr or Cashu SEC1 format:
/// - 66-char compressed SEC1 hex (`02...` or `03...`) — e.g. NIP-61 `kind:10019` pubkey
/// - 64-char x-only Nostr hex pubkey (normalized to `"02" + x_only` per NIP-61/BIP-340)
/// - `npub1...` bech32 Nostr public key (normalized to `"02" + x_only`)
pub fn parse_cashu_p2pk_pubkey(input: &str) -> Result<cdk::nuts::PublicKey, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("Empty P2PK public key".to_string());
    }
    if trimmed.len() == 66
        && trimmed.chars().all(|c| c.is_ascii_hexdigit())
        && (trimmed.starts_with("02")
            || trimmed.starts_with("03")
            || trimmed.starts_with("02".to_uppercase().as_str())
            || trimmed.starts_with("03".to_uppercase().as_str()))
    {
        return cdk::nuts::PublicKey::from_hex(trimmed)
            .map_err(|e| format!("Invalid compressed SEC1 P2PK pubkey: {}", e));
    }
    nostr_pubkey_to_cdk_pubkey(trimmed)
}

/// CDK 0.18.8 PR #2830 safeguard:
///
/// After a swapped `PreparedSend::confirm()`, `cdk-0.18.8` leaves
/// `used_by_operation = Some(operation_id)` on the already-`Spent` swap inputs
/// while the newly issued `State::PendingSpent` token proofs have
/// `used_by_operation = None`. On restart, `recover_incomplete_sagas()` calls
/// `localstore.get_reserved_proofs(&operation_id)` and sees only the `Spent`
/// inputs, falsely concluding an unclaimed token was claimed and deleting the
/// send saga.
///
/// Re-bind `used_by_operation` in `localstore` so ONLY the `State::PendingSpent`
/// sent token proofs carry `Some(operation_id)` and any `State::Spent` swap
/// inputs are detached to `None`.
pub(crate) async fn rebind_send_saga_proof_operation_in_db<D>(
    localstore: &D,
    operation_id: uuid::Uuid,
    sent_proofs: &[cdk::nuts::Proof],
) -> Result<(), String>
where
    D: cdk_common::database::WalletDatabase<cdk_common::database::Error> + ?Sized,
{
    let sent_ys: Vec<cdk::nuts::PublicKey> = sent_proofs
        .iter()
        .filter_map(|p| p.y().ok())
        .collect();
    let sent_y_set: std::collections::HashSet<cdk::nuts::PublicKey> =
        sent_ys.iter().copied().collect();
    let mut updates: Vec<cdk::types::ProofInfo> = Vec::new();

    if let Ok(reserved) = localstore.get_reserved_proofs(&operation_id).await {
        for mut info in reserved {
            if info.state == State::Spent && !sent_y_set.contains(&info.y) {
                info.used_by_operation = None;
                updates.push(info);
            }
        }
    }

    if !sent_ys.is_empty()
        && let Ok(sent_infos) = localstore.get_proofs_by_ys(sent_ys).await
    {
        for mut info in sent_infos {
            if info.state == State::PendingSpent && info.used_by_operation != Some(operation_id) {
                info.used_by_operation = Some(operation_id);
                updates.push(info);
            }
        }
    }

    if !updates.is_empty() {
        localstore
            .update_proofs(updates, vec![])
            .await
            .map_err(|e| format!("Failed to rebind send saga operation_id {operation_id}: {e}"))?;
    }
    Ok(())
}

/// Apply [`rebind_send_saga_proof_operation_in_db`] against `SHARED_LOCALSTORE`.
pub(crate) async fn rebind_send_saga_proof_operation(
    operation_id: uuid::Uuid,
    sent_proofs: &[cdk::nuts::Proof],
) -> Result<(), String> {
    let Some(localstore) = SHARED_LOCALSTORE.peek().clone() else {
        return Ok(());
    };
    rebind_send_saga_proof_operation_in_db(&*localstore, operation_id, sent_proofs).await
}

/// Convert a Nostr public key to a CDK public key for P2PK spending conditions
///
/// Nostr uses 32-byte x-only public keys (BIP340), while CDK/Cashu uses 33-byte
/// compressed secp256k1 public keys. Per BIP340 convention, x-only pubkeys
/// implicitly represent the point with even Y parity, so we try 02 prefix first.
/// Falls back to 03 (odd parity) if even fails validation.
pub(crate) fn nostr_pubkey_to_cdk_pubkey(
    nostr_pubkey: &str,
) -> Result<cdk::nuts::PublicKey, String> {
    let parsed = nostr::key::PublicKey::parse(nostr_pubkey)
        .map_err(|e| format!("Invalid Nostr pubkey: {}", e))?;
    let x_only_hex = parsed.to_hex();
    let compressed_even = format!("02{}", x_only_hex);
    if let Ok(pk) = cdk::nuts::PublicKey::from_hex(&compressed_even) {
        return Ok(pk);
    }
    let compressed_odd = format!("03{}", x_only_hex);
    cdk::nuts::PublicKey::from_hex(&compressed_odd)
        .map_err(|e| format!("Failed to create CDK pubkey from either parity: {}", e))
}
/// Initialize the WalletRepository with all mints from the wallet event
pub(crate) async fn init_multi_mint_wallet(mints: &[nostr::types::url::Url]) -> Result<(), String> {
    log::info!("Initializing WalletRepository with {} mints", mints.len());
    let localstore = get_shared_localstore().await?;
    let seed = derive_wallet_seed().await?;
    let multi_wallet = cashu_cdk_bridge::init_multi_wallet(localstore, seed).await?;
    for mint_url in mints {
        let mint_str = mint_url.to_string();
        if !cashu_cdk_bridge::has_mint(&mint_str).await
            && let Err(e) = cashu_cdk_bridge::add_mint_without_sync(&mint_str).await {
                log::warn!("Failed to add mint {}: {}", mint_str, e);
            }
    }
    log::info!(
        "WalletRepository initialized with {} wallets",
        multi_wallet.get_wallets().await.len()
    );
    Ok(())
}
/// Inject NIP-60 proofs into CDK's database
///
/// This function bridges the gap between NIP-60 (proofs stored in Nostr events)
/// and CDK (proofs stored in IndexedDB). After loading proofs from NIP-60 via
/// `fetch_tokens()`, we need to inject them into CDK's database so that
/// `sync_wallet_state()` and other CDK operations can find them.
///
/// Architecture Note:
/// - NIP-60 is the source of truth for cross-device wallet sync
/// - CDK is used for local operations (mint, melt, swap, NUT-07 checks)
/// - This injection bridges these two systems
pub(crate) async fn inject_nip60_proofs_to_cdk() -> Result<(), String> {
    use cdk::mint_url::MintUrl as CdkMintUrl;
    use cdk::types::ProofInfo;
    let localstore = get_shared_localstore().await?;
    let tokens = WALLET_TOKENS.resolve().data().read().clone();
    if tokens.is_empty() {
        log::debug!("No NIP-60 proofs to inject into CDK");
        return Ok(());
    }
    let mut total_proofs = 0;
    let mut failed_mints = Vec::new();
    for token in &tokens {
        let mint_url: CdkMintUrl = match token.mint.parse() {
            Ok(url) => url,
            Err(e) => {
                log::warn!("Invalid mint URL '{}': {}", token.mint, e);
                failed_mints.push(token.mint.clone());
                continue;
            }
        };
        let unit = <CurrencyUnit as std::str::FromStr>::from_str(&token.unit)
            .unwrap_or(CurrencyUnit::Sat);
        // Preserve any non-Unspent state already tracked in CDK (Pending,
        // PendingSpent, Reserved, Spent) so NIP-60 injection cannot unlock
        // in-flight or spent proofs. Fail closed on DB read error so we never
        // overwrite Reserved/Pending/Spent proofs back to Unspent.
        let non_unspent_ys: std::collections::HashSet<cdk::nuts::PublicKey> = match localstore
            .get_proofs(Some(mint_url.clone()), None, None, None)
            .await
        {
            Ok(existing) => existing
                .into_iter()
                .filter(|info| info.state != State::Unspent)
                .map(|info| info.y)
                .collect(),
            Err(e) => {
                log::error!(
                    "Failed to read existing CDK proof states for {} (skipping NIP-60 injection to avoid overwriting non-unspent states): {}",
                    token.mint,
                    e
                );
                failed_mints.push(token.mint.clone());
                continue;
            }
        };
        let proof_infos: Vec<ProofInfo> = token
            .proofs
            .iter()
            .filter_map(|p| match proof_data_to_cdk_proof(p) {
                Ok(cdk_proof) => {
                    if let Ok(y) = cdk_proof.y()
                        && non_unspent_ys.contains(&y)
                    {
                        return None;
                    }
                    ProofInfo::new(cdk_proof, mint_url.clone(), State::Unspent, unit.clone()).ok()
                }
                Err(e) => {
                    log::warn!("Failed to convert proof: {}", e);
                    None
                }
            })
            .collect();
        if !proof_infos.is_empty() {
            total_proofs += proof_infos.len();
            if let Err(e) = localstore.update_proofs(proof_infos, vec![]).await {
                log::warn!("Failed to inject proofs for {}: {}", token.mint, e);
                failed_mints.push(token.mint.clone());
            }
        }
    }
    if total_proofs > 0 {
        log::info!("Injected {} NIP-60 proofs into CDK database", total_proofs);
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
use std::sync::LazyLock;
use std::collections::HashMap;
/// Per-mint recovery state - combines lock flag and pending queue atomically
/// CDK pattern: single lock per wallet, but we need per-mint for parallel recovery
#[derive(Default)]
struct MintRecoveryState {
    /// True if recovery is currently running for this mint
    in_recovery: bool,
    /// Proofs queued while recovery was in progress
    pending_proofs: Vec<cdk::nuts::Proof>,
}
/// Per-mint recovery coordination - mutex ensures atomic check-and-enqueue
/// Key is normalized mint URL
static MINT_RECOVERY_STATE: LazyLock<Mutex<HashMap<String, MintRecoveryState>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Clear per-mint recovery state on logout/account switch.
pub(crate) fn clear_mint_recovery_state() {
    MINT_RECOVERY_STATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// RAII guard ensuring `MINT_RECOVERY_STATE[mint].in_recovery` is cleared even
/// if `try_operation_or_recover` is cancelled/dropped mid-await.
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
/// CDK pattern: batch proof syncs to avoid overwhelming mint API
const BATCH_PROOF_SIZE: usize = 100;
/// Execute an operation with automatic proof state recovery on failure
///
/// This wraps any operation that uses proofs and automatically syncs proof states
/// with the mint if the operation fails. This prevents proof "limbo" where proofs
/// might be spent at the mint but our local state doesn't reflect this.
///
/// Based on CDK's `try_proof_operation_or_reclaim` pattern.
///
/// Uses per-mint locking to allow recovery for different mints to proceed in parallel
/// while preventing concurrent recovery for the same mint.
pub(crate) async fn try_operation_or_recover<F, R>(
    mint_url: &str,
    proofs: Vec<cdk::nuts::Proof>,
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
                        let mut states = MINT_RECOVERY_STATE.lock().unwrap_or_else(|e| e.into_inner());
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
/// Sync proof states with mint after a failed operation
///
/// Checks which proofs are actually spent/pending at the mint and updates
/// our local state accordingly.
async fn sync_proofs_with_mint_after_failure(
    mint_url: &str,
    proofs: &[cdk::nuts::Proof],
) -> Result<(), String> {
    if proofs.is_empty() {
        return Ok(());
    }
    let wallet = cashu_cdk_bridge::get_wallet(mint_url)
        .await
        .map_err(|e| format!("Failed to get wallet: {}", e))?;
    let states = wallet
        .check_proofs_spent(proofs.to_vec())
        .await
        .map_err(|e| format!("Failed to check proof states: {}", e))?;
    let mut spent_count = 0;
    let mut pending_count = 0;
    for (proof, state_opt) in super::utils::align_cdk_proof_states(proofs, &states) {
        let Some(state) = state_opt else {
            continue;
        };
        match state {
            State::Spent => {
                spent_count += 1;
                super::proofs::move_proofs_to_spent(&[proof.secret.to_string()]);
            }
            State::Pending => {
                pending_count += 1;
                super::proofs::register_proofs_pending_at_mint(&[proof.secret.to_string()]);
            }
            State::Unspent => {
                super::proofs::revert_proofs_to_spendable(&[proof.secret.to_string()]);
            }
            State::Reserved => {
                pending_count += 1;
                super::proofs::register_proofs_pending_at_mint(&[proof.secret.to_string()]);
            }
            _ => {}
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

    #[test]
    fn partition_non_spent_proofs_never_includes_pending_or_reserved_in_unspent() {
        use cdk::nuts::{Id, Proof, SecretKey};
        use cdk::secret::Secret;
        use cdk::types::ProofInfo;
        use cdk::Amount;
        use std::str::FromStr;

        let mint: cdk::mint_url::MintUrl = "https://mint.example".parse().unwrap();
        let ks = Id::from_str("009a1f293253e41e").unwrap();
        let mk = |amount: u64, state: State| -> ProofInfo {
            let p = Proof::new(
                Amount::from(amount),
                ks,
                Secret::generate(),
                SecretKey::generate().public_key(),
            );
            ProofInfo::new(p, mint.clone(), state, CurrencyUnit::Sat).unwrap()
        };

        let p_unspent = mk(100, State::Unspent);
        let p_reserved = mk(50, State::Reserved);
        let p_pending = mk(25, State::Pending);
        let p_pending_spent = mk(10, State::PendingSpent);
        let p_spent = mk(5, State::Spent);

        let u_sec = p_unspent.proof.secret.to_string();
        let r_sec = p_reserved.proof.secret.to_string();
        let pend_sec = p_pending.proof.secret.to_string();
        let ps_sec = p_pending_spent.proof.secret.to_string();

        let partitioned = partition_non_spent_proofs(vec![
            p_unspent,
            p_reserved,
            p_pending,
            p_pending_spent,
            p_spent,
        ]);

        assert_eq!(partitioned.unspent.len(), 1);
        assert_eq!(partitioned.unspent[0].secret.to_string(), u_sec);

        assert_eq!(partitioned.non_unspent.len(), 3);
        assert!(partitioned.protected_secrets.contains(&r_sec));
        assert!(partitioned.protected_secrets.contains(&pend_sec));
        assert!(partitioned.protected_secrets.contains(&ps_sec));
        assert!(!partitioned.protected_secrets.contains(&u_sec));

        // Ensure NIP-09 deletion keeps an old event holding a protected PendingSpent proof
        // while deleting an old event whose unspent proof moved to the replacement event.
        let events = vec![
            ("ev-unspent-only".to_string(), vec![u_sec.clone()]),
            ("ev-with-pending".to_string(), vec![u_sec.clone(), ps_sec.clone()]),
        ];
        let retained: std::collections::HashSet<String> = [u_sec].into_iter().collect();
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

        // Find keys with both even (02) and odd (03) Y parity.
        let mut even_pk = None;
        let mut odd_pk = None;
        for _ in 0..64 {
            let sk = cdk::nuts::SecretKey::generate();
            let pk = sk.public_key();
            let hex = pk.to_hex();
            if hex.starts_with("02") && even_pk.is_none() {
                even_pk = Some(pk);
            } else if hex.starts_with("03") && odd_pk.is_none() {
                odd_pk = Some(pk);
            }
            if even_pk.is_some() && odd_pk.is_some() {
                break;
            }
        }
        let even_pk = even_pk.expect("generated even parity key");
        let odd_pk = odd_pk.expect("generated odd parity key");

        // 1. 66-char 02... compressed SEC1 hex
        let parsed_even = parse_cashu_p2pk_pubkey(&even_pk.to_hex()).expect("02 SEC1");
        assert_eq!(parsed_even, even_pk);

        // 2. 66-char 03... compressed SEC1 hex (with surrounding whitespace & uppercase)
        let parsed_odd =
            parse_cashu_p2pk_pubkey(&format!("  {}  ", odd_pk.to_hex().to_uppercase()))
                .expect("03 SEC1");
        assert_eq!(parsed_odd, odd_pk);

        // 3. 64-char x-only Nostr hex and npub1...
        let nostr_keys = nostr::key::Keys::generate();
        let x_only_hex = nostr_keys.public_key().to_hex();
        let npub = nostr_keys.public_key().to_bech32().expect("npub");
        let parsed_xonly = parse_cashu_p2pk_pubkey(&x_only_hex).expect("64-char x-only");
        let parsed_npub = parse_cashu_p2pk_pubkey(&npub).expect("npub1");
        assert_eq!(parsed_xonly, parsed_npub);
        assert!(parsed_xonly.to_hex().starts_with("02"));
        assert_eq!(
            hex::encode(parsed_xonly.x_only_public_key().serialize()),
            x_only_hex
        );

        // 4. Reject invalid inputs
        assert!(parse_cashu_p2pk_pubkey("").is_err());
        assert!(parse_cashu_p2pk_pubkey("not-a-key").is_err());
        assert!(parse_cashu_p2pk_pubkey(&format!("04{}", "11".repeat(32))).is_err());
        assert!(parse_cashu_p2pk_pubkey("021234").is_err());
    }

    #[cfg(feature = "cashu_native")]
    #[tokio::test]
    async fn rebind_send_saga_detaches_spent_inputs_and_binds_pending_sent_proofs() {
        use cdk::nuts::{Id, Proof, SecretKey};
        use cdk::secret::Secret;
        use cdk::types::ProofInfo;
        use cdk::Amount;
        use cdk_common::database::WalletDatabase;
        use std::str::FromStr;

        let tmp = std::env::temp_dir().join(format!(
            "cashu-pr2830-test-{}.redb",
            uuid::Uuid::new_v4()
        ));
        let db = cdk_redb::WalletRedbDatabase::new(&tmp).expect("open temp redb");
        let mint: cdk::mint_url::MintUrl = "https://mint.example".parse().unwrap();
        let ks = Id::from_str("009a1f293253e41e").unwrap();
        let op_id = uuid::Uuid::new_v4();

        let spent_input = Proof::new(
            Amount::from(100),
            ks,
            Secret::generate(),
            SecretKey::generate().public_key(),
        );
        let mut spent_info =
            ProofInfo::new(spent_input, mint.clone(), State::Spent, CurrencyUnit::Sat).unwrap();
        spent_info.used_by_operation = Some(op_id);

        let sent_proof = Proof::new(
            Amount::from(40),
            ks,
            Secret::generate(),
            SecretKey::generate().public_key(),
        );
        let sent_info = ProofInfo::new(
            sent_proof.clone(),
            mint.clone(),
            State::PendingSpent,
            CurrencyUnit::Sat,
        )
        .unwrap();
        // Simulates cdk 0.18.8 state immediately after swapped `confirm()`:
        // `spent_info` still carries `used_by_operation = Some(op_id)` while
        // `sent_info` has `used_by_operation = None`.
        db.update_proofs(vec![spent_info.clone(), sent_info.clone()], vec![])
            .await
            .unwrap();

        rebind_send_saga_proof_operation_in_db(&db, op_id, &[sent_proof])
            .await
            .expect("rebind succeeds");

        let reserved = db.get_reserved_proofs(&op_id).await.unwrap();
        assert_eq!(reserved.len(), 1);
        assert_eq!(reserved[0].y, sent_info.y);
        assert_eq!(reserved[0].state, State::PendingSpent);

        let _ = std::fs::remove_file(&tmp);
    }

    fn secrets(values: &[&str]) -> Vec<String> {
        values.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn only_fully_spent_originals_are_deleted() {
        let events = vec![
            ("all-spent".to_string(), secrets(&["a", "b"])),
            ("one-live".to_string(), secrets(&["b", "live"])),
            ("all-live".to_string(), secrets(&["live", "pending"])),
        ];
        let spent: std::collections::HashSet<String> = secrets(&["a", "b"]).into_iter().collect();
        assert_eq!(fully_spent_event_ids(&events, &spent), vec!["all-spent".to_string()]);
    }

    #[test]
    fn empty_originals_are_never_selected() {
        let events = vec![("empty".to_string(), vec![])];
        assert!(fully_spent_event_ids(&events, &Default::default()).is_empty());
    }

    #[test]
    fn nothing_spent_means_no_deletions() {
        let events = vec![("e".to_string(), secrets(&["a"]))];
        assert!(fully_spent_event_ids(&events, &Default::default()).is_empty());
    }
}

#[cfg(all(test, feature = "cashu_native"))]
mod redb_scoping_tests {
    use super::*;

    #[test]
    fn account_path_uses_the_first_16_hex_chars_of_the_pubkey() {
        let dir = std::path::Path::new("/data");
        let hex = "63fe6318dc5856c02833f6cdd5dce7f8e6f1d47a9faf1e569e7a5bdf8b0b2c0a";
        assert_eq!(
            account_redb_path(dir, Some(hex), None),
            dir.join("wallet_63fe6318dc5856c0.redb")
        );
        assert_eq!(
            account_redb_path(dir, Some(hex), Some("deadbeef")),
            dir.join("wallet_63fe6318dc5856c0_deadbeef.redb")
        );
        // No (or a too-short) pubkey keeps the legacy shared name.
        assert_eq!(account_redb_path(dir, None, None), dir.join(LEGACY_REDB_NAME));
        assert_eq!(account_redb_path(dir, Some("abc"), None), dir.join(LEGACY_REDB_NAME));
    }

    #[test]
    fn migration_sets_the_legacy_file_aside_and_the_first_account_claims_it() {
        let dir = std::env::temp_dir().join(format!("nostrblue-redb-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let legacy = dir.join(LEGACY_REDB_NAME);
        std::fs::write(&legacy, b"legacy-bytes").unwrap();
        let account = dir.join("wallet_0123456789abcdef.redb");

        migrate_legacy_redb(&dir, &account);
        assert!(!legacy.exists(), "legacy file is renamed aside");
        assert!(dir.join(LEGACY_REDB_ASIDE_NAME).exists(), "aside copy is retained");
        assert_eq!(std::fs::read(&account).unwrap(), b"legacy-bytes", "first account claims the data");

        // Idempotent, and a second account with its own file does not overwrite it.
        let second = dir.join("wallet_fedcba9876543210.redb");
        std::fs::write(&second, b"second").unwrap();
        migrate_legacy_redb(&dir, &second);
        assert_eq!(std::fs::read(&second).unwrap(), b"second");
        assert!(dir.join(LEGACY_REDB_ASIDE_NAME).exists());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn migration_without_a_legacy_file_is_a_no_op() {
        let dir = std::env::temp_dir().join(format!("nostrblue-redb-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let account = dir.join("wallet_0123456789abcdef.redb");
        migrate_legacy_redb(&dir, &account);
        assert!(!account.exists());
        assert!(!dir.join(LEGACY_REDB_ASIDE_NAME).exists());
        std::fs::remove_dir_all(&dir).ok();
    }
}

/// `get_or_create_single_flight` lock discipline, exercised on a plain
/// `Mutex<Option<T>>` stand-in for the signal (no Dioxus runtime needed).
#[cfg(test)]
mod localstore_single_flight_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    /// Stand-in for `SHARED_LOCALSTORE`: `None` until a creator publishes.
    type Slot<T> = Arc<Mutex<Option<T>>>;

    fn read_slot<T: Clone>(slot: &Slot<T>) -> Option<T> {
        slot.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn publish_slot<T: Clone>(slot: &Slot<T>, value: &T) {
        *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(value.clone());
    }

    /// Hand the executor one turn (runtime-agnostic `yield_now`): pending
    /// on the first poll, ready on the next.
    async fn yield_once() {
        let mut yielded = false;
        std::future::poll_fn(|cx| {
            if yielded {
                return std::task::Poll::Ready(());
            }
            yielded = true;
            cx.waker().wake_by_ref();
            std::task::Poll::Pending
        })
        .await
    }

    #[tokio::test]
    async fn concurrent_callers_share_one_creation_and_reads_never_block() {
        let slot: Slot<u32> = Arc::new(Mutex::new(None));
        let creations = Arc::new(AtomicUsize::new(0));
        let lock = Arc::new(tokio::sync::Mutex::new(()));

        let make_caller = || {
            let slot = Arc::clone(&slot);
            let creations = Arc::clone(&creations);
            let lock = Arc::clone(&lock);
            async move {
                get_or_create_single_flight(
                    &lock,
                    || read_slot(&slot),
                    |value| publish_slot(&slot, value),
                    || {
                        let slot = Arc::clone(&slot);
                        let creations = Arc::clone(&creations);
                        async move {
                            creations.fetch_add(1, Ordering::SeqCst);
                            // A slow platform open stays pending across
                            // several executor turns, during which the other
                            // callers are polled...
                            for _ in 0..3 {
                                yield_once().await;
                            }
                            // ...and the "signal" stays readable throughout:
                            // no write guard is held across this await.
                            assert_eq!(
                                read_slot(&slot),
                                None,
                                "the cell must not be borrowed while creating"
                            );
                            Ok::<u32, String>(42)
                        }
                    },
                )
                .await
            }
        };

        let results = futures::future::join_all((0..8).map(|_| make_caller())).await;
        assert!(
            results.iter().all(|r| r.as_ref() == Ok(&42)),
            "every caller gets the same store: {results:?}"
        );
        assert_eq!(creations.load(Ordering::SeqCst), 1, "the creator runs once");
        assert_eq!(read_slot(&slot), Some(42));

        // Once published, callers take the fast path without re-entering.
        assert_eq!(make_caller().await, Ok(42));
        assert_eq!(creations.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn failed_creation_publishes_nothing_and_lets_the_next_caller_retry() {
        let slot: Slot<u32> = Arc::new(Mutex::new(None));
        let lock = tokio::sync::Mutex::new(());

        let first = get_or_create_single_flight(
            &lock,
            || read_slot(&slot),
            |value| publish_slot(&slot, value),
            || async { Err::<u32, String>("open failed".to_string()) },
        )
        .await;
        assert_eq!(first, Err("open failed".to_string()));
        assert_eq!(read_slot(&slot), None, "a failed creation publishes nothing");

        let second = get_or_create_single_flight(
            &lock,
            || read_slot(&slot),
            |value| publish_slot(&slot, value),
            || async { Ok::<u32, String>(7) },
        )
        .await;
        assert_eq!(second, Ok(7), "the lock was released after the failure");
        assert_eq!(read_slot(&slot), Some(7));
    }

    #[tokio::test]
    async fn clearing_the_cell_allows_a_fresh_creation() {
        // Logout calls `clear_shared_localstore`; the native store is
        // per-account, so a `OnceCell` would keep serving the previous
        // account's database to the next login.
        async fn run(
            slot: &Slot<u32>,
            lock: &tokio::sync::Mutex<()>,
            creations: &AtomicUsize,
            value: u32,
        ) -> u32 {
            get_or_create_single_flight(
                lock,
                || read_slot(slot),
                |v| publish_slot(slot, v),
                || async move {
                    creations.fetch_add(1, Ordering::SeqCst);
                    Ok::<u32, String>(value)
                },
            )
            .await
            .unwrap()
        }

        let slot: Slot<u32> = Arc::new(Mutex::new(None));
        let lock = tokio::sync::Mutex::new(());
        let creations = AtomicUsize::new(0);

        assert_eq!(run(&slot, &lock, &creations, 1).await, 1);
        assert_eq!(run(&slot, &lock, &creations, 2).await, 1, "published value wins");
        assert_eq!(creations.load(Ordering::SeqCst), 1);

        *slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
        assert_eq!(run(&slot, &lock, &creations, 2).await, 2, "cleared cell re-creates");
        assert_eq!(creations.load(Ordering::SeqCst), 2);
        assert_eq!(read_slot(&slot), Some(2));
    }
}
