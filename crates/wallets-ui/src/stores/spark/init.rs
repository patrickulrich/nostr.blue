//! Spark (`/sparkwallet`) wallet lifecycle, engine holder, key-source switching,
//! Nostr `lud16` / NIP-A3 `kind:10133` publisher, and high-level wallet operations.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::LazyLock;
use std::time::Duration;

use dioxus::prelude::*;
use nostr::event::Kind;
use nostr::filter::Filter;
use nostr::key::PublicKey;
use nostr::nips::nip01::Metadata;
use nostrblue_spark::{
    build_time_api_key, spark_seed_fingerprint_8hex, SparkInitConfig, SparkLightningAddress,
    SparkNetwork, SparkOnchainSpeed, SparkParsedInput, SparkPayOutcome, SparkPaymentRow,
    SparkProxyConfig, SparkSendPreview, SparkWithdrawOutcome, SparkWithdrawQuote, Zeroizing,
    DEFAULT_LIGHTNING_PAY_TIMEOUT_SECS,
};
use tokio::sync::Mutex;

use super::engine_client::SparkEngineClient;
use super::monitors::{build_event_listener, stop_receive_poll};
use super::nip78_backup;
use super::operation_gate::{acquire_operation, try_acquire_operation};
use super::signals::{
    clear_connected_display_state, project_snapshot_granular, SparkKeySource, SparkPrefsData,
    SparkWalletStatus, SparkWalletStoreStoreExt, SPARK_WALLET,
};
use crate::stores::nostr_client::{self, FetchProfile, FetchTarget};
use crate::stores::{auth_store, onboarding, relay};
use crate::utils::nips::nipa3;
use crate::utils::zeroize_string::ZeroizeString;

const KEY_SPARK_API_KEY_OVERRIDE: &str = "spark_api_key_override";

pub(crate) struct SparkEngineHolder {
    pub owner_pubkey: String,
    pub seed_fingerprint: String,
    pub generation: u64,
    pub listener_id: Option<String>,
    pub engine: SparkEngineClient,
}

pub(crate) static SPARK_ENGINE: LazyLock<Mutex<Option<SparkEngineHolder>>> =
    LazyLock::new(|| Mutex::new(None));
static SPARK_ENGINE_GEN: AtomicU64 = AtomicU64::new(0);

fn active_pubkey_hex() -> Option<String> {
    auth_store::get_pubkey().map(|s| s.trim().to_ascii_lowercase())
}

fn terms_storage_key(pubkey: &str) -> String {
    format!("spark_terms_accepted/{pubkey}")
}

/// Resolve the effective Breez API key: device-local override first, then build-time env.
/// Never logs or serializes the secret value.
pub fn resolve_effective_api_key() -> Option<String> {
    if let Some(override_key) = crate::platform::secure_storage::get_secret(KEY_SPARK_API_KEY_OVERRIDE) {
        let trimmed = override_key.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    build_time_api_key().map(ToString::to_string)
}

/// Returns `true` when the user has configured a device-local Breez API key override.
pub fn has_api_key_override() -> bool {
    crate::platform::secure_storage::get_secret(KEY_SPARK_API_KEY_OVERRIDE)
        .is_some_and(|s| !s.trim().is_empty())
}

/// Returns `true` when a usable Breez API key is present (either build-time or override).
pub fn has_effective_api_key() -> bool {
    resolve_effective_api_key().is_some()
}

/// Save a device-local Breez API key override in `secure_storage` (NEVER synced to relays).
pub async fn set_api_key_override(api_key: &str) -> Result<(), String> {
    let trimmed = api_key.trim();
    if trimmed.is_empty() {
        return Err("API key cannot be empty".to_string());
    }
    crate::platform::secure_storage::set_secret_async(KEY_SPARK_API_KEY_OVERRIDE, trimmed)
        .await
        .map_err(|e| format!("Failed saving API key: {e}"))?;
    if dioxus::core::Runtime::try_current().is_some() {
        SPARK_WALLET.resolve().has_api_key_override().set(true);
    }
    disconnect_wallet().await;
    init_wallet().await
}

/// Clear any device-local Breez API key override and reconnect if a build-time key exists.
pub async fn clear_api_key_override() -> Result<(), String> {
    let _ = crate::platform::secure_storage::delete_secret_async(KEY_SPARK_API_KEY_OVERRIDE).await;
    if dioxus::core::Runtime::try_current().is_some() {
        SPARK_WALLET.resolve().has_api_key_override().set(false);
    }
    disconnect_wallet().await;
    if has_effective_api_key() && has_active_spark_key() {
        init_wallet().await
    } else {
        Ok(())
    }
}

/// Parse the active native SOCKS5/Tor proxy URL (returns `Ok(None)` on WASM or when disabled).
/// Fails closed if a non-empty proxy URL is configured but cannot be parsed.
#[cfg(not(target_arch = "wasm32"))]
fn resolve_native_proxy() -> Result<Option<SparkProxyConfig>, String> {
    let Some(raw) = crate::stores::settings_store::get_proxy_url() else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let normalized = if trimmed.contains("://") {
        trimmed.replace("onion://", "socks5h://")
    } else {
        format!("socks5h://{trimmed}")
    };
    let parsed = url::Url::parse(&normalized).map_err(|e| {
        format!("Invalid proxy URL configured for Spark wallet (refusing direct clearnet fallback): {e}")
    })?;
    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| {
            "Configured proxy URL is missing a host (refusing direct clearnet fallback)".to_string()
        })?
        .to_string();
    let port = parsed.port().unwrap_or(9050);
    let username = (!parsed.username().is_empty()).then(|| parsed.username().to_string());
    let password = parsed.password().map(ToString::to_string);
    Ok(Some(SparkProxyConfig {
        host,
        port,
        username,
        password,
    }))
}

#[cfg(target_arch = "wasm32")]
fn resolve_native_proxy() -> Result<Option<SparkProxyConfig>, String> {
    Ok(None)
}

