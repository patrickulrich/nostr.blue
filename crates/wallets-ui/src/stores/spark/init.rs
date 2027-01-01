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
    build_time_api_key, spark_seed_fingerprint_8hex, SparkCheckRecoverFundsResult,
    SparkClaimDepositQuote, SparkDepositMaxFee, SparkError, SparkExitStateExport,
    SparkExitStateImportResult, SparkInitConfig, SparkLightningAddress, SparkNetwork,
    SparkOnchainSpeed, SparkParsedInput, SparkPayOutcome, SparkPaymentRow, SparkPaymentsPage,
    SparkPaymentsPageQuery, SparkPrepareRecoverFundsResult, SparkProxyConfig,
    SparkRecoverFundsResult, SparkRecoverySelection, SparkSendPreview, SparkWithdrawOutcome,
    SparkWithdrawQuote, Zeroizing, DEFAULT_LIGHTNING_PAY_TIMEOUT_SECS,
    SPARK_INITIAL_PAYMENTS_PAGE_SIZE,
};
use tokio::sync::Mutex;

use super::engine_client::SparkEngineClient;
use super::monitors::{build_event_listener, stop_receive_poll};
use super::nip78_backup;
use super::operation_gate::{acquire_operation, try_acquire_operation};
use super::signals::{
    clear_connected_display_state, merge_payment_rows, project_snapshot_granular, SparkKeySource,
    SparkPrefsData, SparkWalletStatus, SparkWalletStoreStoreExt, SPARK_WALLET,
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

pub(crate) fn active_pubkey_hex() -> Option<String> {
    if dioxus::core::Runtime::try_current().is_some() {
        auth_store::AUTH_STATE
            .peek()
            .pubkey
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
    } else {
        auth_store::mirrored_pubkey()
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
    }
}

pub(crate) fn check_spark_session_matches(
    session_current: bool,
    active_pk: Option<&str>,
    expected_pk_hex: &str,
) -> Result<(), String> {
    if !session_current {
        return Err("Session changed; aborting Spark operation".to_string());
    }
    let expected = expected_pk_hex.trim();
    if expected.is_empty()
        || !active_pk.is_some_and(|cur| cur.trim().eq_ignore_ascii_case(expected))
    {
        return Err("Active account changed; aborting Spark operation".to_string());
    }
    Ok(())
}

pub(crate) fn ensure_spark_session(
    session_gen: u64,
    expected_pk_hex: &str,
) -> Result<(), String> {
    let active_pk = active_pubkey_hex();
    check_spark_session_matches(
        auth_store::session_current(session_gen),
        active_pk.as_deref(),
        expected_pk_hex,
    )
}

pub(crate) fn is_engine_still_current(session_gen: u64, engine_gen: u64) -> bool {
    auth_store::session_current(session_gen)
        && SPARK_ENGINE_GEN.load(Ordering::SeqCst) == engine_gen
}

fn apply_init_error_to_fields(
    status: &mut SparkWalletStatus,
    last_error: &mut Option<String>,
    msg: &str,
) {
    *status = SparkWalletStatus::Error(msg.to_string());
    *last_error = Some(msg.to_string());
}

fn record_init_error(session_gen: u64, expected_engine_gen: Option<u64>, msg: &str) {
    let still_current = match expected_engine_gen {
        Some(engine_gen) => is_engine_still_current(session_gen, engine_gen),
        None => auth_store::session_current(session_gen),
    };
    if still_current && dioxus::core::Runtime::try_current().is_some() {
        let store = SPARK_WALLET.resolve();
        let mut next_status = store.status().peek().clone();
        let mut next_err = store.last_error().peek().clone();
        apply_init_error_to_fields(&mut next_status, &mut next_err, msg);
        store.status().set(next_status);
        store.last_error().set(next_err);
    }
}

fn project_snapshot_if_current(
    session_gen: u64,
    engine_gen: u64,
    snap: &nostrblue_spark::SparkWalletSnapshot,
) {
    if !is_engine_still_current(session_gen, engine_gen) {
        return;
    }
    let source = if dioxus::core::Runtime::try_current().is_some() {
        *SPARK_WALLET.resolve().key_source().peek()
    } else {
        SparkKeySource::UnifiedFundingKey
    };
    project_current_snapshot(snap, source);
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
    let session_gen = auth_store::session_generation();
    let trimmed = api_key.trim();
    if trimmed.is_empty() {
        return Err("API key cannot be empty".to_string());
    }
    crate::platform::secure_storage::set_secret_async(KEY_SPARK_API_KEY_OVERRIDE, trimmed)
        .await
        .map_err(|e| format!("Failed saving API key: {e}"))?;
    if !auth_store::session_current(session_gen) {
        return Ok(());
    }
    if dioxus::core::Runtime::try_current().is_some() {
        SPARK_WALLET.resolve().has_api_key_override().set(true);
    }
    disconnect_wallet().await;
    if !auth_store::session_current(session_gen) {
        return Ok(());
    }
    init_wallet().await
}

/// Clear any device-local Breez API key override and reconnect if a build-time key exists.
pub async fn clear_api_key_override() -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let _ = crate::platform::secure_storage::delete_secret_async(KEY_SPARK_API_KEY_OVERRIDE).await;
    if !auth_store::session_current(session_gen) {
        return Ok(());
    }
    if dioxus::core::Runtime::try_current().is_some() {
        SPARK_WALLET.resolve().has_api_key_override().set(false);
    }
    disconnect_wallet().await;
    if !auth_store::session_current(session_gen) {
        return Ok(());
    }
    if has_effective_api_key() && has_active_spark_key() {
        init_wallet().await
    } else {
        Ok(())
    }
}

/// Decode RFC 3986 percent-encoding at most ONCE, rejecting malformed escapes,
/// invalid UTF-8, and any ASCII control characters (including CR, LF, NUL).
#[cfg(any(not(target_arch = "wasm32"), test))]
fn percent_decode_once(input: &str) -> Result<String, String> {
    fn hex_val(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }

    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err("Invalid percent-encoding in Spark proxy credentials".to_string());
            }
            let Some(hi) = hex_val(bytes[i + 1]) else {
                return Err("Invalid percent-encoding in Spark proxy credentials".to_string());
            };
            let Some(lo) = hex_val(bytes[i + 2]) else {
                return Err("Invalid percent-encoding in Spark proxy credentials".to_string());
            };
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }

    if out.iter().any(|&b| b < 0x20 || b == 0x7f) {
        return Err(
            "Proxy credentials contain disallowed control characters (refusing direct clearnet fallback)"
                .to_string(),
        );
    }
    String::from_utf8(out)
        .map_err(|_| "Proxy credentials are not valid UTF-8 (refusing direct clearnet fallback)".to_string())
}

/// Strictly parse a configured native SOCKS5/Tor proxy URL:
/// - Allowlists ONLY `socks5://`, `socks5h://`, `socks://`, `onion://` (case-insensitive)
///   or bare `host:port` without a scheme; fails closed on `http://`, `https://`, `socks4://`, etc.
/// - Rejects control characters / CR / LF anywhere in the URL or decoded credentials.
/// - Performs at most a single percent-decode of `username`/`password` (so `breez-sdk-spark`
///   never double-encodes special characters like `@`, `:`, `/`, `%`).
/// - Rejects half-set credentials (matching `breez_sdk_spark::ProxyConfig::validate`).
#[cfg(any(not(target_arch = "wasm32"), test))]
pub(crate) fn parse_native_proxy_url(raw: &str) -> Result<Option<SparkProxyConfig>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(
            "Proxy URL contains disallowed control characters (refusing direct clearnet fallback)"
                .to_string(),
        );
    }

    let normalized = if let Some((scheme_raw, rest)) = trimmed.split_once("://") {
        let scheme = scheme_raw.to_ascii_lowercase();
        if !matches!(scheme.as_str(), "socks5" | "socks5h" | "socks" | "onion") {
            return Err(format!(
                "Unsupported proxy scheme '{scheme_raw}://': Spark requires a SOCKS5/Tor proxy (socks5h:// or socks5://); refusing direct clearnet fallback"
            ));
        }
        format!("socks5h://{rest}")
    } else {
        format!("socks5h://{trimmed}")
    };

    let parsed = url::Url::parse(&normalized).map_err(|e| {
        format!("Invalid proxy URL configured for Spark wallet (refusing direct clearnet fallback): {e}")
    })?;
    if parsed.scheme() != "socks5h" {
        return Err(
            "Spark requires a SOCKS5/Tor proxy (socks5h:// or socks5://); refusing direct clearnet fallback"
                .to_string(),
        );
    }
    if (!parsed.path().is_empty() && parsed.path() != "/")
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(
            "SOCKS5 proxy URL must not include a path, query, or fragment (refusing direct clearnet fallback)"
                .to_string(),
        );
    }

    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| {
            "Configured proxy URL is missing a host (refusing direct clearnet fallback)".to_string()
        })?
        .to_string();
    let port = parsed.port().unwrap_or(9050);
    if port == 0 {
        return Err(
            "Configured proxy URL has invalid port 0 (refusing direct clearnet fallback)".to_string(),
        );
    }

    let username = if parsed.username().is_empty() {
        None
    } else {
        Some(percent_decode_once(parsed.username())?)
    };
    let password = match parsed.password() {
        Some(raw_pass) => Some(percent_decode_once(raw_pass)?),
        None => None,
    };
    if username.is_some() != password.is_some() {
        return Err(
            "SOCKS5 proxy authentication requires both username and password (refusing direct clearnet fallback)"
                .to_string(),
        );
    }

    Ok(Some(SparkProxyConfig {
        host,
        port,
        username,
        password,
    }))
}

