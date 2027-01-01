use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use nwc::prelude::*;
use std::str::FromStr;
use std::sync::Arc;

const LEGACY_STORAGE_KEY_NWC_URI: &str = "nwc_uri";
const STORAGE_KEY_NWC_URI_PREFIX: &str = "nwc_uri_v1/";
const AUTH_STORAGE_KEY_NPUB: &str = "nostr_npub";
/// Connection status for NWC
#[derive(Clone, Debug, PartialEq)]
pub enum ConnectionStatus {
    Disconnected,
    Connecting,
    Connected,
    Error(String),
}
/// Global NWC client
pub static NWC_CLIENT: GlobalSignal<Option<Arc<NostrWalletConnect>>> = Signal::global(|| None);
/// Connection status
pub static NWC_STATUS: GlobalSignal<ConnectionStatus> =
    Signal::global(|| ConnectionStatus::Disconnected);
/// Cached wallet balance in millisatoshis
pub static NWC_BALANCE: GlobalSignal<Option<u64>> = Signal::global(|| None);
/// Metadata reported by the connected NWC service (`get_info` + `kind:13194`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NwcWalletInfo {
    pub alias: Option<String>,
    pub methods: Vec<String>,
    pub network: Option<String>,
    pub pubkey: Option<String>,
    /// Optional NIP-47 extensions advertised by the wallet's `kind:13194` info event (e.g. `"nwc-06"`).
    pub extensions: Vec<String>,
    /// Negotiated NIP-47 cipher from `kind:13194` `encryption` tag (defaults to NIP-04 when absent).
    pub cipher: Option<nostr::nips::nip47::Nip47Ciphers>,
}
/// Cached wallet metadata from NIP-47 `get_info`.
pub static NWC_INFO: GlobalSignal<Option<NwcWalletInfo>> = Signal::global(|| None);
/// Monotonic counter bumped whenever the active NWC client connects, switches,
/// disconnects, or resets so mounted UI workspaces can cancel stale polls and
/// clear wallet-scoped state.
pub static NWC_CONNECTION_GEN: GlobalSignal<u64> = Signal::global(|| 0);
static NWC_STORAGE_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));
static NWC_STORAGE_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Tracks whether the currently active NWC session was established with
/// `remember_wallet = true` so `reapply_proxy()` preserves ephemeral sessions
/// without accidentally persisting their URI to storage.
static NWC_REMEMBER_WALLET: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// Deduplicates concurrent `restore_connection()` calls (e.g. `main.rs` boot
/// restore racing `auth_store::warmup::run_post_login_init`) for the same
/// `(session_generation, pubkey_hex)`.
static NWC_RESTORE_IN_FLIGHT: std::sync::LazyLock<std::sync::Mutex<Option<(u64, String)>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(None));

struct NwcRestoreGuard {
    key: (u64, String),
}

impl NwcRestoreGuard {
    fn try_acquire(session_gen: u64, pk_lower: &str) -> Option<Self> {
        let key = (session_gen, pk_lower.to_string());
        let mut guard = NWC_RESTORE_IN_FLIGHT
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if guard.as_ref() == Some(&key) {
            return None;
        }
        *guard = Some(key.clone());
        Some(Self { key })
    }
}

impl Drop for NwcRestoreGuard {
    fn drop(&mut self) {
        let mut guard = NWC_RESTORE_IN_FLIGHT
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if guard.as_ref() == Some(&self.key) {
            *guard = None;
        }
    }
}

fn clear_restore_in_flight() {
    let mut guard = NWC_RESTORE_IN_FLIGHT
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    *guard = None;
}

fn bump_connection_gen() {
    if dioxus::core::Runtime::try_current().is_some() {
        let next = NWC_CONNECTION_GEN.peek().wrapping_add(1);
        *NWC_CONNECTION_GEN.write() = next;
    }
}

fn normalize_pubkey_hex(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(trimmed.to_ascii_lowercase());
    }
    nostr::key::PublicKey::parse(trimmed)
        .ok()
        .map(|pk| pk.to_hex())
}

pub(crate) fn nwc_uri_storage_key(pubkey_hex: &str) -> Option<String> {
    let pk_lower = normalize_pubkey_hex(pubkey_hex)?;
    Some(format!("{STORAGE_KEY_NWC_URI_PREFIX}{pk_lower}"))
}

/// Active signed-in account's lowercase hex pubkey, gated strictly on
/// `HAS_SIGNER` + `is_authenticated` + active pubkey.
fn active_signed_in_pubkey_hex() -> Option<String> {
    dioxus::core::Runtime::try_current()?;
    if !*crate::stores::nostr_client::HAS_SIGNER.peek() {
        return None;
    }
    let auth = crate::stores::auth_store::AUTH_STATE.peek();
    if !auth.is_authenticated {
        return None;
    }
    auth.pubkey.as_deref().and_then(normalize_pubkey_hex)
}

trait NwcSecretBackend {
    fn get_scoped(&self, scoped_key: &str) -> Option<String>;
    fn set_scoped(&mut self, scoped_key: &str, value: &str) -> std::result::Result<(), String>;
    fn get_legacy(&self) -> Option<String>;
    fn delete_legacy(&mut self);
    fn stored_owner_pubkey(&self) -> Option<String>;
}

struct PlatformNwcSecretBackend {
    mutated_secure_storage: bool,
}

impl PlatformNwcSecretBackend {
    fn new() -> Self {
        Self {
            mutated_secure_storage: false,
        }
    }
}

impl NwcSecretBackend for PlatformNwcSecretBackend {
    fn get_scoped(&self, scoped_key: &str) -> Option<String> {
        crate::platform::secure_storage::get_or_migrate(scoped_key)
    }

    fn set_scoped(&mut self, scoped_key: &str, value: &str) -> std::result::Result<(), String> {
        crate::platform::secure_storage::set_secret(scoped_key, value)?;
        self.mutated_secure_storage = true;
        Ok(())
    }

    fn get_legacy(&self) -> Option<String> {
        if let Some(val) = crate::platform::secure_storage::get_secret(LEGACY_STORAGE_KEY_NWC_URI) {
            let trimmed = val.trim().to_string();
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
        if let Some(val) = crate::platform::storage::get::<String>(LEGACY_STORAGE_KEY_NWC_URI)
            .ok()
            .or_else(|| crate::platform::storage::get_string(LEGACY_STORAGE_KEY_NWC_URI))
        {
            let trimmed = val.trim().to_string();
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
        #[cfg(feature = "native")]
        {
            let legacy_path = crate::platform::storage::data_dir().join("nwc_uri.secure");
            if let Ok(legacy) = std::fs::read_to_string(&legacy_path) {
                let trimmed = legacy.trim().to_string();
                if !trimmed.is_empty() {
                    return Some(trimmed);
                }
            }
        }
        None
    }

    fn delete_legacy(&mut self) {
        let _ = crate::platform::storage::delete(LEGACY_STORAGE_KEY_NWC_URI);
        let _ = crate::platform::secure_storage::delete_secret(LEGACY_STORAGE_KEY_NWC_URI);
        self.mutated_secure_storage = true;
        #[cfg(feature = "native")]
        {
            let legacy_path = crate::platform::storage::data_dir().join("nwc_uri.secure");
            let _ = std::fs::remove_file(legacy_path);
        }
    }

    fn stored_owner_pubkey(&self) -> Option<String> {
        crate::platform::storage::get::<String>(AUTH_STORAGE_KEY_NPUB)
            .ok()
            .or_else(|| crate::platform::storage::get_string(AUTH_STORAGE_KEY_NPUB))
    }
}

/// Pure, unit-testable scoped loader and guarded one-time legacy migrator.
///
/// - Reads `nwc_uri_v1/{pk_lower}` first (scrubbing any lingering legacy global slot).
/// - Migrates legacy unscoped `"nwc_uri"` / `nwc_uri.secure` ONLY when
///   `STORAGE_KEY_NPUB` matches `pk_lower`, immediately deleting the global slot/file.
/// - Scrubs any orphaned legacy unscoped key when `STORAGE_KEY_NPUB` is absent or
///   belongs to a different account.
fn load_or_migrate_nwc_uri_with_backend(
    pubkey_hex: &str,
    backend: &mut impl NwcSecretBackend,
) -> Option<String> {
    let pk_lower = normalize_pubkey_hex(pubkey_hex)?;
    let scoped_key = format!("{STORAGE_KEY_NWC_URI_PREFIX}{pk_lower}");
    if let Some(val) = backend
        .get_scoped(&scoped_key)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        if backend.get_legacy().is_some() {
            backend.delete_legacy();
        }
        return Some(val);
    }

    let legacy_val = backend
        .get_legacy()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())?;
    let stored_owner = backend
        .stored_owner_pubkey()
        .and_then(|raw| normalize_pubkey_hex(&raw));
    if stored_owner.as_deref() == Some(pk_lower.as_str()) {
        match backend.set_scoped(&scoped_key, &legacy_val) {
            Ok(()) => {
                backend.delete_legacy();
                log::info!("Migrated legacy unscoped NWC URI to per-account secure storage");
                Some(legacy_val)
            }
            Err(e) => {
                log::warn!("Failed to migrate legacy NWC URI to scoped storage: {e}");
                None
            }
        }
    } else {
        log::warn!(
            "Scrubbing orphaned legacy unscoped NWC URI (stored owner does not match active account)"
        );
        backend.delete_legacy();
        None
    }
}

fn load_nwc_uri_secure_for_pubkey(pk_lower: &str) -> (Option<String>, bool) {
    let mut backend = PlatformNwcSecretBackend::new();
    let val = load_or_migrate_nwc_uri_with_backend(pk_lower, &mut backend);
    (val, backend.mutated_secure_storage)
}

fn scrub_legacy_unscoped_nwc_uri_sync() {
    let _ = crate::platform::storage::delete(LEGACY_STORAGE_KEY_NWC_URI);
    let _ = crate::platform::secure_storage::delete_secret(LEGACY_STORAGE_KEY_NWC_URI);
    #[cfg(feature = "native")]
    {
        let legacy_path = crate::platform::storage::data_dir().join("nwc_uri.secure");
        let _ = std::fs::remove_file(legacy_path);
    }
}

async fn scrub_legacy_unscoped_nwc_uri_locked() {
    let _ = crate::platform::storage::delete(LEGACY_STORAGE_KEY_NWC_URI);
    let _ = crate::platform::secure_storage::delete_secret_async(LEGACY_STORAGE_KEY_NWC_URI).await;
    #[cfg(feature = "native")]
    {
        let legacy_path = crate::platform::storage::data_dir().join("nwc_uri.secure");
        let _ = std::fs::remove_file(legacy_path);
    }
}

/// Scrub any orphaned legacy unscoped `"nwc_uri"` / `nwc_uri.secure` if the
/// stored `nostr_npub` owner is absent or does not match `incoming_pubkey_hex`.
pub(crate) async fn scrub_legacy_nwc_uri_if_owner_mismatch(incoming_pubkey_hex: &str) {
    let incoming_norm = normalize_pubkey_hex(incoming_pubkey_hex);
    let _guard = NWC_STORAGE_LOCK.lock().await;
    let stored_owner = crate::platform::storage::get::<String>(AUTH_STORAGE_KEY_NPUB)
        .ok()
        .or_else(|| crate::platform::storage::get_string(AUTH_STORAGE_KEY_NPUB))
        .and_then(|raw| normalize_pubkey_hex(&raw));
    if incoming_norm.is_none() || stored_owner != incoming_norm {
        scrub_legacy_unscoped_nwc_uri_locked().await;
    }
}

/// Persist an NWC URI strictly under `nwc_uri_v1/{pk_lower}` for an explicit
/// `pubkey_hex` (enabling Google Drive backup restore before `write_auth_state`).
///
/// When `expected_session_gen` is `Some`, re-checks `session_current` under
/// `NWC_STORAGE_LOCK` so a superseded session can never write into storage.
pub(crate) async fn save_nwc_uri_secure_for_pubkey_async(
    pubkey_hex: &str,
    uri: &str,
    expected_session_gen: Option<u64>,
) -> std::result::Result<(), String> {
    let Some(scoped_key) = nwc_uri_storage_key(pubkey_hex) else {
        return Err("Sign in with a valid account before saving an NWC wallet".to_string());
    };
    let _guard = NWC_STORAGE_LOCK.lock().await;
    if let Some(expected_gen) = expected_session_gen
        && !crate::stores::auth_store::session_current(expected_gen)
    {
        return Err("Session changed while saving NWC wallet".to_string());
    }
    NWC_STORAGE_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    crate::platform::secure_storage::set_secret_async(&scoped_key, uri).await?;
    scrub_legacy_unscoped_nwc_uri_locked().await;
    Ok(())
}