/// Resolve the currently selected BIP-39 mnemonic and active [`SparkKeySource`].
pub fn resolve_active_mnemonic() -> Option<(ZeroizeString, SparkKeySource)> {
    let pref_source = if dioxus::core::Runtime::try_current().is_some() {
        SPARK_WALLET.resolve().prefs().peek().key_source
    } else {
        SparkKeySource::UnifiedFundingKey
    };

    let standalone = onboarding::load_standalone_spark_mnemonic();
    let unified = onboarding::load_funds_mnemonic();

    match pref_source {
        SparkKeySource::StandaloneImported => {
            if let Some(m) = standalone {
                Some((m, SparkKeySource::StandaloneImported))
            } else {
                unified.map(|m| (m, SparkKeySource::UnifiedFundingKey))
            }
        }
        SparkKeySource::UnifiedFundingKey => {
            if let Some(m) = unified {
                Some((m, SparkKeySource::UnifiedFundingKey))
            } else {
                standalone.map(|m| (m, SparkKeySource::StandaloneImported))
            }
        }
    }
}

/// Returns `true` if the active account has either a Unified Funding Key or an
/// imported standalone Spark mnemonic ready to initialize Spark.
pub fn has_active_spark_key() -> bool {
    resolve_active_mnemonic().is_some()
}

/// Returns `true` when the active account's Spark wallet engine is initialized and ready.
pub fn is_wallet_ready() -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    *SPARK_WALLET.resolve().status().peek() == SparkWalletStatus::Ready
}

/// Check whether the active account has accepted Spark wallet terms
/// (satisfied automatically if unified app-wide terms are accepted).
pub fn check_terms_accepted() -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    if SPARK_WALLET.resolve().terms_accepted().peek().unwrap_or(false) {
        return true;
    }
    if onboarding::has_accepted_app_terms() {
        SPARK_WALLET.resolve().terms_accepted().set(Some(true));
        return true;
    }
    let Some(pk) = active_pubkey_hex() else {
        return false;
    };
    let accepted = crate::platform::storage::get::<bool>(&terms_storage_key(&pk)).unwrap_or(false);
    if accepted {
        SPARK_WALLET.resolve().terms_accepted().set(Some(true));
    }
    accepted
}

/// Persist Spark wallet terms acceptance locally and sync to encrypted `UserPrefsBlob`.
pub async fn accept_terms() -> Result<(), String> {
    if let Some(pk) = active_pubkey_hex() {
        let _ = crate::platform::storage::set(&terms_storage_key(&pk), &true);
    }
    if auth_store::is_authenticated()
        && let Err(e) = crate::lifecycle::run_prefs_publish_now_hook().await
    {
        log::warn!("spark::accept_terms: main blob publish deferred ({e})");
    }
    if dioxus::core::Runtime::try_current().is_some() {
        SPARK_WALLET.resolve().terms_accepted().set(Some(true));
    }
    Ok(())
}

/// Apply synced Spark terms acceptance version from `UserPrefsBlob`.
pub fn apply_spark_terms(version: u32) {
    if version >= 1 {
        if let Some(pk) = active_pubkey_hex() {
            let _ = crate::platform::storage::set(&terms_storage_key(&pk), &true);
        }
        if dioxus::core::Runtime::try_current().is_some() {
            SPARK_WALLET.resolve().terms_accepted().set(Some(true));
        }
    }
}

/// Apply synced non-secret Spark preferences from `UserPrefsBlob`.
pub fn apply_spark_prefs(prefs: SparkPrefsData) {
    if dioxus::core::Runtime::try_current().is_some() {
        let store = SPARK_WALLET.resolve();
        store.key_source().set(prefs.key_source);
        store.prefs().set(prefs);
    }
}

/// Update and persist synced Spark preferences.
pub fn update_spark_prefs<F: FnOnce(&mut SparkPrefsData)>(f: F) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let store = SPARK_WALLET.resolve();
    let mut prefs = store.prefs().peek().clone();
    f(&mut prefs);
    let key_source = prefs.key_source;
    store.key_source().set(key_source);
    store.prefs().set(prefs);
    crate::platform::spawn::spawn_forever_catch_unwind(
        "spark_prefs_enqueue",
        crate::lifecycle::run_prefs_enqueue_main_hooks(),
    );
}

/// Gracefully disconnect the active Spark SDK engine, removing its listener and
/// wiping connected display fields before rekeying or logging out.
pub async fn disconnect_wallet() {
    stop_receive_poll();
    SPARK_ENGINE_GEN.fetch_add(1, Ordering::SeqCst);
    let taken = {
        let mut guard = SPARK_ENGINE.lock().await;
        guard.take()
    };
    if let Some(holder) = taken
        && let Err(e) = holder.engine.disconnect(holder.listener_id.as_deref()).await
    {
        log::warn!("spark::disconnect_wallet: disconnect returned warning: {e}");
    }
    clear_connected_display_state();
    if dioxus::core::Runtime::try_current().is_some() {
        SPARK_WALLET
            .resolve()
            .status()
            .set(SparkWalletStatus::Uninitialized);
    }
}

/// Tear down the stale Spark engine handle and transition UI status out of `Ready`
/// after an unrecoverable Web Worker crash, message error, or RPC timeout.
#[cfg(all(not(feature = "spark_native"), target_arch = "wasm32"))]
pub(crate) fn clear_engine_on_worker_fault(reason: &str) {
    stop_receive_poll();
    let clear_gen = SPARK_ENGINE_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    if let Ok(mut guard) = SPARK_ENGINE.try_lock() {
        *guard = None;
    } else {
        crate::platform::spawn::spawn_cleanup_catch_unwind(
            "spark_clear_engine_worker_fault",
            async move {
                let mut guard = SPARK_ENGINE.lock().await;
                if guard.as_ref().is_some_and(|h| h.generation < clear_gen) {
                    *guard = None;
                }
            },
        );
    }
    if dioxus::core::Runtime::try_current().is_some() {
        let store = SPARK_WALLET.resolve();
        let cur = store.status().peek().clone();
        if cur == SparkWalletStatus::Ready || cur == SparkWalletStatus::Loading {
            store
                .status()
                .set(SparkWalletStatus::Error(reason.to_string()));
        }
        store.last_error().set(Some(reason.to_string()));
    }
}