/// Parse the active native SOCKS5/Tor proxy URL (returns `Ok(None)` on WASM or when disabled).
/// Fails closed if a non-empty proxy URL is configured with an unsupported scheme or invalid syntax.
#[cfg(not(target_arch = "wasm32"))]
fn resolve_native_proxy() -> Result<Option<SparkProxyConfig>, String> {
    let Some(raw) = crate::stores::settings_store::get_proxy_url() else {
        return Ok(None);
    };
    parse_native_proxy_url(&raw)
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
    let session_gen = auth_store::session_generation();
    let expected_pk = active_pubkey_hex();
    if let Some(ref pk) = expected_pk {
        let _ = crate::platform::storage::set(&terms_storage_key(pk), &true);
    }
    if auth_store::is_authenticated()
        && let Err(e) = crate::lifecycle::run_prefs_publish_now_hook().await
    {
        log::warn!("spark::accept_terms: main blob publish deferred ({e})");
    }
    let still_current = match expected_pk.as_deref() {
        Some(pk) => ensure_spark_session(session_gen, pk).is_ok(),
        None => auth_store::session_current(session_gen),
    };
    if still_current && dioxus::core::Runtime::try_current().is_some() {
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
    nostrblue_core::stores::wallet_balance_cache::clear_spark_sats();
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

async fn get_active_engine_with_gen() -> Result<(SparkEngineClient, u64), String> {
    let active_pk = active_pubkey_hex();
    let mut guard = SPARK_ENGINE.lock().await;
    if let Some(holder) = guard.as_ref() {
        let current_gen = SPARK_ENGINE_GEN.load(Ordering::SeqCst);
        if active_pk.as_deref() != Some(holder.owner_pubkey.as_str())
            || holder.generation != current_gen
        {
            log::warn!("Spark engine owner or generation mismatch; disconnecting stale engine");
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
        return Ok((holder.engine.clone(), holder.generation));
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
    let (custom_domain, private_default, max_deposit_claim_fee, real_time_sync_enabled) =
        if dioxus::core::Runtime::try_current().is_some() {
            let p = SPARK_WALLET.resolve().prefs().peek().clone();
            let claim_ceiling = p.effective_auto_claim_max_fee();
            (
                p.custom_lnurl_domain,
                p.private_mode,
                Some(claim_ceiling),
                p.real_time_sync_enabled,
            )
        } else {
            (None, true, Some(SparkDepositMaxFee::default()), false)
        };
    Ok(SparkInitConfig {
        mnemonic: Zeroizing::new(mnemonic.0.clone()),
        network: SparkNetwork::Mainnet,
        api_key: api_key.map(Zeroizing::new),
        lnurl_domain: custom_domain,
        private_enabled_default: private_default,
        proxy: resolve_native_proxy()?,
        max_deposit_claim_fee,
        real_time_sync_enabled,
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
        let current_gen = SPARK_ENGINE_GEN.load(Ordering::SeqCst);
        if let Some(holder) = guard.as_ref()
            && holder.owner_pubkey == pk
            && holder.seed_fingerprint == seed_fp
            && holder.generation == current_gen
        {
            Some((holder.engine.clone(), holder.generation))
        } else {
            // Different account, key source, or superseded generation — cleanly disconnect stale engine first.
            let stale = guard.take();
            drop(guard);
            if let Some(old) = stale {
                let _ = old.engine.disconnect(old.listener_id.as_deref()).await;
            }
            None
        }
    };

    if let Some((engine, existing_gen)) = existing_engine {
        if let Ok(snap) = engine.snapshot(false).await {
            if !is_engine_still_current(session_gen, existing_gen) {
                return Ok(());
            }
            project_current_snapshot(&snap, active_source);
        }
        if is_engine_still_current(session_gen, existing_gen)
            && dioxus::core::Runtime::try_current().is_some()
        {
            SPARK_WALLET.resolve().status().set(SparkWalletStatus::Ready);
        }
        return Ok(());
    }

    if !auth_store::session_current(session_gen) {
        return Ok(());
    }
    if dioxus::core::Runtime::try_current().is_some() {
        let store = SPARK_WALLET.resolve();
        store.status().set(SparkWalletStatus::Loading);
        store.last_error().set(None);
        store.key_source().set(active_source);
    }

    let init_cfg = match build_init_config(mnemonic) {
        Ok(cfg) => cfg,
        Err(msg) => {
            record_init_error(session_gen, None, &msg);
            return Err(msg);
        }
    };
    let storage_key = format!("spark_wallet_{pk}_{seed_fp}");
    let init_gen = SPARK_ENGINE_GEN.fetch_add(1, Ordering::SeqCst) + 1;

    let (engine, listener_id) = match SparkEngineClient::connect(
        init_cfg,
        storage_key,
        false,
        Some(build_event_listener(session_gen, init_gen)),
    )
    .await
    {
        Ok(pair) => pair,
        Err(e) => {
            let msg = e.to_string();
            record_init_error(session_gen, Some(init_gen), &msg);
            return Err(msg);
        }
    };

    if !is_engine_still_current(session_gen, init_gen) {
        let _ = engine.disconnect(listener_id.as_deref()).await;
        return Ok(());
    }

    let snap = match engine.snapshot(false).await {
        Ok(snap) => snap,
        Err(e) => {
            let msg = e.to_string();
            let _ = engine.disconnect(listener_id.as_deref()).await;
            record_init_error(session_gen, Some(init_gen), &msg);
            return Err(msg);
        }
    };

    {
        let mut guard = SPARK_ENGINE.lock().await;
        if !is_engine_still_current(session_gen, init_gen) {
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
        if !is_engine_still_current(session_gen, init_gen) {
            return;
        }
        if let Err(e) = engine.sync_wallet().await {
            log::warn!("spark initial sync failed (cached snapshot preserved): {e}");
            if is_engine_still_current(session_gen, init_gen)
                && dioxus::core::Runtime::try_current().is_some()
            {
                SPARK_WALLET.resolve().last_error().set(Some(e.to_string()));
            }
        } else if let Ok(fresh) = engine.snapshot(false).await
            && is_engine_still_current(session_gen, init_gen)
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
        if !is_engine_still_current(session_gen, init_gen) {
            return;
        }
        if let Ok(exists) = nip78_backup::probe_backup_exists_for_session(session_gen, &pk).await
            && is_engine_still_current(session_gen, init_gen)
            && dioxus::core::Runtime::try_current().is_some()
        {
            SPARK_WALLET.resolve().has_nip78_backup().set(exists);
        }
    });

    Ok(())
}

/// Non-blocking snapshot refresh invoked by background SDK events and receive polling.
pub(crate) async fn refresh_snapshot_nonblocking(sync_first: bool) {
    let session_gen = auth_store::session_generation();
    let Some(_op) = try_acquire_operation(if sync_first {
        "Checking Spark deposits…"
    } else {
        "Refreshing Spark balance…"
    }) else {
        return;
    };
    let Ok((engine, engine_gen)) = get_active_engine_with_gen().await else {
        return;
    };
    if !is_engine_still_current(session_gen, engine_gen) {
        return;
    }
    if sync_first {
        let _ = engine.sync_wallet().await;
        if !is_engine_still_current(session_gen, engine_gen) {
            return;
        }
    }
    if let Ok(snap) = engine.snapshot(false).await {
        project_snapshot_if_current(session_gen, engine_gen, &snap);
    }
}

/// Trigger an explicit user-initiated wallet sync & UI refresh.
pub async fn sync_wallet() -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let _op = acquire_operation("Syncing Spark wallet…").await;
    if !auth_store::session_current(session_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    let (engine, engine_gen) = get_active_engine_with_gen().await?;
    if !is_engine_still_current(session_gen, engine_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    engine.sync_wallet().await.map_err(|e| {
        let msg = e.to_string();
        if is_engine_still_current(session_gen, engine_gen)
            && dioxus::core::Runtime::try_current().is_some()
        {
            SPARK_WALLET.resolve().last_error().set(Some(msg.clone()));
        }
        msg
    })?;
    if !is_engine_still_current(session_gen, engine_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    let snap = engine.snapshot(false).await.map_err(|e| e.to_string())?;
    if !is_engine_still_current(session_gen, engine_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    project_snapshot_if_current(session_gen, engine_gen, &snap);
    if dioxus::core::Runtime::try_current().is_some() {
        SPARK_WALLET.resolve().last_error().set(None);
    }
    Ok(())
}

/// Reconnect the Spark SDK if currently connected so startup-level preferences
/// (such as real-time sync opt-in or automatic deposit claim fee ceiling) take effect.
pub async fn reconnect_wallet() -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let was_connected = {
        let guard = SPARK_ENGINE.lock().await;
        guard.is_some()
    };
    if !was_connected || !auth_store::session_current(session_gen) {
        return Ok(());
    }
    disconnect_wallet().await;
    if !auth_store::session_current(session_gen) {
        return Ok(());
    }
    init_wallet().await
}

/// Reconnect Spark on native platforms when the user updates their SOCKS5/Tor proxy URL.
#[cfg(not(target_arch = "wasm32"))]
pub async fn reapply_proxy() -> Result<(), String> {
    reconnect_wallet().await
}

/// Switch between the Unified 24-word Funding Key and an imported standalone key.
pub async fn switch_key_source(source: SparkKeySource) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let pk = active_pubkey_hex().ok_or("Not authenticated")?;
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
    ensure_spark_session(session_gen, &pk)?;
    update_spark_prefs(|p| p.key_source = source);
    init_wallet().await
}

async fn import_standalone_mnemonic_for_session(
    words: &str,
    session_gen: u64,
    expected_pk: &str,
) -> Result<(), String> {
    ensure_spark_session(session_gen, expected_pk)?;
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
    ensure_spark_session(session_gen, expected_pk)?;
    disconnect_wallet().await;
    ensure_spark_session(session_gen, expected_pk)?;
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
    ensure_spark_session(session_gen, expected_pk)?;
    init_wallet().await
}

/// Import a user-supplied 12- or 24-word BIP-39 phrase as a standalone Spark key
/// ("Import Your Own Key"), persist in `secure_storage`, sync encrypted via
/// `UserPrefsBlob`, and reconnect Spark under the imported key.
pub async fn import_standalone_mnemonic(words: &str) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let pk = active_pubkey_hex().ok_or("Not authenticated")?;
    import_standalone_mnemonic_for_session(words, session_gen, &pk).await
}

/// Non-empty asset holdings on a Spark wallet snapshot that cannot be ignored
/// during standalone key removal, migration, or legacy sweep (`W1-P1-07`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SparkAssetHoldingsSummary {
    pub balance_sats: u64,
    pub token_count: usize,
    pub unclaimed_deposit_count: usize,
    pub recoverable_funds_sats: u64,
}

fn token_holding_has_nonzero_balance(token: &nostrblue_spark::SparkTokenHolding) -> bool {
    let trimmed = token.raw_balance_str.trim();
    if trimmed.is_empty() {
        return false;
    }
    trimmed
        .parse::<u128>()
        .map(|v| v > 0)
        .unwrap_or_else(|_| trimmed != "0")
}

impl SparkAssetHoldingsSummary {
    pub fn from_snapshot(snap: &nostrblue_spark::SparkWalletSnapshot) -> Self {
        Self {
            balance_sats: snap.balance_sats,
            token_count: snap
                .tokens
                .iter()
                .filter(|t| token_holding_has_nonzero_balance(t))
                .count(),
            unclaimed_deposit_count: snap
                .unclaimed_deposits
                .iter()
                .filter(|d| !d.is_already_claimed)
                .count(),
            recoverable_funds_sats: snap.recoverable_funds_sats,
        }
    }

    pub fn has_any_assets(&self) -> bool {
        self.balance_sats > 0
            || self.token_count > 0
            || self.unclaimed_deposit_count > 0
            || self.recoverable_funds_sats > 0
    }

    /// Assets other than standard spendable Spark BTC sats that cannot be swept
    /// by a simple BTC Spark transfer and require manual transfer/claim/recovery.
    pub fn has_non_btc_or_locked_assets(&self) -> bool {
        self.token_count > 0
            || self.unclaimed_deposit_count > 0
            || self.recoverable_funds_sats > 0
    }

    pub fn describe_blocking_assets(&self, include_balance_sats: bool) -> Option<String> {
        let mut parts = Vec::new();
        if include_balance_sats && self.balance_sats > 0 {
            parts.push(format!("{} sats spendable balance", self.balance_sats));
        }
        if self.token_count > 0 {
            parts.push(format!("{} Spark token holding(s)", self.token_count));
        }
        if self.unclaimed_deposit_count > 0 {
            parts.push(format!(
                "{} unclaimed Bitcoin L1 deposit(s)",
                self.unclaimed_deposit_count
            ));
        }
        if self.recoverable_funds_sats > 0 {
            parts.push(format!(
                "{} sats recoverable funds (Emergency Recovery)",
                self.recoverable_funds_sats
            ));
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join(", "))
        }
    }
}

/// Fail-closed archive-before-delete helper for removing a standalone Spark phrase (`W1-P1-07`).
///
/// Always archives the existing standalone mnemonic into `legacy_spark_mnemonics` BEFORE
/// deleting the standalone slot, aborting on any read or archival failure so funds are never orphaned.
pub(crate) fn archive_and_delete_standalone_spark_with<FLoad, FArchive, FDelete>(
    try_load: FLoad,
    archive_legacy: FArchive,
    delete_standalone: FDelete,
) -> Result<bool, String>
where
    FLoad: FnOnce() -> Result<Option<ZeroizeString>, String>,
    FArchive: FnOnce(&str) -> Result<(), String>,
    FDelete: FnOnce() -> Result<(), String>,
{
    let prev = try_load()?;
    let archived = if let Some(ref phrase) = prev {
        archive_legacy(phrase).map_err(|e| {
            format!("Refusing to remove standalone Spark key without archiving recovery backup: {e}")
        })?;
        true
    } else {
        false
    };
    delete_standalone()?;
    Ok(archived)
}

/// Decide whether an active Spark engine must tear down and re-initialize after a
/// Unified Funding Key rotation/upgrade (`W1-P1-06`).
///
/// Preserves standalone Spark overrides when the active resolved mnemonic fingerprint matches
/// the currently loaded engine.
pub(crate) fn spark_needs_rekey(
    active_owner_and_fp: Option<&(String, String)>,
    current_owner: &str,
    resolved_fp: Option<&str>,
) -> bool {
    let Some((owner, fp)) = active_owner_and_fp else {
        return false;
    };
    match resolved_fp {
        Some(next_fp) => !(owner.eq_ignore_ascii_case(current_owner) && fp == next_fp),
        None => true,
    }
}

/// Tear down and re-initialize an active Spark engine cleanly when the Unified Funding Key
/// (or remote standalone Spark key) changes, preserving standalone Spark overrides (`W1-P1-06`).
pub async fn rekey_on_funds_key_change() {
    let session_gen = auth_store::session_generation();
    if dioxus::core::Runtime::try_current().is_some() {
        let store = SPARK_WALLET.resolve();
        store
            .has_standalone_key()
            .set(onboarding::load_standalone_spark_mnemonic().is_some());
        store
            .legacy_spark_mnemonics_count()
            .set(onboarding::load_legacy_spark_mnemonics().len());
    }
    let Some(pk) = active_pubkey_hex() else {
        return;
    };
    let active = {
        let guard = SPARK_ENGINE.lock().await;
        guard
            .as_ref()
            .map(|h| (h.owner_pubkey.clone(), h.seed_fingerprint.clone()))
    };
    let resolved_fp = resolve_active_mnemonic()
        .and_then(|(m, _)| spark_seed_fingerprint_8hex(&m).ok());
    if !spark_needs_rekey(active.as_ref(), &pk, resolved_fp.as_deref()) {
        return;
    }
    log::info!("Spark effective seed changed; disconnecting and re-initializing active Spark wallet");
    disconnect_wallet().await;
    if !auth_store::session_current(session_gen) {
        return;
    }
    if resolved_fp.is_some() && has_effective_api_key() {
        if let Err(e) = init_wallet().await {
            log::warn!("Spark wallet re-initialization after Funding Key rotation failed: {e}");
        }
    } else if resolved_fp.is_none() && dioxus::core::Runtime::try_current().is_some() {
        SPARK_WALLET
            .resolve()
            .status()
            .set(SparkWalletStatus::NeedsKey);
    }
}

/// Inspect live assets (spendable sats, Spark tokens, unclaimed Bitcoin L1 deposits, and
/// recoverable funds) on the stored standalone Spark key before destructive removal (`W1-P1-07`).
pub async fn inspect_standalone_assets() -> Result<SparkAssetHoldingsSummary, String> {
    let session_gen = auth_store::session_generation();
    let pk = active_pubkey_hex().ok_or("Not authenticated")?;
    let standalone = onboarding::try_load_standalone_spark_mnemonic()?
        .ok_or("No standalone Spark key configured")?;
    let standalone_fp = spark_seed_fingerprint_8hex(&standalone).map_err(|e| e.to_string())?;

    // Fast path: the currently connected Spark engine is already running the standalone key.
    let active_matches_standalone = {
        let guard = SPARK_ENGINE.lock().await;
        guard.as_ref().and_then(|h| {
            let current_gen = SPARK_ENGINE_GEN.load(Ordering::SeqCst);
            if h.owner_pubkey == pk
                && h.seed_fingerprint == standalone_fp
                && h.generation == current_gen
            {
                Some((h.engine.clone(), h.generation))
            } else {
                None
            }
        })
    };
    if let Some((engine, engine_gen)) = active_matches_standalone {
        let _op = acquire_operation("Inspecting standalone Spark wallet assets…").await;
        ensure_spark_session(session_gen, &pk)?;
        let _ = engine.sync_wallet().await;
        if !is_engine_still_current(session_gen, engine_gen) {
            return Err("Spark wallet session changed".to_string());
        }
        let snap = engine
            .snapshot(true)
            .await
            .map_err(|e| format!("Failed reading standalone Spark assets: {e}"))?;
        if !is_engine_still_current(session_gen, engine_gen) {
            return Err("Spark wallet session changed".to_string());
        }
        project_snapshot_if_current(session_gen, engine_gen, &snap);
        return Ok(SparkAssetHoldingsSummary::from_snapshot(&snap));
    }

    // Slow path: currently connected to Unified key (or disconnected) — temporarily inspect
    // the standalone wallet, then reconnect the user's prior wallet if one was connected.
    let was_connected = {
        let guard = SPARK_ENGINE.lock().await;
        guard.is_some()
    };
    let _op = acquire_operation("Inspecting standalone Spark wallet assets…").await;
    ensure_spark_session(session_gen, &pk)?;
    if was_connected {
        disconnect_wallet().await;
        ensure_spark_session(session_gen, &pk)?;
    }

    let inspect_res = async {
        let (standalone_engine, _) = SparkEngineClient::connect(
            build_init_config(standalone)?,
            format!("spark_wallet_{pk}_{standalone_fp}"),
            false,
            None,
        )
        .await
        .map_err(|e| format!("Failed connecting standalone Spark wallet for inspection: {e}"))?;
        let inner = async {
            ensure_spark_session(session_gen, &pk)?;
            let _ = standalone_engine.sync_wallet().await;
            ensure_spark_session(session_gen, &pk)?;
            let snap = standalone_engine
                .snapshot(true)
                .await
                .map_err(|e| format!("Failed reading standalone Spark assets: {e}"))?;
            Ok(SparkAssetHoldingsSummary::from_snapshot(&snap))
        }
        .await;
        let _ = standalone_engine.disconnect(None).await;
        inner
    }
    .await;

    drop(_op);
    if was_connected && ensure_spark_session(session_gen, &pk).is_ok() {
        let _ = init_wallet().await;
    }
    inspect_res
}

/// Remove the standalone imported Spark key (archiving it fail-closed into
/// `legacy_spark_mnemonics` first so it can never be silently lost) and revert to
/// the Unified Funding Key (`W1-P1-07`).
pub async fn clear_standalone_mnemonic() -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let pk = active_pubkey_hex().ok_or("Not authenticated")?;
    disconnect_wallet().await;
    nostrblue_core::stores::wallet_balance_cache::clear_spark_sats();
    ensure_spark_session(session_gen, &pk)?;
    archive_and_delete_standalone_spark_with(
        onboarding::try_load_standalone_spark_mnemonic,
        onboarding::archive_legacy_spark_mnemonic,
        onboarding::delete_standalone_spark_mnemonic,
    )?;
    crate::platform::secure_storage::flush_web_vault()
        .await
        .map_err(|e| format!("Failed to flush Spark recovery phrase removal to secure vault: {e}"))?;
    ensure_spark_session(session_gen, &pk)?;
    if dioxus::core::Runtime::try_current().is_some() {
        let store = SPARK_WALLET.resolve();
        store.has_standalone_key().set(false);
        store
            .legacy_spark_mnemonics_count()
            .set(onboarding::load_legacy_spark_mnemonics().len());
    }
    update_spark_prefs(|p| p.key_source = SparkKeySource::UnifiedFundingKey);
    if auth_store::is_authenticated() {
        let _ = crate::lifecycle::run_prefs_publish_now_hook().await;
    }
    ensure_spark_session(session_gen, &pk)?;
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
    let session_gen = auth_store::session_generation();
    let pk = active_pubkey_hex().ok_or("Not authenticated")?;
    let standalone = onboarding::load_standalone_spark_mnemonic()
        .ok_or("No standalone Spark key configured")?;
    let unified = onboarding::load_funds_mnemonic()
        .ok_or("No Unified 24-word Funding Key configured")?;
    if *standalone == *unified {
        return Err("Standalone key and Unified Funding Key are identical".to_string());
    }
    let _op = acquire_operation("Migrating Spark wallet to Unified Funding Key…").await;
    ensure_spark_session(session_gen, &pk)?;

    // 1. Obtain unified wallet's Spark address & identity pubkey cleanly without concurrent live SDKs.
    disconnect_wallet().await;
    ensure_spark_session(session_gen, &pk)?;
    let unified_id_pk = SparkEngineClient::derive_identity_pubkey_hex(&unified, SparkNetwork::Mainnet)
        .await
        .map_err(|e| e.to_string())?;
    ensure_spark_session(session_gen, &pk)?;
    let unified_fp = spark_seed_fingerprint_8hex(&unified).map_err(|e| e.to_string())?;
    let (unified_tmp, _) = SparkEngineClient::connect(
        build_init_config(unified.clone())?,
        format!("spark_wallet_{pk}_{unified_fp}"),
        false,
        None,
    )
    .await
    .map_err(|e| format!("Failed connecting Unified Spark wallet: {e}"))?;
    if let Err(err) = ensure_spark_session(session_gen, &pk) {
        let _ = unified_tmp.disconnect(None).await;
        return Err(err);
    }
    let target_spark_addr_res = unified_tmp
        .get_spark_address()
        .await
        .map_err(|e| format!("Failed reading Unified Spark address: {e}"));
    let _ = unified_tmp.disconnect(None).await;
    ensure_spark_session(session_gen, &pk)?;
    let target_spark_addr = target_spark_addr_res?;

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
    if let Err(err) = ensure_spark_session(session_gen, &pk) {
        let _ = standalone_engine.disconnect(None).await;
        return Err(err);
    }
    let _ = standalone_engine.sync_wallet().await;
    if let Err(err) = ensure_spark_session(session_gen, &pk) {
        let _ = standalone_engine.disconnect(None).await;
        return Err(err);
    }
    let snap = match standalone_engine
        .snapshot(true)
        .await
        .map_err(|e| format!("Failed syncing standalone balance: {e}"))
    {
        Ok(s) => s,
        Err(e) => {
            let _ = standalone_engine.disconnect(None).await;
            return Err(e);
        }
    };

    let mut transfer_auth = None;
    let migrate_res: Result<(u64, Option<_>), String> = async {
        ensure_spark_session(session_gen, &pk)?;
        let holdings = SparkAssetHoldingsSummary::from_snapshot(&snap);
        if let Some(blocking) = holdings.describe_blocking_assets(false) {
            return Err(format!(
                "Cannot migrate standalone Spark wallet yet — it still holds {blocking}. Transfer Spark tokens, claim or refund Bitcoin L1 deposits, and finish any Emergency Recovery on the standalone wallet before consolidating."
            ));
        }
        if transfer_lightning_address && snap.lightning_address.is_some() {
            let auth = standalone_engine
                .authorize_lightning_address_transfer(&unified_id_pk)
                .await
                .map_err(|e| format!("Failed authorizing Lightning Address transfer: {e}"))?;
            transfer_auth = Some(auth);
            ensure_spark_session(session_gen, &pk)?;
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
                    None,
                    Some(uuid::Uuid::new_v4().to_string()),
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
            if ensure_spark_session(session_gen, &pk).is_ok() {
                let _ = init_wallet().await;
            }
            return Err(err);
        }
    };

    ensure_spark_session(session_gen, &pk)?;
    // 3. Switch preferences to Unified Funding Key and connect.
    update_spark_prefs(|p| p.key_source = SparkKeySource::UnifiedFundingKey);
    drop(_op);
    ensure_spark_session(session_gen, &pk)?;
    init_wallet().await?;
    ensure_spark_session(session_gen, &pk)?;

    // 4. Claim transferred Lightning Address on the newly connected Unified wallet.
    let mut transferred_addr: Option<String> = None;
    if let Some(auth) = transfer_auth {
        let (engine, engine_gen) = get_active_engine_with_gen().await?;
        ensure_spark_session(session_gen, &pk)?;
        if !is_engine_still_current(session_gen, engine_gen) {
            return Err("Spark wallet session changed".to_string());
        }
        let claimed = engine
            .claim_lightning_address_transfer(auth, None)
            .await
            .map_err(|e| format!("Sats swept, but claiming Lightning Address failed: {e}"))?;
        transferred_addr = Some(claimed.lightning_address);
        if is_engine_still_current(session_gen, engine_gen)
            && ensure_spark_session(session_gen, &pk).is_ok()
        {
            let _ = sync_wallet().await;
        }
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
    let session_gen = auth_store::session_generation();
    let pk = active_pubkey_hex().ok_or("Not authenticated")?;
    let legacy_list = onboarding::load_legacy_spark_mnemonics();
    let legacy = legacy_list
        .get(index)
        .cloned()
        .ok_or("Archived Spark key not found")?;

    let target_spark_addr = {
        let (engine, engine_gen) = get_active_engine_with_gen().await?;
        ensure_spark_session(session_gen, &pk)?;
        let addr = engine
            .get_spark_address()
            .await
            .map_err(|e| format!("Failed reading destination Spark address: {e}"))?;
        ensure_spark_session(session_gen, &pk)?;
        if !is_engine_still_current(session_gen, engine_gen) {
            return Err("Spark wallet session changed".to_string());
        }
        addr
    };

    let _op = acquire_operation("Scanning & sweeping archived Spark key…").await;
    ensure_spark_session(session_gen, &pk)?;
    disconnect_wallet().await;
    ensure_spark_session(session_gen, &pk)?;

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
            ensure_spark_session(session_gen, &pk)?;
            let _ = legacy_engine.sync_wallet().await;
            ensure_spark_session(session_gen, &pk)?;
            let snap = legacy_engine
                .snapshot(true)
                .await
                .map_err(|e| format!("Failed reading archived Spark balance: {e}"))?;
            ensure_spark_session(session_gen, &pk)?;

            let holdings = SparkAssetHoldingsSummary::from_snapshot(&snap);
            let mut swept = 0u64;
            if snap.balance_sats > 0 {
                let row = legacy_engine
                    .execute_send(
                        &target_spark_addr,
                        Some(snap.balance_sats),
                        None,
                        SparkOnchainSpeed::Medium,
                        false,
                        None,
                        Some(uuid::Uuid::new_v4().to_string()),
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
            if let Some(blocking) = holdings.describe_blocking_assets(false) {
                return Err(if swept > 0 {
                    format!(
                        "Swept {swept} sats (0 fee), but archived Spark key STILL holds {blocking}. Import this archived key temporarily to transfer tokens, claim/refund L1 deposits, or run Emergency Recovery."
                    )
                } else {
                    format!(
                        "Archived Spark key has 0 spendable BTC sats, but STILL holds {blocking}. Import this archived key temporarily to transfer tokens, claim/refund L1 deposits, or run Emergency Recovery."
                    )
                });
            }
            Ok(swept)
        }
        .await;
        let _ = legacy_engine.disconnect(None).await;
        inner
    }
    .await;

    drop(_op);
    if ensure_spark_session(session_gen, &pk).is_ok() {
        let _ = init_wallet().await;
    }
    sweep_res
}

/// Safely publish the active Spark Lightning Address (`user@domain`) to Nostr:
/// 1. Strict read-modify-write `kind:0` updating ONLY `metadata.lud16` (aborts safely
///    if no verified existing `kind:0` with identity fields can be loaded, preventing
///    profile wipe!).
/// 2. Canonical NIP-A3 `kind:10133` read-modify-write updating `["payto", "lightning", addr]`
///    while preserving every other payment target.
pub async fn publish_lightning_address_to_nostr(address: &str) -> Result<String, String> {
    let session_gen = auth_store::session_generation();
    let pk_hex = active_pubkey_hex().ok_or("Not authenticated")?;
    ensure_spark_session(session_gen, &pk_hex)?;
    if dioxus::core::Runtime::try_current().is_some() && !*nostr_client::HAS_SIGNER.peek() {
        return Err("Sign in with a signer to publish your Lightning Address".to_string());
    }
    let clean = address.trim().to_ascii_lowercase();
    if !clean.contains('@') || clean.split('@').count() != 2 {
        return Err("Invalid Lightning Address format".to_string());
    }
    let my_pk = PublicKey::parse(&pk_hex).map_err(|e| e.to_string())?;

    // 1. Safe read-modify-write `kind:0` (queries DB, DISCOVERY indexers, and user relays).
    let filter_kind0 = Filter::new().author(my_pk).kind(Kind::Metadata).limit(5);
    let mut candidates = Vec::new();
    if let Some(client) = nostr_client::get_client() {
        if let Ok(local) = client.database().query(filter_kind0.clone()).await {
            candidates.extend(local);
        }
        ensure_spark_session(session_gen, &pk_hex)?;
        if let Ok(idx) =
            relay::nip65::fetch_events_from_indexers(&client, filter_kind0.clone(), Duration::from_secs(4))
                .await
        {
            candidates.extend(idx);
        }
        ensure_spark_session(session_gen, &pk_hex)?;
    }
    if let Ok(remote) =
        nostr_client::fetch(FetchTarget::Auto(vec![filter_kind0]), FetchProfile::Discovery).await
    {
        candidates.extend(remote);
    }
    ensure_spark_session(session_gen, &pk_hex)?;

    let newest = candidates
        .into_iter()
        .filter(|e| e.verify().is_ok() && e.pubkey == my_pk && e.kind == Kind::Metadata)
        .max_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| b.id.cmp(&a.id)))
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

    ensure_spark_session(session_gen, &pk_hex)?;
    metadata.lud16 = Some(clean.clone());
    nostr_client::publish_metadata_with_extra_tags(metadata, newest.tags.iter().cloned().collect())
        .await?;
    ensure_spark_session(session_gen, &pk_hex)?;

    // 2. Canonical NIP-A3 `kind:10133` safe read-modify-write + indexer broadcast.
    if let Err(e) = nipa3::upsert_payment_target("lightning", &clean).await {
        log::warn!("NIP-A3 kind:10133 lightning publish warning (kind:0 lud16 succeeded): {e}");
    }
    ensure_spark_session(session_gen, &pk_hex)?;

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
    let session_gen = auth_store::session_generation();
    let _op = acquire_operation("Paying Lightning invoice with Spark…").await;
    if !auth_store::session_current(session_gen) {
        return SparkPayOutcome::Failed {
            before_send: true,
            reason: "Spark wallet session changed".to_string(),
        };
    }
    let (engine, engine_gen) = match get_active_engine_with_gen().await {
        Ok(pair) => pair,
        Err(reason) => {
            return SparkPayOutcome::Failed {
                before_send: true,
                reason,
            };
        }
    };
    if !is_engine_still_current(session_gen, engine_gen) {
        return SparkPayOutcome::Failed {
            before_send: true,
            reason: "Spark wallet session changed".to_string(),
        };
    }
    let outcome = engine
        .pay_bolt11_verified(
            bolt11,
            amount_sats_override,
            idempotency_key,
            Some(DEFAULT_LIGHTNING_PAY_TIMEOUT_SECS),
        )
        .await;
    if is_engine_still_current(session_gen, engine_gen)
        && let Ok(snap) = engine.snapshot(false).await
    {
        project_snapshot_if_current(session_gen, engine_gen, &snap);
    }
    outcome
}

pub async fn parse_input(raw: &str) -> Result<SparkParsedInput, String> {
    let session_gen = auth_store::session_generation();
    let (engine, engine_gen) = get_active_engine_with_gen().await?;
    let parsed = engine.parse_input(raw).await.map_err(|e| e.to_string())?;
    if !is_engine_still_current(session_gen, engine_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    Ok(parsed)
}

pub async fn preview_send(
    input: &str,
    amount_sats: Option<u64>,
    comment: Option<String>,
    fees_included: bool,
) -> Result<SparkSendPreview, String> {
    let session_gen = auth_store::session_generation();
    let (engine, engine_gen) = get_active_engine_with_gen().await?;
    let preview = engine
        .preview_send(input, amount_sats, comment, fees_included)
        .await
        .map_err(|e| e.to_string())?;
    if !is_engine_still_current(session_gen, engine_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    Ok(preview)
}

#[allow(clippy::too_many_arguments)]
pub async fn execute_send(
    input: &str,
    amount_sats: Option<u64>,
    comment: Option<String>,
    speed: SparkOnchainSpeed,
    fees_included: bool,
    quote_id: Option<String>,
    idempotency_key: Option<String>,
) -> Result<SparkPaymentRow, SparkError> {
    let session_gen = auth_store::session_generation();
    let _op = acquire_operation("Sending Spark payment…").await;
    if !auth_store::session_current(session_gen) {
        return Err(SparkError::NotConnected);
    }
    let (engine, engine_gen) = get_active_engine_with_gen()
        .await
        .map_err(|_| SparkError::NotConnected)?;
    if !is_engine_still_current(session_gen, engine_gen) {
        return Err(SparkError::NotConnected);
    }
    let row = engine
        .execute_send(
            input,
            amount_sats,
            comment,
            speed,
            fees_included,
            quote_id,
            idempotency_key,
        )
        .await?;
    if is_engine_still_current(session_gen, engine_gen)
        && let Ok(snap) = engine.snapshot(false).await
    {
        project_snapshot_if_current(session_gen, engine_gen, &snap);
    }
    Ok(row)
}

pub async fn get_payment(payment_id: &str) -> Result<Option<SparkPaymentRow>, String> {
    let session_gen = auth_store::session_generation();
    let (engine, engine_gen) = get_active_engine_with_gen().await?;
    let payment = engine
        .get_payment(payment_id)
        .await
        .map_err(|e| e.to_string())?;
    if !is_engine_still_current(session_gen, engine_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    Ok(payment)
}

/// Read-only paginated Spark payment query (never contends on `SPARK_OP_LOCK`).
/// Guarded by `session_current` + `SPARK_ENGINE_GEN` so account/key switches mid-RPC
/// never return stale pages to a newly connected wallet.
pub async fn list_payments_page(query: SparkPaymentsPageQuery) -> Result<SparkPaymentsPage, String> {
    let session_gen = auth_store::session_generation();
    let (engine, engine_gen) = get_active_engine_with_gen().await?;
    let page = engine
        .list_payments_page(query)
        .await
        .map_err(|e| e.to_string())?;
    if !is_engine_still_current(session_gen, engine_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    Ok(page)
}

/// Load the next unfiltered page of Spark payment history into `SPARK_WALLET.payments`
/// (read-only: never acquires `SPARK_OP_LOCK`, guarded by `session_current` + `SPARK_ENGINE_GEN`).
///
/// Returns `Ok(has_more)`.
pub async fn load_more_payments() -> Result<bool, String> {
    const MAX_OVERLAP_HOPS: usize = 3;

    let session_gen = auth_store::session_generation();
    let (engine, engine_gen) = get_active_engine_with_gen().await?;
    let mut offset = if dioxus::core::Runtime::try_current().is_some() {
        SPARK_WALLET.resolve().payments().peek().len() as u32
    } else {
        0
    };

    let mut final_has_more = false;
    for _ in 0..MAX_OVERLAP_HOPS {
        let page = engine
            .list_payments_page(SparkPaymentsPageQuery {
                offset,
                limit: SPARK_INITIAL_PAYMENTS_PAGE_SIZE,
                direction_filter: None,
                status_filter: None,
            })
            .await
            .map_err(|e| e.to_string())?;

        if !is_engine_still_current(session_gen, engine_gen) {
            return Ok(false);
        }

        final_has_more = page.has_more;

        if dioxus::core::Runtime::try_current().is_none() {
            return Ok(final_has_more);
        }

        let store = SPARK_WALLET.resolve();
        let (prev_len, merged, changed) = {
            let payments_lens = store.payments();
            let existing = payments_lens.peek();
            let merged = merge_payment_rows(&existing, &page.payments);
            let changed = merged != *existing;
            (existing.len(), merged, changed)
        };
        let added_new = merged.len().saturating_sub(prev_len);

        if changed {
            store.payments().set(merged);
            let next_rev = store.payments_revision().peek().wrapping_add(1);
            store.payments_revision().set(next_rev);
        }

        if !page.has_more {
            store.payments_has_more().set(false);
            store.payments_exhausted().set(true);
            return Ok(false);
        }

        store.payments_has_more().set(true);
        store.payments_exhausted().set(false);

        if added_new > 0 || page.next_offset <= offset {
            return Ok(true);
        }
        offset = page.next_offset;
    }

    Ok(final_has_more)
}

pub async fn claim_lnurl_withdraw(
    lnurl_input: &str,
    amount_sats: u64,
) -> Result<Option<SparkPaymentRow>, String> {
    let session_gen = auth_store::session_generation();
    let _op = acquire_operation("Claiming LNURL-withdraw…").await;
    if !auth_store::session_current(session_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    let (engine, engine_gen) = get_active_engine_with_gen().await?;
    if !is_engine_still_current(session_gen, engine_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    let row = engine
        .claim_lnurl_withdraw(lnurl_input, amount_sats)
        .await
        .map_err(|e| e.to_string())?;
    if is_engine_still_current(session_gen, engine_gen)
        && let Ok(snap) = engine.snapshot(false).await
    {
        project_snapshot_if_current(session_gen, engine_gen, &snap);
    }
    Ok(row)
}

pub async fn create_bolt11_invoice(
    amount_sats: Option<u64>,
    description: Option<String>,
    expiry_secs: Option<u32>,
) -> Result<String, String> {
    let session_gen = auth_store::session_generation();
    let (engine, engine_gen) = get_active_engine_with_gen().await?;
    let invoice = engine
        .create_bolt11_invoice(amount_sats, description, expiry_secs)
        .await
        .map_err(|e| e.to_string())?;
    if !is_engine_still_current(session_gen, engine_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    Ok(invoice)
}

pub async fn create_spark_invoice(
    amount_sats: Option<u64>,
    description: Option<String>,
    expiry_time: Option<u64>,
) -> Result<String, String> {
    let session_gen = auth_store::session_generation();
    let (engine, engine_gen) = get_active_engine_with_gen().await?;
    let invoice = engine
        .create_spark_invoice(amount_sats, description, expiry_time)
        .await
        .map_err(|e| e.to_string())?;
    if !is_engine_still_current(session_gen, engine_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    Ok(invoice)
}

pub async fn check_lightning_address_available(username: &str) -> Result<bool, String> {
    let session_gen = auth_store::session_generation();
    let (engine, engine_gen) = get_active_engine_with_gen().await?;
    let available = engine
        .check_lightning_address_available(username)
        .await
        .map_err(|e| e.to_string())?;
    if !is_engine_still_current(session_gen, engine_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    Ok(available)
}

pub async fn register_lightning_address(
    username: &str,
    description: Option<String>,
) -> Result<SparkLightningAddress, String> {
    let session_gen = auth_store::session_generation();
    let _op = acquire_operation("Registering Lightning Address…").await;
    if !auth_store::session_current(session_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    let (engine, engine_gen) = get_active_engine_with_gen().await?;
    if !is_engine_still_current(session_gen, engine_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    let addr = engine
        .register_lightning_address(username, description)
        .await
        .map_err(|e| e.to_string())?;
    if is_engine_still_current(session_gen, engine_gen)
        && dioxus::core::Runtime::try_current().is_some()
    {
        SPARK_WALLET
            .resolve()
            .lightning_address()
            .set(Some(addr.clone()));
    }
    Ok(addr)
}

pub async fn delete_lightning_address() -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let _op = acquire_operation("Removing Lightning Address…").await;
    if !auth_store::session_current(session_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    let (engine, engine_gen) = get_active_engine_with_gen().await?;
    if !is_engine_still_current(session_gen, engine_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    engine
        .delete_lightning_address()
        .await
        .map_err(|e| e.to_string())?;
    if is_engine_still_current(session_gen, engine_gen)
        && dioxus::core::Runtime::try_current().is_some()
    {
        SPARK_WALLET.resolve().lightning_address().set(None);
    }
    Ok(())
}

pub async fn get_bitcoin_deposit_address(new_address: bool) -> Result<String, String> {
    let session_gen = auth_store::session_generation();
    let (engine, engine_gen) = get_active_engine_with_gen().await?;
    let addr = engine
        .get_bitcoin_deposit_address(new_address)
        .await
        .map_err(|e| e.to_string())?;
    if !is_engine_still_current(session_gen, engine_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    Ok(addr)
}

pub async fn fetch_claim_deposit_quote(
    txid: &str,
    vout: u32,
) -> Result<SparkClaimDepositQuote, String> {
    let session_gen = auth_store::session_generation();
    let (engine, engine_gen) = get_active_engine_with_gen().await?;
    let quote = engine
        .fetch_claim_deposit_quote(txid, vout)
        .await
        .map_err(|e| e.to_string())?;
    if !is_engine_still_current(session_gen, engine_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    Ok(quote)
}

pub async fn claim_deposit(
    txid: &str,
    vout: u32,
    max_fee: SparkDepositMaxFee,
) -> Result<String, String> {
    let session_gen = auth_store::session_generation();
    let _op = acquire_operation("Claiming Bitcoin L1 deposit…").await;
    if !auth_store::session_current(session_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    let (engine, engine_gen) = get_active_engine_with_gen().await?;
    if !is_engine_still_current(session_gen, engine_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    let status = engine
        .claim_deposit(txid, vout, max_fee)
        .await
        .map_err(|e| e.to_string())?;
    if is_engine_still_current(session_gen, engine_gen)
        && let Ok(snap) = engine.snapshot(false).await
    {
        project_snapshot_if_current(session_gen, engine_gen, &snap);
    }
    Ok(status)
}

pub async fn refund_deposit(
    txid: &str,
    vout: u32,
    destination_address: &str,
    fee_sat_per_vbyte: u64,
) -> Result<String, String> {
    let session_gen = auth_store::session_generation();
    let _op = acquire_operation("Refunding Bitcoin L1 deposit…").await;
    if !auth_store::session_current(session_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    let (engine, engine_gen) = get_active_engine_with_gen().await?;
    if !is_engine_still_current(session_gen, engine_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    let txid = engine
        .refund_deposit(txid, vout, destination_address, fee_sat_per_vbyte)
        .await
        .map_err(|e| e.to_string())?;
    if is_engine_still_current(session_gen, engine_gen)
        && let Ok(snap) = engine.snapshot(false).await
    {
        project_snapshot_if_current(session_gen, engine_gen, &snap);
    }
    Ok(txid)
}

pub async fn quote_full_drain_withdraw(
    destination_address: &str,
    speed: SparkOnchainSpeed,
) -> Result<SparkWithdrawQuote, String> {
    let session_gen = auth_store::session_generation();
    let (engine, engine_gen) = get_active_engine_with_gen().await?;
    let quote = engine
        .quote_full_drain_withdraw(destination_address, speed)
        .await
        .map_err(|e| e.to_string())?;
    if !is_engine_still_current(session_gen, engine_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    Ok(quote)
}

pub async fn execute_quoted_withdraw(
    confirmed: &SparkWithdrawQuote,
) -> Result<SparkWithdrawOutcome, String> {
    let session_gen = auth_store::session_generation();
    let _op = acquire_operation("Executing Bitcoin L1 withdrawal…").await;
    if !auth_store::session_current(session_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    let (engine, engine_gen) = get_active_engine_with_gen().await?;
    if !is_engine_still_current(session_gen, engine_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    let outcome = engine
        .execute_quoted_withdraw(confirmed)
        .await
        .map_err(|e| e.to_string())?;
    if is_engine_still_current(session_gen, engine_gen)
        && let Ok(snap) = engine.snapshot(false).await
    {
        project_snapshot_if_current(session_gen, engine_gen, &snap);
    }
    Ok(outcome)
}

pub async fn optimize_leaves() -> Result<u32, String> {
    let session_gen = auth_store::session_generation();
    let _op = acquire_operation("Optimizing Spark leaves…").await;
    if !auth_store::session_current(session_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    let (engine, engine_gen) = get_active_engine_with_gen().await?;
    if !is_engine_still_current(session_gen, engine_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    let rounds = engine.optimize_leaves().await.map_err(|e| e.to_string())?;
    if is_engine_still_current(session_gen, engine_gen)
        && let Ok(snap) = engine.snapshot(false).await
    {
        project_snapshot_if_current(session_gen, engine_gen, &snap);
    }
    Ok(rounds)
}

pub async fn set_private_mode(enabled: bool) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let _op = acquire_operation("Updating Spark privacy mode…").await;
    if !auth_store::session_current(session_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    let (engine, engine_gen) = get_active_engine_with_gen().await?;
    if !is_engine_still_current(session_gen, engine_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    engine
        .set_private_mode(enabled)
        .await
        .map_err(|e| e.to_string())?;
    if !is_engine_still_current(session_gen, engine_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    if dioxus::core::Runtime::try_current().is_some() {
        SPARK_WALLET.resolve().private_mode_enabled().set(enabled);
    }
    update_spark_prefs(|p| p.private_mode = enabled);
    Ok(())
}

pub async fn export_unilateral_exit_state() -> Result<SparkExitStateExport, String> {
    let session_gen = auth_store::session_generation();
    let (engine, engine_gen) = get_active_engine_with_gen().await?;
    let exported = engine
        .export_unilateral_exit_state()
        .await
        .map_err(|e| e.to_string())?;
    if !is_engine_still_current(session_gen, engine_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    Ok(exported)
}

pub async fn import_unilateral_exit_state(
    exit_state: &str,
) -> Result<SparkExitStateImportResult, String> {
    let session_gen = auth_store::session_generation();
    let _op = acquire_operation("Importing unilateral exit state…").await;
    if !auth_store::session_current(session_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    let (engine, engine_gen) = get_active_engine_with_gen().await?;
    if !is_engine_still_current(session_gen, engine_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    let res = engine
        .import_unilateral_exit_state(exit_state)
        .await
        .map_err(|e| e.to_string())?;
    if is_engine_still_current(session_gen, engine_gen)
        && let Ok(snap) = engine.snapshot(false).await
    {
        project_snapshot_if_current(session_gen, engine_gen, &snap);
    }
    Ok(res)
}

pub async fn prepare_recover_funds(
    destination: &str,
    fee_rate_sat_per_vbyte: u64,
    selection: SparkRecoverySelection,
) -> Result<SparkPrepareRecoverFundsResult, String> {
    let session_gen = auth_store::session_generation();
    let _op = acquire_operation("Preparing Spark fund recovery quote…").await;
    if !auth_store::session_current(session_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    let (engine, engine_gen) = get_active_engine_with_gen().await?;
    if !is_engine_still_current(session_gen, engine_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    let res = engine
        .prepare_recover_funds(destination, fee_rate_sat_per_vbyte, selection)
        .await
        .map_err(|e| e.to_string())?;
    if !is_engine_still_current(session_gen, engine_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    Ok(res)
}

pub async fn recover_funds(
    prepared_json: &str,
    cooperative_only: bool,
) -> Result<SparkRecoverFundsResult, String> {
    let session_gen = auth_store::session_generation();
    let _op = acquire_operation("Building signed Spark recovery transactions…").await;
    if !auth_store::session_current(session_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    let (engine, engine_gen) = get_active_engine_with_gen().await?;
    if !is_engine_still_current(session_gen, engine_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    let res = engine
        .recover_funds(prepared_json, cooperative_only)
        .await
        .map_err(|e| e.to_string())?;
    if is_engine_still_current(session_gen, engine_gen)
        && let Ok(snap) = engine.snapshot(false).await
    {
        project_snapshot_if_current(session_gen, engine_gen, &snap);
    }
    Ok(res)
}

pub async fn check_recover_funds(
    recovery_json: &str,
) -> Result<SparkCheckRecoverFundsResult, String> {
    let session_gen = auth_store::session_generation();
    let _op = acquire_operation("Checking Spark recovery transactions on-chain…").await;
    if !auth_store::session_current(session_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    let (engine, engine_gen) = get_active_engine_with_gen().await?;
    if !is_engine_still_current(session_gen, engine_gen) {
        return Err("Spark wallet session changed".to_string());
    }
    let res = engine
        .check_recover_funds(recovery_json)
        .await
        .map_err(|e| e.to_string())?;
    if is_engine_still_current(session_gen, engine_gen)
        && let Ok(snap) = engine.snapshot(false).await
    {
        project_snapshot_if_current(session_gen, engine_gen, &snap);
    }
    Ok(res)
}

/// Publish the active Spark mnemonic to Nostr relays as a strictly NIP-44 self-encrypted
/// NIP-78 backup event (`d = "spark-wallet-backup:<sha256_16hex>"`).
pub async fn publish_nip78_backup() -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let pk = active_pubkey_hex().ok_or("Not authenticated")?;
    ensure_spark_session(session_gen, &pk)?;
    let (mnemonic, _) =
        resolve_active_mnemonic().ok_or("No active Spark recovery phrase to back up")?;
    nip78_backup::publish_encrypted_backup_for_session(session_gen, Some(&pk), &mnemonic).await?;
    ensure_spark_session(session_gen, &pk)?;
    if dioxus::core::Runtime::try_current().is_some() {
        SPARK_WALLET.resolve().has_nip78_backup().set(true);
    }
    Ok(())
}

/// List all active (non-tombstoned) NIP-78 encrypted Spark backup slots on relays.
pub async fn list_nip78_backup_slots() -> Result<Vec<nip78_backup::SparkBackupSlotInfo>, String> {
    let session_gen = auth_store::session_generation();
    let pk = active_pubkey_hex().ok_or("Not authenticated")?;
    ensure_spark_session(session_gen, &pk)?;
    let slots = nip78_backup::list_backup_slots_for_session(session_gen, Some(&pk)).await?;
    ensure_spark_session(session_gen, &pk)?;
    if dioxus::core::Runtime::try_current().is_some() {
        SPARK_WALLET
            .resolve()
            .has_nip78_backup()
            .set(!slots.is_empty());
    }
    Ok(slots)
}

/// Restore and import a Spark mnemonic from a specific NIP-78 `spark-wallet-backup*`
/// slot (`Some(d_tag)`) or the newest active slot (`None`) as the standalone Spark key.
pub async fn restore_from_nip78_backup_slot(d_tag: Option<&str>) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let pk = active_pubkey_hex().ok_or("Not authenticated")?;
    ensure_spark_session(session_gen, &pk)?;
    let mnemonic =
        nip78_backup::restore_encrypted_backup_for_slot_session(session_gen, Some(&pk), d_tag)
            .await?;
    ensure_spark_session(session_gen, &pk)?;
    import_standalone_mnemonic_for_session(&mnemonic, session_gen, &pk).await
}

/// Restore and import a Spark mnemonic from the newest active NIP-44 self-encrypted
/// NIP-78 `spark-wallet-backup*` backup event as the standalone Spark key.
pub async fn restore_from_nip78_backup() -> Result<(), String> {
    restore_from_nip78_backup_slot(None).await
}

/// Tombstone (delete) a single verified `spark-wallet-backup*` NIP-78 slot on relays
/// (defaults to the active user's primary pubkey-scoped slot when `d_tag` is `None`).
pub async fn delete_nip78_backup(d_tag: Option<&str>) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let pk_hex = active_pubkey_hex().ok_or("Not authenticated")?;
    ensure_spark_session(session_gen, &pk_hex)?;
    let resolved_tag = match d_tag {
        Some(tag) => tag.to_string(),
        None => {
            if dioxus::core::Runtime::try_current().is_some() && !*nostr_client::HAS_SIGNER.peek()
            {
                return Err("Sign in with a signer to delete an encrypted backup".to_string());
            }
            let active = crate::stores::signer::get_signer()
                .ok_or("Sign in with a signer to delete an encrypted backup")?
                .as_nostr_signer();
            let pk = active
                .get_public_key()
                .await
                .map_err(|e| format!("Failed resolving signer public key: {e}"))?;
            ensure_spark_session(session_gen, &pk_hex)?;
            if !pk.to_hex().eq_ignore_ascii_case(&pk_hex) {
                return Err("Active account changed; aborting Spark backup deletion".to_string());
            }
            nip78_backup::backup_d_tag(&pk.to_hex())
        }
    };
    nip78_backup::delete_encrypted_backup_for_session(session_gen, Some(&pk_hex), &resolved_tag)
        .await?;
    ensure_spark_session(session_gen, &pk_hex)?;
    if let Ok(exists) = nip78_backup::probe_backup_exists_for_session(session_gen, &pk_hex).await
        && ensure_spark_session(session_gen, &pk_hex).is_ok()
        && dioxus::core::Runtime::try_current().is_some()
    {
        SPARK_WALLET.resolve().has_nip78_backup().set(exists);
    }
    Ok(())
}

/// Clear the non-fatal error banner in `/sparkwallet`.
pub fn clear_error_banner() {
    if dioxus::core::Runtime::try_current().is_some() {
        SPARK_WALLET.resolve().last_error().set(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_proxy_allowlists_socks5_and_rejects_http_or_other_schemes() {
        assert_eq!(parse_native_proxy_url("").unwrap(), None);
        assert_eq!(parse_native_proxy_url("   ").unwrap(), None);

        let p1 = parse_native_proxy_url("socks5h://127.0.0.1:9050")
            .unwrap()
            .unwrap();
        assert_eq!(p1.host, "127.0.0.1");
        assert_eq!(p1.port, 9050);
        assert_eq!(p1.username, None);
        assert_eq!(p1.password, None);

        let p2 = parse_native_proxy_url("SOCKS5://127.0.0.1:9150")
            .unwrap()
            .unwrap();
        assert_eq!(p2.host, "127.0.0.1");
        assert_eq!(p2.port, 9150);

        let p3 = parse_native_proxy_url("onion://127.0.0.1:9050")
            .unwrap()
            .unwrap();
        assert_eq!(p3.host, "127.0.0.1");
        assert_eq!(p3.port, 9050);

        // Bare host:port defaults to socks5h.
        let p4 = parse_native_proxy_url("127.0.0.1:9050").unwrap().unwrap();
        assert_eq!(p4.host, "127.0.0.1");
        assert_eq!(p4.port, 9050);

        // Strictly reject HTTP/HTTPS/SOCKS4/FTP/etc. fail-closed.
        for bad in [
            "http://127.0.0.1:8080",
            "https://proxy.example.com:443",
            "HTTP://127.0.0.1:8080",
            "socks4://127.0.0.1:9050",
            "socks4a://127.0.0.1:9050",
            "ftp://127.0.0.1:21",
            "socks5h://127.0.0.1:0",
            "socks5h://127.0.0.1:9050/extra-path",
            "socks5h://127.0.0.1:9050?foo=bar",
        ] {
            assert!(
                parse_native_proxy_url(bad).is_err(),
                "expected proxy URL '{bad}' to be rejected"
            );
        }
    }

    #[test]
    fn native_proxy_decodes_credentials_once_and_rejects_crlf_and_half_creds() {
        // Single percent-decode preserves special chars (`@`, `:`, `/`, `%`) without double-decoding.
        let p = parse_native_proxy_url(
            "socks5h://alice%40tor:p%40ss%3A%2F%25%2540@127.0.0.1:9050",
        )
        .unwrap()
        .unwrap();
        assert_eq!(p.username.as_deref(), Some("alice@tor"));
        // `%25` -> `%`, `%2540` -> `%40` (NOT double-decoded to `@`!).
        assert_eq!(p.password.as_deref(), Some("p@ss:/%%40"));

        // Leading scheme normalization must not rewrite "onion://" embedded inside credentials.
        let p_embedded = parse_native_proxy_url(
            "socks5h://user:onion%3A%2F%2Fsecret@127.0.0.1:9050",
        )
        .unwrap()
        .unwrap();
        assert_eq!(p_embedded.password.as_deref(), Some("onion://secret"));

        // Reject CR/LF/NUL control characters both raw and percent-encoded.
        assert!(parse_native_proxy_url("socks5h://127.0.0.1:9050\r\n").is_ok()); // trimmed outer whitespace
        assert!(parse_native_proxy_url("socks5h://user\r:pass@127.0.0.1:9050").is_err());
        assert!(parse_native_proxy_url("socks5h://user:pa%0d%0ass@127.0.0.1:9050").is_err());
        assert!(parse_native_proxy_url("socks5h://user:pa%00ss@127.0.0.1:9050").is_err());
        assert!(parse_native_proxy_url("socks5h://user:bad%ZZ@127.0.0.1:9050").is_err());

        // Reject half-set credentials (username without password, or password without username).
        assert!(parse_native_proxy_url("socks5h://onlyuser@127.0.0.1:9050").is_err());
        assert!(parse_native_proxy_url("socks5h://:onlypass@127.0.0.1:9050").is_err());
    }

    #[test]
    fn spark_session_and_engine_generation_guards_fail_closed_on_switch() {
        let pk_a = "aa".repeat(32);
        let pk_b = "bb".repeat(32);
        assert!(check_spark_session_matches(true, Some(&pk_a), &pk_a).is_ok());
        assert!(check_spark_session_matches(true, Some(&pk_a.to_uppercase()), &pk_a).is_ok());
        assert!(check_spark_session_matches(false, Some(&pk_a), &pk_a).is_err());
        assert!(check_spark_session_matches(true, Some(&pk_b), &pk_a).is_err());
        assert!(check_spark_session_matches(true, None, &pk_a).is_err());
        assert!(check_spark_session_matches(true, Some(&pk_a), "").is_err());

        let cur_session = auth_store::session_generation();
        let prev_gen = SPARK_ENGINE_GEN.fetch_add(1, Ordering::SeqCst);
        let next_gen = prev_gen + 1;
        assert!(
            !is_engine_still_current(cur_session, prev_gen),
            "superseded SPARK_ENGINE_GEN must immediately fail is_engine_still_current"
        );
        assert!(
            !is_engine_still_current(cur_session.wrapping_add(1), next_gen),
            "mismatched session_generation must fail is_engine_still_current"
        );
        assert!(
            ensure_spark_session(cur_session.wrapping_add(1), &pk_a).is_err(),
            "stale session generation must fail ensure_spark_session"
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn get_active_engine_with_gen_fails_closed_when_disconnected() {
        assert!(get_active_engine_with_gen().await.is_err());
    }

    #[test]
    fn init_config_proxy_failure_transitions_loading_status_to_error() {
        let proxy_err = parse_native_proxy_url("http://127.0.0.1:8080")
            .expect_err("HTTP proxy scheme must fail closed for Spark");
        let mut status = SparkWalletStatus::Loading;
        let mut last_error = None;

        apply_init_error_to_fields(&mut status, &mut last_error, &proxy_err);

        assert_eq!(status, SparkWalletStatus::Error(proxy_err.clone()));
        assert_eq!(last_error, Some(proxy_err));
    }

    #[test]
    fn spark_needs_rekey_preserves_standalone_override_and_detects_seed_rotation() {
        let pk = "aa".repeat(32);
        let active = (pk.clone(), "deadbeef".to_string());

        // No active engine -> never auto-starts.
        assert!(!spark_needs_rekey(None, &pk, Some("cafebabe")));
        // Same owner + same resolved fingerprint (e.g. standalone override unaffected by unified rotation) -> no-op.
        assert!(!spark_needs_rekey(
            Some(&active),
            &pk.to_uppercase(),
            Some("deadbeef"),
        ));
        // Effective seed changed -> must rekey.
        assert!(spark_needs_rekey(Some(&active), &pk, Some("cafebabe")));
        // Active seed removed -> must disconnect.
        assert!(spark_needs_rekey(Some(&active), &pk, None));
    }

    #[test]
    fn spark_asset_holdings_summary_tracks_balance_tokens_deposits_and_recoverable_funds() {
        let empty = nostrblue_spark::SparkWalletSnapshot::default();
        let summary_empty = SparkAssetHoldingsSummary::from_snapshot(&empty);
        assert!(!summary_empty.has_any_assets());
        assert!(!summary_empty.has_non_btc_or_locked_assets());
        assert!(summary_empty.describe_blocking_assets(true).is_none());

        let mut snap = nostrblue_spark::SparkWalletSnapshot {
            balance_sats: 12_500,
            recoverable_funds_sats: 4_000,
            ..Default::default()
        };
        snap.tokens.push(nostrblue_spark::SparkTokenHolding {
            token_identifier: "tok1".into(),
            name: "USD".into(),
            ticker: "USDB".into(),
            decimals: 2,
            raw_balance_str: "500".into(),
            formatted_balance: "5.00".into(),
        });
        snap.tokens.push(nostrblue_spark::SparkTokenHolding {
            token_identifier: "tok0".into(),
            name: "Zero".into(),
            ticker: "Z".into(),
            decimals: 0,
            raw_balance_str: "0".into(),
            formatted_balance: "0".into(),
        });
        snap.unclaimed_deposits
            .push(nostrblue_spark::SparkUnclaimedDeposit {
                txid: "11".repeat(32),
                vout: 0,
                amount_sats: 50_000,
                is_mature: true,
                claim_error: None,
                refund_txid: None,
                is_claim_submitted: false,
                is_already_claimed: false,
            });

        let summary = SparkAssetHoldingsSummary::from_snapshot(&snap);
        assert_eq!(summary.balance_sats, 12_500);
        assert_eq!(summary.token_count, 1);
        assert_eq!(summary.unclaimed_deposit_count, 1);
        assert_eq!(summary.recoverable_funds_sats, 4_000);
        assert!(summary.has_any_assets());
        assert!(summary.has_non_btc_or_locked_assets());

        let non_btc_desc = summary.describe_blocking_assets(false).unwrap();
        assert!(!non_btc_desc.contains("12500"));
        assert!(non_btc_desc.contains("1 Spark token"));
        assert!(non_btc_desc.contains("1 unclaimed Bitcoin L1 deposit"));
        assert!(non_btc_desc.contains("4000 sats recoverable"));

        let full_desc = summary.describe_blocking_assets(true).unwrap();
        assert!(full_desc.contains("12500 sats spendable"));
    }

    #[test]
    fn clear_standalone_spark_archives_before_deleting_and_fails_closed_on_errors() {
        const PHRASE: &str =
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

        // 1. Storage read error -> fail closed, never delete.
        let mut deleted = false;
        let err = archive_and_delete_standalone_spark_with(
            || Err("vault locked".to_string()),
            |_| panic!("archive must not run on load error"),
            || {
                deleted = true;
                Ok(())
            },
        );
        assert!(err.is_err());
        assert!(!deleted);

        // 2. Archive error -> fail closed, never delete.
        let err = archive_and_delete_standalone_spark_with(
            || Ok(Some(ZeroizeString::from(PHRASE))),
            |_| Err("archive disk full".to_string()),
            || {
                deleted = true;
                Ok(())
            },
        );
        assert!(err.is_err());
        assert!(!deleted);

        // 3. Normal removal -> archives FIRST, then deletes!
        let events = std::cell::RefCell::new(Vec::<(&'static str, String)>::new());
        let archived = archive_and_delete_standalone_spark_with(
            || Ok(Some(ZeroizeString::from(PHRASE))),
            |p| {
                events.borrow_mut().push(("archive", p.to_string()));
                Ok(())
            },
            || {
                events.borrow_mut().push(("delete", String::new()));
                Ok(())
            },
        )
        .expect("archive-then-delete must succeed");
        assert!(archived);
        assert_eq!(
            *events.borrow(),
            vec![
                ("archive", PHRASE.to_string()),
                ("delete", String::new()),
            ]
        );
    }
}