async fn load_nwc_uri_secure_for_pubkey_async(pk_lower: &str) -> Option<String> {
    let _guard = NWC_STORAGE_LOCK.lock().await;
    let pk_owned = pk_lower.to_string();
    #[cfg(feature = "native")]
    let (val, _mutated) = tokio::task::spawn_blocking(move || load_nwc_uri_secure_for_pubkey(&pk_owned))
        .await
        .ok()
        .unwrap_or((None, false));
    #[cfg(not(feature = "native"))]
    let (val, mutated) = load_nwc_uri_secure_for_pubkey(&pk_owned);
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    if mutated {
        let _ = crate::platform::secure_storage::flush_web_vault().await;
    }
    #[cfg(all(not(feature = "native"), not(all(feature = "web", target_arch = "wasm32"))))]
    let _ = mutated;
    val
}

async fn delete_nwc_uri_secure_for_pubkey_locked(pk_lower: Option<&str>) {
    if let Some(scoped_key) = pk_lower.and_then(nwc_uri_storage_key) {
        let _ = crate::platform::storage::delete(&scoped_key);
        let _ = crate::platform::secure_storage::delete_secret_async(&scoped_key).await;
    }
    scrub_legacy_unscoped_nwc_uri_locked().await;
}

async fn delete_nwc_uri_secure_for_pubkey_async(
    pk_lower: Option<&str>,
    expected_session_gen: Option<u64>,
) {
    let _guard = NWC_STORAGE_LOCK.lock().await;
    if let Some(expected_gen) = expected_session_gen
        && !crate::stores::auth_store::session_current(expected_gen)
    {
        log::debug!("Skipping stale NWC secret delete after session change");
        return;
    }
    delete_nwc_uri_secure_for_pubkey_locked(pk_lower).await;
}

async fn delete_nwc_uri_secure_for_pubkey_if_gen(pk_lower: Option<String>, expected_gen: u64) {
    let _guard = NWC_STORAGE_LOCK.lock().await;
    if NWC_STORAGE_GEN.load(std::sync::atomic::Ordering::SeqCst) != expected_gen {
        log::debug!("Skipping stale NWC secret delete superseded by a newer save");
        return;
    }
    delete_nwc_uri_secure_for_pubkey_locked(pk_lower.as_deref()).await;
}

/// Synchronously delete a removed account's persisted `nwc_uri_v1/{pk}` secret
/// (called from `account_roster::remove_account`).
pub fn delete_nwc_uri_for_account(pubkey_hex: &str) {
    let Some(pk_lower) = normalize_pubkey_hex(pubkey_hex) else {
        return;
    };
    let scoped_key = format!("{STORAGE_KEY_NWC_URI_PREFIX}{pk_lower}");
    let _ = crate::platform::storage::delete(&scoped_key);
    let _ = crate::platform::secure_storage::delete_secret(&scoped_key);
    let stored_owner = crate::platform::storage::get::<String>(AUTH_STORAGE_KEY_NPUB)
        .ok()
        .or_else(|| crate::platform::storage::get_string(AUTH_STORAGE_KEY_NPUB))
        .and_then(|raw| normalize_pubkey_hex(&raw));
    if stored_owner.as_deref() == Some(pk_lower.as_str()) {
        scrub_legacy_unscoped_nwc_uri_sync();
    }
}

/// Asynchronously delete a removed account's persisted `nwc_uri_v1/{pk}` secret
/// and flush WebCrypto IndexedDB vault writes (called from `account_roster::remove_account`).
pub async fn delete_nwc_uri_for_account_async(pubkey_hex: &str) {
    let Some(pk_lower) = normalize_pubkey_hex(pubkey_hex) else {
        return;
    };
    let _guard = NWC_STORAGE_LOCK.lock().await;
    let scoped_key = format!("{STORAGE_KEY_NWC_URI_PREFIX}{pk_lower}");
    let _ = crate::platform::storage::delete(&scoped_key);
    let _ = crate::platform::secure_storage::delete_secret_async(&scoped_key).await;
    let stored_owner = crate::platform::storage::get::<String>(AUTH_STORAGE_KEY_NPUB)
        .ok()
        .or_else(|| crate::platform::storage::get_string(AUTH_STORAGE_KEY_NPUB))
        .and_then(|raw| normalize_pubkey_hex(&raw));
    if stored_owner.as_deref() == Some(pk_lower.as_str()) {
        scrub_legacy_unscoped_nwc_uri_locked().await;
    }
}

/// Return the current reusable NWC URI from per-account secure storage for the
/// active signed-in user (gated on `HAS_SIGNER` + active pubkey).
///
/// This is intended for features that need to reuse the user's configured
/// wallet connection, such as PPQ auto-topup setup and encrypted cloud backups.
#[cfg_attr(not(feature = "ai_chat"), allow(dead_code))]
pub fn current_nwc_uri() -> Option<String> {
    let pk_lower = active_signed_in_pubkey_hex()?;
    let (val, _mutated) = load_nwc_uri_secure_for_pubkey(&pk_lower);
    val
}

/// Validate that an NWC wallet reports Bitcoin mainnet (or omits the optional
/// NIP-47 `network` field). Rejects testnet, signet, regtest, and unknown
/// non-mainnet networks so funds/invoices cannot be mixed across networks.
fn validate_nwc_mainnet(network: Option<&str>) -> std::result::Result<(), String> {
    let Some(raw) = network.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let lower = raw.to_ascii_lowercase();
    if matches!(lower.as_str(), "mainnet" | "bitcoin" | "main" | "btc") {
        Ok(())
    } else {
        Err(format!(
            "Unsupported NWC wallet network '{raw}': only Bitcoin mainnet wallets are supported"
        ))
    }
}

/// Connect to NWC using a connection URI
/// If remember_wallet is true, the URI will be stored securely under `nwc_uri_v1/{pk_lower}`
pub async fn connect_nwc(
    uri_string: &str,
    remember_wallet: bool,
) -> std::result::Result<(), String> {
    let session_gen = crate::stores::auth_store::session_generation();
    let active_pk = active_signed_in_pubkey_hex();
    if remember_wallet && active_pk.is_none() {
        let error_msg =
            "Sign in with a Nostr signer before saving an NWC wallet connection.".to_string();
        *NWC_STATUS.write() = ConnectionStatus::Error(error_msg.clone());
        return Err(error_msg);
    }
    NWC_STATUS.write().clone_from(&ConnectionStatus::Connecting);
    let uri = NostrWalletConnectUri::from_str(uri_string.trim()).map_err(|e| {
        let error_msg = format!("Invalid NWC URI: {}", e);
        *NWC_STATUS.write() = ConnectionStatus::Error(error_msg.clone());
        error_msg
    })?;
    // Use a 60-second NWC request timeout so multi-hop Lightning routes and
    // Mostro hold invoices don't spuriously time out at the 10-second default.
    // Route NWC relay traffic through the active native SOCKS5/Tor proxy when set.
    let nwc = NostrWalletConnect::builder(uri)
        .timeout(std::time::Duration::from_secs(60))
        .relay(crate::stores::nostr_client::active_relay_options_with_proxy())
        .build();
    // Wrap `get_info()` in a bounded 20-second timeout because `nwc 0.45.3`'s
    // internal `get_wallet_cipher()` relay fetch has no upper timeout.
    let info_result = {
        use futures::future::{select, Either};
        let req = std::pin::pin!(async { nwc.get_info().await });
        let timer = std::pin::pin!(crate::platform::timer::sleep_ms(20_000));
        match select(req, timer).await {
            Either::Left((res, _)) => res.map_err(|e| format!("Failed to connect to wallet: {}", e)),
            Either::Right((_, _)) => {
                Err("Timed out connecting to NWC wallet (20s)".to_string())
            }
        }
    };
    match info_result {
        Ok(info) => {
            if !crate::stores::auth_store::session_current(session_gen) {
                nwc.shutdown().await;
                return Err("Session changed while connecting NWC wallet".to_string());
            }
            if let Err(net_err) = validate_nwc_mainnet(info.network.as_deref()) {
                nwc.shutdown().await;
                if crate::stores::auth_store::session_current(session_gen) {
                    *NWC_STATUS.write() = ConnectionStatus::Error(net_err.clone());
                }
                return Err(net_err);
            }
            log::info!(
                "Connected to NWC wallet: {}",
                info.alias.as_deref().unwrap_or("Unknown")
            );
            if remember_wallet {
                let Some(ref pk_lower) = active_pk else {
                    nwc.shutdown().await;
                    let err = "Sign in with a Nostr signer before saving an NWC wallet connection."
                        .to_string();
                    if crate::stores::auth_store::session_current(session_gen) {
                        *NWC_STATUS.write() = ConnectionStatus::Error(err.clone());
                    }
                    return Err(err);
                };
                if let Err(e) = save_nwc_uri_secure_for_pubkey_async(
                    pk_lower,
                    uri_string.trim(),
                    Some(session_gen),
                )
                .await
                {
                    nwc.shutdown().await;
                    if crate::stores::auth_store::session_current(session_gen) {
                        *NWC_STATUS.write() = ConnectionStatus::Error(e.clone());
                    }
                    return Err(e);
                }
            } else if active_pk.is_some() {
                delete_nwc_uri_secure_for_pubkey_async(active_pk.as_deref(), Some(session_gen))
                    .await;
            }
            if !crate::stores::auth_store::session_current(session_gen) {
                nwc.shutdown().await;
                return Err("Session changed while saving NWC wallet".to_string());
            }
            let (negotiated_cipher, advertised_extensions) = inspect_wallet_info_event(&nwc).await;
            if !crate::stores::auth_store::session_current(session_gen) {
                nwc.shutdown().await;
                return Err("Session changed while reading NWC wallet capabilities".to_string());
            }
            let wallet_info = NwcWalletInfo {
                alias: info.alias.clone(),
                methods: info.methods.iter().map(ToString::to_string).collect(),
                network: info.network.clone(),
                pubkey: info.pubkey.clone(),
                extensions: advertised_extensions,
                cipher: negotiated_cipher,
            };
            NWC_REMEMBER_WALLET.store(remember_wallet, std::sync::atomic::Ordering::SeqCst);
            let prev = NWC_CLIENT.write().replace(Arc::new(nwc));
            if let Some(old) = prev {
                crate::platform::spawn::spawn_forever_catch_unwind("nwc_shutdown", async move {
                    old.shutdown().await;
                });
            }
            *NWC_INFO.write() = Some(wallet_info);
            *NWC_STATUS.write() = ConnectionStatus::Connected;
            bump_connection_gen();
            crate::platform::spawn::spawn_forever_catch_unwind("nwc_refresh_balance", async {
                let _ = refresh_balance().await;
            });
            Ok(())
        }
        Err(error_msg) => {
            nwc.shutdown().await;
            if crate::stores::auth_store::session_current(session_gen) {
                *NWC_STATUS.write() = ConnectionStatus::Error(error_msg.clone());
            }
            Err(error_msg)
        }
    }
}
/// Reconnect the active NWC wallet transport after a native SOCKS5/Tor proxy
/// change so subsequent wallet RPCs use the updated proxy.
///
/// Extracts the URI directly from the live `NWC_CLIENT` when connected so
/// ephemeral (`remember_wallet = false`) sessions are also reconnected through
/// the proxy without persisting their URI to storage, and shuts down/clears the
/// pre-proxy client BEFORE reconnecting so proxy failures fail closed.
pub async fn reapply_proxy() -> std::result::Result<(), String> {
    let session_gen = crate::stores::auth_store::session_generation();
    let active_client = NWC_CLIENT.write().take();
    let (uri, remember_wallet) = if let Some(old_client) = active_client {
        let active_uri = old_client.uri().to_string();
        let remember = NWC_REMEMBER_WALLET.load(std::sync::atomic::Ordering::SeqCst);
        // Fail-closed: clear live status/metadata and shut down the old
        // pre-proxy client BEFORE reconnecting so clearnet traffic can never
        // stay live if the proxy reconnect fails.
        *NWC_BALANCE.write() = None;
        *NWC_INFO.write() = None;
        *NWC_STATUS.write() = ConnectionStatus::Connecting;
        bump_connection_gen();
        old_client.shutdown().await;
        if !crate::stores::auth_store::session_current(session_gen) {
            return Ok(());
        }
        (active_uri, remember)
    } else {
        let Some(pk_lower) = active_signed_in_pubkey_hex() else {
            return Ok(());
        };
        let Some(stored_uri) = load_nwc_uri_secure_for_pubkey_async(&pk_lower).await else {
            return Ok(());
        };
        if !crate::stores::auth_store::session_current(session_gen) {
            return Ok(());
        }
        (stored_uri, true)
    };

    match connect_nwc(&uri, remember_wallet).await {
        Ok(()) => Ok(()),
        Err(e) => {
            let msg = format!(
                "NWC wallet disconnected after proxy change (reconnect failed: {e})"
            );
            if crate::stores::auth_store::session_current(session_gen) {
                *NWC_CLIENT.write() = None;
                *NWC_BALANCE.write() = None;
                *NWC_INFO.write() = None;
                *NWC_STATUS.write() = ConnectionStatus::Error(msg.clone());
                bump_connection_gen();
            }
            Err(msg)
        }
    }
}