/// Best-effort synchronous teardown invoked from `account_reset` on logout / account switch.
pub fn shutdown_runtime() {
    stop_receive_poll();
    let clear_gen = SPARK_ENGINE_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    // On Web WASM, immediately terminate `/spark-worker.js` and reject pending RPC promises.
    SparkEngineClient::terminate_worker_sync("Spark wallet session reset");
    if let Ok(mut guard) = SPARK_ENGINE.try_lock() {
        if let Some(holder) = guard.take() {
            crate::platform::spawn::spawn_cleanup_catch_unwind("spark_disconnect_sync", async move {
                let _ = holder.engine.disconnect(holder.listener_id.as_deref()).await;
            });
        }
    } else {
        crate::platform::spawn::spawn_cleanup_catch_unwind("spark_disconnect_async", async move {
            let taken = {
                let mut guard = SPARK_ENGINE.lock().await;
                if guard.as_ref().is_some_and(|h| h.generation < clear_gen) {
                    guard.take()
                } else {
                    None
                }
            };
            if let Some(holder) = taken {
                let _ = holder.engine.disconnect(holder.listener_id.as_deref()).await;
            }
        });
    }
}

async fn get_active_engine() -> Result<SparkEngineClient, String> {
    let active_pk = auth_store::mirrored_pubkey().map(|s| s.trim().to_ascii_lowercase());
    let mut guard = SPARK_ENGINE.lock().await;
    if let Some(holder) = guard.as_ref() {
        if active_pk.as_deref() != Some(holder.owner_pubkey.as_str()) {
            log::warn!("Spark engine owner mismatch; disconnecting stale engine");
            if let Some(stale) = guard.take() {
                drop(guard);
                stop_receive_poll();
                crate::platform::spawn::spawn_cleanup_catch_unwind(
                    "spark_disconnect_owner_mismatch",
                    async move {
                        let _ = stale.engine.disconnect(stale.listener_id.as_deref()).await;
                    },
                );
            }
            return Err("Spark wallet is not connected".to_string());
        }
        return Ok(holder.engine.clone());
    }
    Err("Spark wallet is not connected".to_string())
}

fn project_current_snapshot(snapshot: &nostrblue_spark::SparkWalletSnapshot, source: SparkKeySource) {
    let has_standalone = onboarding::load_standalone_spark_mnemonic().is_some();
    let legacy_count = onboarding::load_legacy_spark_mnemonics().len();
    let has_override = has_api_key_override();
    project_snapshot_granular(snapshot, source, has_standalone, legacy_count, has_override);
}

fn build_init_config(mnemonic: ZeroizeString) -> Result<SparkInitConfig, String> {
    let api_key = resolve_effective_api_key();
    let (custom_domain, private_default) = if dioxus::core::Runtime::try_current().is_some() {
        let p = SPARK_WALLET.resolve().prefs().peek().clone();
        (p.custom_lnurl_domain, p.private_mode)
    } else {
        (None, true)
    };
    Ok(SparkInitConfig {
        mnemonic: Zeroizing::new(mnemonic.0.clone()),
        network: SparkNetwork::Mainnet,
        api_key: api_key.map(Zeroizing::new),
        lnurl_domain: custom_domain,
        private_enabled_default: private_default,
        proxy: resolve_native_proxy()?,
    })
}

/// Initialize the self-custodial Spark Bitcoin Lightning wallet for the active account.
///
/// Works seamlessly with BOTH 24-word (`V3`) and 12-word (`V2`) Unified Funding Keys
/// as well as user-imported standalone BIP-39 mnemonics.
pub async fn init_wallet() -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let pk = active_pubkey_hex().ok_or("Sign in to initialize Spark Wallet")?;
    let _op = acquire_operation("Opening Spark Lightning wallet…").await;
    if !auth_store::session_current(session_gen) {
        return Ok(());
    }

    let Some((mnemonic, active_source)) = resolve_active_mnemonic() else {
        if dioxus::core::Runtime::try_current().is_some() {
            let store = SPARK_WALLET.resolve();
            store.status().set(SparkWalletStatus::NeedsKey);
            store
                .has_standalone_key()
                .set(onboarding::load_standalone_spark_mnemonic().is_some());
            store
                .legacy_spark_mnemonics_count()
                .set(onboarding::load_legacy_spark_mnemonics().len());
            store.has_api_key_override().set(has_api_key_override());
        }
        return Ok(());
    };

    if !has_effective_api_key() {
        if dioxus::core::Runtime::try_current().is_some() {
            let store = SPARK_WALLET.resolve();
            store.status().set(SparkWalletStatus::NeedsApiKey);
            store.key_source().set(active_source);
            store
                .has_standalone_key()
                .set(onboarding::load_standalone_spark_mnemonic().is_some());
            store.has_api_key_override().set(false);
        }
        return Ok(());
    }

    let seed_fp = spark_seed_fingerprint_8hex(&mnemonic).map_err(|e| e.to_string())?;

    // Check if an engine for this exact (pubkey, seed_fingerprint) is already connected.
    let existing_engine = {
        let mut guard = SPARK_ENGINE.lock().await;
        if let Some(holder) = guard.as_ref()
            && holder.owner_pubkey == pk
            && holder.seed_fingerprint == seed_fp
        {
            Some(holder.engine.clone())
        } else {
            // Different account or key source — cleanly disconnect stale engine first.
            let stale = guard.take();
            drop(guard);
            if let Some(old) = stale {
                let _ = old.engine.disconnect(old.listener_id.as_deref()).await;
            }
            None
        }
    };

    if let Some(engine) = existing_engine {
        if let Ok(snap) = engine.snapshot(false).await {
            project_current_snapshot(&snap, active_source);
        }
        if dioxus::core::Runtime::try_current().is_some() {
            SPARK_WALLET.resolve().status().set(SparkWalletStatus::Ready);
        }
        return Ok(());
    }

    if dioxus::core::Runtime::try_current().is_some() {
        let store = SPARK_WALLET.resolve();
        store.status().set(SparkWalletStatus::Loading);
        store.last_error().set(None);
        store.key_source().set(active_source);
    }

    let init_cfg = build_init_config(mnemonic)?;
    let storage_key = format!("spark_wallet_{pk}_{seed_fp}");
    let init_gen = SPARK_ENGINE_GEN.fetch_add(1, Ordering::SeqCst) + 1;

    let (engine, listener_id) = match SparkEngineClient::connect(
        init_cfg,
        storage_key,
        false,
        Some(build_event_listener(session_gen)),
    )
    .await
    {
        Ok(pair) => pair,
        Err(e) => {
            let msg = e.to_string();
            if auth_store::session_current(session_gen) && dioxus::core::Runtime::try_current().is_some() {
                let store = SPARK_WALLET.resolve();
                store.status().set(SparkWalletStatus::Error(msg.clone()));
                store.last_error().set(Some(msg.clone()));
            }
            return Err(msg);
        }
    };

    if !auth_store::session_current(session_gen)
        || SPARK_ENGINE_GEN.load(Ordering::SeqCst) != init_gen
    {
        let _ = engine.disconnect(listener_id.as_deref()).await;
        return Ok(());
    }

    let snap = match engine.snapshot(false).await {
        Ok(snap) => snap,
        Err(e) => {
            let msg = e.to_string();
            let _ = engine.disconnect(listener_id.as_deref()).await;
            if auth_store::session_current(session_gen)
                && dioxus::core::Runtime::try_current().is_some()
            {
                SPARK_WALLET
                    .resolve()
                    .status()
                    .set(SparkWalletStatus::Error(msg.clone()));
            }
            return Err(msg);
        }
    };

    {
        let mut guard = SPARK_ENGINE.lock().await;
        if !auth_store::session_current(session_gen)
            || SPARK_ENGINE_GEN.load(Ordering::SeqCst) != init_gen
        {
            drop(guard);
            let _ = engine.disconnect(listener_id.as_deref()).await;
            return Ok(());
        }
        *guard = Some(SparkEngineHolder {
            owner_pubkey: pk.clone(),
            seed_fingerprint: seed_fp,
            generation: init_gen,
            listener_id,
            engine: engine.clone(),
        });
    }

    project_current_snapshot(&snap, active_source);
    if dioxus::core::Runtime::try_current().is_some() {
        let store = SPARK_WALLET.resolve();
        store.status().set(SparkWalletStatus::Ready);
        store.last_error().set(None);
    }

    // Background sync so fresh balance/payments arrive without blocking initial render.
    crate::platform::spawn::spawn_forever_catch_unwind("spark_initial_sync", async move {
        if !auth_store::session_current(session_gen) {
            return;
        }
        if let Err(e) = engine.sync_wallet().await {
            log::warn!("spark initial sync failed (cached snapshot preserved): {e}");
            if auth_store::session_current(session_gen)
                && dioxus::core::Runtime::try_current().is_some()
            {
                SPARK_WALLET.resolve().last_error().set(Some(e.to_string()));
            }
        } else if let Ok(fresh) = engine.snapshot(false).await
            && auth_store::session_current(session_gen)
        {
            project_current_snapshot(&fresh, active_source);
            if dioxus::core::Runtime::try_current().is_some() {
                SPARK_WALLET.resolve().last_error().set(None);
            }
        }
    });

    // Non-intrusive metadata probe for an optional NIP-78 encrypted Spark backup
    // (NEVER auto-decrypts; only sets a UI hint in Settings).
    crate::platform::spawn::spawn_forever_catch_unwind("spark_probe_nip78_backup", async move {
        if !auth_store::session_current(session_gen) {
            return;
        }
        if let Ok(exists) = nip78_backup::probe_backup_exists().await
            && auth_store::session_current(session_gen)
            && dioxus::core::Runtime::try_current().is_some()
        {
            SPARK_WALLET.resolve().has_nip78_backup().set(exists);
        }
    });

    Ok(())
}

/// Non-blocking snapshot refresh invoked by background SDK events and receive polling.
pub(crate) async fn refresh_snapshot_nonblocking(sync_first: bool) {
    let Some(_op) = try_acquire_operation(if sync_first {
        "Checking Spark deposits…"
    } else {
        "Refreshing Spark balance…"
    }) else {
        return;
    };
    let Ok(engine) = get_active_engine().await else {
        return;
    };
    if sync_first {
        let _ = engine.sync_wallet().await;
    }
    if let Ok(snap) = engine.snapshot(false).await {
        let source = if dioxus::core::Runtime::try_current().is_some() {
            *SPARK_WALLET.resolve().key_source().peek()
        } else {
            SparkKeySource::UnifiedFundingKey
        };
        project_current_snapshot(&snap, source);
    }
}

/// Trigger an explicit user-initiated wallet sync & UI refresh.
pub async fn sync_wallet() -> Result<(), String> {
    let _op = acquire_operation("Syncing Spark wallet…").await;
    let engine = get_active_engine().await?;
    engine.sync_wallet().await.map_err(|e| {
        let msg = e.to_string();
        if dioxus::core::Runtime::try_current().is_some() {
            SPARK_WALLET.resolve().last_error().set(Some(msg.clone()));
        }
        msg
    })?;
    let snap = engine.snapshot(false).await.map_err(|e| e.to_string())?;
    let source = if dioxus::core::Runtime::try_current().is_some() {
        *SPARK_WALLET.resolve().key_source().peek()
    } else {
        SparkKeySource::UnifiedFundingKey
    };
    project_current_snapshot(&snap, source);
    if dioxus::core::Runtime::try_current().is_some() {
        SPARK_WALLET.resolve().last_error().set(None);
    }
    Ok(())
}

/// Reconnect Spark on native platforms when the user updates their SOCKS5/Tor proxy URL.
#[cfg(not(target_arch = "wasm32"))]
pub async fn reapply_proxy() -> Result<(), String> {
    let was_connected = {
        let guard = SPARK_ENGINE.lock().await;
        guard.is_some()
    };
    if !was_connected {
        return Ok(());
    }
    disconnect_wallet().await;
    init_wallet().await
}

/// Switch between the Unified 24-word Funding Key and an imported standalone key.
pub async fn switch_key_source(source: SparkKeySource) -> Result<(), String> {
    match source {
        SparkKeySource::UnifiedFundingKey => {
            if onboarding::load_funds_mnemonic().is_none() {
                return Err("Set up a Unified 24-word Funding Key first".to_string());
            }
        }
        SparkKeySource::StandaloneImported => {
            if onboarding::load_standalone_spark_mnemonic().is_none() {
                return Err("Import a standalone Spark recovery phrase first".to_string());
            }
        }
    }
    disconnect_wallet().await;
    update_spark_prefs(|p| p.key_source = source);
    init_wallet().await
}