/// Disconnect from NWC asynchronously, awaiting secure-storage deletion when
/// `preserve_storage == false` (explicit user disconnect).
///
/// When `preserve_storage == true` (logout, account switch, vault lock),
/// immediately tears down in-memory client/status/balance/info while preserving
/// the account's scoped `nwc_uri_v1/{pk}` in encrypted storage.
pub async fn disconnect_nwc_async(preserve_storage: bool) {
    let target_pk = active_signed_in_pubkey_hex();
    clear_restore_in_flight();
    NWC_REMEMBER_WALLET.store(false, std::sync::atomic::Ordering::SeqCst);
    let prev = NWC_CLIENT.write().take();
    if let Some(old) = prev {
        crate::platform::spawn::spawn_forever_catch_unwind("nwc_shutdown", async move {
            old.shutdown().await;
        });
    }
    *NWC_STATUS.write() = ConnectionStatus::Disconnected;
    *NWC_BALANCE.write() = None;
    *NWC_INFO.write() = None;
    bump_connection_gen();
    if !preserve_storage {
        crate::stores::wallet_balance_cache::clear_nwc_sats();
        NWC_STORAGE_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        delete_nwc_uri_secure_for_pubkey_async(target_pk.as_deref(), None).await;
    }
    log::info!("Disconnected from NWC wallet");
}

/// Disconnect from NWC (synchronous UI entrypoint).
/// If `preserve_storage` is true, the account's scoped URI is kept for reconnection.
/// If `preserve_storage` is false (explicit user Disconnect), the account's
/// scoped `nwc_uri_v1/{pk}` secret is deleted from secure storage.
pub fn disconnect_nwc(preserve_storage: bool) {
    let target_pk = active_signed_in_pubkey_hex();
    clear_restore_in_flight();
    NWC_REMEMBER_WALLET.store(false, std::sync::atomic::Ordering::SeqCst);
    let prev = NWC_CLIENT.write().take();
    if let Some(old) = prev {
        crate::platform::spawn::spawn_forever_catch_unwind("nwc_shutdown", async move {
            old.shutdown().await;
        });
    }
    *NWC_STATUS.write() = ConnectionStatus::Disconnected;
    *NWC_BALANCE.write() = None;
    *NWC_INFO.write() = None;
    bump_connection_gen();
    if !preserve_storage {
        crate::stores::wallet_balance_cache::clear_nwc_sats();
        let gen_stamp = NWC_STORAGE_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        if let Some(ref scoped_key) = target_pk.as_deref().and_then(nwc_uri_storage_key) {
            let _ = crate::platform::storage::delete(scoped_key);
        }
        let _ = crate::platform::storage::delete(LEGACY_STORAGE_KEY_NWC_URI);
        crate::platform::spawn::spawn_forever_catch_unwind("nwc_delete_secret", async move {
            delete_nwc_uri_secure_for_pubkey_if_gen(target_pk, gen_stamp).await;
        });
    }
    log::info!("Disconnected from NWC wallet");
}

/// Pure-memory reset for all NWC signals during logout / vault lock (`account_reset.rs`).
/// Performs zero storage I/O and preserves scoped `nwc_uri_v1/{pk}` in encrypted storage.
pub fn reset_nwc_memory() {
    NWC_REMEMBER_WALLET.store(false, std::sync::atomic::Ordering::SeqCst);
    clear_restore_in_flight();
    if dioxus::core::Runtime::try_current().is_some() {
        let prev = NWC_CLIENT.write().take();
        #[cfg(not(test))]
        if let Some(old) = prev {
            crate::platform::spawn::spawn_forever_catch_unwind("nwc_shutdown", async move {
                old.shutdown().await;
            });
        }
        #[cfg(test)]
        drop(prev);
        *NWC_STATUS.write() = ConnectionStatus::Disconnected;
        *NWC_BALANCE.write() = None;
        *NWC_INFO.write() = None;
        bump_connection_gen();
    }
}

/// Teardown invoked when auth state is cleared (including boot-restore failures):
/// resets all in-memory NWC state and scrubs any orphaned legacy unscoped `"nwc_uri"`.
pub fn on_auth_cleared() {
    reset_nwc_memory();
    scrub_legacy_unscoped_nwc_uri_sync();
}

/// Restore NWC connection from per-account secure storage (`nwc_uri_v1/{pk}`).
///
/// Strictly gated on `HAS_SIGNER` + authenticated active pubkey + no pending
/// password unlock prompt, and deduplicated across concurrent boot/warmup callers.
pub async fn restore_connection() {
    let session_gen = crate::stores::auth_store::session_generation();
    let Some(pk_lower) = active_signed_in_pubkey_hex() else {
        log::debug!("Skipping NWC restore: no active signed-in session with signer");
        return;
    };
    if crate::stores::auth_store::PASSWORD_PROMPT.peek().required {
        log::debug!("Skipping NWC restore: awaiting key unlock password prompt");
        return;
    }
    if NWC_CLIENT.peek().is_some() {
        log::debug!("Skipping NWC restore: NWC client already connected");
        return;
    }
    let Some(_restore_guard) = NwcRestoreGuard::try_acquire(session_gen, &pk_lower) else {
        log::debug!("Skipping duplicate NWC restore already in flight for current session");
        return;
    };
    let stored_uri = load_nwc_uri_secure_for_pubkey_async(&pk_lower).await;
    if !crate::stores::auth_store::session_current(session_gen) {
        return;
    }
    if NWC_CLIENT.peek().is_some()
        || active_signed_in_pubkey_hex().as_deref() != Some(pk_lower.as_str())
    {
        return;
    }
    match stored_uri {
        Some(uri) => {
            log::info!("Restoring NWC connection from per-account secure storage");
            if let Err(e) = connect_nwc(&uri, true).await {
                log::warn!("Failed to restore NWC connection: {}", e);
                if crate::stores::auth_store::session_current(session_gen) {
                    disconnect_nwc(true);
                }
            }
        }
        None => {
            log::debug!("No NWC connection to restore for active account");
        }
    }
}
/// Get wallet balance in millisatoshis
pub async fn get_balance() -> std::result::Result<u64, String> {
    let client = NWC_CLIENT.peek().clone().ok_or("NWC not connected")?;
    let response = client
        .get_balance()
        .await
        .map_err(|e| format!("Failed to get balance: {}", e))?;
    Ok(response.balance)
}
/// Refresh the cached balance (guarded by session generation and active client
/// identity so stale in-flight responses from a prior account or connection
/// never overwrite the new session's balance).
pub async fn refresh_balance() -> std::result::Result<(), String> {
    let session_gen = crate::stores::auth_store::session_generation();
    let client = NWC_CLIENT.peek().clone().ok_or("NWC not connected")?;
    let response = match client.get_balance().await {
        Ok(resp) => resp,
        Err(e) => {
            let msg = format!("Failed to get balance: {}", e);
            log::error!("{}", msg);
            return Err(msg);
        }
    };
    if !crate::stores::auth_store::session_current(session_gen) {
        log::debug!("Discarding stale NWC balance refresh after session change");
        return Ok(());
    }
    let still_active_client = NWC_CLIENT
        .peek()
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, &client));
    if !still_active_client {
        log::debug!("Discarding stale NWC balance refresh after NWC client replacement");
        return Ok(());
    }
    let balance = response.balance;
    *NWC_BALANCE.write() = Some(balance);
    crate::stores::wallet_balance_cache::update_nwc_sats(balance / 1000);
    Ok(())
}
/// Outcome of an NWC invoice payment with NIP-47 `lookup_invoice` verification
/// on errors to prevent double-paying after transport timeouts/dropped responses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NwcPayOutcome {
    /// Wallet confirmed payment settled or accepted (including hold invoices).
    Paid {
        preimage: Option<String>,
        fees_paid: Option<u64>,
    },
    /// Definitive non-payment (safe to fall back to WebLN/QR or retry).
    Failed(String),
    /// Payment may be in-flight or settled (pending, timeout/no-response, or
    /// unverifiable lookup). Callers MUST NOT silently fall back to another wallet!
    Ambiguous(String),
}

fn spawn_balance_refresh() {
    crate::platform::spawn::spawn_forever_catch_unwind("nwc_refresh_balance", async {
        let _ = refresh_balance().await;
    });
}

fn non_empty_preimage(preimage: &Option<String>) -> Option<String> {
    preimage
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_string)
}