/// Import a user-supplied 12- or 24-word BIP-39 phrase as a standalone Spark key
/// ("Import Your Own Key"), persist in `secure_storage`, sync encrypted via
/// `UserPrefsBlob`, and reconnect Spark under the imported key.
pub async fn import_standalone_mnemonic(words: &str) -> Result<(), String> {
    let valid = onboarding::validate_funds_mnemonic(words)?;
    // Archive any previously stored distinct standalone Spark mnemonic before overwriting
    // so importing a second phrase or restoring from NIP-78 never orphans prior funds.
    if let Some(prev) = onboarding::try_load_standalone_spark_mnemonic()?
        && prev.trim() != valid.trim()
    {
        onboarding::archive_legacy_spark_mnemonic(&prev).map_err(|e| {
            format!("Refusing to overwrite existing standalone Spark phrase: {e}")
        })?;
        if dioxus::core::Runtime::try_current().is_some() {
            SPARK_WALLET
                .resolve()
                .legacy_spark_mnemonics_count()
                .set(onboarding::load_legacy_spark_mnemonics().len());
        }
    }
    onboarding::store_standalone_spark_mnemonic(&valid)?;
    crate::platform::secure_storage::flush_web_vault()
        .await
        .map_err(|e| format!("Failed to flush imported Spark recovery phrase to secure vault: {e}"))?;
    disconnect_wallet().await;
    if dioxus::core::Runtime::try_current().is_some() {
        let store = SPARK_WALLET.resolve();
        store.has_standalone_key().set(true);
    }
    update_spark_prefs(|p| {
        p.key_source = SparkKeySource::StandaloneImported;
        p.seed_backup_acked = true;
    });
    if auth_store::is_authenticated() {
        let _ = crate::lifecycle::run_prefs_publish_now_hook().await;
    }
    init_wallet().await
}

/// Remove the standalone imported Spark key and revert to the Unified Funding Key.
pub async fn clear_standalone_mnemonic() -> Result<(), String> {
    disconnect_wallet().await;
    onboarding::delete_standalone_spark_mnemonic()?;
    crate::platform::secure_storage::flush_web_vault()
        .await
        .map_err(|e| format!("Failed to flush Spark recovery phrase removal to secure vault: {e}"))?;
    if dioxus::core::Runtime::try_current().is_some() {
        SPARK_WALLET.resolve().has_standalone_key().set(false);
    }
    update_spark_prefs(|p| p.key_source = SparkKeySource::UnifiedFundingKey);
    if auth_store::is_authenticated() {
        let _ = crate::lifecycle::run_prefs_publish_now_hook().await;
    }
    if onboarding::load_funds_mnemonic().is_some() {
        init_wallet().await
    } else {
        if dioxus::core::Runtime::try_current().is_some() {
            SPARK_WALLET
                .resolve()
                .status()
                .set(SparkWalletStatus::NeedsKey);
        }
        Ok(())
    }
}

/// Sweep all sats (zero-fee Spark-to-Spark transfer) and optionally transfer the
/// hosted Lightning Address from the standalone imported Spark key into the
/// Unified 24-word Funding Key, then switch the active wallet to the Unified key.
pub async fn migrate_standalone_to_unified(transfer_lightning_address: bool) -> Result<String, String> {
    let pk = active_pubkey_hex().ok_or("Not authenticated")?;
    let standalone = onboarding::load_standalone_spark_mnemonic()
        .ok_or("No standalone Spark key configured")?;
    let unified = onboarding::load_funds_mnemonic()
        .ok_or("No Unified 24-word Funding Key configured")?;
    if *standalone == *unified {
        return Err("Standalone key and Unified Funding Key are identical".to_string());
    }
    let _op = acquire_operation("Migrating Spark wallet to Unified Funding Key…").await;

    // 1. Obtain unified wallet's Spark address & identity pubkey cleanly without concurrent live SDKs.
    disconnect_wallet().await;
    let unified_id_pk = SparkEngineClient::derive_identity_pubkey_hex(&unified, SparkNetwork::Mainnet)
        .await
        .map_err(|e| e.to_string())?;
    let unified_fp = spark_seed_fingerprint_8hex(&unified).map_err(|e| e.to_string())?;
    let (unified_tmp, _) = SparkEngineClient::connect(
        build_init_config(unified.clone())?,
        format!("spark_wallet_{pk}_{unified_fp}"),
        false,
        None,
    )
    .await
    .map_err(|e| format!("Failed connecting Unified Spark wallet: {e}"))?;
    let target_spark_addr = unified_tmp
        .get_spark_address()
        .await
        .map_err(|e| format!("Failed reading Unified Spark address: {e}"))?;
    let _ = unified_tmp.disconnect(None).await;

    // 2. Connect standalone wallet, authorize Lightning Address transfer if requested, and sweep balance.
    let standalone_fp = spark_seed_fingerprint_8hex(&standalone).map_err(|e| e.to_string())?;
    let (standalone_engine, _) = SparkEngineClient::connect(
        build_init_config(standalone)?,
        format!("spark_wallet_{pk}_{standalone_fp}"),
        false,
        None,
    )
    .await
    .map_err(|e| format!("Failed connecting standalone Spark wallet: {e}"))?;
    let _ = standalone_engine.sync_wallet().await;
    let snap = standalone_engine
        .snapshot(true)
        .await
        .map_err(|e| format!("Failed syncing standalone balance: {e}"))?;

    let mut transfer_auth = None;
    let migrate_res: Result<(u64, Option<_>), String> = async {
        if transfer_lightning_address && snap.lightning_address.is_some() {
            let auth = standalone_engine
                .authorize_lightning_address_transfer(&unified_id_pk)
                .await
                .map_err(|e| format!("Failed authorizing Lightning Address transfer: {e}"))?;
            transfer_auth = Some(auth);
        }

        let swept_sats = snap.balance_sats;
        if swept_sats > 0 {
            let row = standalone_engine
                .execute_send(
                    &target_spark_addr,
                    Some(swept_sats),
                    None,
                    SparkOnchainSpeed::Medium,
                    false,
                )
                .await
                .map_err(|e| format!("Failed sweeping {swept_sats} sats to Unified wallet: {e}"))?;
            match row.status {
                nostrblue_spark::SparkPaymentStatus::Completed => {}
                nostrblue_spark::SparkPaymentStatus::Pending => {
                    return Err(format!(
                        "Sweep of {swept_sats} sats is still pending (id: {}). Wait for confirmation before switching keys.",
                        row.id
                    ));
                }
                nostrblue_spark::SparkPaymentStatus::Failed => {
                    return Err(format!(
                        "Sweep of {swept_sats} sats failed on Spark (id: {}).",
                        row.id
                    ));
                }
            }
        }
        Ok((swept_sats, transfer_auth))
    }
    .await;

    let _ = standalone_engine.disconnect(None).await;
    let (swept_sats, transfer_auth) = match migrate_res {
        Ok(pair) => pair,
        Err(err) => {
            drop(_op);
            let _ = init_wallet().await;
            return Err(err);
        }
    };

    // 3. Switch preferences to Unified Funding Key and connect.
    update_spark_prefs(|p| p.key_source = SparkKeySource::UnifiedFundingKey);
    drop(_op);
    init_wallet().await?;

    // 4. Claim transferred Lightning Address on the newly connected Unified wallet.
    let mut transferred_addr: Option<String> = None;
    if let Some(auth) = transfer_auth {
        let engine = get_active_engine().await?;
        let claimed = engine
            .claim_lightning_address_transfer(auth, None)
            .await
            .map_err(|e| format!("Sats swept, but claiming Lightning Address failed: {e}"))?;
        transferred_addr = Some(claimed.lightning_address);
        let _ = sync_wallet().await;
    }

    Ok(match (swept_sats, transferred_addr) {
        (0, Some(addr)) => format!("Switched to Unified Funding Key and transferred {addr}."),
        (sats, Some(addr)) => {
            format!("Swept {sats} sats (0 fee) and transferred {addr} to your Unified Funding Key.")
        }
        (sats, None) => format!("Swept {sats} sats (0 fee) to your Unified Funding Key."),
    })
}