/// Classify a NIP-47 `LookupInvoiceResponse` into a payment outcome, or `None`
/// when the wallet returned no definitive settlement or failure indicator.
///
/// Checks `status.state` **first** so failed/pending responses that echo a
/// sender-generated keysend preimage are never misclassified as `Paid`.
fn classify_lookup_status(
    status: &LookupInvoiceResponse,
    is_keysend: bool,
) -> Option<NwcPayOutcome> {
    use nostr::nips::nip47::TransactionState;
    let preimage = non_empty_preimage(&status.preimage);
    match status.state {
        Some(TransactionState::Settled | TransactionState::Accepted) => {
            Some(NwcPayOutcome::Paid {
                preimage,
                fees_paid: Some(status.fees_paid),
            })
        }
        Some(TransactionState::Pending) => Some(NwcPayOutcome::Ambiguous(
            "NWC payment is still pending at your wallet; check your wallet before retrying to prevent double payment.".to_string(),
        )),
        Some(TransactionState::Failed | TransactionState::Expired) => Some(NwcPayOutcome::Failed(
            "Wallet reported invoice payment failed or expired".to_string(),
        )),
        None => {
            if status.settled_at.is_some_and(|t| t.as_secs() > 0) {
                return Some(NwcPayOutcome::Paid {
                    preimage,
                    fees_paid: Some(status.fees_paid),
                });
            }
            if preimage.is_some() {
                if !is_keysend {
                    return Some(NwcPayOutcome::Paid {
                        preimage,
                        fees_paid: Some(status.fees_paid),
                    });
                }
                // For keysend, the sender supplied the preimage upfront; without
                // an explicit Settled state or non-zero `settled_at`, treat as Ambiguous.
                return Some(NwcPayOutcome::Ambiguous(
                    "Keysend lookup echoed preimage without a settled state or timestamp; check your wallet before retrying.".to_string(),
                ));
            }
            None
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NwcPayErrorTier {
    /// Tier 1: one of the 6 definitive pre-execution NIP-47 `ErrorCode`s.
    PreExecutionDefinitive,
    /// Tier 2: NIP-47 `[PaymentFailed]` without uncertain/in-flight/timeout wording.
    PaymentFailedClean,
    /// Tier 3: everything else — fails closed to `Ambiguous` unless `lookup_invoice`
    /// explicitly confirms `Failed` / `Expired`.
    Ambiguous,
}

fn extract_nip47_other_message(err: &nwc::error::Error) -> Option<String> {
    if err.kind() != nwc::error::ErrorKind::Protocol {
        return None;
    }
    let nostr_err = std::error::Error::source(err)
        .and_then(|src| src.downcast_ref::<nostr::error::Error>())?;
    if nostr_err.kind() != nostr::error::ErrorKind::Other {
        return None;
    }
    Some(nostr_err.to_string())
}

/// 3-tier fail-closed NIP-47 payment error classifier (`P0-08`).
///
/// - **Tier 1 (6 pre-execution `ErrorCode`s)**: `Protocol` wrapping inner
///   `nostr::error::ErrorKind::Other` ending with `" [InsufficientBalance]"`,
///   `" [QuotaExceeded]"`, `" [Restricted]"`, `" [Unauthorized]"`,
///   `" [RateLimited]"`, or `" [NotImplemented]"`.
/// - **Tier 2 (`[PaymentFailed]`)**: clean only when the message body contains
///   none of the uncertain/timeout/in-flight/pending/unknown/deadline/cancel indicators.
/// - **Tier 3**: all other errors (including `ErrorKind::Other`, `NoResponse`,
///   `Sdk`, `UnrelatedResponse`, `[Internal]`, `[Other]`, decrypt/JSON/malformed/
///   missing-preimage `Protocol` errors) fail closed to `Ambiguous`.
fn classify_nwc_error_tier(err: &nwc::error::Error) -> NwcPayErrorTier {
    let Some(msg) = extract_nip47_other_message(err) else {
        return NwcPayErrorTier::Ambiguous;
    };
    const TIER1_SUFFIXES: &[&str] = &[
        " [InsufficientBalance]",
        " [QuotaExceeded]",
        " [Restricted]",
        " [Unauthorized]",
        " [RateLimited]",
        " [NotImplemented]",
    ];
    if TIER1_SUFFIXES.iter().any(|suffix| msg.ends_with(suffix)) {
        return NwcPayErrorTier::PreExecutionDefinitive;
    }
    if let Some(body) = msg.strip_suffix(" [PaymentFailed]") {
        let lower = body.to_ascii_lowercase();
        const UNCERTAIN_WORDS: &[&str] = &[
            "timeout",
            "timed out",
            "in flight",
            "in-flight",
            "pending",
            "unknown",
            "deadline",
            "cancel",
        ];
        if !UNCERTAIN_WORDS.iter().any(|word| lower.contains(word)) {
            return NwcPayErrorTier::PaymentFailedClean;
        }
    }
    NwcPayErrorTier::Ambiguous
}

fn is_nwc_not_found_error(err: &nwc::error::Error) -> bool {
    extract_nip47_other_message(err).is_some_and(|msg| msg.ends_with(" [NotFound]"))
}

fn resolve_nwc_pay_error_outcome(
    pay_err: &nwc::error::Error,
    lookup_result: std::result::Result<LookupInvoiceResponse, nwc::error::Error>,
    is_keysend: bool,
) -> NwcPayOutcome {
    let err_msg = format!("{pay_err}");
    let tier = classify_nwc_error_tier(pay_err);
    let lookup_answered_not_found = match lookup_result {
        Ok(status) => {
            if let Some(outcome) = classify_lookup_status(&status, is_keysend) {
                return match outcome {
                    NwcPayOutcome::Failed(_) => NwcPayOutcome::Failed(err_msg),
                    other => other,
                };
            }
            false
        }
        Err(lookup_err) => {
            log::debug!("NWC lookup_invoice after pay error also failed: {lookup_err}");
            is_nwc_not_found_error(&lookup_err)
        }
    };

    match tier {
        NwcPayErrorTier::PreExecutionDefinitive => NwcPayOutcome::Failed(err_msg),
        NwcPayErrorTier::PaymentFailedClean if !is_keysend && lookup_answered_not_found => {
            NwcPayOutcome::Failed(err_msg)
        }
        NwcPayErrorTier::PaymentFailedClean | NwcPayErrorTier::Ambiguous => {
            if is_keysend {
                NwcPayOutcome::Ambiguous(format!(
                    "Keysend payment outcome could not be confirmed ({err_msg}). Check your wallet before retrying to avoid double payment."
                ))
            } else {
                NwcPayOutcome::Ambiguous(format!(
                    "NWC payment outcome could not be confirmed ({err_msg}). Check your wallet before retrying to avoid double payment."
                ))
            }
        }
    }
}

/// Pay a lightning invoice via NWC and verify any error against `lookup_invoice`
/// directly on the captured client handle before deciding whether fallback/retry is safe.
pub async fn pay_invoice_verified(invoice: String) -> NwcPayOutcome {
    let Some(client) = NWC_CLIENT.peek().clone() else {
        return NwcPayOutcome::Failed("NWC not connected".to_string());
    };
    let decoded_payment_hash = invoice
        .trim()
        .parse::<lightning_invoice::Bolt11Invoice>()
        .ok()
        .map(|inv| inv.payment_hash().to_string());
    let request = PayInvoiceRequest::new(&invoice);
    match client.pay_invoice(request).await {
        Ok(response) => {
            spawn_balance_refresh();
            NwcPayOutcome::Paid {
                preimage: non_empty_preimage(&Some(response.preimage)),
                fees_paid: response.fees_paid,
            }
        }
        Err(err) => {
            let tier = classify_nwc_error_tier(&err);
            log::warn!(
                "NWC pay_invoice returned error (tier={tier:?}): {err}; reconciling via captured client lookup_invoice"
            );
            let lookup_res = client
                .lookup_invoice(LookupInvoiceRequest {
                    invoice: Some(invoice),
                    payment_hash: decoded_payment_hash,
                })
                .timeout(std::time::Duration::from_secs(10))
                .await;
            let outcome = resolve_nwc_pay_error_outcome(&err, lookup_res, false);
            if matches!(outcome, NwcPayOutcome::Paid { .. }) {
                log::info!("NWC lookup_invoice confirmed payment settled/accepted");
                spawn_balance_refresh();
            }
            outcome
        }
    }
}

/// Pay a keysend payment via NWC using a pre-generated 32-byte preimage and
/// SHA-256 payment hash so ambiguous timeouts/errors can be verified via
/// `client.lookup_invoice(None, Some(payment_hash))` before declaring failure.
pub async fn pay_keysend_verified(
    pubkey: String,
    amount_msats: u64,
    tlv_records: Vec<KeysendTLVRecord>,
) -> NwcPayOutcome {
    use rand::RngCore;
    use sha2::{Digest, Sha256};

    let Some(client) = NWC_CLIENT.peek().clone() else {
        return NwcPayOutcome::Failed("NWC not connected".to_string());
    };

    let mut preimage_bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut preimage_bytes);
    let preimage_hex = hex::encode(preimage_bytes);
    let payment_hash_hex = hex::encode(Sha256::digest(preimage_bytes));

    let request = PayKeysendRequest {
        id: None,
        amount: amount_msats,
        pubkey,
        preimage: Some(preimage_hex),
        tlv_records,
    };

    match client.pay_keysend(request).await {
        Ok(response) => {
            spawn_balance_refresh();
            NwcPayOutcome::Paid {
                preimage: non_empty_preimage(&Some(response.preimage)),
                fees_paid: response.fees_paid,
            }
        }
        Err(err) => {
            let tier = classify_nwc_error_tier(&err);
            log::warn!(
                "NWC pay_keysend returned error (tier={tier:?}): {err}; reconciling via captured client lookup_invoice by payment_hash"
            );
            let lookup_res = client
                .lookup_invoice(LookupInvoiceRequest {
                    invoice: None,
                    payment_hash: Some(payment_hash_hex),
                })
                .timeout(std::time::Duration::from_secs(10))
                .await;
            let outcome = resolve_nwc_pay_error_outcome(&err, lookup_res, true);
            if matches!(outcome, NwcPayOutcome::Paid { .. }) {
                log::info!("NWC lookup_invoice confirmed keysend payment settled");
                spawn_balance_refresh();
            }
            outcome
        }
    }
}

/// Format NWC errors into user-friendly messages
fn format_nwc_error(error: nwc::error::Error) -> String {
    format!("{}", error)
}
/// Check if NWC is connected (reactive for UI components)
pub fn is_connected() -> bool {
    NWC_CLIENT.read().is_some()
}
/// Non-reactive check for whether an NWC connection is already active,
/// connecting, or being restored in flight (used to deduplicate boot/warmup restores).
pub fn is_connected_or_connecting() -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    NWC_CLIENT.peek().is_some()
        || matches!(*NWC_STATUS.peek(), ConnectionStatus::Connecting)
        || NWC_RESTORE_IN_FLIGHT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
}
/// List recent NWC wallet transactions via NIP-47 `list_transactions`.
pub async fn list_transactions(
    limit: u64,
    offset: u64,
    unpaid: bool,
) -> std::result::Result<Vec<LookupInvoiceResponse>, String> {
    let client = NWC_CLIENT.peek().clone().ok_or("NWC not connected")?;
    let params = ListTransactionsRequest {
        from: None,
        until: None,
        limit: Some(limit),
        offset: Some(offset),
        unpaid: Some(unpaid),
        transaction_type: None,
    };
    client
        .list_transactions(params)
        .await
        .map_err(format_nwc_error)
}

/// Look up a single Lightning invoice or payment hash via NIP-47 `lookup_invoice`.
pub async fn lookup_invoice(
    invoice: Option<String>,
    payment_hash: Option<String>,
) -> std::result::Result<LookupInvoiceResponse, String> {
    let client = NWC_CLIENT.peek().clone().ok_or("NWC not connected")?;
    let request = LookupInvoiceRequest {
        payment_hash,
        invoice,
    };
    client
        .lookup_invoice(request)
        .await
        .map_err(format_nwc_error)
}

/// Generate a Lightning invoice via NWC
#[cfg_attr(not(any(feature = "mostro", feature = "marketplace")), allow(dead_code))]
pub async fn make_invoice(
    amount_msats: u64,
    description: Option<String>,
    expiry_secs: Option<u64>,
) -> std::result::Result<MakeInvoiceResponse, String> {
    let client = NWC_CLIENT.peek().clone().ok_or("NWC not connected")?;
    let request = MakeInvoiceRequest {
        amount: amount_msats,
        description,
        description_hash: None,
        expiry: expiry_secs,
    };
    match client.make_invoice(request).await {
        Ok(response) => {
            spawn_balance_refresh();
            Ok(response)
        }
        Err(e) => Err(format_nwc_error(e)),
    }
}

// ---------------------------------------------------------------------------
// NIP-47 `"pay"` BOLT12 support & NIP-B1 BOLT12 Zap execution (all builds)
// ---------------------------------------------------------------------------

/// 60-second timeout for NIP-47 `"pay"` BOLT12 requests (covers 2-phase onion
/// invoice-request / invoice exchange plus multi-hop HTLC routing).
const NWC_BOLT12_PAY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Extract negotiated cipher and optional extensions from a wallet's `kind:13194` event.
fn parse_wallet_info_event_capabilities(
    event: &nostr::event::Event,
) -> (Option<nostr::nips::nip47::Nip47Ciphers>, Vec<String>) {
    use nostr::nips::nip47::Nip47Tag;

    let cipher = event.tags.iter().find_map(|tag| match Nip47Tag::try_from(tag).ok()? {
        Nip47Tag::Encryption(ciphers) => Some(ciphers.latest()),
    });

    let mut extensions = Vec::new();
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        let Some(name) = slice.first().map(|s| s.to_ascii_lowercase()) else {
            continue;
        };
        if matches!(name.as_str(), "extensions" | "extension" | "ext") {
            for raw in slice.iter().skip(1) {
                for tok in raw.split_whitespace() {
                    let norm = tok.trim().to_ascii_lowercase();
                    if !norm.is_empty() && !extensions.contains(&norm) {
                        extensions.push(norm);
                    }
                }
            }
        }
    }
    (cipher, extensions)
}

/// Inspect the connected wallet's `kind:13194` (`WalletConnectInfo`) event from
/// `nwc.client()`'s local cache first (already fetched by `get_info()`), falling
/// back to a bounded 4-second relay stream if not yet cached.
async fn inspect_wallet_info_event(
    nwc: &NostrWalletConnect,
) -> (Option<nostr::nips::nip47::Nip47Ciphers>, Vec<String>) {
    let wallet_pk = nwc.uri().public_key;
    let filter = Filter::new()
        .kind(Kind::WalletConnectInfo)
        .author(wallet_pk)
        .limit(1);

    let mut events: Vec<nostr::event::Event> = nwc
        .client()
        .database()
        .query(filter.clone())
        .await
        .map(|set| set.into_iter().collect())
        .unwrap_or_default();

    if events.is_empty()
        && let Ok(fetched) = crate::stores::nostr_client::streaming::collect_stream_events(
            nwc.client(),
            filter,
            std::time::Duration::from_secs(4),
        )
        .await
    {
        events = fetched;
    }

    events
        .into_iter()
        .filter(|ev| ev.kind == Kind::WalletConnectInfo && ev.pubkey == wallet_pk)
        .filter(|ev| ev.verify().is_ok())
        .max_by_key(|ev| ev.created_at)
        .map(|ev| parse_wallet_info_event_capabilities(&ev))
        .unwrap_or((None, Vec::new()))
}

fn wallet_info_supports_bolt12_pay(info: &NwcWalletInfo) -> bool {
    info.methods.iter().any(|m| m.eq_ignore_ascii_case("pay"))
}

fn wallet_info_supports_nwc06(info: &NwcWalletInfo) -> bool {
    let matches_nwc06 = |s: &str| {
        let lower = s.trim().to_ascii_lowercase();
        matches!(lower.as_str(), "nwc-06" | "nwc_06" | "nwc06" | "metadata")
    };
    info.extensions.iter().any(|e| matches_nwc06(e))
        || info.methods.iter().any(|m| matches_nwc06(m))
}

/// Non-reactive check for whether the connected NWC wallet advertises NIP-47 `"pay"`
/// (BOLT12 offer payment support).
pub fn supports_bolt12_pay() -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    NWC_INFO
        .peek()
        .as_ref()
        .is_some_and(wallet_info_supports_bolt12_pay)
}

/// Reactive check for whether the connected NWC wallet advertises NIP-47 `"pay"`.
pub fn supports_bolt12_pay_tracked() -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    NWC_INFO
        .read()
        .as_ref()
        .is_some_and(wallet_info_supports_bolt12_pay)
}

/// Non-reactive check for whether the connected NWC wallet advertises the NWC-06
/// metadata extension.
pub fn supports_nwc06_metadata() -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    NWC_INFO
        .peek()
        .as_ref()
        .is_some_and(wallet_info_supports_nwc06)
}

/// Successful NIP-47 `"pay"` BOLT12 settlement result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NwcBolt12PayResult {
    pub preimage: Option<String>,
    pub payer_proof: Option<String>,
    pub fees_paid_msat: Option<u64>,
}

/// 3-state fail-closed outcome for a NIP-47 `"pay"` BOLT12 request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NwcBolt12PayOutcome {
    /// Wallet confirmed settlement with a preimage and/or `lnp1…` payer proof.
    Paid(NwcBolt12PayResult),
    /// Definitive pre-execution rejection (safe to fall back or retry).
    Failed(String),
    /// Outcome could not be confirmed (timeout, stream close, decrypt/parse error,
    /// or post-execution wallet error). Callers MUST NOT auto-retry or fall back.
    Ambiguous(String),
}

fn build_nip47_bolt12_pay_request_json(
    canonical_offer: &str,
    amount_msats: u64,
    payer_note: Option<&str>,
    include_metadata: Option<&serde_json::Value>,
    allow_nwc06_metadata: bool,
) -> String {
    let mut params = serde_json::Map::new();
    params.insert(
        "payment".to_string(),
        serde_json::Value::String(format!("bitcoin:?lno={canonical_offer}")),
    );
    params.insert(
        "amount".to_string(),
        serde_json::Value::Number(amount_msats.into()),
    );
    if let Some(note) = payer_note.map(str::trim).filter(|s| !s.is_empty()) {
        params.insert(
            "payer_note".to_string(),
            serde_json::Value::String(note.to_string()),
        );
    }
    if allow_nwc06_metadata
        && let Some(meta) = include_metadata
    {
        params.insert("metadata".to_string(), meta.clone());
    }
    serde_json::json!({
        "method": "pay",
        "params": serde_json::Value::Object(params),
    })
    .to_string()
}

#[derive(Debug, serde::Deserialize)]
struct RawNip47PayResponse {
    #[serde(default)]
    result_type: Option<String>,
    #[serde(default)]
    error: Option<nostr::nips::nip47::NIP47Error>,
    #[serde(default)]
    result: Option<RawNip47PayResult>,
}

#[derive(Debug, serde::Deserialize)]
struct RawNip47PayResult {
    #[serde(default)]
    preimage: Option<String>,
    #[serde(default)]
    payer_proof: Option<String>,
    #[serde(default)]
    fees_paid: Option<u64>,
}

/// Apply our 3-tier fail-closed NIP-47 error policy to a `"pay"` response error.
///
/// Only the 6 definitive pre-execution `ErrorCode`s (`InsufficientBalance`,
/// `QuotaExceeded`, `Restricted`, `Unauthorized`, `RateLimited`, `NotImplemented`)
/// classify as `Failed`. `PaymentFailed`, `Internal`, `Other`, and `NotFound`
/// fail closed to `Ambiguous` because BOLT12 offers have no upfront `payment_hash`
/// for post-error `lookup_invoice` reconciliation.
fn classify_nip47_bolt12_pay_error(
    err: &nostr::nips::nip47::NIP47Error,
) -> NwcBolt12PayOutcome {
    use nostr::nips::nip47::ErrorCode;
    match err.code {
        ErrorCode::InsufficientBalance
        | ErrorCode::QuotaExceeded
        | ErrorCode::Restricted
        | ErrorCode::Unauthorized
        | ErrorCode::RateLimited
        | ErrorCode::NotImplemented => NwcBolt12PayOutcome::Failed(err.to_string()),
        ErrorCode::PaymentFailed
        | ErrorCode::NotFound
        | ErrorCode::Internal
        | ErrorCode::Other => NwcBolt12PayOutcome::Ambiguous(format!(
            "NWC BOLT12 payment outcome could not be confirmed ({err}). Check your wallet before retrying to avoid double payment."
        )),
    }
}

fn parse_nip47_bolt12_pay_response_json(plaintext: &str) -> NwcBolt12PayOutcome {
    let parsed: RawNip47PayResponse = match serde_json::from_str(plaintext) {
        Ok(r) => r,
        Err(e) => {
            return NwcBolt12PayOutcome::Ambiguous(format!(
                "Could not parse NWC BOLT12 payment response ({e}). Check your wallet before retrying to avoid double payment."
            ));
        }
    };
    if !parsed
        .result_type
        .as_deref()
        .is_some_and(|rt| rt.eq_ignore_ascii_case("pay"))
    {
        return NwcBolt12PayOutcome::Ambiguous(
            "Received NWC response with unexpected result_type for BOLT12 pay. Check your wallet before retrying."
                .to_string(),
        );
    }
    if let Some(ref err) = parsed.error {
        return classify_nip47_bolt12_pay_error(err);
    }
    let Some(res) = parsed.result else {
        return NwcBolt12PayOutcome::Ambiguous(
            "NWC BOLT12 pay response omitted both result and error. Check your wallet before retrying."
                .to_string(),
        );
    };
    let preimage = non_empty_preimage(&res.preimage);
    let payer_proof = res
        .payer_proof
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if preimage.is_none() && payer_proof.is_none() {
        return NwcBolt12PayOutcome::Ambiguous(
            "NWC BOLT12 pay response contained neither preimage nor payer_proof. Check your wallet before retrying."
                .to_string(),
        );
    }
    NwcBolt12PayOutcome::Paid(NwcBolt12PayResult {
        preimage,
        payer_proof,
        fees_paid_msat: res.fees_paid,
    })
}

/// Verify NIP-47 response event signature, author, request correlation (`e` + optional `p`),
/// and decrypt its content using the negotiated NIP-47 cipher.
fn verify_and_decrypt_nwc_response(
    uri: &NostrWalletConnectUri,
    request_id: EventId,
    response_event: &nostr::event::Event,
    request_cipher: nostr::nips::nip47::Nip47Ciphers,
) -> std::result::Result<String, String> {
    use nostr::nips::nip47::Nip47Tag;

    if response_event.pubkey != uri.public_key {
        return Err("NWC response author mismatch".to_string());
    }
    if response_event.kind != Kind::WalletConnectResponse {
        return Err("Unexpected NWC response event kind".to_string());
    }
    response_event
        .verify()
        .map_err(|e| format!("Invalid NWC response signature: {e}"))?;
    if !response_event.tags.event_ids().any(|id| id == request_id) {
        return Err("NWC response does not reference request event ID".to_string());
    }
    let client_pubkey = Keys::new(uri.secret.clone()).public_key();
    if let Some(target_pk) = response_event.tags.public_keys().next()
        && target_pk != client_pubkey
    {
        return Err("NWC response addressed to a different client pubkey".to_string());
    }

    let response_cipher = response_event
        .tags
        .iter()
        .find_map(|tag| match Nip47Tag::try_from(tag).ok()? {
            Nip47Tag::Encryption(c) => Some(c.latest()),
        })
        .unwrap_or(request_cipher);

    response_cipher
        .decrypt(&uri.secret, &response_event.pubkey, &response_event.content)
        .map_err(|e| format!("Failed to decrypt NWC response: {e}"))
}