/// Sweep funds from an archived superseded Funding Key (`legacy_spark_mnemonics[index]`)
/// into the active Spark wallet via a zero-fee Spark transfer.
pub async fn sweep_legacy_spark_mnemonic(index: usize) -> Result<u64, String> {
    let legacy_list = onboarding::load_legacy_spark_mnemonics();
    let legacy = legacy_list
        .get(index)
        .cloned()
        .ok_or("Archived Spark key not found")?;

    let target_spark_addr = {
        let engine = get_active_engine().await?;
        engine
            .get_spark_address()
            .await
            .map_err(|e| format!("Failed reading destination Spark address: {e}"))?
    };

    let _op = acquire_operation("Scanning & sweeping archived Spark key…").await;
    disconnect_wallet().await;

    let sweep_res: Result<u64, String> = async {
        let legacy_fp = spark_seed_fingerprint_8hex(&legacy).map_err(|e| e.to_string())?;
        let (legacy_engine, _) = SparkEngineClient::connect(
            build_init_config(legacy)?,
            format!("spark_legacy_sweep_{legacy_fp}"),
            true,
            None,
        )
        .await
        .map_err(|e| format!("Failed opening archived Spark key: {e}"))?;
        let inner: Result<u64, String> = async {
            let _ = legacy_engine.sync_wallet().await;
            let snap = legacy_engine
                .snapshot(true)
                .await
                .map_err(|e| format!("Failed reading archived Spark balance: {e}"))?;

            let mut swept = 0u64;
            if snap.balance_sats > 0 {
                let row = legacy_engine
                    .execute_send(
                        &target_spark_addr,
                        Some(snap.balance_sats),
                        None,
                        SparkOnchainSpeed::Medium,
                        false,
                    )
                    .await
                    .map_err(|e| format!("Failed sweeping archived Spark balance: {e}"))?;
                match row.status {
                    nostrblue_spark::SparkPaymentStatus::Completed => {
                        swept = snap.balance_sats;
                    }
                    nostrblue_spark::SparkPaymentStatus::Pending => {
                        return Err(format!(
                            "Sweep of {} sats is still pending (id: {}). Check your wallet before retrying.",
                            snap.balance_sats, row.id
                        ));
                    }
                    nostrblue_spark::SparkPaymentStatus::Failed => {
                        return Err(format!(
                            "Sweep of {} sats failed on Spark (id: {}).",
                            snap.balance_sats, row.id
                        ));
                    }
                }
            }
            Ok(swept)
        }
        .await;
        let _ = legacy_engine.disconnect(None).await;
        inner
    }
    .await;

    drop(_op);
    let _ = init_wallet().await;
    sweep_res
}