/// Pay a Bitcoin mainnet BOLT12 offer (`lno1…`) via NIP-47 `"pay"`, returning
/// a 3-state fail-closed [`NwcBolt12PayOutcome`].
pub async fn pay_bolt12_offer_outcome(
    offer: &str,
    amount_msats: u64,
    payer_note: Option<&str>,
    include_metadata: Option<serde_json::Value>,
) -> NwcBolt12PayOutcome {
    use crate::stores::subscription_manager::{ReqWatcher, SubTarget, WatchEnd};
    use nostr::event::FinalizeEvent;
    use nostr::nips::nip47::{Nip47Ciphers, Nip47Tag};
    use nostrblue_protocol::nips::bolt12;

    if amount_msats == 0 {
        return NwcBolt12PayOutcome::Failed(
            "BOLT12 payment amount must be greater than zero".to_string(),
        );
    }
    let offer_summary = match bolt12::decode_mainnet_bolt12_offer(offer) {
        Ok(summary) => summary,
        Err(e) => return NwcBolt12PayOutcome::Failed(format!("Invalid mainnet BOLT12 offer: {e}")),
    };
    if let Err(e) = bolt12::resolve_bip321_bolt12_amount(Some(amount_msats), &offer_summary) {
        return NwcBolt12PayOutcome::Failed(e);
    }
    let canonical_offer = match bolt12::canonicalize_mainnet_bolt12_offer(offer) {
        Ok(canon) => canon,
        Err(e) => return NwcBolt12PayOutcome::Failed(format!("Invalid mainnet BOLT12 offer: {e}")),
    };

    let Some(client) = NWC_CLIENT.peek().clone() else {
        return NwcBolt12PayOutcome::Failed("NWC not connected".to_string());
    };
    if !supports_bolt12_pay() {
        return NwcBolt12PayOutcome::Failed(
            "Connected NWC wallet does not advertise NIP-47 'pay' (BOLT12) support".to_string(),
        );
    }
    let allow_nwc06 = supports_nwc06_metadata();
    let cached_cipher = NWC_INFO.peek().as_ref().and_then(|info| info.cipher);

    let cipher = match cached_cipher {
        Some(c) => c.latest(),
        None => inspect_wallet_info_event(&client)
            .await
            .0
            .unwrap_or(Nip47Ciphers::NIP04),
    };

    let uri = client.uri();
    let request_json = build_nip47_bolt12_pay_request_json(
        &canonical_offer,
        amount_msats,
        payer_note,
        include_metadata.as_ref(),
        allow_nwc06,
    );
    let encrypted = match cipher.encrypt(&uri.secret, &uri.public_key, &request_json) {
        Ok(enc) => enc,
        Err(e) => {
            return NwcBolt12PayOutcome::Failed(format!(
                "Failed to encrypt NIP-47 BOLT12 pay request: {e}"
            ));
        }
    };

    let uri_keys = Keys::new(uri.secret.clone());
    let mut builder = EventBuilder::new(Kind::WalletConnectRequest, encrypted)
        .tag(Tag::public_key(uri.public_key))
        .custom_created_at(nostr::types::Timestamp::from(
            crate::platform::timestamp::now_secs(),
        ));
    if cipher == Nip47Ciphers::NIP44V2 {
        builder = builder.tag(Nip47Tag::Encryption(cipher));
    }
    let request_event = match builder.finalize(&uri_keys) {
        Ok(ev) => ev,
        Err(e) => {
            return NwcBolt12PayOutcome::Failed(format!(
                "Failed to sign NIP-47 BOLT12 pay request: {e}"
            ));
        }
    };

    let response_filter = Filter::new()
        .author(uri.public_key)
        .kind(Kind::WalletConnectResponse)
        .event(request_event.id);

    let mut watcher = match ReqWatcher::open(
        client.client().clone(),
        SubTarget::Auto(response_filter),
        None,
        "nwc_pay_bolt12",
    )
    .await
    {
        Ok(w) => w,
        Err(e) => {
            return NwcBolt12PayOutcome::Failed(format!(
                "Failed to subscribe for NWC BOLT12 response: {e}"
            ));
        }
    };

    #[allow(
        clippy::disallowed_methods,
        reason = "NWC isolated relay client sends kind:23194 encrypted wallet RPC directly; main publish_queue targets public user relays"
    )]
    let send_result = client
        .client()
        .send_event(&request_event)
        .save_into_database(false)
        .broadcast()
        .await;

    match send_result {
        Ok(output) if !output.success.is_empty() => {}
        Ok(output) => {
            let detail = output
                .failed
                .into_iter()
                .map(|(url, reason)| format!("{url}: {reason}"))
                .collect::<Vec<_>>()
                .join("; ");
            watcher.close().await;
            return NwcBolt12PayOutcome::Failed(if detail.is_empty() {
                "No NWC relay accepted the BOLT12 pay request".to_string()
            } else {
                format!("NWC relays rejected the BOLT12 pay request: {detail}")
            });
        }
        Err(e) => {
            watcher.close().await;
            return NwcBolt12PayOutcome::Failed(format!(
                "Failed to publish NWC BOLT12 pay request: {e}"
            ));
        }
    }

    let uri_owned = uri.clone();
    let req_id = request_event.id;
    let (answer, end) = watcher
        .wait(NWC_BOLT12_PAY_TIMEOUT, move |ev| {
            let uri_ref = uri_owned.clone();
            async move {
                match verify_and_decrypt_nwc_response(&uri_ref, req_id, &ev, cipher) {
                    Ok(plaintext) => Some(parse_nip47_bolt12_pay_response_json(&plaintext)),
                    Err(e) => {
                        log::debug!("Ignoring unrelated or undecryptable NWC event: {e}");
                        None
                    }
                }
            }
        })
        .await;
    watcher.close().await;

    match (answer, end) {
        (Some(outcome), _) => {
            if matches!(outcome, NwcBolt12PayOutcome::Paid(_)) {
                spawn_balance_refresh();
            }
            outcome
        }
        (None, WatchEnd::TimedOut) => NwcBolt12PayOutcome::Ambiguous(
            "Timed out waiting for NWC BOLT12 payment response (60s). Check your wallet before retrying to avoid double payment."
                .to_string(),
        ),
        (None, _) => NwcBolt12PayOutcome::Ambiguous(
            "NWC relay stream closed before BOLT12 payment response arrived. Check your wallet before retrying to avoid double payment."
                .to_string(),
        ),
    }
}

/// Pay a Bitcoin mainnet BOLT12 offer (`lno1…`) via NIP-47 `"pay"` with a
/// 60-second timeout and 3-tier fail-closed error handling.
pub async fn pay_bolt12_offer(
    offer: &str,
    amount_msats: u64,
    payer_note: Option<&str>,
    include_metadata: Option<serde_json::Value>,
) -> std::result::Result<NwcBolt12PayResult, String> {
    match pay_bolt12_offer_outcome(offer, amount_msats, payer_note, include_metadata).await {
        NwcBolt12PayOutcome::Paid(res) => Ok(res),
        NwcBolt12PayOutcome::Failed(err) => Err(err),
        NwcBolt12PayOutcome::Ambiguous(err) => Err(format!("AMBIGUOUS: {err}")),
    }
}

/// Input parameters for executing a NIP-B1 BOLT12 Zap via NWC `"pay"`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bolt12ZapRequestParams {
    pub recipient_pubkey: PublicKey,
    pub offer: String,
    pub amount_msats: u64,
    pub target_event_id: Option<EventId>,
    pub target_coordinate: Option<nostr::nips::nip01::Coordinate>,
    pub target_kind: Option<u16>,
    pub comment: String,
    pub anonymous: bool,
    pub relays: Vec<String>,
}

/// Outcome of executing a NIP-B1 BOLT12 Zap via NWC `"pay"`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Bolt12ZapExecutionOutcome {
    /// Lightning payment settled, `lnp1…` payer proof passed full cryptographic
    /// verification via `Bolt12ProofVerifier`, and `kind:9736` was queued for publish.
    VerifiedZapPublished {
        zap_event_id: EventId,
        verified_zap: Box<nostrblue_protocol::nips::nip_b1::VerifiedBolt12Zap>,
        preimage: Option<String>,
        fees_paid_msat: Option<u64>,
    },
    /// Lightning payment settled, but the wallet omitted `payer_proof` or returned
    /// a proof that failed `Bolt12ProofVerifier`; degraded cleanly to a non-zap
    /// settlement without publishing an unverified `kind:9736`.
    SettledWithoutVerifiedProof {
        preimage: Option<String>,
        fees_paid_msat: Option<u64>,
        degraded_reason: String,
    },
    /// Payment outcome could not be confirmed; callers MUST NOT auto-retry.
    Ambiguous { reason: String },
}