/// Safely publish the active Spark Lightning Address (`user@domain`) to Nostr:
/// 1. Strict read-modify-write `kind:0` updating ONLY `metadata.lud16` (aborts safely
///    if no verified existing `kind:0` with identity fields can be loaded, preventing
///    profile wipe!).
/// 2. Canonical NIP-A3 `kind:10133` read-modify-write updating `["payto", "lightning", addr]`
///    while preserving every other payment target.
pub async fn publish_lightning_address_to_nostr(address: &str) -> Result<String, String> {
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("Sign in with a signer to publish your Lightning Address".to_string());
    }
    let clean = address.trim().to_ascii_lowercase();
    if !clean.contains('@') || clean.split('@').count() != 2 {
        return Err("Invalid Lightning Address format".to_string());
    }
    let pk_hex = active_pubkey_hex().ok_or("Not authenticated")?;
    let my_pk = PublicKey::parse(&pk_hex).map_err(|e| e.to_string())?;

    // 1. Safe read-modify-write `kind:0` (queries DB, DISCOVERY indexers, and user relays).
    let filter_kind0 = Filter::new().author(my_pk).kind(Kind::Metadata).limit(1);
    let mut candidates = Vec::new();
    if let Some(client) = nostr_client::get_client() {
        if let Ok(local) = client.database().query(filter_kind0.clone()).await {
            candidates.extend(local);
        }
        if let Ok(idx) =
            relay::nip65::fetch_events_from_indexers(&client, filter_kind0.clone(), Duration::from_secs(4))
                .await
        {
            candidates.extend(idx);
        }
    }
    if let Ok(remote) =
        nostr_client::fetch(FetchTarget::Auto(vec![filter_kind0]), FetchProfile::Discovery).await
    {
        candidates.extend(remote);
    }

    let newest = candidates
        .into_iter()
        .filter(|e| e.verify().is_ok())
        .max_by_key(|e| e.created_at)
        .ok_or("Could not load an existing Nostr profile (kind:0); edit your profile first so existing fields are not overwritten")?;

    let mut metadata = Metadata::from_json(&newest.content)
        .map_err(|e| format!("Failed parsing existing profile JSON: {e}"))?;

    let has_identity = metadata.name.as_deref().is_some_and(|s| !s.trim().is_empty())
        || metadata
            .display_name
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        || metadata.about.as_deref().is_some_and(|s| !s.trim().is_empty())
        || metadata.picture.is_some();
    if !has_identity {
        return Err(
            "Existing profile lacks name/about/picture; set up your profile first before syncing lud16"
                .to_string(),
        );
    }

    metadata.lud16 = Some(clean.clone());
    nostr_client::publish_metadata(metadata).await?;

    // 2. Canonical NIP-A3 `kind:10133` safe read-modify-write + indexer broadcast.
    if let Err(e) = nipa3::upsert_payment_target("lightning", &clean).await {
        log::warn!("NIP-A3 kind:10133 lightning publish warning (kind:0 lud16 succeeded): {e}");
    }

    update_spark_prefs(|p| p.last_published_lud16 = Some(clean.clone()));
    Ok(clean)
}

// ── Delegated Wallet Operations ──────────────────────────────────────────

/// Strict 3-state BOLT11 payment for the Payment Coordinator (Zaps, Shop, AI, Blossom, etc.).
pub async fn pay_bolt11_verified(
    bolt11: &str,
    amount_sats_override: Option<u64>,
    idempotency_key: Option<String>,
) -> SparkPayOutcome {
    let _op = acquire_operation("Paying Lightning invoice with Spark…").await;
    let engine = match get_active_engine().await {
        Ok(e) => e,
        Err(reason) => {
            return SparkPayOutcome::Failed {
                before_send: true,
                reason,
            };
        }
    };
    let outcome = engine
        .pay_bolt11_verified(
            bolt11,
            amount_sats_override,
            idempotency_key,
            Some(DEFAULT_LIGHTNING_PAY_TIMEOUT_SECS),
        )
        .await;
    if let Ok(snap) = engine.snapshot(false).await {
        let source = if dioxus::core::Runtime::try_current().is_some() {
            *SPARK_WALLET.resolve().key_source().peek()
        } else {
            SparkKeySource::UnifiedFundingKey
        };
        project_current_snapshot(&snap, source);
    }
    outcome
}

pub async fn parse_input(raw: &str) -> Result<SparkParsedInput, String> {
    let engine = get_active_engine().await?;
    engine.parse_input(raw).await.map_err(|e| e.to_string())
}

pub async fn preview_send(
    input: &str,
    amount_sats: Option<u64>,
    comment: Option<String>,
    fees_included: bool,
) -> Result<SparkSendPreview, String> {
    let engine = get_active_engine().await?;
    engine
        .preview_send(input, amount_sats, comment, fees_included)
        .await
        .map_err(|e| e.to_string())
}

pub async fn execute_send(
    input: &str,
    amount_sats: Option<u64>,
    comment: Option<String>,
    speed: SparkOnchainSpeed,
    fees_included: bool,
) -> Result<SparkPaymentRow, String> {
    let _op = acquire_operation("Sending Spark payment…").await;
    let engine = get_active_engine().await?;
    let row = engine
        .execute_send(input, amount_sats, comment, speed, fees_included)
        .await
        .map_err(|e| e.to_string())?;
    if let Ok(snap) = engine.snapshot(false).await {
        let source = if dioxus::core::Runtime::try_current().is_some() {
            *SPARK_WALLET.resolve().key_source().peek()
        } else {
            SparkKeySource::UnifiedFundingKey
        };
        project_current_snapshot(&snap, source);
    }
    Ok(row)
}

pub async fn claim_lnurl_withdraw(
    lnurl_input: &str,
    amount_sats: u64,
) -> Result<Option<SparkPaymentRow>, String> {
    let _op = acquire_operation("Claiming LNURL-withdraw…").await;
    let engine = get_active_engine().await?;
    let row = engine
        .claim_lnurl_withdraw(lnurl_input, amount_sats)
        .await
        .map_err(|e| e.to_string())?;
    if let Ok(snap) = engine.snapshot(false).await {
        let source = if dioxus::core::Runtime::try_current().is_some() {
            *SPARK_WALLET.resolve().key_source().peek()
        } else {
            SparkKeySource::UnifiedFundingKey
        };
        project_current_snapshot(&snap, source);
    }
    Ok(row)
}

pub async fn create_bolt11_invoice(
    amount_sats: Option<u64>,
    description: Option<String>,
    expiry_secs: Option<u32>,
) -> Result<String, String> {
    let engine = get_active_engine().await?;
    engine
        .create_bolt11_invoice(amount_sats, description, expiry_secs)
        .await
        .map_err(|e| e.to_string())
}

pub async fn create_spark_invoice(
    amount_sats: Option<u64>,
    description: Option<String>,
    expiry_time: Option<u64>,
) -> Result<String, String> {
    let engine = get_active_engine().await?;
    engine
        .create_spark_invoice(amount_sats, description, expiry_time)
        .await
        .map_err(|e| e.to_string())
}

pub async fn check_lightning_address_available(username: &str) -> Result<bool, String> {
    let engine = get_active_engine().await?;
    engine
        .check_lightning_address_available(username)
        .await
        .map_err(|e| e.to_string())
}

pub async fn register_lightning_address(
    username: &str,
    description: Option<String>,
) -> Result<SparkLightningAddress, String> {
    let _op = acquire_operation("Registering Lightning Address…").await;
    let engine = get_active_engine().await?;
    let addr = engine
        .register_lightning_address(username, description)
        .await
        .map_err(|e| e.to_string())?;
    if dioxus::core::Runtime::try_current().is_some() {
        SPARK_WALLET
            .resolve()
            .lightning_address()
            .set(Some(addr.clone()));
    }
    Ok(addr)
}

pub async fn delete_lightning_address() -> Result<(), String> {
    let _op = acquire_operation("Removing Lightning Address…").await;
    let engine = get_active_engine().await?;
    engine
        .delete_lightning_address()
        .await
        .map_err(|e| e.to_string())?;
    if dioxus::core::Runtime::try_current().is_some() {
        SPARK_WALLET.resolve().lightning_address().set(None);
    }
    Ok(())
}

pub async fn get_bitcoin_deposit_address(new_address: bool) -> Result<String, String> {
    let engine = get_active_engine().await?;
    engine
        .get_bitcoin_deposit_address(new_address)
        .await
        .map_err(|e| e.to_string())
}

pub async fn claim_deposit(
    txid: &str,
    vout: u32,
    leeway_sat_per_vbyte: u64,
) -> Result<String, String> {
    let _op = acquire_operation("Claiming Bitcoin L1 deposit…").await;
    let engine = get_active_engine().await?;
    let status = engine
        .claim_deposit(txid, vout, leeway_sat_per_vbyte)
        .await
        .map_err(|e| e.to_string())?;
    if let Ok(snap) = engine.snapshot(false).await {
        let source = if dioxus::core::Runtime::try_current().is_some() {
            *SPARK_WALLET.resolve().key_source().peek()
        } else {
            SparkKeySource::UnifiedFundingKey
        };
        project_current_snapshot(&snap, source);
    }
    Ok(status)
}

pub async fn refund_deposit(
    txid: &str,
    vout: u32,
    destination_address: &str,
    fee_sat_per_vbyte: u64,
) -> Result<String, String> {
    let _op = acquire_operation("Refunding Bitcoin L1 deposit…").await;
    let engine = get_active_engine().await?;
    let txid = engine
        .refund_deposit(txid, vout, destination_address, fee_sat_per_vbyte)
        .await
        .map_err(|e| e.to_string())?;
    if let Ok(snap) = engine.snapshot(false).await {
        let source = if dioxus::core::Runtime::try_current().is_some() {
            *SPARK_WALLET.resolve().key_source().peek()
        } else {
            SparkKeySource::UnifiedFundingKey
        };
        project_current_snapshot(&snap, source);
    }
    Ok(txid)
}

pub async fn quote_full_drain_withdraw(
    destination_address: &str,
    speed: SparkOnchainSpeed,
) -> Result<SparkWithdrawQuote, String> {
    let engine = get_active_engine().await?;
    engine
        .quote_full_drain_withdraw(destination_address, speed)
        .await
        .map_err(|e| e.to_string())
}

pub async fn execute_quoted_withdraw(
    confirmed: &SparkWithdrawQuote,
) -> Result<SparkWithdrawOutcome, String> {
    let _op = acquire_operation("Executing Bitcoin L1 withdrawal…").await;
    let engine = get_active_engine().await?;
    let outcome = engine
        .execute_quoted_withdraw(confirmed)
        .await
        .map_err(|e| e.to_string())?;
    if let Ok(snap) = engine.snapshot(false).await {
        let source = if dioxus::core::Runtime::try_current().is_some() {
            *SPARK_WALLET.resolve().key_source().peek()
        } else {
            SparkKeySource::UnifiedFundingKey
        };
        project_current_snapshot(&snap, source);
    }
    Ok(outcome)
}

pub async fn optimize_leaves() -> Result<u32, String> {
    let _op = acquire_operation("Optimizing Spark leaves…").await;
    let engine = get_active_engine().await?;
    let rounds = engine.optimize_leaves().await.map_err(|e| e.to_string())?;
    if let Ok(snap) = engine.snapshot(false).await {
        let source = if dioxus::core::Runtime::try_current().is_some() {
            *SPARK_WALLET.resolve().key_source().peek()
        } else {
            SparkKeySource::UnifiedFundingKey
        };
        project_current_snapshot(&snap, source);
    }
    Ok(rounds)
}

pub async fn set_private_mode(enabled: bool) -> Result<(), String> {
    let _op = acquire_operation("Updating Spark privacy mode…").await;
    let engine = get_active_engine().await?;
    engine
        .set_private_mode(enabled)
        .await
        .map_err(|e| e.to_string())?;
    if dioxus::core::Runtime::try_current().is_some() {
        SPARK_WALLET.resolve().private_mode_enabled().set(enabled);
    }
    update_spark_prefs(|p| p.private_mode = enabled);
    Ok(())
}

pub async fn export_unilateral_exit_state() -> Result<String, String> {
    let engine = get_active_engine().await?;
    engine
        .export_unilateral_exit_state()
        .await
        .map_err(|e| e.to_string())
}

/// Publish the active Spark mnemonic to Nostr relays as a strictly NIP-44 self-encrypted
/// NIP-78 backup event (`d = "spark-wallet-backup:<sha256_16hex>"`).
pub async fn publish_nip78_backup() -> Result<(), String> {
    let (mnemonic, _) =
        resolve_active_mnemonic().ok_or("No active Spark recovery phrase to back up")?;
    nip78_backup::publish_encrypted_backup(&mnemonic).await?;
    if dioxus::core::Runtime::try_current().is_some() {
        SPARK_WALLET.resolve().has_nip78_backup().set(true);
    }
    Ok(())
}

/// Restore and import a Spark mnemonic from a NIP-44 self-encrypted NIP-78 backup
/// event (`d = "spark-wallet-backup:<sha256_16hex>"`) as the standalone Spark key.
pub async fn restore_from_nip78_backup() -> Result<(), String> {
    let mnemonic = nip78_backup::restore_encrypted_backup().await?;
    import_standalone_mnemonic(&mnemonic).await
}

/// Clear the non-fatal error banner in `/sparkwallet`.
pub fn clear_error_banner() {
    if dioxus::core::Runtime::try_current().is_some() {
        SPARK_WALLET.resolve().last_error().set(None);
    }
}