/// Execute a full NIP-B1 BOLT12 Zap over NWC `"pay"`:
/// 1. Builds & signs `kind:9737` zap intent with a fresh CSPRNG 16-byte lowercase hex `zap_id`.
/// 2. Calls NWC `"pay"` with `payer_note = "nostr:nipB1:<intent.id>"`.
/// 3. Cryptographically verifies any returned `lnp1…` payer proof through
///    `Bolt12ProofVerifier` BEFORE signing and publishing `kind:9736` (degrading
///    cleanly without publishing `kind:9736` if omitted or invalid).
pub async fn execute_bolt12_zap_via_nwc(
    params: Bolt12ZapRequestParams,
) -> std::result::Result<Bolt12ZapExecutionOutcome, String> {
    use nostr::event::FinalizeEvent;
    use nostrblue_protocol::nips::{bolt12, nip_b1};

    if params.amount_msats == 0 {
        return Err("BOLT12 zap amount must be greater than zero".to_string());
    }
    if params.target_event_id.is_some() && params.target_coordinate.is_some() {
        return Err("BOLT12 zap cannot specify both e and a targets (e XOR a)".to_string());
    }
    let offer_summary = bolt12::decode_mainnet_bolt12_offer(&params.offer)
        .map_err(|e| format!("Invalid mainnet BOLT12 offer: {e}"))?;
    bolt12::resolve_bip321_bolt12_amount(Some(params.amount_msats), &offer_summary)?;
    let canonical_offer = bolt12::canonicalize_mainnet_bolt12_offer(&params.offer)
        .map_err(|e| format!("Invalid mainnet BOLT12 offer: {e}"))?;

    if NWC_CLIENT.peek().is_none() {
        return Err("NWC not connected".to_string());
    }
    if !supports_bolt12_pay() {
        return Err(
            "Connected NWC wallet does not advertise NIP-47 'pay' (BOLT12) support".to_string(),
        );
    }

    let zap_id = nip_b1::generate_zap_id()?;
    let intent_builder = nip_b1::build_bolt12_zap_intent_builder(&nip_b1::Bolt12ZapIntentParams {
        recipient_pubkey: params.recipient_pubkey,
        amount_msats: params.amount_msats,
        offer: canonical_offer.clone(),
        zap_id,
        target_event_id: params.target_event_id,
        target_coordinate: params.target_coordinate.clone(),
        target_kind: params.target_kind,
        comment: params.comment.clone(),
        relays: params.relays.clone(),
    })?;

    let ephemeral_keys = if params.anonymous {
        Some(Keys::generate())
    } else {
        None
    };

    let intent_event = if let Some(ref anon_keys) = ephemeral_keys {
        intent_builder
            .custom_created_at(nostr::types::Timestamp::from(
                crate::platform::timestamp::now_secs(),
            ))
            .finalize(anon_keys)
            .map_err(|e| format!("Failed to sign anonymous kind:9737 zap intent: {e}"))?
    } else {
        crate::stores::publish_queue::signing::sign_event_builder(intent_builder)
            .await
            .map_err(|e| format!("Failed to sign kind:9737 zap intent: {e}"))?
    };

    let payer_note = nip_b1::expected_payer_note(&intent_event.id.to_hex());

    match pay_bolt12_offer_outcome(&canonical_offer, params.amount_msats, Some(&payer_note), None)
        .await
    {
        NwcBolt12PayOutcome::Failed(reason) => Err(reason),
        NwcBolt12PayOutcome::Ambiguous(reason) => Ok(Bolt12ZapExecutionOutcome::Ambiguous { reason }),
        NwcBolt12PayOutcome::Paid(pay_res) => {
            let Some(ref proof_lnp) = pay_res.payer_proof else {
                return Ok(Bolt12ZapExecutionOutcome::SettledWithoutVerifiedProof {
                    preimage: pay_res.preimage,
                    fees_paid_msat: pay_res.fees_paid_msat,
                    degraded_reason: "Wallet settled the BOLT12 payment without returning an lnp1 payer proof; settled as a plain non-zap payment."
                        .to_string(),
                });
            };

            let zap_builder = match nip_b1::build_bolt12_zap_event_builder(
                &intent_event,
                proof_lnp,
                params.anonymous,
            ) {
                Ok(b) => b,
                Err(verify_err) => {
                    log::warn!(
                        "NWC BOLT12 payment settled, but payer proof failed Bolt12ProofVerifier ({verify_err}); skipping kind:9736 publish"
                    );
                    return Ok(Bolt12ZapExecutionOutcome::SettledWithoutVerifiedProof {
                        preimage: pay_res.preimage,
                        fees_paid_msat: pay_res.fees_paid_msat,
                        degraded_reason: format!(
                            "BOLT12 payment settled, but payer proof failed cryptographic verification ({verify_err}); skipped kind:9736 publication."
                        ),
                    });
                }
            };

            let queue_type = crate::stores::publish_queue::types::QueueEventType::Other(
                "bolt12_zap".to_string(),
            );
            let zap_event = if let Some(ref anon_keys) = ephemeral_keys {
                let signed = zap_builder
                    .custom_created_at(nostr::types::Timestamp::from(
                        crate::platform::timestamp::now_secs(),
                    ))
                    .finalize(anon_keys)
                    .map_err(|e| format!("Failed to sign anonymous kind:9736 event: {e}"))?;
                crate::stores::publish_queue::enqueue_to_relays_and_outbox(
                    signed.clone(),
                    queue_type,
                    &params.relays,
                )
                .await;
                signed
            } else {
                crate::stores::publish_queue::enqueue_builder_to_relays_and_outbox(
                    zap_builder,
                    queue_type,
                    &params.relays,
                )
                .await
                .map_err(|e| format!("Failed to sign/publish kind:9736 event: {e}"))?
            };

            let verified_zap = nip_b1::verify_bolt12_zap_event(&zap_event).map_err(|e| {
                format!("Published kind:9736 failed self-verification: {e}")
            })?;

            Ok(Bolt12ZapExecutionOutcome::VerifiedZapPublished {
                zap_event_id: zap_event.id,
                verified_zap: Box::new(verified_zap),
                preimage: pay_res.preimage,
                fees_paid_msat: pay_res.fees_paid_msat,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::nips::nip47::{TransactionState, TransactionType};
    use nostr::types::Timestamp;

    fn sample_lookup(
        state: Option<TransactionState>,
        preimage: Option<&str>,
        settled_at: Option<u64>,
    ) -> LookupInvoiceResponse {
        LookupInvoiceResponse {
            transaction_type: Some(TransactionType::Outgoing),
            state,
            invoice: None,
            description: None,
            description_hash: None,
            preimage: preimage.map(str::to_string),
            payment_hash: "00".repeat(32),
            amount: 1000,
            fees_paid: 10,
            created_at: Timestamp::from(1_700_000_000),
            expires_at: None,
            settled_at: settled_at.map(Timestamp::from),
            metadata: None,
        }
    }

    #[test]
    fn classify_lookup_status_handles_all_wallet_representations() {
        // Explicit Settled and Accepted (hold invoice) -> Paid.
        assert!(matches!(
            classify_lookup_status(&sample_lookup(Some(TransactionState::Settled), Some("abc"), None), false),
            Some(NwcPayOutcome::Paid { preimage: Some(p), .. }) if p == "abc"
        ));
        assert!(matches!(
            classify_lookup_status(&sample_lookup(Some(TransactionState::Accepted), None, None), false),
            Some(NwcPayOutcome::Paid { preimage: None, .. })
        ));
        // Omitted state + non-zero settled_at or non-empty preimage (non-keysend) -> Paid.
        assert!(matches!(
            classify_lookup_status(&sample_lookup(None, None, Some(1_700_000_100)), false),
            Some(NwcPayOutcome::Paid { .. })
        ));
        assert!(matches!(
            classify_lookup_status(&sample_lookup(None, Some("deadbeef"), None), false),
            Some(NwcPayOutcome::Paid { preimage: Some(p), .. }) if p == "deadbeef"
        ));
        // Keysend with omitted state and echoed preimage (no settled_at) MUST be Ambiguous, not Paid!
        assert!(matches!(
            classify_lookup_status(&sample_lookup(None, Some("deadbeef"), None), true),
            Some(NwcPayOutcome::Ambiguous(_))
        ));
        // Keysend with explicit Failed state and echoed preimage MUST be Failed, not Paid!
        assert!(matches!(
            classify_lookup_status(&sample_lookup(Some(TransactionState::Failed), Some("deadbeef"), None), true),
            Some(NwcPayOutcome::Failed(_))
        ));
        // Keysend with omitted state and positive settled_at -> Paid.
        assert!(matches!(
            classify_lookup_status(&sample_lookup(None, Some("deadbeef"), Some(1_700_000_100)), true),
            Some(NwcPayOutcome::Paid { .. })
        ));
        // Empty string preimage with state: None must NOT count as Paid!
        assert_eq!(
            classify_lookup_status(&sample_lookup(None, Some(""), None), false),
            None
        );
        // Pending -> Ambiguous; Failed/Expired -> Failed.
        assert!(matches!(
            classify_lookup_status(&sample_lookup(Some(TransactionState::Pending), None, None), false),
            Some(NwcPayOutcome::Ambiguous(_))
        ));
        assert!(matches!(
            classify_lookup_status(&sample_lookup(Some(TransactionState::Failed), None, None), false),
            Some(NwcPayOutcome::Failed(_))
        ));
        assert!(matches!(
            classify_lookup_status(&sample_lookup(Some(TransactionState::Expired), None, None), false),
            Some(NwcPayOutcome::Failed(_))
        ));
    }

    fn nip47_error_for(code: nostr::nips::nip47::ErrorCode, message: &str) -> nwc::error::Error {
        let resp = nostr::nips::nip47::Response {
            result_type: nostr::nips::nip47::Method::PayInvoice,
            error: Some(nostr::nips::nip47::NIP47Error {
                code,
                message: message.to_string(),
            }),
            result: None,
        };
        nwc::error::Error::from(resp.to_pay_invoice().unwrap_err())
    }

    #[test]
    fn three_tier_error_classifier_covers_all_ten_nip47_codes_and_protocol_failures() {
        use nostr::nips::nip47::ErrorCode;

        // Tier 1: the 6 definitive pre-execution ErrorCodes.
        for code in [
            ErrorCode::InsufficientBalance,
            ErrorCode::QuotaExceeded,
            ErrorCode::Restricted,
            ErrorCode::Unauthorized,
            ErrorCode::RateLimited,
            ErrorCode::NotImplemented,
        ] {
            let err = nip47_error_for(code, "pre-execution reject");
            assert_eq!(
                classify_nwc_error_tier(&err),
                NwcPayErrorTier::PreExecutionDefinitive,
                "Tier 1 code {code:?} must classify as PreExecutionDefinitive"
            );
            // Fails cleanly to Failed even if lookup_invoice fails with NoResponse.
            let outcome = resolve_nwc_pay_error_outcome(
                &err,
                Err(nwc::error::Error::simple(nwc::error::ErrorKind::NoResponse)),
                false,
            );
            assert!(matches!(outcome, NwcPayOutcome::Failed(_)));
            // Even for keysend, Tier 1 pre-execution codes are definitively Failed.
            let ks_outcome = resolve_nwc_pay_error_outcome(
                &err,
                Err(nwc::error::Error::simple(nwc::error::ErrorKind::NoResponse)),
                true,
            );
            assert!(matches!(ks_outcome, NwcPayOutcome::Failed(_)));
        }

        // Tier 2: PaymentFailed without uncertain wording.
        let clean_pf = nip47_error_for(ErrorCode::PaymentFailed, "no route found");
        assert_eq!(
            classify_nwc_error_tier(&clean_pf),
            NwcPayErrorTier::PaymentFailedClean
        );
        // BOLT11 + clean PaymentFailed + lookup [NotFound] -> Failed.
        let not_found_err = nip47_error_for(ErrorCode::NotFound, "invoice not found");
        assert!(is_nwc_not_found_error(&not_found_err));
        assert!(matches!(
            resolve_nwc_pay_error_outcome(&clean_pf, Err(not_found_err), false),
            NwcPayOutcome::Failed(_)
        ));
        // BOLT11 + clean PaymentFailed + lookup NoResponse / Internal / inconclusive Ok -> Ambiguous!
        assert!(matches!(
            resolve_nwc_pay_error_outcome(
                &clean_pf,
                Err(nwc::error::Error::simple(nwc::error::ErrorKind::NoResponse)),
                false,
            ),
            NwcPayOutcome::Ambiguous(_)
        ));
        assert!(matches!(
            resolve_nwc_pay_error_outcome(
                &clean_pf,
                Err(nip47_error_for(ErrorCode::Internal, "db busy")),
                false,
            ),
            NwcPayOutcome::Ambiguous(_)
        ));
        assert!(matches!(
            resolve_nwc_pay_error_outcome(&clean_pf, Ok(sample_lookup(None, None, None)), false),
            NwcPayOutcome::Ambiguous(_)
        ));
        // Keysend + clean PaymentFailed + lookup [NotFound] -> ALWAYS Ambiguous!
        let not_found_err_ks = nip47_error_for(ErrorCode::NotFound, "not found");
        assert!(matches!(
            resolve_nwc_pay_error_outcome(&clean_pf, Err(not_found_err_ks), true),
            NwcPayOutcome::Ambiguous(_)
        ));
        // Keysend + clean PaymentFailed + explicit lookup Ok(Failed) -> Failed!
        assert!(matches!(
            resolve_nwc_pay_error_outcome(
                &clean_pf,
                Ok(sample_lookup(Some(TransactionState::Failed), None, None)),
                true,
            ),
            NwcPayOutcome::Failed(_)
        ));

        // Tier 2 uncertain-wording PaymentFailed -> fails closed to Ambiguous even with [NotFound]!
        for uncertain in [
            "HTLC timeout waiting for peer",
            "payment timed out in routing",
            "payment still in flight",
            "in-flight HTLC",
            "route pending settlement",
            "unknown routing state",
            "deadline exceeded",
            "cancelled by peer",
        ] {
            let pf = nip47_error_for(ErrorCode::PaymentFailed, uncertain);
            assert_eq!(
                classify_nwc_error_tier(&pf),
                NwcPayErrorTier::Ambiguous,
                "PaymentFailed with '{uncertain}' must classify as Ambiguous"
            );
            let nf = nip47_error_for(ErrorCode::NotFound, "not found");
            assert!(matches!(
                resolve_nwc_pay_error_outcome(&pf, Err(nf), false),
                NwcPayOutcome::Ambiguous(_)
            ));
        }

        // Tier 3: Internal, Other, NotFound on pay, non-Other Protocol errors, and all non-Protocol ErrorKinds.
        for code in [ErrorCode::Internal, ErrorCode::Other, ErrorCode::NotFound] {
            let err = nip47_error_for(code, "error");
            assert_eq!(classify_nwc_error_tier(&err), NwcPayErrorTier::Ambiguous);
            assert!(matches!(
                resolve_nwc_pay_error_outcome(
                    &err,
                    Err(nip47_error_for(ErrorCode::NotFound, "not found")),
                    false,
                ),
                NwcPayOutcome::Ambiguous(_)
            ));
        }

        // Malformed JSON / Crypto decrypt / Invalid / Missing Protocol errors spoofing a Tier-1 suffix MUST fail closed!
        for nostr_kind in [
            nostr::error::ErrorKind::Malformed,
            nostr::error::ErrorKind::Crypto,
            nostr::error::ErrorKind::Invalid,
            nostr::error::ErrorKind::Missing,
            nostr::error::ErrorKind::Unsupported,
        ] {
            let spoofed = nwc::error::Error::from(nostr::error::Error::new(
                nostr_kind,
                "spoofed [InsufficientBalance]",
            ));
            assert_eq!(
                classify_nwc_error_tier(&spoofed),
                NwcPayErrorTier::Ambiguous,
                "non-Other nostr ErrorKind {nostr_kind:?} must never classify as Tier 1"
            );
        }

        for kind in [
            nwc::error::ErrorKind::NoResponse,
            nwc::error::ErrorKind::Sdk,
            nwc::error::ErrorKind::UnrelatedResponse,
            nwc::error::ErrorKind::Other,
        ] {
            let err = nwc::error::Error::simple(kind);
            assert_eq!(classify_nwc_error_tier(&err), NwcPayErrorTier::Ambiguous);
            assert!(matches!(
                resolve_nwc_pay_error_outcome(
                    &err,
                    Err(nwc::error::Error::simple(nwc::error::ErrorKind::NoResponse)),
                    false,
                ),
                NwcPayOutcome::Ambiguous(_)
            ));
            // Explicit lookup Ok(Settled) overrides any pay error into Paid.
            assert!(matches!(
                resolve_nwc_pay_error_outcome(
                    &err,
                    Ok(sample_lookup(Some(TransactionState::Settled), Some("pre123"), None)),
                    false,
                ),
                NwcPayOutcome::Paid { preimage: Some(p), .. } if p == "pre123"
            ));
            // Explicit lookup Ok(Expired) overrides any pay error into Failed.
            assert!(matches!(
                resolve_nwc_pay_error_outcome(
                    &err,
                    Ok(sample_lookup(Some(TransactionState::Expired), None, None)),
                    false,
                ),
                NwcPayOutcome::Failed(_)
            ));
        }
    }

    #[derive(Default)]
    struct MockNwcSecretBackend {
        scoped: std::collections::HashMap<String, String>,
        legacy: Option<String>,
        owner_npub: Option<String>,
    }

    impl NwcSecretBackend for MockNwcSecretBackend {
        fn get_scoped(&self, scoped_key: &str) -> Option<String> {
            self.scoped.get(scoped_key).cloned()
        }

        fn set_scoped(
            &mut self,
            scoped_key: &str,
            value: &str,
        ) -> std::result::Result<(), String> {
            self.scoped
                .insert(scoped_key.to_string(), value.to_string());
            Ok(())
        }

        fn get_legacy(&self) -> Option<String> {
            self.legacy.clone()
        }

        fn delete_legacy(&mut self) {
            self.legacy = None;
        }

        fn stored_owner_pubkey(&self) -> Option<String> {
            self.owner_npub.clone()
        }
    }

    #[test]
    fn scoped_nwc_uri_isolates_accounts_and_guards_legacy_migration() {
        let pk_a = "aa".repeat(32);
        let pk_b = "bb".repeat(32);
        let uri_a = "nostr+walletconnect://aaaa?relay=wss://a.example&secret=1111";
        let uri_b = "nostr+walletconnect://bbbb?relay=wss://b.example&secret=2222";

        let mut backend = MockNwcSecretBackend::default();
        let key_a = nwc_uri_storage_key(&pk_a).expect("valid pk_a");
        let key_b = nwc_uri_storage_key(&pk_b).expect("valid pk_b");
        assert_eq!(key_a, format!("nwc_uri_v1/{pk_a}"));
        assert_eq!(key_b, format!("nwc_uri_v1/{pk_b}"));

        // Save Account A's scoped URI; Account B must never see it (even after clear_auth).
        backend.set_scoped(&key_a, uri_a).unwrap();
        assert_eq!(
            load_or_migrate_nwc_uri_with_backend(&pk_b, &mut backend),
            None
        );
        // Switching back to Account A restores Account A's scoped URI; Account B stores independently.
        assert_eq!(
            load_or_migrate_nwc_uri_with_backend(&pk_a, &mut backend).as_deref(),
            Some(uri_a)
        );
        backend.set_scoped(&key_b, uri_b).unwrap();
        assert_eq!(
            load_or_migrate_nwc_uri_with_backend(&pk_b, &mut backend).as_deref(),
            Some(uri_b)
        );
        assert_eq!(
            load_or_migrate_nwc_uri_with_backend(&pk_a, &mut backend).as_deref(),
            Some(uri_a)
        );

        // Legacy unscoped migration succeeds ONLY when STORAGE_KEY_NPUB matches active pk,
        // and immediately deletes the legacy slot.
        let mut legacy_match = MockNwcSecretBackend {
            scoped: std::collections::HashMap::new(),
            legacy: Some(uri_a.to_string()),
            owner_npub: Some(pk_a.to_uppercase()),
        };
        assert_eq!(
            load_or_migrate_nwc_uri_with_backend(&pk_a, &mut legacy_match).as_deref(),
            Some(uri_a)
        );
        assert_eq!(legacy_match.legacy, None, "legacy slot must be deleted after migration");
        assert_eq!(
            legacy_match.scoped.get(&key_a).map(String::as_str),
            Some(uri_a)
        );

        // Legacy unscoped key with mismatched owner (Account B logging in after Account A)
        // MUST NOT migrate to Account B and MUST be scrubbed immediately.
        let mut legacy_mismatch = MockNwcSecretBackend {
            scoped: std::collections::HashMap::new(),
            legacy: Some(uri_a.to_string()),
            owner_npub: Some(pk_a.clone()),
        };
        assert_eq!(
            load_or_migrate_nwc_uri_with_backend(&pk_b, &mut legacy_mismatch),
            None
        );
        assert_eq!(
            legacy_mismatch.legacy, None,
            "orphaned legacy slot must be scrubbed on mismatch"
        );
        assert!(legacy_mismatch.scoped.is_empty());

        // Legacy unscoped key with missing owner (clear_auth / cleared STORAGE_KEY_NPUB)
        // MUST NOT migrate and MUST be scrubbed.
        let mut legacy_orphan = MockNwcSecretBackend {
            scoped: std::collections::HashMap::new(),
            legacy: Some(uri_a.to_string()),
            owner_npub: None,
        };
        assert_eq!(
            load_or_migrate_nwc_uri_with_backend(&pk_b, &mut legacy_orphan),
            None
        );
        assert_eq!(legacy_orphan.legacy, None);
        assert!(legacy_orphan.scoped.is_empty());
    }

    #[test]
    fn current_nwc_uri_requires_runtime_and_signer() {
        // Off-runtime must return None without panicking.
        assert_eq!(current_nwc_uri(), None);
        assert!(!is_connected_or_connecting());
        // Read-only / missing HAS_SIGNER must return None inside runtime.
        let vdom = dioxus::prelude::VirtualDom::new(|| dioxus::prelude::rsx! { div {} });
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());
        *crate::stores::nostr_client::HAS_SIGNER.write() = false;
        assert_eq!(active_signed_in_pubkey_hex(), None);
        assert_eq!(current_nwc_uri(), None);
    }

    #[test]
    fn validate_nwc_mainnet_allows_mainnet_and_rejects_test_networks() {
        assert!(validate_nwc_mainnet(None).is_ok());
        assert!(validate_nwc_mainnet(Some("")).is_ok());
        assert!(validate_nwc_mainnet(Some("  ")).is_ok());
        assert!(validate_nwc_mainnet(Some("mainnet")).is_ok());
        assert!(validate_nwc_mainnet(Some("Mainnet")).is_ok());
        assert!(validate_nwc_mainnet(Some("bitcoin")).is_ok());
        assert!(validate_nwc_mainnet(Some("main")).is_ok());
        assert!(validate_nwc_mainnet(Some("testnet")).is_err());
        assert!(validate_nwc_mainnet(Some("testnet4")).is_err());
        assert!(validate_nwc_mainnet(Some("signet")).is_err());
        assert!(validate_nwc_mainnet(Some("regtest")).is_err());
        assert!(validate_nwc_mainnet(Some("mutinynet")).is_err());
    }

    #[test]
    fn bolt12_pay_capability_and_nwc06_detection() {
        let basic = NwcWalletInfo {
            methods: vec!["pay_invoice".into(), "get_balance".into()],
            ..Default::default()
        };
        assert!(!wallet_info_supports_bolt12_pay(&basic));
        assert!(!wallet_info_supports_nwc06(&basic));

        let with_pay = NwcWalletInfo {
            methods: vec!["pay_invoice".into(), "pay".into()],
            extensions: vec!["nwc-06".into()],
            ..Default::default()
        };
        assert!(wallet_info_supports_bolt12_pay(&with_pay));
        assert!(wallet_info_supports_nwc06(&with_pay));

        // Safe off-runtime checks.
        assert!(!supports_bolt12_pay());
        assert!(!supports_nwc06_metadata());
    }

    #[test]
    fn bolt12_pay_request_json_canonicalizes_bip321_and_gates_nwc06_metadata() {
        let offer = "lno1pgx9getnwss8vetrw3hhyuckyypwa3eyt44h6txtxquqh7lz5djge4afgfjn7k4rgrkuag0jsd5xvxg";
        let meta = serde_json::json!({ "zap_kind": 9737 });

        // Without NWC-06 advertised, metadata MUST be omitted.
        let without_meta = build_nip47_bolt12_pay_request_json(
            offer,
            21_000,
            Some("nostr:nipB1:abcd"),
            Some(&meta),
            false,
        );
        let parsed: serde_json::Value = serde_json::from_str(&without_meta).unwrap();
        assert_eq!(parsed["method"], "pay");
        assert_eq!(parsed["params"]["payment"], format!("bitcoin:?lno={offer}"));
        assert_eq!(parsed["params"]["amount"], 21_000);
        assert_eq!(parsed["params"]["payer_note"], "nostr:nipB1:abcd");
        assert!(parsed["params"].get("metadata").is_none());

        // With NWC-06 advertised, metadata IS included.
        let with_meta = build_nip47_bolt12_pay_request_json(
            offer,
            21_000,
            None,
            Some(&meta),
            true,
        );
        let parsed2: serde_json::Value = serde_json::from_str(&with_meta).unwrap();
        assert!(parsed2["params"].get("payer_note").is_none());
        assert_eq!(parsed2["params"]["metadata"], meta);
    }

    #[test]
    fn bolt12_pay_response_parser_enforces_three_tier_fail_closed_policy() {
        // Paid with both preimage and payer_proof.
        let ok_json = r#"{"result_type":"pay","result":{"preimage":"aa","payer_proof":"lnp1xyz","fees_paid":150}}"#;
        assert_eq!(
            parse_nip47_bolt12_pay_response_json(ok_json),
            NwcBolt12PayOutcome::Paid(NwcBolt12PayResult {
                preimage: Some("aa".to_string()),
                payer_proof: Some("lnp1xyz".to_string()),
                fees_paid_msat: Some(150),
            })
        );

        // Tier 1 pre-execution error -> Failed.
        for code in [
            "INSUFFICIENT_BALANCE",
            "QUOTA_EXCEEDED",
            "RESTRICTED",
            "UNAUTHORIZED",
            "RATE_LIMITED",
            "NOT_IMPLEMENTED",
        ] {
            let err_json = format!(
                r#"{{"result_type":"pay","error":{{"code":"{code}","message":"rejected"}}}}"#
            );
            assert!(
                matches!(
                    parse_nip47_bolt12_pay_response_json(&err_json),
                    NwcBolt12PayOutcome::Failed(_)
                ),
                "Tier 1 code {code} should map to Failed"
            );
        }

        // Tier 2/3 errors -> fail closed to Ambiguous (never falsely claim Failed).
        for code in ["PAYMENT_FAILED", "INTERNAL", "OTHER", "NOT_FOUND"] {
            let err_json = format!(
                r#"{{"result_type":"pay","error":{{"code":"{code}","message":"uncertain"}}}}"#
            );
            assert!(
                matches!(
                    parse_nip47_bolt12_pay_response_json(&err_json),
                    NwcBolt12PayOutcome::Ambiguous(_)
                ),
                "Non-Tier-1 code {code} must fail closed to Ambiguous"
            );
        }

        // Empty result, wrong result_type, or malformed JSON -> Ambiguous.
        assert!(matches!(
            parse_nip47_bolt12_pay_response_json(r#"{"result_type":"pay","result":{}}"#),
            NwcBolt12PayOutcome::Ambiguous(_)
        ));
        assert!(matches!(
            parse_nip47_bolt12_pay_response_json(r#"{"result_type":"pay_invoice","result":{"preimage":"aa"}}"#),
            NwcBolt12PayOutcome::Ambiguous(_)
        ));
        assert!(matches!(
            parse_nip47_bolt12_pay_response_json("not-json"),
            NwcBolt12PayOutcome::Ambiguous(_)
        ));
    }

    #[test]
    fn bolt12_pay_response_correlation_and_cipher_verification() {
        use nostr::event::FinalizeEvent;
        use nostr::nips::nip47::{Nip47Ciphers, Nip47Tag};

        let wallet_keys = Keys::generate();
        let client_keys = Keys::generate();
        let relay = nostr::types::url::RelayUrl::parse("wss://relay.example.com").unwrap();
        let uri = NostrWalletConnectUri::new(
            wallet_keys.public_key(),
            vec![relay],
            client_keys.secret_key().clone(),
            None,
        );
        let req_id = EventId::from_byte_array([0x33; 32]);
        let plaintext = r#"{"result_type":"pay","result":{"preimage":"deadbeef"}}"#.to_string();

        for cipher in [Nip47Ciphers::NIP44V2, Nip47Ciphers::NIP04] {
            let encrypted = cipher
                .encrypt(wallet_keys.secret_key(), &client_keys.public_key(), &plaintext)
                .unwrap();
            let mut builder = EventBuilder::new(Kind::WalletConnectResponse, encrypted)
                .tag(Tag::public_key(client_keys.public_key()))
                .tag(Tag::event(req_id))
                .custom_created_at(Timestamp::from(1_700_000_000));
            if cipher == Nip47Ciphers::NIP44V2 {
                builder = builder.tag(Nip47Tag::Encryption(cipher));
            }
            let ev = builder.finalize(&wallet_keys).unwrap();
            let decrypted = verify_and_decrypt_nwc_response(&uri, req_id, &ev, cipher).unwrap();
            assert_eq!(decrypted, plaintext);

            // Wrong request ID rejected.
            let wrong_req = EventId::from_byte_array([0x44; 32]);
            assert!(verify_and_decrypt_nwc_response(&uri, wrong_req, &ev, cipher).is_err());

            // Spoofed author rejected.
            let spoofer = Keys::generate();
            let spoof_ev = EventBuilder::new(Kind::WalletConnectResponse, "bad")
                .tag(Tag::public_key(client_keys.public_key()))
                .tag(Tag::event(req_id))
                .custom_created_at(Timestamp::from(1_700_000_000))
                .finalize(&spoofer)
                .unwrap();
            assert!(verify_and_decrypt_nwc_response(&uri, req_id, &spoof_ev, cipher).is_err());
        }
    }
}
