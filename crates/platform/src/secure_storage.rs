//! Encrypted-at-rest secret storage for sensitive credentials (`nostr_app_keys`,
//! `nwc_uri`, `mostro_mnemonic`, `funds_mnemonic`, AI provider keys, etc.).
//!
//! Platform backends:
//! - **Desktop** (`feature = "desktop"`): OS keyring (`keyring` crate) storing
//!   one JSON map under a single `vault-v1` entry so desktop keyrings never
//!   prompt per-key. Fails closed whenever a prior keyring vault exists or the
//!   keyring error is not `NoStorageAccess(_)`, falling back to an owner-only
//!   (`0o600`) file in `storage::data_dir()` only on true headless/CI hosts
//!   without a secret service. In-memory entries are stored in `ZeroizeString`.
//! - **Android** (`feature = "mobile_platform"`): Android Keystore
//!   (`AES/GCM/NoPadding`) via `MainActivity.secureStorage{Lookup,Set,Delete}`.
//! - **Web** (`feature = "web"` on `wasm32`): WebCrypto AES-GCM-256 encrypted
//!   vault in IndexedDB (`nostrblue_mls_vault` v2). By default uses an
//!   automatically generated **non-extractable** `CryptoKey` stored in IndexedDB
//!   (never accessible as raw key bytes in JS or `localStorage`). Users can
//!   optionally opt into a **passphrase / PIN lock** in Settings, which derives
//!   a non-extractable AES-GCM-256 key via PBKDF2-HMAC-SHA256 (310,000
//!   iterations) and deletes the unguarded device key from IndexedDB.

#[cfg(not(all(feature = "web", target_arch = "wasm32")))]
use nostrblue_protocol::zeroize_string::ZeroizeString;

/// Outcome of looking up a secret in platform secure storage.
///
/// Distinguishes genuine absence ([`SecretLookup::NotFound`]) from transient
/// backend/keystore failures or a locked Web vault ([`SecretLookup::Error`]) so
/// callers never wipe or regenerate credentials during a transient glitch or
/// before the user unlocks their vault.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SecretLookup {
    Found(String),
    NotFound,
    Error(String),
}

/// Result of initializing the encrypted WebCrypto IndexedDB vault at startup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WebVaultInitStatus {
    /// Vault is ready and unlocked using the automatic non-extractable device key.
    UnlockedDevice,
    /// User opted into a passphrase/PIN lock; UI must prompt to unlock before
    /// reading vault secrets.
    LockedPassphrase,
    /// Non-web target, or WebCrypto/IndexedDB unavailable in this browser context.
    UnsupportedOrFallback,
}

/// Snapshot of the local encrypted vault configuration and lock state
/// (WebCrypto IndexedDB vault on Web WASM, or encrypted passphrase fallback
/// vault on headless Linux Desktop without an OS secret service).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WebVaultInfo {
    /// True on Web WASM when WebCrypto + IndexedDB are available, or on Desktop
    /// when running in encrypted passphrase fallback mode.
    pub supported: bool,
    /// True once `init_web_vault()` has completed.
    pub initialized: bool,
    /// True when passphrase/PIN protection is enabled.
    pub passphrase_enabled: bool,
    /// True when passphrase/PIN protection is active and the vault is locked.
    pub locked: bool,
    /// True on headless Desktop when a legacy plaintext `vault.secure` (or
    /// first-time headless write) requires setting a passphrase to encrypt at rest.
    pub needs_migration: bool,
    /// True when the active passphrase vault is the Desktop headless fallback
    /// (rather than the browser WebCrypto vault).
    pub is_desktop_fallback: bool,
}

/// Look up a secret value by key, preserving backend errors.
pub fn lookup_secret(key: &str) -> SecretLookup {
    backend::lookup_secret(key)
}

/// Read a secret value by key.
///
/// If the key is not yet in secure storage but exists in legacy plaintext
/// `platform::storage`, callers can use [`get_or_migrate`] to transparently
/// upgrade it and remove the plaintext copy.
pub fn get_secret(key: &str) -> Option<String> {
    match backend::lookup_secret(key) {
        SecretLookup::Found(v) => Some(v),
        SecretLookup::NotFound | SecretLookup::Error(_) => None,
    }
}

/// Store a secret value under `key`.
pub fn set_secret(key: &str, value: &str) -> Result<(), String> {
    backend::set_secret(key, value)
}

/// Delete a secret value under `key`.
pub fn delete_secret(key: &str) -> Result<(), String> {
    backend::delete_secret(key)
}

/// Clear and zeroize any in-memory secret cache (used on desktop logout so
/// plaintext secrets do not remain resident in heap memory after sign-out).
///
/// On headless Linux desktop fallback vaults this also zeroizes and drops the
/// in-memory passphrase-derived master key and locks the vault until re-unlocked.
/// Never deletes persistent secrets from OS keyring, Android Keystore, or
/// IndexedDB.
pub fn clear_memory_cache() {
    backend::clear_memory_cache();
}

static VAULT_STATE_CHANGE_HOOK: std::sync::OnceLock<fn()> = std::sync::OnceLock::new();

/// Register a UI callback invoked whenever the local encrypted vault
/// transitions lock/passphrase state (e.g. headless Desktop fallback locking
/// on logout or unlocking via passphrase).
pub fn register_vault_state_change_hook(hook: fn()) {
    let _ = VAULT_STATE_CHANGE_HOOK.set(hook);
}

#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
pub(crate) fn notify_vault_state_changed() {
    if let Some(hook) = VAULT_STATE_CHANGE_HOOK.get() {
        hook();
    }
}

/// Suspend until a locked headless Desktop fallback vault is unlocked (or reset).
///
/// Surfaces the unlock modal via the registered vault state-change hook before
/// awaiting. Returns immediately on non-desktop targets or when the vault is
/// already unlocked.
pub async fn wait_for_desktop_vault_unlock() {
    #[cfg(feature = "desktop")]
    {
        backend::wait_for_desktop_vault_unlock().await;
    }
}

/// True when the active secure-storage backend writes to an encrypted store
/// distinct from plain `platform::storage` (`localStorage` / `settings.json`).
pub fn is_distinct_from_plain_storage() -> bool {
    backend::is_distinct_from_plain_storage()
}

/// Flush any pending encrypted WebCrypto vault writes to IndexedDB on Web WASM.
/// No-op on native targets where writes are committed synchronously.
pub async fn flush_web_vault() -> Result<(), String> {
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        web_vault::flush_now().await
    }
    #[cfg(not(all(feature = "web", target_arch = "wasm32")))]
    {
        Ok(())
    }
}

/// Read `key` from secure storage, distinguishing genuine absence from backend
/// errors. If absent (`NotFound`), checks legacy `platform::storage`, migrates
/// into secure storage, and deletes the legacy plaintext entry whenever secure
/// storage is backed by a distinct encrypted store.
pub fn lookup_or_migrate(key: &str) -> SecretLookup {
    match backend::lookup_secret(key) {
        SecretLookup::Found(val) => SecretLookup::Found(val),
        SecretLookup::Error(err) => SecretLookup::Error(err),
        SecretLookup::NotFound => {
            let legacy = crate::storage::get::<String>(key)
                .ok()
                .or_else(|| crate::storage::get_string(key));
            if let Some(val) = legacy {
                if set_secret(key, &val).is_ok() && backend::is_distinct_from_plain_storage() {
                    let _ = crate::storage::delete(key);
                }
                return SecretLookup::Found(val);
            }
            SecretLookup::NotFound
        }
    }
}

/// Read `key` from secure storage; if absent, check legacy `platform::storage`
/// (both JSON-encoded string and raw string), migrate it into secure storage,
/// and delete the legacy plaintext entry.
pub fn get_or_migrate(key: &str) -> Option<String> {
    match lookup_or_migrate(key) {
        SecretLookup::Found(val) => Some(val),
        SecretLookup::NotFound | SecretLookup::Error(_) => None,
    }
}

/// Async wrapper around [`set_secret`] that offloads blocking OS keyring / JNI /
/// filesystem I/O onto `tokio::task::spawn_blocking` on native targets and
/// awaits the encrypted IndexedDB commit on Web WASM.
pub async fn set_secret_async(key: &str, value: &str) -> Result<(), String> {
    #[cfg(feature = "desktop")]
    {
        let key = key.to_string();
        let value = ZeroizeString(value.to_string());
        let res = tokio::task::spawn_blocking(move || set_secret(&key, &value))
            .await
            .map_err(|e| format!("secure_storage::set_secret task failed: {e}"))?;
        if res.is_err() && backend::desktop_vault_info().locked {
            notify_vault_state_changed();
        }
        res
    }
    #[cfg(all(feature = "native", not(feature = "desktop")))]
    {
        let key = key.to_string();
        let value = ZeroizeString(value.to_string());
        tokio::task::spawn_blocking(move || set_secret(&key, &value))
            .await
            .map_err(|e| format!("secure_storage::set_secret task failed: {e}"))?
    }
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        set_secret(key, value)?;
        web_vault::flush_now().await
    }
    #[cfg(not(any(feature = "native", all(feature = "web", target_arch = "wasm32"))))]
    {
        set_secret(key, value)
    }
}

/// Async wrapper around [`delete_secret`] that offloads blocking I/O on native
/// targets and awaits the encrypted IndexedDB commit on Web WASM.
pub async fn delete_secret_async(key: &str) -> Result<(), String> {
    #[cfg(feature = "desktop")]
    {
        let key = key.to_string();
        let res = tokio::task::spawn_blocking(move || delete_secret(&key))
            .await
            .map_err(|e| format!("secure_storage::delete_secret task failed: {e}"))?;
        if res.is_err() && backend::desktop_vault_info().locked {
            notify_vault_state_changed();
        }
        res
    }
    #[cfg(all(feature = "native", not(feature = "desktop")))]
    {
        let key = key.to_string();
        tokio::task::spawn_blocking(move || delete_secret(&key))
            .await
            .map_err(|e| format!("secure_storage::delete_secret task failed: {e}"))?
    }
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        delete_secret(key)?;
        web_vault::flush_now().await
    }
    #[cfg(not(any(feature = "native", all(feature = "web", target_arch = "wasm32"))))]
    {
        delete_secret(key)
    }
}

// ---------------------------------------------------------------------------
// Web encrypted vault lifecycle & optional user passphrase/PIN lock
// ---------------------------------------------------------------------------

/// Initialize the encrypted WebCrypto IndexedDB vault on Web WASM.
///
/// Must be awaited during startup before `restore_session_async()` so encrypted
/// credentials (`nostr_app_keys`, `nwc_uri`, mnemonics, AI keys) are hydrated
/// into the in-memory `ZeroizeString` cache (or gated behind the user's
/// optional passphrase/PIN unlock prompt).
///
/// No-op returning [`WebVaultInitStatus::UnsupportedOrFallback`] on native targets.
pub async fn init_web_vault() -> WebVaultInitStatus {
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        web_vault::init().await
    }
    #[cfg(feature = "desktop")]
    {
        tokio::task::spawn_blocking(backend::init_desktop_vault)
            .await
            .unwrap_or(WebVaultInitStatus::UnsupportedOrFallback)
    }
    #[cfg(not(any(all(feature = "web", target_arch = "wasm32"), feature = "desktop")))]
    {
        WebVaultInitStatus::UnsupportedOrFallback
    }
}

/// Inspect the current local encrypted vault status (Web or Desktop fallback).
pub fn web_vault_info() -> WebVaultInfo {
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        web_vault::info()
    }
    #[cfg(feature = "desktop")]
    {
        backend::desktop_vault_info()
    }
    #[cfg(not(any(all(feature = "web", target_arch = "wasm32"), feature = "desktop")))]
    {
        WebVaultInfo::default()
    }
}

/// Opt into protecting the local encrypted vault with a user passphrase or PIN
/// (or set the initial passphrase for a headless Desktop fallback vault).
pub async fn enable_web_vault_passphrase(passphrase: &str) -> Result<(), String> {
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        web_vault::enable_passphrase(passphrase).await
    }
    #[cfg(feature = "desktop")]
    {
        let pass = ZeroizeString(passphrase.to_string());
        let res = tokio::task::spawn_blocking(move || backend::setup_desktop_passphrase(&pass))
            .await
            .map_err(|e| format!("desktop vault task failed: {e}"))?;
        if res.is_ok() {
            notify_vault_state_changed();
        }
        res
    }
    #[cfg(not(any(all(feature = "web", target_arch = "wasm32"), feature = "desktop")))]
    {
        let _ = passphrase;
        Err("Vault passphrase lock is only available on web and headless desktop builds".to_string())
    }
}

/// Unlock a passphrase/PIN-protected vault for the current session.
pub async fn unlock_web_vault_with_passphrase(passphrase: &str) -> Result<(), String> {
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        web_vault::unlock_with_passphrase(passphrase).await
    }
    #[cfg(feature = "desktop")]
    {
        let pass = ZeroizeString(passphrase.to_string());
        let res = tokio::task::spawn_blocking(move || backend::unlock_desktop_with_passphrase(&pass))
            .await
            .map_err(|e| format!("desktop vault unlock task failed: {e}"))?;
        if res.is_ok() {
            notify_vault_state_changed();
        }
        res
    }
    #[cfg(not(any(all(feature = "web", target_arch = "wasm32"), feature = "desktop")))]
    {
        let _ = passphrase;
        Err("Vault passphrase lock is only available on web and headless desktop builds".to_string())
    }
}

/// Change the user's vault passphrase or PIN, re-encrypting the vault atomically
/// with a fresh random salt.
pub async fn change_web_vault_passphrase(current: &str, next: &str) -> Result<(), String> {
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        web_vault::change_passphrase(current, next).await
    }
    #[cfg(feature = "desktop")]
    {
        let cur = ZeroizeString(current.to_string());
        let nxt = ZeroizeString(next.to_string());
        let res = tokio::task::spawn_blocking(move || backend::change_desktop_passphrase(&cur, &nxt))
            .await
            .map_err(|e| format!("desktop vault change-passphrase task failed: {e}"))?;
        if res.is_ok() {
            notify_vault_state_changed();
        }
        res
    }
    #[cfg(not(any(all(feature = "web", target_arch = "wasm32"), feature = "desktop")))]
    {
        let _ = (current, next);
        Err("Vault passphrase lock is only available on web and headless desktop builds".to_string())
    }
}

/// Disable optional passphrase/PIN protection on Web builds.
pub async fn disable_web_vault_passphrase(current: &str) -> Result<(), String> {
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        web_vault::disable_passphrase(current).await
    }
    #[cfg(not(all(feature = "web", target_arch = "wasm32")))]
    {
        let _ = current;
        Err("Cannot disable encryption on a headless desktop fallback vault".to_string())
    }
}

/// Flush pending writes, then lock the passphrase-protected vault and wipe
/// cached secrets + derived key material from memory.
pub async fn lock_web_vault_now_async() -> Result<(), String> {
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        web_vault::lock_now_async().await
    }
    #[cfg(feature = "desktop")]
    {
        backend::lock_desktop_vault_now();
        Ok(())
    }
    #[cfg(not(any(all(feature = "web", target_arch = "wasm32"), feature = "desktop")))]
    {
        Err("Vault passphrase lock is only available on web and headless desktop builds".to_string())
    }
}

/// Reset a forgotten passphrase/PIN-locked vault by clearing its encrypted
/// local store and starting clean.
pub async fn reset_locked_web_vault() -> Result<(), String> {
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        web_vault::reset_vault().await
    }
    #[cfg(feature = "desktop")]
    {
        let res = tokio::task::spawn_blocking(backend::reset_desktop_fallback_vault)
            .await
            .map_err(|e| format!("desktop vault reset task failed: {e}"))?;
        if res.is_ok() {
            notify_vault_state_changed();
        }
        res
    }
    #[cfg(not(any(all(feature = "web", target_arch = "wasm32"), feature = "desktop")))]
    {
        Err("Vault reset is only available on web and headless desktop builds".to_string())
    }
}

/// Self-test the OS keyring backend (used by `--keyring-self-test` in Desktop CI).
#[cfg(feature = "desktop")]
pub fn desktop_keyring_self_test() -> Result<String, String> {
    backend::keyring_self_test()
}

// ---------------------------------------------------------------------------
// Encrypted large-blob storage (for MLS keystores & decrypted message logs)
// ---------------------------------------------------------------------------
//
// - **Web (wasm32)**: Encrypted directly with the WebCrypto AES-GCM-256
//   non-extractable `CryptoKey` (device key or user passphrase-derived key)
//   and stored in IndexedDB (`nostrblue_mls_vault` / `blobs`). Zero key
//   material is stored in `localStorage`.
// - **Desktop / Android**: Keeps a 32-byte ChaCha20-Poly1305 master key inside
//   the OS keyring / Android Keystore while storing encrypted blobs in
//   owner-only `0o600` files under `storage::data_dir()/mls_vault/`.

#[cfg_attr(
    all(feature = "web", not(target_arch = "wasm32")),
    allow(dead_code)
)]
const BLOB_MASTER_KEY_SLOT: &str = "nb_mls_blob_master_key_v1";

/// Serializes first-write creation of `BLOB_MASTER_KEY_SLOT` so concurrent
/// `set_blob` / `set_blobs_batch` / legacy migration tasks on native threads
/// never generate conflicting master keys and corrupt encrypted blobs (`P1-08`).
///
/// Canonical lock hierarchy across `secure_storage`:
///   `BLOB_MASTER_KEY_LOCK -> cache() -> runtime()`
/// Nothing holding `cache()` or `runtime()` may ever acquire `BLOB_MASTER_KEY_LOCK`,
/// and `notify_vault_state_changed()` is invoked strictly AFTER dropping all locks.
#[cfg(not(all(feature = "web", target_arch = "wasm32")))]
static BLOB_MASTER_KEY_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(not(all(feature = "web", target_arch = "wasm32")))]
fn lookup_secret_defer_notify(key: &str, state_changed: &mut bool) -> SecretLookup {
    #[cfg(feature = "desktop")]
    {
        let (lookup, changed) = backend::lookup_secret_defer_notify(key);
        *state_changed |= changed;
        lookup
    }
    #[cfg(not(feature = "desktop"))]
    {
        let _ = state_changed;
        backend::lookup_secret(key)
    }
}

#[cfg(not(all(feature = "web", target_arch = "wasm32")))]
fn set_secret_defer_notify(
    key: &str,
    value: &str,
    state_changed: &mut bool,
) -> Result<(), String> {
    #[cfg(feature = "desktop")]
    {
        let (res, changed) = backend::set_secret_defer_notify(key, value);
        *state_changed |= changed;
        res
    }
    #[cfg(not(feature = "desktop"))]
    {
        let _ = state_changed;
        backend::set_secret(key, value)
    }
}

#[cfg(not(all(feature = "web", target_arch = "wasm32")))]
fn parse_blob_master_key(
    lookup: SecretLookup,
) -> Result<Option<zeroize::Zeroizing<[u8; 32]>>, String> {
    match lookup {
        SecretLookup::Found(existing_hex) => {
            let existing_hex = ZeroizeString(existing_hex);
            let bytes = zeroize::Zeroizing::new(
                hex::decode(existing_hex.trim())
                    .map_err(|e| format!("corrupt blob master key hex: {e}"))?,
            );
            if bytes.len() != 32 {
                return Err(format!(
                    "corrupt blob master key length: expected 32 bytes, got {}",
                    bytes.len()
                ));
            }
            let mut key = zeroize::Zeroizing::new([0u8; 32]);
            key.copy_from_slice(&bytes);
            Ok(Some(key))
        }
        SecretLookup::NotFound => Ok(None),
        SecretLookup::Error(e) => Err(format!(
            "secure storage temporarily unavailable while reading blob master key: {e}"
        )),
    }
}

#[cfg(not(all(feature = "web", target_arch = "wasm32")))]
fn get_existing_blob_master_key() -> Result<Option<zeroize::Zeroizing<[u8; 32]>>, String> {
    parse_blob_master_key(lookup_secret(BLOB_MASTER_KEY_SLOT))
}

#[cfg(not(all(feature = "web", target_arch = "wasm32")))]
fn create_blob_master_key_locked(
    state_changed: &mut bool,
) -> Result<zeroize::Zeroizing<[u8; 32]>, String> {
    let _init_guard = BLOB_MASTER_KEY_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(key) = parse_blob_master_key(lookup_secret_defer_notify(
        BLOB_MASTER_KEY_SLOT,
        state_changed,
    ))? {
        return Ok(key);
    }
    let mut key = zeroize::Zeroizing::new([0u8; 32]);
    getrandom::getrandom(&mut *key).map_err(|e| format!("generate blob master key: {e}"))?;
    let encoded = ZeroizeString(hex::encode(*key));
    set_secret_defer_notify(BLOB_MASTER_KEY_SLOT, &encoded, state_changed)?;
    Ok(key)
}

#[cfg(not(all(feature = "web", target_arch = "wasm32")))]
fn get_or_create_blob_master_key() -> Result<zeroize::Zeroizing<[u8; 32]>, String> {
    if let Some(key) = get_existing_blob_master_key()? {
        return Ok(key);
    }
    let mut state_changed = false;
    let result = create_blob_master_key_locked(&mut state_changed);
    #[cfg(feature = "desktop")]
    if state_changed {
        notify_vault_state_changed();
    }
    #[cfg(not(feature = "desktop"))]
    let _ = state_changed;
    result
}

/// Outcome of looking up an encrypted large blob in platform secure storage.
///
/// Mirrors [`SecretLookup`] so critical stores (like the Marmot MLS keystore)
/// never silently wipe and reinitialize state on a transient I/O, decrypt,
/// keyring, or locked-vault error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlobLookup {
    Found(String),
    NotFound,
    Error(String),
}

/// Read an encrypted large blob by `key`, distinguishing genuine absence
/// (`BlobLookup::NotFound`) from storage/decrypt/vault errors (`BlobLookup::Error`).
pub async fn lookup_blob(key: &str) -> BlobLookup {
    #[cfg(feature = "native")]
    {
        let key_owned = key.to_string();
        match tokio::task::spawn_blocking(move || {
            if let Some(raw_enc) = blob_backend::read_raw_sync(&key_owned) {
                return match get_existing_blob_master_key() {
                    Ok(Some(master_key)) => {
                        match nostrblue_protocol::local_blob::open_local_blob(
                            &master_key,
                            &key_owned,
                            &raw_enc,
                        ) {
                            Ok(plain) => BlobLookup::Found(plain),
                            Err(e) => {
                                log::warn!("Failed to decrypt local vault blob `{key_owned}`: {e}");
                                BlobLookup::Error(format!(
                                    "Failed to decrypt local vault blob `{key_owned}`: {e}"
                                ))
                            }
                        }
                    }
                    Ok(None) => {
                        log::warn!(
                            "Vault blob `{key_owned}` exists on disk but blob master key is absent"
                        );
                        BlobLookup::Error(format!(
                            "Vault blob `{key_owned}` exists on disk but blob master key is absent"
                        ))
                    }
                    Err(e) => {
                        log::warn!("Cannot decrypt local vault blob `{key_owned}`: {e}");
                        BlobLookup::Error(format!(
                            "Cannot decrypt local vault blob `{key_owned}`: {e}"
                        ))
                    }
                };
            }
            match lookup_secret(&key_owned) {
                SecretLookup::Found(legacy) if !legacy.is_empty() => {
                    if let Ok(master_key) = get_or_create_blob_master_key()
                        && let Ok(sealed) = nostrblue_protocol::local_blob::seal_local_blob(
                            &master_key,
                            &key_owned,
                            &legacy,
                        )
                        && blob_backend::write_raw_sync(&key_owned, &sealed).is_ok()
                    {
                        let _ = delete_secret(&key_owned);
                    }
                    BlobLookup::Found(legacy)
                }
                SecretLookup::Found(_) | SecretLookup::NotFound => BlobLookup::NotFound,
                SecretLookup::Error(e) => BlobLookup::Error(e),
            }
        })
        .await
        {
            Ok(res) => res,
            Err(e) => BlobLookup::Error(format!("Blob lookup task failed: {e}")),
        }
    }
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        web_vault::lookup_blob(key).await
    }
    #[cfg(not(any(feature = "native", all(feature = "web", target_arch = "wasm32"))))]
    {
        if let Some(raw_enc) = blob_backend::read_raw(key).await {
            return match get_existing_blob_master_key() {
                Ok(Some(master_key)) => {
                    match nostrblue_protocol::local_blob::open_local_blob(
                        &master_key,
                        key,
                        &raw_enc,
                    ) {
                        Ok(plain) => BlobLookup::Found(plain),
                        Err(e) => {
                            log::warn!("Failed to decrypt local vault blob `{key}`: {e}");
                            BlobLookup::Error(format!(
                                "Failed to decrypt local vault blob `{key}`: {e}"
                            ))
                        }
                    }
                }
                Ok(None) => {
                    log::warn!("Vault blob `{key}` exists on disk but blob master key is absent");
                    BlobLookup::Error(format!(
                        "Vault blob `{key}` exists on disk but blob master key is absent"
                    ))
                }
                Err(e) => {
                    log::warn!("Cannot decrypt local vault blob `{key}`: {e}");
                    BlobLookup::Error(format!("Cannot decrypt local vault blob `{key}`: {e}"))
                }
            };
        }
        match lookup_secret(key) {
            SecretLookup::Found(legacy) if !legacy.is_empty() => {
                if set_blob(key, &legacy).await.is_ok() {
                    let _ = delete_secret(key);
                }
                BlobLookup::Found(legacy)
            }
            SecretLookup::Found(_) | SecretLookup::NotFound => BlobLookup::NotFound,
            SecretLookup::Error(e) => BlobLookup::Error(e),
        }
    }
}

/// Read an encrypted large blob by `key`, transparently migrating any legacy
/// copy previously saved directly in `secure_storage`.
pub async fn get_blob(key: &str) -> Option<String> {
    match lookup_blob(key).await {
        BlobLookup::Found(v) => Some(v),
        BlobLookup::NotFound | BlobLookup::Error(_) => None,
    }
}

/// Encrypt and persist a large blob under `key`.
pub async fn set_blob(key: &str, plaintext: &str) -> Result<(), String> {
    #[cfg(feature = "native")]
    {
        let key_owned = key.to_string();
        let plaintext_owned = ZeroizeString(plaintext.to_string());
        tokio::task::spawn_blocking(move || {
            let master_key = get_or_create_blob_master_key()?;
            let sealed = nostrblue_protocol::local_blob::seal_local_blob(
                &master_key,
                &key_owned,
                &plaintext_owned,
            )?;
            blob_backend::write_raw_sync(&key_owned, &sealed)
        })
        .await
        .map_err(|e| format!("secure_storage::set_blob task failed: {e}"))?
    }
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        web_vault::set_blob(key, plaintext).await
    }
    #[cfg(not(any(feature = "native", all(feature = "web", target_arch = "wasm32"))))]
    {
        let master_key = get_or_create_blob_master_key()?;
        let sealed = nostrblue_protocol::local_blob::seal_local_blob(&master_key, key, plaintext)?;
        blob_backend::write_raw(key, &sealed).await
    }
}

/// Delete an encrypted large blob under `key` (and any legacy copy).
pub async fn delete_blob(key: &str) -> Result<(), String> {
    #[cfg(feature = "native")]
    {
        let key_owned = key.to_string();
        tokio::task::spawn_blocking(move || {
            let _ = delete_secret(&key_owned);
            blob_backend::delete_raw_sync(&key_owned)
        })
        .await
        .map_err(|e| format!("secure_storage::delete_blob task failed: {e}"))?
    }
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        let _ = delete_secret(key);
        web_vault::delete_blob(key).await
    }
    #[cfg(not(any(feature = "native", all(feature = "web", target_arch = "wasm32"))))]
    {
        let _ = delete_secret(key);
        blob_backend::delete_raw(key).await
    }
}

/// Atomically encrypt and persist a batch of large blobs (`puts`) and remove
/// deleted blob keys (`deletes`) inside one IndexedDB write transaction on Web
/// (preserving WebCrypto AES-GCM + AAD, passphrase lock, rekey, and wipe).
pub async fn set_blobs_batch(puts: &[(&str, &str)], deletes: &[&str]) -> Result<(), String> {
    if puts.is_empty() && deletes.is_empty() {
        return Ok(());
    }
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        web_vault::set_blobs_batch(puts, deletes).await
    }
    #[cfg(feature = "native")]
    {
        let owned_puts: Vec<(String, ZeroizeString)> = puts
            .iter()
            .map(|(k, v)| ((*k).to_string(), ZeroizeString((*v).to_string())))
            .collect();
        let owned_deletes: Vec<String> = deletes.iter().map(|k| (*k).to_string()).collect();
        tokio::task::spawn_blocking(move || {
            if !owned_puts.is_empty() {
                let master_key = get_or_create_blob_master_key()?;
                for (key, plain) in &owned_puts {
                    let sealed = nostrblue_protocol::local_blob::seal_local_blob(
                        &master_key,
                        key,
                        plain,
                    )?;
                    blob_backend::write_raw_sync(key, &sealed)?;
                }
            }
            for key in &owned_deletes {
                let _ = delete_secret(key);
                blob_backend::delete_raw_sync(key)?;
            }
            Ok(())
        })
        .await
        .map_err(|e| format!("secure_storage::set_blobs_batch task failed: {e}"))?
    }
    #[cfg(not(any(feature = "native", all(feature = "web", target_arch = "wasm32"))))]
    {
        for (key, plain) in puts {
            set_blob(key, plain).await?;
        }
        for key in deletes {
            delete_blob(key).await?;
        }
        Ok(())
    }
}

/// List all blob keys currently stored in the encrypted blob store whose key
/// starts with `prefix`.
pub async fn list_blob_keys_with_prefix(prefix: &str) -> Result<Vec<String>, String> {
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        web_vault::list_blob_keys_with_prefix(prefix).await
    }
    #[cfg(not(all(feature = "web", target_arch = "wasm32")))]
    {
        let _ = prefix;
        Ok(Vec::new())
    }
}

/// Returns true if a browser `localStorage` key holds sensitive credential data
/// that must be migrated into the encrypted WebCrypto IndexedDB vault and purged
/// from plaintext `localStorage`.
#[cfg(any(all(feature = "web", target_arch = "wasm32"), test))]
fn is_legacy_secret_storage_key(key: &str) -> bool {
    matches!(
        key,
        "nostr_app_keys"
            | "nwc_uri"
            | "mostro_mnemonic"
            | "funds_mnemonic"
            | "scruple_mnemonic"
            | "spark_standalone_mnemonic"
            | "spark_api_key_override"
            | "legacy_cashu_p2pk_privkeys"
            | "legacy_cashu_seeds"
            | "legacy_bch_mnemonics"
            | "legacy_btc_mnemonics"
            | "legacy_spark_mnemonics"
            | "legacy_scruple_mnemonics"
            | "nostr_blue_ai_provider_state"
            | "pending_offline_tokens"
    ) || key.starts_with("nwc_uri_v1/")
        || key.starts_with("mostro_mnemonic_")
        || key.starts_with("funds_mnemonic_")
        || key.starts_with("scruple_mnemonic_")
        || key.starts_with("spark_standalone_mnemonic_")
        || key.starts_with("legacy_cashu_p2pk_privkeys_")
        || key.starts_with("legacy_cashu_seeds_")
        || key.starts_with("legacy_bch_mnemonics_")
        || key.starts_with("legacy_btc_mnemonics_")
        || key.starts_with("legacy_spark_mnemonics_")
        || key.starts_with("legacy_scruple_mnemonics_")
        || key.starts_with("pending_offline_tokens/")
        || key.starts_with("dm_unwrap_index_key_v1:")
        || key.starts_with("marmot_kp_ref_")
        || (key.starts_with("account_")
            && (key.ends_with("_ncryptsec") || key.ends_with("_app_keys")))
}

// ---------------------------------------------------------------------------
// WebCrypto AES-GCM + IndexedDB encrypted vault (Web WASM)
// ---------------------------------------------------------------------------

#[cfg(all(feature = "web", target_arch = "wasm32"))]
mod web_vault {
    use super::{
        is_legacy_secret_storage_key, SecretLookup, WebVaultInfo, WebVaultInitStatus,
        BLOB_MASTER_KEY_SLOT,
    };
    use crate::indexeddb::IdbKvDb;
    use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
    use nostrblue_protocol::zeroize_string::ZeroizeString;
    use serde::{Deserialize, Serialize};
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::JsFuture;
    use web_sys::{CryptoKey, SubtleCrypto};

    const DB_NAME: &str = "nostrblue_mls_vault";
    const DB_VERSION: u32 = 2;
    const STORE_BLOBS: &str = "blobs";
    const STORE_KEYS: &str = "keys";
    const STORE_VAULT: &str = "vault";

    const DEVICE_KEY_ID: &str = "device_aes_key_v1";
    const VAULT_META_KEY: &str = "vault_meta_v1";
    const VAULT_SECRETS_KEY: &str = "secrets_v1";
    const WC_PREFIX: &str = "wc1:";
    const SECRETS_AAD: &str = "nostr.blue:web_vault:secrets_v1";
    const PBKDF2_ITERATIONS: u32 = 310_000;
    const MIN_PASSPHRASE_LEN: usize = 4;

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum VaultMode {
        #[default]
        Device,
        Passphrase,
    }

    #[derive(Clone, Debug, Serialize, Deserialize)]
    struct VaultMeta {
        mode: VaultMode,
        #[serde(default)]
        salt_b64: Option<String>,
        #[serde(default)]
        iterations: u32,
    }

    impl VaultMeta {
        fn device() -> Self {
            Self {
                mode: VaultMode::Device,
                salt_b64: None,
                iterations: 0,
            }
        }

        fn passphrase(salt_b64: String, iterations: u32) -> Self {
            Self {
                mode: VaultMode::Passphrase,
                salt_b64: Some(salt_b64),
                iterations,
            }
        }
    }

    #[derive(Default)]
    struct RuntimeState {
        initialized: bool,
        supported: bool,
        /// Non-`None` when an existing IndexedDB vault failed to load/decrypt.
        /// Keeps the backend fail-closed so we neither leak new secrets to
        /// plaintext `localStorage` nor overwrite intact ciphertext.
        vault_error: Option<String>,
        mode: VaultMode,
        locked: bool,
        active_key: Option<CryptoKey>,
        secrets: BTreeMap<String, ZeroizeString>,
        /// Incremented whenever the active key / lock / vault epoch changes so
        /// stale async flushes or blob writes can never commit under an old key.
        epoch: u64,
        /// Incremented on every `set_secret` / `delete_secret` mutation so
        /// `atomic_rekey` never clobbers a concurrent synchronous write.
        secrets_rev: u64,
        flush_in_flight: bool,
        flush_dirty: bool,
    }

    /// Serializes all IndexedDB vault/blob mutations (`init`, `schedule_flush`,
    /// `flush_now`, `set_blob`, `delete_blob`, `enable/change/disable_passphrase`,
    /// `unlock`, `lock_now_async`, `reset_vault`).
    static VAULT_IO_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
        std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

    thread_local! {
        static STATE: RefCell<RuntimeState> = RefCell::new(RuntimeState::default());
    }

    fn blob_aad(key: &str) -> String {
        format!("nostr.blue:mls_blob:{key}")
    }

    async fn open_db() -> Result<IdbKvDb, String> {
        IdbKvDb::open(
            DB_NAME,
            DB_VERSION,
            &[STORE_BLOBS, STORE_KEYS, STORE_VAULT],
            &[],
        )
        .await
    }

    fn subtle_crypto() -> Result<SubtleCrypto, String> {
        let window = web_sys::window().ok_or_else(|| "window unavailable".to_string())?;
        let crypto = window
            .crypto()
            .map_err(|e| format!("WebCrypto unavailable: {e:?}"))?;
        Ok(crypto.subtle())
    }

    fn set_prop(obj: &js_sys::Object, key: &str, value: &JsValue) -> Result<(), String> {
        js_sys::Reflect::set(obj, &JsValue::from_str(key), value)
            .map_err(|e| format!("JS object property set `{key}` failed: {e:?}"))?;
        Ok(())
    }

    fn js_usages(usages: &[&str]) -> JsValue {
        let arr = js_sys::Array::new();
        for u in usages {
            arr.push(&JsValue::from_str(u));
        }
        arr.into()
    }

    async fn generate_device_key(subtle: &SubtleCrypto) -> Result<CryptoKey, String> {
        let alg = js_sys::Object::new();
        set_prop(&alg, "name", &JsValue::from_str("AES-GCM"))?;
        set_prop(&alg, "length", &JsValue::from_f64(256.0))?;
        let promise = subtle
            .generate_key_with_object(&alg, false, &js_usages(&["encrypt", "decrypt"]))
            .map_err(|e| format!("WebCrypto generateKey failed: {e:?}"))?;
        let val = JsFuture::from(promise)
            .await
            .map_err(|e| format!("WebCrypto generateKey rejected: {e:?}"))?;
        val.dyn_into::<CryptoKey>()
            .map_err(|_| "WebCrypto generateKey did not return CryptoKey".to_string())
    }

    async fn derive_passphrase_key(
        subtle: &SubtleCrypto,
        passphrase: &str,
        salt: &[u8],
        iterations: u32,
    ) -> Result<CryptoKey, String> {
        let raw_bytes = js_sys::Uint8Array::from(passphrase.as_bytes());
        let import_promise = subtle
            .import_key_with_str(
                "raw",
                raw_bytes.as_ref(),
                "PBKDF2",
                false,
                &js_usages(&["deriveKey"]),
            )
            .map_err(|e| format!("WebCrypto PBKDF2 importKey failed: {e:?}"))?;
        let base_key = JsFuture::from(import_promise)
            .await
            .map_err(|e| format!("WebCrypto PBKDF2 importKey rejected: {e:?}"))?
            .dyn_into::<CryptoKey>()
            .map_err(|_| "WebCrypto importKey did not return CryptoKey".to_string())?;
        // Zero out the JS view of passphrase bytes immediately after importKey.
        raw_bytes.fill(0, 0, raw_bytes.length());

        let pbkdf2_params = js_sys::Object::new();
        set_prop(&pbkdf2_params, "name", &JsValue::from_str("PBKDF2"))?;
        let salt_arr = js_sys::Uint8Array::from(salt);
        set_prop(&pbkdf2_params, "salt", salt_arr.as_ref())?;
        set_prop(&pbkdf2_params, "iterations", &JsValue::from_f64(iterations as f64))?;
        set_prop(&pbkdf2_params, "hash", &JsValue::from_str("SHA-256"))?;

        let derived_alg = js_sys::Object::new();
        set_prop(&derived_alg, "name", &JsValue::from_str("AES-GCM"))?;
        set_prop(&derived_alg, "length", &JsValue::from_f64(256.0))?;

        let derive_promise = subtle
            .derive_key_with_object_and_object(
                &pbkdf2_params,
                &base_key,
                &derived_alg,
                false,
                &js_usages(&["encrypt", "decrypt"]),
            )
            .map_err(|e| format!("WebCrypto deriveKey failed: {e:?}"))?;
        let derived = JsFuture::from(derive_promise)
            .await
            .map_err(|e| format!("WebCrypto deriveKey rejected: {e:?}"))?;
        derived
            .dyn_into::<CryptoKey>()
            .map_err(|_| "WebCrypto deriveKey did not return CryptoKey".to_string())
    }

    async fn wc_encrypt(key: &CryptoKey, aad: &str, plaintext: &[u8]) -> Result<String, String> {
        let subtle = subtle_crypto()?;
        let mut iv = [0u8; 12];
        getrandom::getrandom(&mut iv).map_err(|e| format!("RNG error: {e}"))?;
        let iv_js = js_sys::Uint8Array::from(iv.as_slice());
        let aad_js = js_sys::Uint8Array::from(aad.as_bytes());
        let params = js_sys::Object::new();
        set_prop(&params, "name", &JsValue::from_str("AES-GCM"))?;
        set_prop(&params, "iv", iv_js.as_ref())?;
        set_prop(&params, "additionalData", aad_js.as_ref())?;
        set_prop(&params, "tagLength", &JsValue::from_f64(128.0))?;

        let promise = subtle
            .encrypt_with_object_and_u8_array(&params, key, plaintext)
            .map_err(|e| format!("WebCrypto AES-GCM encrypt failed: {e:?}"))?;
        let buf = JsFuture::from(promise)
            .await
            .map_err(|e| format!("WebCrypto AES-GCM encrypt rejected: {e:?}"))?;
        let ct = js_sys::Uint8Array::new(&buf).to_vec();
        let mut combined = Vec::with_capacity(12 + ct.len());
        combined.extend_from_slice(&iv);
        combined.extend_from_slice(&ct);
        Ok(format!("{WC_PREFIX}{}", BASE64.encode(&combined)))
    }

    async fn wc_decrypt(key: &CryptoKey, aad: &str, encoded: &str) -> Result<Vec<u8>, String> {
        let b64 = encoded
            .strip_prefix(WC_PREFIX)
            .ok_or_else(|| "Invalid WebCrypto ciphertext prefix".to_string())?;
        let raw = BASE64
            .decode(b64)
            .map_err(|e| format!("Invalid WebCrypto base64 payload: {e}"))?;
        if raw.len() < 12 + 16 {
            return Err("Truncated WebCrypto AES-GCM payload".to_string());
        }
        let (iv, ct) = raw.split_at(12);
        let subtle = subtle_crypto()?;
        let iv_js = js_sys::Uint8Array::from(iv);
        let aad_js = js_sys::Uint8Array::from(aad.as_bytes());
        let params = js_sys::Object::new();
        set_prop(&params, "name", &JsValue::from_str("AES-GCM"))?;
        set_prop(&params, "iv", iv_js.as_ref())?;
        set_prop(&params, "additionalData", aad_js.as_ref())?;
        set_prop(&params, "tagLength", &JsValue::from_f64(128.0))?;

        let promise = subtle
            .decrypt_with_object_and_u8_array(&params, key, ct)
            .map_err(|e| format!("WebCrypto AES-GCM decrypt failed: {e:?}"))?;
        let buf = JsFuture::from(promise)
            .await
            .map_err(|_| "Incorrect passphrase/PIN or tampered vault ciphertext".to_string())?;
        Ok(js_sys::Uint8Array::new(&buf).to_vec())
    }

    async fn encrypt_secrets_map(
        key: &CryptoKey,
        secrets: &BTreeMap<String, ZeroizeString>,
    ) -> Result<String, String> {
        let json = ZeroizeString(
            serde_json::to_string(secrets)
                .map_err(|e| format!("Failed to serialize web vault secrets: {e}"))?,
        );
        wc_encrypt(key, SECRETS_AAD, json.as_bytes()).await
    }

    async fn decrypt_secrets_map(
        key: &CryptoKey,
        ciphertext: &str,
    ) -> Result<BTreeMap<String, ZeroizeString>, String> {
        let mut plain_bytes = zeroize::Zeroizing::new(wc_decrypt(key, SECRETS_AAD, ciphertext).await?);
        let plain_str = ZeroizeString(
            String::from_utf8(std::mem::take(&mut *plain_bytes))
                .map_err(|e| format!("Corrupt UTF-8 in web vault secrets: {e}"))?,
        );
        serde_json::from_str::<BTreeMap<String, ZeroizeString>>(&plain_str)
            .map_err(|e| format!("Corrupt JSON in web vault secrets: {e}"))
    }

    fn read_legacy_local_storage_value(key: &str) -> Option<String> {
        crate::storage::get::<String>(key)
            .ok()
            .or_else(|| crate::storage::get_raw_local_storage_item(key))
    }

    /// Migrate any legacy plaintext secrets from `localStorage` into the
    /// encrypted IndexedDB vault, deleting plaintext copies ONLY after the
    /// encrypted IndexedDB commit succeeds.
    async fn migrate_legacy_local_storage_secrets(
        db: &IdbKvDb,
        key: &CryptoKey,
        secrets: &mut BTreeMap<String, ZeroizeString>,
    ) {
        let mut migrated_keys = Vec::new();
        for ls_key in crate::storage::list_local_storage_keys() {
            if !is_legacy_secret_storage_key(&ls_key) {
                continue;
            }
            if let Some(val) = read_legacy_local_storage_value(&ls_key) {
                secrets
                    .entry(ls_key.clone())
                    .or_insert_with(|| ZeroizeString(val));
                migrated_keys.push(ls_key);
            }
        }
        if migrated_keys.is_empty() {
            return;
        }
        match encrypt_secrets_map(key, secrets).await {
            Ok(enc) => {
                if let Err(e) = db.put(STORE_VAULT, VAULT_SECRETS_KEY, &enc).await {
                    log::warn!("Failed to commit migrated web vault secrets to IndexedDB: {e}");
                    return;
                }
                for ls_key in migrated_keys {
                    let _ = crate::storage::delete(&ls_key);
                }
                log::info!("Migrated legacy web credentials into encrypted WebCrypto IndexedDB vault");
            }
            Err(e) => {
                log::warn!("Failed to encrypt migrated web vault secrets: {e}");
            }
        }
    }

    /// Stage 1 migration: re-encrypt any legacy `nb_blob_v1` MLS blobs under the
    /// non-extractable WebCrypto key and purge `nb_mls_blob_master_key_v1` from
    /// `localStorage` and the secret map.
    async fn migrate_legacy_mls_blobs(
        db: &IdbKvDb,
        key: &CryptoKey,
        secrets: &mut BTreeMap<String, ZeroizeString>,
    ) {
        let legacy_hex = read_legacy_local_storage_value(BLOB_MASTER_KEY_SLOT)
            .or_else(|| secrets.get(BLOB_MASTER_KEY_SLOT).map(|s| s.to_string()));
        let Some(legacy_hex) = legacy_hex.map(ZeroizeString) else {
            return;
        };
        let Ok(bytes) = hex::decode(legacy_hex.trim()).map(zeroize::Zeroizing::new) else {
            let _ = crate::storage::delete(BLOB_MASTER_KEY_SLOT);
            secrets.remove(BLOB_MASTER_KEY_SLOT);
            return;
        };
        if bytes.len() != 32 {
            let _ = crate::storage::delete(BLOB_MASTER_KEY_SLOT);
            secrets.remove(BLOB_MASTER_KEY_SLOT);
            return;
        }
        let mut legacy_master = zeroize::Zeroizing::new([0u8; 32]);
        legacy_master.copy_from_slice(&bytes);

        let Ok(all_blobs) = db.get_all(STORE_BLOBS).await else {
            return;
        };
        let mut reencrypted = Vec::new();
        let mut all_ok = true;
        for (blob_key, raw_enc) in all_blobs {
            if raw_enc.starts_with(WC_PREFIX) {
                continue;
            }
            match nostrblue_protocol::local_blob::open_local_blob(
                &legacy_master,
                &blob_key,
                &raw_enc,
            ) {
                Ok(plain) => {
                    let plain = ZeroizeString(plain);
                    match wc_encrypt(key, &blob_aad(&blob_key), plain.as_bytes()).await {
                        Ok(new_enc) => reencrypted.push((blob_key, new_enc)),
                        Err(e) => {
                            log::warn!("Failed to re-encrypt MLS blob `{blob_key}` with WebCrypto: {e}");
                            all_ok = false;
                        }
                    }
                }
                Err(e) => {
                    log::warn!("Failed to open legacy MLS blob `{blob_key}` during WebCrypto migration: {e}");
                    all_ok = false;
                }
            }
        }
        if !reencrypted.is_empty() {
            let refs: Vec<(&str, &str)> = reencrypted
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            if let Err(e) = db.put_many(STORE_BLOBS, &refs).await {
                log::warn!("Failed to persist migrated MLS blobs: {e}");
                return;
            }
        }
        if all_ok {
            let _ = crate::storage::delete(BLOB_MASTER_KEY_SLOT);
            if secrets.remove(BLOB_MASTER_KEY_SLOT).is_some()
                && let Ok(enc) = encrypt_secrets_map(key, secrets).await
            {
                let _ = db.put(STORE_VAULT, VAULT_SECRETS_KEY, &enc).await;
            }
            log::info!("Migrated MLS blobs to non-extractable WebCrypto key and purged legacy localStorage key");
        }
    }

    const WEB_VAULT_ACTIVE_MARKER: &str = "nb_web_vault_active_v1";

    fn mark_web_vault_active() {
        let _ = crate::storage::set_string(WEB_VAULT_ACTIVE_MARKER, "1");
    }

    fn web_vault_was_active() -> bool {
        crate::storage::get_string(WEB_VAULT_ACTIVE_MARKER).is_some()
    }

    fn set_vault_init_error(reason: String) -> WebVaultInitStatus {
        log::error!("WebCrypto vault fail-closed (preserving existing IndexedDB state): {reason}");
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            st.initialized = true;
            st.supported = true;
            st.vault_error = Some(reason);
            st.active_key = None;
            st.secrets.clear();
            st.flush_dirty = false;
        });
        WebVaultInitStatus::UnsupportedOrFallback
    }

    pub async fn init() -> WebVaultInitStatus {
        let fast_status = || {
            STATE.with(|s| {
                let st = s.borrow();
                if !st.initialized {
                    None
                } else if !st.supported || st.vault_error.is_some() {
                    Some(WebVaultInitStatus::UnsupportedOrFallback)
                } else if st.locked {
                    Some(WebVaultInitStatus::LockedPassphrase)
                } else {
                    Some(WebVaultInitStatus::UnlockedDevice)
                }
            })
        };
        if let Some(status) = fast_status() {
            return status;
        }

        let _io_guard = VAULT_IO_LOCK.lock().await;
        if let Some(status) = fast_status() {
            return status;
        }
        init_locked().await
    }

    async fn init_locked() -> WebVaultInitStatus {
        let subtle = match subtle_crypto() {
            Ok(s) => s,
            Err(e) => {
                if web_vault_was_active() {
                    return set_vault_init_error(format!(
                        "WebCrypto unavailable while encrypted vault marker exists: {e}"
                    ));
                }
                log::warn!("WebCrypto unavailable ({e}); falling back to standard browser storage");
                STATE.with(|s| {
                    let mut st = s.borrow_mut();
                    st.initialized = true;
                    st.supported = false;
                    st.vault_error = None;
                });
                return WebVaultInitStatus::UnsupportedOrFallback;
            }
        };

        let db = match open_db().await {
            Ok(db) => db,
            Err(e) => {
                if web_vault_was_active() {
                    return set_vault_init_error(format!(
                        "IndexedDB vault temporarily unavailable while encrypted vault marker exists: {e}"
                    ));
                }
                log::warn!("IndexedDB vault unavailable ({e}); falling back to standard browser storage");
                STATE.with(|s| {
                    let mut st = s.borrow_mut();
                    st.initialized = true;
                    st.supported = false;
                    st.vault_error = None;
                });
                return WebVaultInitStatus::UnsupportedOrFallback;
            }
        };

        let meta: Option<VaultMeta> = match db.get_json(STORE_VAULT, VAULT_META_KEY).await {
            Ok(m) => m,
            Err(e) => {
                return set_vault_init_error(format!(
                    "Failed to read encrypted vault metadata from IndexedDB: {e}"
                ));
            }
        };
        if let Some(ref m) = meta
            && m.mode == VaultMode::Passphrase
        {
            mark_web_vault_active();
            STATE.with(|s| {
                let mut st = s.borrow_mut();
                st.initialized = true;
                st.supported = true;
                st.vault_error = None;
                st.mode = VaultMode::Passphrase;
                st.locked = true;
                st.active_key = None;
                st.secrets.clear();
            });
            return WebVaultInitStatus::LockedPassphrase;
        }

        // Read existing device key and encrypted payload BEFORE ever generating a
        // fresh device key so transient IDB errors or corrupted records never
        // overwrite an existing key or wipe encrypted secrets.
        let existing_key_val = match db.get_js_value(STORE_KEYS, DEVICE_KEY_ID).await {
            Ok(v) => v,
            Err(e) => {
                return set_vault_init_error(format!(
                    "Failed to read WebCrypto device key from IndexedDB: {e}"
                ));
            }
        };
        let existing_enc_secrets = match db.get(STORE_VAULT, VAULT_SECRETS_KEY).await {
            Ok(v) => v,
            Err(e) => {
                return set_vault_init_error(format!(
                    "Failed to read encrypted vault payload from IndexedDB: {e}"
                ));
            }
        };

        // Device mode (default): load or create non-extractable CryptoKey in IndexedDB.
        let device_key = match existing_key_val {
            Some(val) if !val.is_undefined() && !val.is_null() => match val.dyn_into::<CryptoKey>()
            {
                Ok(k) => k,
                Err(_) => {
                    if existing_enc_secrets.is_some() || web_vault_was_active() {
                        return set_vault_init_error(
                            "Stored WebCrypto device key handle is invalid while encrypted vault data exists"
                                .to_string(),
                        );
                    }
                    match generate_device_key(&subtle).await {
                        Ok(k) => {
                            if let Err(e) =
                                db.put_js_value(STORE_KEYS, DEVICE_KEY_ID, k.as_ref()).await
                            {
                                return set_vault_init_error(format!(
                                    "Failed to store WebCrypto device key: {e}"
                                ));
                            }
                            k
                        }
                        Err(e) => {
                            log::warn!("Failed to generate WebCrypto device key: {e}");
                            STATE.with(|s| {
                                let mut st = s.borrow_mut();
                                st.initialized = true;
                                st.supported = false;
                                st.vault_error = None;
                            });
                            return WebVaultInitStatus::UnsupportedOrFallback;
                        }
                    }
                }
            },
            _ => {
                if existing_enc_secrets.is_some() {
                    return set_vault_init_error(
                        "WebCrypto device key is missing while encrypted vault secrets exist"
                            .to_string(),
                    );
                }
                match generate_device_key(&subtle).await {
                    Ok(k) => {
                        if let Err(e) =
                            db.put_js_value(STORE_KEYS, DEVICE_KEY_ID, k.as_ref()).await
                        {
                            if web_vault_was_active() {
                                return set_vault_init_error(format!(
                                    "Failed to persist WebCrypto device key: {e}"
                                ));
                            }
                            log::warn!("Failed to persist WebCrypto device key: {e}");
                            STATE.with(|s| {
                                let mut st = s.borrow_mut();
                                st.initialized = true;
                                st.supported = false;
                                st.vault_error = None;
                            });
                            return WebVaultInitStatus::UnsupportedOrFallback;
                        }
                        let _ = db
                            .put_json(STORE_VAULT, VAULT_META_KEY, &VaultMeta::device())
                            .await;
                        k
                    }
                    Err(e) => {
                        if web_vault_was_active() {
                            return set_vault_init_error(format!(
                                "Failed to generate WebCrypto device key: {e}"
                            ));
                        }
                        log::warn!("Failed to generate WebCrypto device key: {e}");
                        STATE.with(|s| {
                            let mut st = s.borrow_mut();
                            st.initialized = true;
                            st.supported = false;
                            st.vault_error = None;
                        });
                        return WebVaultInitStatus::UnsupportedOrFallback;
                    }
                }
            }
        };

        if meta.is_none() {
            let _ = db
                .put_json(STORE_VAULT, VAULT_META_KEY, &VaultMeta::device())
                .await;
        }

        let mut secrets = match existing_enc_secrets {
            Some(enc) => match decrypt_secrets_map(&device_key, &enc).await {
                Ok(map) => map,
                Err(e) => {
                    return set_vault_init_error(format!(
                        "Failed to decrypt web vault secrets: {e}"
                    ));
                }
            },
            None => BTreeMap::new(),
        };

        migrate_legacy_local_storage_secrets(&db, &device_key, &mut secrets).await;
        migrate_legacy_mls_blobs(&db, &device_key, &mut secrets).await;

        mark_web_vault_active();
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            st.initialized = true;
            st.supported = true;
            st.vault_error = None;
            st.mode = VaultMode::Device;
            st.locked = false;
            st.epoch = st.epoch.wrapping_add(1);
            st.active_key = Some(device_key);
            st.secrets = secrets;
            st.flush_dirty = false;
        });
        WebVaultInitStatus::UnlockedDevice
    }

    pub fn info() -> WebVaultInfo {
        STATE.with(|s| {
            let st = s.borrow();
            WebVaultInfo {
                supported: st.supported && st.vault_error.is_none(),
                initialized: st.initialized,
                passphrase_enabled: st.mode == VaultMode::Passphrase,
                locked: st.locked,
                needs_migration: false,
                is_desktop_fallback: false,
            }
        })
    }

    pub fn is_distinct_from_plain_storage() -> bool {
        STATE.with(|s| {
            let st = s.borrow();
            st.initialized && st.supported
        })
    }

    pub fn lookup_secret(key: &str) -> SecretLookup {
        STATE.with(|s| {
            let st = s.borrow();
            if !st.initialized {
                return SecretLookup::Error(
                    "Web vault is not initialized yet — refusing plaintext fallback".to_string(),
                );
            }
            if st.supported {
                if let Some(ref err) = st.vault_error {
                    return SecretLookup::Error(err.clone());
                }
                if st.locked {
                    return SecretLookup::Error(
                        "Web vault is locked — enter your passphrase or PIN to unlock".to_string(),
                    );
                }
                return match st.secrets.get(key) {
                    Some(v) => SecretLookup::Found(v.to_string()),
                    None => SecretLookup::NotFound,
                };
            }
            match crate::storage::get_string(key)
                .or_else(|| crate::storage::get::<String>(key).ok())
            {
                Some(v) => SecretLookup::Found(v),
                None => SecretLookup::NotFound,
            }
        })
    }

    fn schedule_flush() {
        let should_spawn = STATE.with(|s| {
            let mut st = s.borrow_mut();
            st.flush_dirty = true;
            if st.flush_in_flight {
                false
            } else {
                st.flush_in_flight = true;
                true
            }
        });
        if should_spawn {
            wasm_bindgen_futures::spawn_local(async move {
                loop {
                    let _io_guard = VAULT_IO_LOCK.lock().await;
                    let snapshot = STATE.with(|s| {
                        let mut st = s.borrow_mut();
                        if !st.flush_dirty
                            || !st.supported
                            || st.vault_error.is_some()
                            || st.locked
                        {
                            st.flush_in_flight = false;
                            return None;
                        }
                        let Some(key) = st.active_key.clone() else {
                            st.flush_in_flight = false;
                            return None;
                        };
                        st.flush_dirty = false;
                        Some((st.epoch, key, st.secrets.clone()))
                    });
                    let Some((epoch, key, secrets)) = snapshot else {
                        break;
                    };
                    if let Err(e) = persist_secrets_snapshot_checked(epoch, &key, &secrets).await {
                        log::warn!("Async web vault flush failed: {e}");
                    }
                }
            });
        }
    }

    async fn persist_secrets_snapshot_checked(
        expected_epoch: u64,
        key: &CryptoKey,
        secrets: &BTreeMap<String, ZeroizeString>,
    ) -> Result<(), String> {
        let db = open_db().await?;
        let enc = encrypt_secrets_map(key, secrets).await?;
        let still_valid = STATE.with(|s| {
            let st = s.borrow();
            st.supported && st.vault_error.is_none() && !st.locked && st.epoch == expected_epoch
        });
        if !still_valid {
            log::debug!("Skipping stale web vault flush from superseded epoch {expected_epoch}");
            return Ok(());
        }
        db.put(STORE_VAULT, VAULT_SECRETS_KEY, &enc).await
    }

    pub async fn flush_now() -> Result<(), String> {
        let _io_guard = VAULT_IO_LOCK.lock().await;
        flush_now_locked().await
    }

    async fn flush_now_locked() -> Result<(), String> {
        let snapshot = STATE.with(|s| {
            let mut st = s.borrow_mut();
            if !st.initialized || !st.supported {
                return Ok(None);
            }
            if let Some(ref err) = st.vault_error {
                return Err(err.clone());
            }
            if st.locked {
                return Err("Web vault is locked".to_string());
            }
            let key = st
                .active_key
                .clone()
                .ok_or_else(|| "Web vault key unavailable".to_string())?;
            st.flush_dirty = false;
            Ok(Some((st.epoch, key, st.secrets.clone())))
        })?;
        if let Some((epoch, key, secrets)) = snapshot {
            persist_secrets_snapshot_checked(epoch, &key, &secrets).await?;
        }
        Ok(())
    }

    pub fn set_secret(key: &str, value: &str) -> Result<(), String> {
        let use_vault = STATE.with(|s| {
            let mut st = s.borrow_mut();
            if !st.initialized {
                return Err(
                    "Web vault is not initialized yet — refusing plaintext storage write"
                        .to_string(),
                );
            }
            if !st.supported {
                return Ok(false);
            }
            if let Some(ref err) = st.vault_error {
                return Err(err.clone());
            }
            if st.locked {
                return Err(
                    "Web vault is locked — enter your passphrase or PIN to save credentials"
                        .to_string(),
                );
            }
            st.secrets
                .insert(key.to_string(), ZeroizeString(value.to_string()));
            st.secrets_rev = st.secrets_rev.wrapping_add(1);
            Ok(true)
        })?;
        if use_vault {
            // Purge any legacy plaintext copy from localStorage.
            let _ = crate::storage::delete(key);
            schedule_flush();
            Ok(())
        } else {
            crate::storage::set_string(key, value)
        }
    }

    pub fn delete_secret(key: &str) -> Result<(), String> {
        let use_vault = STATE.with(|s| {
            let mut st = s.borrow_mut();
            if !st.initialized {
                return Err(
                    "Web vault is not initialized yet — refusing plaintext storage delete"
                        .to_string(),
                );
            }
            if !st.supported {
                return Ok(false);
            }
            if let Some(ref err) = st.vault_error {
                return Err(err.clone());
            }
            if st.locked {
                return Err("Web vault is locked".to_string());
            }
            st.secrets.remove(key);
            st.secrets_rev = st.secrets_rev.wrapping_add(1);
            Ok(true)
        })?;
        if use_vault {
            let _ = crate::storage::delete(key);
            schedule_flush();
            Ok(())
        } else {
            crate::storage::delete(key)
        }
    }

    pub async fn lookup_blob(key: &str) -> super::BlobLookup {
        let _io_guard = VAULT_IO_LOCK.lock().await;
        let active_key = STATE.with(|s| {
            let st = s.borrow();
            if !st.initialized || !st.supported {
                return Err("WebCrypto IndexedDB vault unavailable".to_string());
            }
            if let Some(ref err) = st.vault_error {
                return Err(err.clone());
            }
            if st.locked {
                return Err("Web vault is locked".to_string());
            }
            st.active_key
                .clone()
                .ok_or_else(|| "Web vault key unavailable".to_string())
        });
        let active_key = match active_key {
            Ok(k) => k,
            Err(e) => {
                log::warn!("Cannot read WebCrypto blob `{key}`: {e}");
                return super::BlobLookup::Error(e);
            }
        };
        let db = match open_db().await {
            Ok(db) => db,
            Err(e) => {
                log::warn!("Failed opening WebCrypto IndexedDB for blob `{key}`: {e}");
                return super::BlobLookup::Error(format!("IndexedDB open failed: {e}"));
            }
        };
        match db.get(STORE_BLOBS, key).await {
            Ok(Some(raw_enc)) => {
                if !raw_enc.starts_with(WC_PREFIX) {
                    return super::BlobLookup::Error(format!(
                        "Unrecognized encryption prefix for WebCrypto blob `{key}`"
                    ));
                }
                match wc_decrypt(&active_key, &blob_aad(key), &raw_enc).await {
                    Ok(bytes) => {
                        let mut bytes = zeroize::Zeroizing::new(bytes);
                        match String::from_utf8(std::mem::take(&mut *bytes)) {
                            Ok(plain) => return super::BlobLookup::Found(plain),
                            Err(e) => {
                                log::warn!("Corrupt UTF-8 in MLS blob `{key}`: {e}");
                                return super::BlobLookup::Error(format!(
                                    "Corrupt UTF-8 in WebCrypto blob `{key}`: {e}"
                                ));
                            }
                        }
                    }
                    Err(e) => {
                        log::warn!("Failed to decrypt WebCrypto MLS blob `{key}`: {e}");
                        return super::BlobLookup::Error(format!(
                            "Failed to decrypt WebCrypto blob `{key}`: {e}"
                        ));
                    }
                }
            }
            Ok(None) => {}
            Err(e) => {
                log::warn!("IndexedDB read error for blob `{key}`: {e}");
                return super::BlobLookup::Error(format!("IndexedDB read error: {e}"));
            }
        }
        // Release the I/O lock before one-time migration so `set_blob` can re-acquire it cleanly.
        drop(_io_guard);
        match lookup_secret(key) {
            SecretLookup::Found(legacy) if !legacy.is_empty() => {
                if set_blob(key, &legacy).await.is_ok() {
                    let _ = delete_secret(key);
                }
                super::BlobLookup::Found(legacy)
            }
            SecretLookup::Found(_) | SecretLookup::NotFound => super::BlobLookup::NotFound,
            SecretLookup::Error(e) => super::BlobLookup::Error(e),
        }
    }

    pub async fn set_blob(key: &str, plaintext: &str) -> Result<(), String> {
        let _io_guard = VAULT_IO_LOCK.lock().await;
        let (epoch, active_key) = STATE.with(|s| {
            let st = s.borrow();
            if !st.initialized || !st.supported {
                return Err("WebCrypto IndexedDB vault unavailable".to_string());
            }
            if let Some(ref err) = st.vault_error {
                return Err(err.clone());
            }
            if st.locked {
                return Err("Web vault is locked".to_string());
            }
            let key = st
                .active_key
                .clone()
                .ok_or_else(|| "Web vault key unavailable".to_string())?;
            Ok((st.epoch, key))
        })?;
        let db = open_db().await?;
        let enc = wc_encrypt(&active_key, &blob_aad(key), plaintext.as_bytes()).await?;
        let still_valid = STATE.with(|s| {
            let st = s.borrow();
            st.supported && st.vault_error.is_none() && !st.locked && st.epoch == epoch
        });
        if !still_valid {
            return Err("Web vault locked or rekeyed before blob write completed".to_string());
        }
        db.put(STORE_BLOBS, key, &enc).await
    }

    pub async fn delete_blob(key: &str) -> Result<(), String> {
        let _io_guard = VAULT_IO_LOCK.lock().await;
        let db = open_db().await?;
        db.delete(STORE_BLOBS, key).await
    }

    pub async fn set_blobs_batch(
        puts: &[(&str, &str)],
        deletes: &[&str],
    ) -> Result<(), String> {
        let _io_guard = VAULT_IO_LOCK.lock().await;
        let (epoch, active_key) = STATE.with(|s| {
            let st = s.borrow();
            if !st.initialized || !st.supported {
                return Err("WebCrypto IndexedDB vault unavailable".to_string());
            }
            if let Some(ref err) = st.vault_error {
                return Err(err.clone());
            }
            if st.locked {
                return Err("Web vault is locked".to_string());
            }
            let key = st
                .active_key
                .clone()
                .ok_or_else(|| "Web vault key unavailable".to_string())?;
            Ok((st.epoch, key))
        })?;
        let db = open_db().await?;
        let mut encrypted_puts: Vec<(&str, String)> = Vec::with_capacity(puts.len());
        for &(key, plaintext) in puts {
            let enc = wc_encrypt(&active_key, &blob_aad(key), plaintext.as_bytes()).await?;
            encrypted_puts.push((key, enc));
        }
        let still_valid = STATE.with(|s| {
            let st = s.borrow();
            st.supported && st.vault_error.is_none() && !st.locked && st.epoch == epoch
        });
        if !still_valid {
            return Err("Web vault locked or rekeyed before blob batch write completed".to_string());
        }
        let mut writing = db.writing(&[STORE_BLOBS])?;
        for (key, enc) in &encrypted_puts {
            writing.put(STORE_BLOBS, key, enc)?;
        }
        for key in deletes {
            writing.delete(STORE_BLOBS, key)?;
        }
        writing.commit(STORE_BLOBS).await
    }

    pub async fn list_blob_keys_with_prefix(prefix: &str) -> Result<Vec<String>, String> {
        let _io_guard = VAULT_IO_LOCK.lock().await;
        let db = open_db().await?;
        let all_blobs = db.get_all(STORE_BLOBS).await?;
        let mut keys: Vec<String> = all_blobs
            .into_iter()
            .filter_map(|(k, _)| k.starts_with(prefix).then_some(k))
            .collect();
        keys.sort();
        Ok(keys)
    }

    /// Re-encrypt all blobs and secrets atomically from `old_key` -> `new_key`,
    /// writing the updated blobs, encrypted secrets, metadata, and optional
    /// device key inside a single multi-store IndexedDB transaction.
    async fn atomic_rekey(
        db: &IdbKvDb,
        old_key: &CryptoKey,
        new_key: &CryptoKey,
        secrets: &BTreeMap<String, ZeroizeString>,
        new_meta: &VaultMeta,
        store_device_key: Option<&CryptoKey>,
    ) -> Result<(), String> {
        let all_blobs = db.get_all(STORE_BLOBS).await?;
        let mut reencrypted_blobs = Vec::with_capacity(all_blobs.len());
        for (blob_key, raw_enc) in all_blobs {
            if !raw_enc.starts_with(WC_PREFIX) {
                continue;
            }
            let plain = zeroize::Zeroizing::new(
                wc_decrypt(old_key, &blob_aad(&blob_key), &raw_enc).await?,
            );
            let new_enc = wc_encrypt(new_key, &blob_aad(&blob_key), &plain).await?;
            reencrypted_blobs.push((blob_key, new_enc));
        }

        let new_secrets_enc = encrypt_secrets_map(new_key, secrets).await?;
        let mut writing = db.writing(&[STORE_BLOBS, STORE_KEYS, STORE_VAULT])?;
        for (blob_key, new_enc) in &reencrypted_blobs {
            writing.put(STORE_BLOBS, blob_key, new_enc)?;
        }
        writing.put(STORE_VAULT, VAULT_SECRETS_KEY, &new_secrets_enc)?;
        writing.put_json(STORE_VAULT, VAULT_META_KEY, new_meta)?;
        match store_device_key {
            Some(dk) => writing.put_js_value(STORE_KEYS, DEVICE_KEY_ID, dk.as_ref())?,
            None => writing.delete(STORE_KEYS, DEVICE_KEY_ID)?,
        }
        writing.commit("blobs, keys, vault").await
    }

    pub async fn enable_passphrase(passphrase: &str) -> Result<(), String> {
        if passphrase.len() < MIN_PASSPHRASE_LEN {
            return Err(format!(
                "Passphrase or PIN must be at least {MIN_PASSPHRASE_LEN} characters"
            ));
        }
        let _io_guard = VAULT_IO_LOCK.lock().await;
        let old_key = STATE.with(|s| {
            let st = s.borrow();
            if !st.initialized || !st.supported || st.vault_error.is_some() {
                return Err("Web encrypted vault is unavailable in this browser".to_string());
            }
            if st.mode == VaultMode::Passphrase {
                return Err("Passphrase/PIN lock is already enabled".to_string());
            }
            st.active_key
                .clone()
                .ok_or_else(|| "Vault key unavailable".to_string())
        })?;

        let subtle = subtle_crypto()?;
        let db = open_db().await?;
        let mut salt = [0u8; 16];
        getrandom::getrandom(&mut salt).map_err(|e| format!("RNG error: {e}"))?;
        let new_key = derive_passphrase_key(&subtle, passphrase, &salt, PBKDF2_ITERATIONS).await?;
        let new_meta = VaultMeta::passphrase(BASE64.encode(salt), PBKDF2_ITERATIONS);

        let (captured_rev, secrets) = STATE.with(|s| {
            let st = s.borrow();
            (st.secrets_rev, st.secrets.clone())
        });
        atomic_rekey(&db, &old_key, &new_key, &secrets, &new_meta, None).await?;

        let needs_reflash = STATE.with(|s| {
            let mut st = s.borrow_mut();
            st.epoch = st.epoch.wrapping_add(1);
            st.mode = VaultMode::Passphrase;
            st.locked = false;
            st.active_key = Some(new_key);
            if st.secrets_rev == captured_rev {
                st.flush_dirty = false;
                false
            } else {
                st.flush_dirty = true;
                true
            }
        });
        drop(_io_guard);
        if needs_reflash {
            schedule_flush();
        }
        Ok(())
    }

    async fn verify_current_passphrase(
        db: &IdbKvDb,
        passphrase: &str,
    ) -> Result<(CryptoKey, BTreeMap<String, ZeroizeString>), String> {
        let meta: VaultMeta = db
            .get_json(STORE_VAULT, VAULT_META_KEY)
            .await?
            .ok_or_else(|| "Vault metadata not found".to_string())?;
        if meta.mode != VaultMode::Passphrase {
            return Err("Vault passphrase/PIN lock is not enabled".to_string());
        }
        let salt_b64 = meta
            .salt_b64
            .ok_or_else(|| "Vault salt missing from metadata".to_string())?;
        let salt = BASE64
            .decode(salt_b64)
            .map_err(|e| format!("Corrupt vault salt: {e}"))?;
        let iterations = if meta.iterations > 0 {
            meta.iterations
        } else {
            PBKDF2_ITERATIONS
        };
        let subtle = subtle_crypto()?;
        let candidate_key = derive_passphrase_key(&subtle, passphrase, &salt, iterations).await?;
        let enc = db
            .get(STORE_VAULT, VAULT_SECRETS_KEY)
            .await?
            .ok_or_else(|| "Encrypted web vault payload is missing".to_string())?;
        let secrets = decrypt_secrets_map(&candidate_key, &enc)
            .await
            .map_err(|_| "Incorrect passphrase or PIN".to_string())?;
        Ok((candidate_key, secrets))
    }

    pub async fn unlock_with_passphrase(passphrase: &str) -> Result<(), String> {
        if passphrase.is_empty() {
            return Err("Please enter your vault passphrase or PIN".to_string());
        }
        let _io_guard = VAULT_IO_LOCK.lock().await;
        let db = open_db().await?;
        let (key, mut secrets) = verify_current_passphrase(&db, passphrase).await?;
        migrate_legacy_local_storage_secrets(&db, &key, &mut secrets).await;
        migrate_legacy_mls_blobs(&db, &key, &mut secrets).await;
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            st.initialized = true;
            st.supported = true;
            st.vault_error = None;
            st.mode = VaultMode::Passphrase;
            st.locked = false;
            st.epoch = st.epoch.wrapping_add(1);
            st.active_key = Some(key);
            st.secrets = secrets;
            st.flush_dirty = false;
        });
        Ok(())
    }

    pub async fn change_passphrase(current: &str, next: &str) -> Result<(), String> {
        if next.len() < MIN_PASSPHRASE_LEN {
            return Err(format!(
                "New passphrase or PIN must be at least {MIN_PASSPHRASE_LEN} characters"
            ));
        }
        let _io_guard = VAULT_IO_LOCK.lock().await;
        let db = open_db().await?;
        let (old_key, disk_secrets) = verify_current_passphrase(&db, current).await?;
        let subtle = subtle_crypto()?;
        let mut salt = [0u8; 16];
        getrandom::getrandom(&mut salt).map_err(|e| format!("RNG error: {e}"))?;
        let new_key = derive_passphrase_key(&subtle, next, &salt, PBKDF2_ITERATIONS).await?;
        let new_meta = VaultMeta::passphrase(BASE64.encode(salt), PBKDF2_ITERATIONS);

        // Prefer live unlocked in-memory secrets (including any unflushed writes)
        // over the IndexedDB snapshot when the vault is currently unlocked.
        let (captured_rev, secrets) = STATE.with(|s| {
            let st = s.borrow();
            if st.initialized && st.supported && !st.locked && st.mode == VaultMode::Passphrase {
                (st.secrets_rev, st.secrets.clone())
            } else {
                (st.secrets_rev, disk_secrets)
            }
        });
        atomic_rekey(&db, &old_key, &new_key, &secrets, &new_meta, None).await?;

        let needs_reflash = STATE.with(|s| {
            let mut st = s.borrow_mut();
            st.epoch = st.epoch.wrapping_add(1);
            st.mode = VaultMode::Passphrase;
            st.locked = false;
            st.active_key = Some(new_key);
            if st.secrets_rev == captured_rev {
                st.secrets = secrets;
                st.flush_dirty = false;
                false
            } else {
                st.flush_dirty = true;
                true
            }
        });
        drop(_io_guard);
        if needs_reflash {
            schedule_flush();
        }
        Ok(())
    }

    pub async fn disable_passphrase(current: &str) -> Result<(), String> {
        let _io_guard = VAULT_IO_LOCK.lock().await;
        let db = open_db().await?;
        let (old_key, disk_secrets) = verify_current_passphrase(&db, current).await?;
        let subtle = subtle_crypto()?;
        let device_key = generate_device_key(&subtle).await?;
        let new_meta = VaultMeta::device();

        let (captured_rev, secrets) = STATE.with(|s| {
            let st = s.borrow();
            if st.initialized && st.supported && !st.locked && st.mode == VaultMode::Passphrase {
                (st.secrets_rev, st.secrets.clone())
            } else {
                (st.secrets_rev, disk_secrets)
            }
        });
        atomic_rekey(
            &db,
            &old_key,
            &device_key,
            &secrets,
            &new_meta,
            Some(&device_key),
        )
        .await?;

        let needs_reflash = STATE.with(|s| {
            let mut st = s.borrow_mut();
            st.epoch = st.epoch.wrapping_add(1);
            st.mode = VaultMode::Device;
            st.locked = false;
            st.active_key = Some(device_key);
            if st.secrets_rev == captured_rev {
                st.secrets = secrets;
                st.flush_dirty = false;
                false
            } else {
                st.flush_dirty = true;
                true
            }
        });
        drop(_io_guard);
        if needs_reflash {
            schedule_flush();
        }
        Ok(())
    }

    pub async fn lock_now_async() -> Result<(), String> {
        let _io_guard = VAULT_IO_LOCK.lock().await;
        let is_passphrase = STATE.with(|s| s.borrow().mode == VaultMode::Passphrase);
        if !is_passphrase {
            return Err("Enable passphrase/PIN lock first".to_string());
        }
        // Fail closed on flush error so unflushed secrets are never wiped from RAM
        // before being durably written to IndexedDB (`D5`).
        flush_now_locked().await.map_err(|e| {
            format!("Refusing to lock web vault because flushing secrets to IndexedDB failed: {e}")
        })?;
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            if st.mode != VaultMode::Passphrase {
                return Err("Enable passphrase/PIN lock first".to_string());
            }
            st.epoch = st.epoch.wrapping_add(1);
            st.secrets.clear();
            st.active_key = None;
            st.locked = true;
            st.flush_dirty = false;
            Ok(())
        })
    }

    pub async fn reset_vault() -> Result<(), String> {
        let _io_guard = VAULT_IO_LOCK.lock().await;
        let db = open_db().await?;
        db.delete_all(&[STORE_BLOBS, STORE_KEYS, STORE_VAULT])
            .await?;
        let _ = crate::storage::delete(WEB_VAULT_ACTIVE_MARKER);
        STATE.with(|s| {
            let mut st = s.borrow_mut();
            st.epoch = st.epoch.wrapping_add(1);
            st.secrets.clear();
            st.active_key = None;
            st.vault_error = None;
            st.locked = false;
            st.mode = VaultMode::Device;
            st.initialized = false;
            st.flush_dirty = false;
        });
        init_locked().await;
        Ok(())
    }
}

#[cfg(all(feature = "web", not(target_arch = "wasm32")))]
mod blob_backend {
    use crate::indexeddb::IdbKvDb;

    const DB_NAME: &str = "nostrblue_mls_vault";
    const DB_VERSION: u32 = 2;
    const STORE_NAME: &str = "blobs";

    async fn open_db() -> Result<IdbKvDb, String> {
        IdbKvDb::open(DB_NAME, DB_VERSION, &[STORE_NAME, "keys", "vault"], &[]).await
    }

    pub async fn read_raw(key: &str) -> Option<String> {
        let db = open_db().await.ok()?;
        db.get(STORE_NAME, key).await.ok().flatten()
    }

    pub async fn write_raw(key: &str, value: &str) -> Result<(), String> {
        let db = open_db().await?;
        db.put(STORE_NAME, key, value).await
    }

    pub async fn delete_raw(key: &str) -> Result<(), String> {
        let db = open_db().await?;
        db.delete(STORE_NAME, key).await
    }
}

#[cfg(not(feature = "web"))]
mod blob_backend {
    use std::path::PathBuf;

    #[cfg(all(test, feature = "desktop"))]
    static TEST_BLOB_DIR: std::sync::OnceLock<std::sync::Mutex<Option<PathBuf>>> =
        std::sync::OnceLock::new();

    #[cfg(all(test, feature = "desktop"))]
    pub(super) fn set_test_blob_dir(dir: Option<PathBuf>) {
        *TEST_BLOB_DIR
            .get_or_init(|| std::sync::Mutex::new(None))
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = dir;
    }

    fn vault_blob_dir() -> PathBuf {
        #[cfg(all(test, feature = "desktop"))]
        if let Some(dir) = TEST_BLOB_DIR
            .get()
            .and_then(|m| m.lock().unwrap_or_else(|e| e.into_inner()).clone())
        {
            return dir;
        }
        crate::storage::data_dir().join("mls_vault")
    }

    fn legacy_blob_path(key: &str) -> PathBuf {
        let safe_name: String = key
            .bytes()
            .map(|b| match b {
                b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' => b as char,
                _ => '_',
            })
            .collect();
        vault_blob_dir().join(format!("{safe_name}.enc"))
    }

    fn blob_path(key: &str) -> PathBuf {
        use sha2::{Digest, Sha256};
        // Safe deterministic filename with a short SHA-256 suffix so keys differing only
        // in punctuation (e.g. `foo:bar` vs `foo/bar`) never collide on disk.
        let safe_name: String = key
            .bytes()
            .map(|b| match b {
                b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' => b as char,
                _ => '_',
            })
            .collect();
        let digest = Sha256::digest(key.as_bytes());
        let suffix = hex::encode(&digest[..4]);
        vault_blob_dir().join(format!("{safe_name}_{suffix}.enc"))
    }

    pub fn read_raw_sync(key: &str) -> Option<String> {
        let path = blob_path(key);
        if let Ok(content) = std::fs::read_to_string(&path) {
            return Some(content);
        }
        std::fs::read_to_string(legacy_blob_path(key)).ok()
    }

    pub fn write_raw_sync(key: &str, value: &str) -> Result<(), String> {
        let path = blob_path(key);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed to create mls_vault directory: {e}"))?;
        }
        crate::storage::write_private_file(&path, value.as_bytes())
            .map_err(|e| format!("Failed to write encrypted vault blob: {e}"))
    }

    pub fn delete_raw_sync(key: &str) -> Result<(), String> {
        for path in [blob_path(key), legacy_blob_path(key)] {
            match std::fs::remove_file(path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("Failed to delete encrypted vault blob: {e}")),
            }
        }
        Ok(())
    }

    #[cfg(not(feature = "native"))]
    pub async fn read_raw(key: &str) -> Option<String> {
        read_raw_sync(key)
    }

    #[cfg(not(feature = "native"))]
    pub async fn write_raw(key: &str, value: &str) -> Result<(), String> {
        write_raw_sync(key, value)
    }

    #[cfg(not(feature = "native"))]
    pub async fn delete_raw(key: &str) -> Result<(), String> {
        delete_raw_sync(key)
    }
}

#[cfg(feature = "desktop")]
mod backend {
    use chacha20poly1305::aead::{Aead, KeyInit, Payload};
    use chacha20poly1305::{ChaCha20Poly1305, Nonce};
    use nostrblue_protocol::zeroize_string::ZeroizeString;
    use std::collections::BTreeMap;
    use std::sync::{Mutex, OnceLock};
    use zeroize::Zeroizing;

    const SERVICE_NAME: &str = "nostr.blue";
    const VAULT_ENTRY: &str = "vault-v1";
    const SELF_TEST_ENTRY: &str = "keyring-self-test";
    const FALLBACK_FILE: &str = "vault.secure";
    const KEYRING_MARKER_FILE: &str = "vault.keyring_active";

    /// Binary AEAD envelope magics for encrypted headless desktop fallback files.
    /// Layout: `NBDV2` (or legacy `NBDV1`) (5) | `log_n` (1) | `r_le` (4) | `p_le` (4) | `salt` (16) | `nonce` (12) | `ciphertext+tag`.
    /// `NBDV2` binds the full 42-byte header as ChaCha20-Poly1305 AEAD AAD;
    /// legacy `NBDV1` envelopes remain readable (empty AAD) and upgrade on next write.
    const ENVELOPE_MAGIC_V1: &[u8; 5] = b"NBDV1";
    const ENVELOPE_MAGIC_V2: &[u8; 5] = b"NBDV2";
    const ENVELOPE_HEADER_LEN: usize = 5 + 1 + 4 + 4 + 16 + 12;
    const SCRYPT_LOG_N: u8 = 15;
    const SCRYPT_R: u32 = 8;
    const SCRYPT_P: u32 = 1;
    /// Strict upper bounds accepted from untrusted vault headers on disk so a
    /// crafted file cannot trigger unbounded scrypt CPU/RAM allocation (DoS/OOM).
    const SCRYPT_MAX_LOG_N: u8 = 20;
    const SCRYPT_MAX_R: u32 = 32;
    const SCRYPT_MAX_P: u32 = 16;
    /// 256 MiB ceiling on scrypt scratch space (`128 * r * (2^log_n + p)`).
    const SCRYPT_MAX_MEMORY_BYTES: u64 = 1 << 28;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum EnvelopeVersion {
        V1,
        V2,
    }

    fn has_encrypted_envelope_magic(bytes: &[u8]) -> bool {
        bytes.starts_with(ENVELOPE_MAGIC_V2) || bytes.starts_with(ENVELOPE_MAGIC_V1)
    }

    fn parse_envelope_version(raw: &[u8]) -> Result<EnvelopeVersion, String> {
        if raw.len() < ENVELOPE_HEADER_LEN + 16 {
            return Err("Invalid encrypted desktop vault header".to_string());
        }
        if &raw[..5] == ENVELOPE_MAGIC_V2 {
            Ok(EnvelopeVersion::V2)
        } else if &raw[..5] == ENVELOPE_MAGIC_V1 {
            Ok(EnvelopeVersion::V1)
        } else {
            Err("Invalid encrypted desktop vault header".to_string())
        }
    }

    pub(super) fn validate_scrypt_params(log_n: u8, r: u32, p: u32) -> Result<(), String> {
        if log_n == 0 || log_n > SCRYPT_MAX_LOG_N {
            return Err(format!("Unsupported desktop vault KDF cost (log_n = {log_n})"));
        }
        if r == 0 || r > SCRYPT_MAX_R {
            return Err(format!("Unsupported desktop vault KDF block size (r = {r})"));
        }
        if p == 0 || p > SCRYPT_MAX_P {
            return Err(format!("Unsupported desktop vault KDF parallelism (p = {p})"));
        }
        let n = 1u64 << log_n;
        let mem = 128u64
            .saturating_mul(u64::from(r))
            .saturating_mul(n.saturating_add(u64::from(p)));
        if mem > SCRYPT_MAX_MEMORY_BYTES {
            return Err("Desktop vault KDF cost exceeds supported memory budget".to_string());
        }
        Ok(())
    }

    #[derive(Default)]
    pub(super) struct DesktopVaultRuntime {
        pub(super) initialized: bool,
        pub(super) using_fallback: bool,
        pub(super) locked: bool,
        pub(super) needs_migration: bool,
        pub(super) passphrase_key: Option<Zeroizing<[u8; 32]>>,
        pub(super) salt: Option<[u8; 16]>,
        /// Temporary plaintext JSON read from a legacy pre-encryption `vault.secure`
        /// waiting for the user to choose a passphrase to encrypt it at rest.
        pub(super) legacy_plaintext: Option<BTreeMap<String, ZeroizeString>>,
    }

    impl DesktopVaultRuntime {
        /// Zeroize and drop the in-memory passphrase key, salt, and any legacy
        /// plaintext buffer on logout/account switch, and mark the fallback
        /// vault locked whenever an encrypted fallback file exists on disk.
        pub(super) fn clear_fallback_key_for_logout(&mut self, fallback_file_exists: bool) {
            self.passphrase_key = None;
            self.salt = None;
            self.legacy_plaintext = None;
            if self.using_fallback {
                self.locked = fallback_file_exists;
            }
        }
    }

    static VAULT_CACHE: OnceLock<Mutex<Option<BTreeMap<String, ZeroizeString>>>> = OnceLock::new();
    static RUNTIME: OnceLock<Mutex<DesktopVaultRuntime>> = OnceLock::new();
    static UNLOCK_NOTIFY: OnceLock<tokio::sync::Notify> = OnceLock::new();

    #[cfg(test)]
    static TEST_FALLBACK_DIR: OnceLock<Mutex<Option<std::path::PathBuf>>> = OnceLock::new();
    #[cfg(test)]
    static TEST_FORCE_HEADLESS_NO_KEYRING: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    // Canonical lock hierarchy across all desktop vault operations (`P1-07`/`P1-08`):
    //   `BLOB_MASTER_KEY_LOCK -> cache() -> runtime()`
    // Never acquire `cache()` while holding `runtime()`, and invoke
    // `notify_vault_state_changed()` strictly AFTER dropping all locks.
    fn cache() -> &'static Mutex<Option<BTreeMap<String, ZeroizeString>>> {
        VAULT_CACHE.get_or_init(|| Mutex::new(None))
    }

    fn runtime() -> &'static Mutex<DesktopVaultRuntime> {
        RUNTIME.get_or_init(|| Mutex::new(DesktopVaultRuntime::default()))
    }

    #[cfg(test)]
    pub(super) fn configure_test_sandbox(
        dir: Option<std::path::PathBuf>,
        force_headless_no_keyring: bool,
    ) {
        *TEST_FALLBACK_DIR
            .get_or_init(|| Mutex::new(None))
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = dir;
        TEST_FORCE_HEADLESS_NO_KEYRING.store(
            force_headless_no_keyring,
            std::sync::atomic::Ordering::SeqCst,
        );
        let mut cache_guard = cache().lock().unwrap_or_else(|e| e.into_inner());
        let mut rt = runtime().lock().unwrap_or_else(|e| e.into_inner());
        *cache_guard = None;
        *rt = DesktopVaultRuntime::default();
    }

    #[cfg(test)]
    pub(super) fn assert_desktop_locks_unheld() {
        assert!(
            cache().try_lock().is_ok(),
            "cache() mutex must not be held during notify_vault_state_changed()"
        );
        assert!(
            runtime().try_lock().is_ok(),
            "runtime() mutex must not be held during notify_vault_state_changed()"
        );
    }

    fn unlock_notify() -> &'static tokio::sync::Notify {
        UNLOCK_NOTIFY.get_or_init(tokio::sync::Notify::new)
    }

    pub async fn wait_for_desktop_vault_unlock() {
        let notify = unlock_notify();
        loop {
            let mut notified = std::pin::pin!(notify.notified());
            notified.as_mut().enable();
            let info = desktop_vault_info();
            if !info.is_desktop_fallback || !info.locked {
                return;
            }
            super::notify_vault_state_changed();
            notified.await;
        }
    }

    pub fn is_distinct_from_plain_storage() -> bool {
        let rt = runtime().lock().unwrap_or_else(|e| e.into_inner());
        if !rt.using_fallback {
            true
        } else {
            // Encrypted fallback is distinct from plain storage once keyed.
            rt.passphrase_key.is_some() || (rt.locked && !rt.needs_migration)
        }
    }

    pub fn desktop_vault_info() -> super::WebVaultInfo {
        let rt = runtime().lock().unwrap_or_else(|e| e.into_inner());
        if !rt.using_fallback {
            return super::WebVaultInfo::default();
        }
        super::WebVaultInfo {
            supported: true,
            initialized: rt.initialized,
            passphrase_enabled: rt.passphrase_key.is_some() || rt.locked,
            locked: rt.locked,
            needs_migration: rt.needs_migration,
            is_desktop_fallback: true,
        }
    }

    pub fn clear_memory_cache() {
        let fallback_exists = fallback_path().exists();
        // Acquire `cache()` BEFORE `runtime()` (canonical lock order) so RAM
        // cache and fallback key material are cleared atomically.
        let mut cache_guard = cache().lock().unwrap_or_else(|e| e.into_inner());
        let mut rt = runtime().lock().unwrap_or_else(|e| e.into_inner());
        // Dropping the BTreeMap runs Drop on every ZeroizeString value.
        *cache_guard = None;
        // Also zeroize and drop any headless fallback master key held in RAM
        // so logout / account switches never retain decrypted key material.
        rt.clear_fallback_key_for_logout(fallback_exists);
    }

    pub fn lock_desktop_vault_now() {
        let fallback_exists = fallback_path().exists();
        {
            let mut cache_guard = cache().lock().unwrap_or_else(|e| e.into_inner());
            let mut rt = runtime().lock().unwrap_or_else(|e| e.into_inner());
            *cache_guard = None;
            rt.clear_fallback_key_for_logout(fallback_exists);
            if rt.using_fallback {
                rt.locked = true;
            }
        }
        super::notify_vault_state_changed();
    }

    fn keyring_entry() -> Result<keyring::Entry, String> {
        #[cfg(test)]
        if TEST_FORCE_HEADLESS_NO_KEYRING.load(std::sync::atomic::Ordering::SeqCst) {
            return Err("test headless mode: no OS keyring".to_string());
        }
        keyring::Entry::new(SERVICE_NAME, VAULT_ENTRY)
            .map_err(|e| format!("keyring init error: {e}"))
    }

    fn fallback_dir() -> std::path::PathBuf {
        #[cfg(test)]
        if let Some(dir) = TEST_FALLBACK_DIR
            .get()
            .and_then(|m| m.lock().unwrap_or_else(|e| e.into_inner()).clone())
        {
            return dir;
        }
        crate::storage::data_dir()
    }

    fn fallback_path() -> std::path::PathBuf {
        fallback_dir().join(FALLBACK_FILE)
    }

    fn keyring_marker_path() -> std::path::PathBuf {
        fallback_dir().join(KEYRING_MARKER_FILE)
    }

    /// True if falling back to an encrypted owner-only `0o600` file is permitted
    /// after an OS keyring error: ONLY on true headless hosts with no secret
    /// service (`NoStorageAccess`) where a keyring vault was never previously created.
    pub(super) fn allow_encrypted_file_fallback(
        prior_keyring_vault: bool,
        is_headless_no_service: bool,
    ) -> bool {
        !prior_keyring_vault && is_headless_no_service
    }

    pub(super) fn derive_key(
        passphrase: &str,
        salt: &[u8; 16],
        log_n: u8,
        r: u32,
        p: u32,
    ) -> Result<Zeroizing<[u8; 32]>, String> {
        validate_scrypt_params(log_n, r, p)?;
        let params = scrypt::Params::new(log_n, r, p)
            .map_err(|e| format!("invalid scrypt params: {e}"))?;
        let mut key = Zeroizing::new([0u8; 32]);
        scrypt::scrypt(passphrase.as_bytes(), salt, &params, key.as_mut())
            .map_err(|e| format!("scrypt KDF failed: {e}"))?;
        Ok(key)
    }

    pub(super) fn encrypt_envelope_with_key(
        plaintext: &[u8],
        key: &[u8; 32],
        salt: &[u8; 16],
    ) -> Result<Vec<u8>, String> {
        let mut nonce_bytes = [0u8; 12];
        getrandom::getrandom(&mut nonce_bytes)
            .map_err(|e| format!("CSPRNG failure generating vault nonce: {e}"))?;
        let mut header = [0u8; ENVELOPE_HEADER_LEN];
        header[0..5].copy_from_slice(ENVELOPE_MAGIC_V2);
        header[5] = SCRYPT_LOG_N;
        header[6..10].copy_from_slice(&SCRYPT_R.to_le_bytes());
        header[10..14].copy_from_slice(&SCRYPT_P.to_le_bytes());
        header[14..30].copy_from_slice(salt);
        header[30..42].copy_from_slice(&nonce_bytes);

        let cipher = ChaCha20Poly1305::new(key.into());
        let ciphertext = cipher
            .encrypt(
                Nonce::from_slice(&nonce_bytes),
                Payload {
                    msg: plaintext,
                    aad: &header,
                },
            )
            .map_err(|e| format!("vault encryption failed: {e}"))?;
        let mut out = Vec::with_capacity(ENVELOPE_HEADER_LEN + ciphertext.len());
        out.extend_from_slice(&header);
        out.extend_from_slice(&ciphertext);
        Ok(out)
    }

    pub(super) type DecryptedDesktopVault = (ZeroizeString, Zeroizing<[u8; 32]>, [u8; 16]);

    pub(super) fn decrypt_envelope_with_key(
        raw: &[u8],
        key: &[u8; 32],
    ) -> Result<ZeroizeString, String> {
        let version = parse_envelope_version(raw)?;
        let header = &raw[..ENVELOPE_HEADER_LEN];
        let nonce = Nonce::from_slice(&raw[30..42]);
        let ciphertext = &raw[42..];
        let aad: &[u8] = match version {
            EnvelopeVersion::V2 => header,
            EnvelopeVersion::V1 => &[],
        };
        let cipher = ChaCha20Poly1305::new(key.into());
        let plain_bytes = Zeroizing::new(
            cipher
                .decrypt(
                    nonce,
                    Payload {
                        msg: ciphertext,
                        aad,
                    },
                )
                .map_err(|_| "Desktop vault key mismatch".to_string())?,
        );
        let json = String::from_utf8(plain_bytes.to_vec())
            .map_err(|e| format!("Decrypted vault is not valid UTF-8: {e}"))?;
        Ok(ZeroizeString(json))
    }

    pub(super) fn decrypt_envelope(
        raw: &[u8],
        passphrase: &str,
    ) -> Result<DecryptedDesktopVault, String> {
        let version = parse_envelope_version(raw)?;
        let log_n = raw[5];
        let r = u32::from_le_bytes(raw[6..10].try_into().unwrap());
        let p = u32::from_le_bytes(raw[10..14].try_into().unwrap());
        validate_scrypt_params(log_n, r, p)?;
        let mut salt = [0u8; 16];
        salt.copy_from_slice(&raw[14..30]);
        let header = &raw[..ENVELOPE_HEADER_LEN];
        let nonce = Nonce::from_slice(&raw[30..42]);
        let ciphertext = &raw[42..];
        let aad: &[u8] = match version {
            EnvelopeVersion::V2 => header,
            EnvelopeVersion::V1 => &[],
        };
        let key = derive_key(passphrase, &salt, log_n, r, p)?;
        let cipher = ChaCha20Poly1305::new(key.as_ref().into());
        let plain_bytes = Zeroizing::new(
            cipher
                .decrypt(
                    nonce,
                    Payload {
                        msg: ciphertext,
                        aad,
                    },
                )
                .map_err(|_| "Incorrect vault passphrase".to_string())?,
        );
        let json = String::from_utf8(plain_bytes.to_vec())
            .map_err(|e| format!("Decrypted vault is not valid UTF-8: {e}"))?;
        Ok((ZeroizeString(json), key, salt))
    }

    /// Probe the OS keyring at startup (off the UI thread). If running headless
    /// without a secret service and an encrypted or legacy `vault.secure` exists,
    /// transition cleanly into the non-blocking passphrase unlock/migration flow.
    pub fn init_desktop_vault() -> super::WebVaultInitStatus {
        let (keyring_ok, loaded_map) = match keyring_entry() {
            Ok(entry) => match entry.get_password() {
                Ok(json) => {
                    let json = ZeroizeString(json);
                    let map = serde_json::from_str::<BTreeMap<String, ZeroizeString>>(&json).ok();
                    (true, map)
                }
                Err(keyring::Error::NoEntry) => (true, None),
                Err(keyring::Error::NoStorageAccess(_)) => (false, None),
                Err(e) => {
                    log::warn!("Desktop keyring probe returned error: {e}");
                    (true, None)
                }
            },
            Err(_) => (false, None),
        };

        if keyring_ok {
            let mut cache_guard = cache().lock().unwrap_or_else(|e| e.into_inner());
            let mut rt = runtime().lock().unwrap_or_else(|e| e.into_inner());
            if let Some(map) = loaded_map {
                *cache_guard = Some(map);
            }
            rt.initialized = true;
            rt.using_fallback = false;
            rt.locked = false;
            rt.needs_migration = false;
            return super::WebVaultInitStatus::UnlockedDevice;
        }

        if keyring_marker_path().exists() {
            // Prior OS keyring vault existed — fail closed rather than creating a fallback vault.
            let mut rt = runtime().lock().unwrap_or_else(|e| e.into_inner());
            rt.initialized = true;
            return super::WebVaultInitStatus::UnsupportedOrFallback;
        }

        let path = fallback_path();
        let disk_read = std::fs::read(&path);
        let mut rt = runtime().lock().unwrap_or_else(|e| e.into_inner());
        rt.initialized = true;
        rt.using_fallback = true;

        match disk_read {
            Ok(bytes) => {
                if has_encrypted_envelope_magic(&bytes) {
                    rt.locked = true;
                    rt.needs_migration = false;
                    return super::WebVaultInitStatus::LockedPassphrase;
                }
                // Legacy pre-encryption plaintext `vault.secure` detected: hold in memory
                // and require passphrase encryption migration on unlock before any reads.
                if let Ok(text) = String::from_utf8(bytes) {
                    let text = ZeroizeString(text);
                    if let Ok(map) =
                        serde_json::from_str::<BTreeMap<String, ZeroizeString>>(&text)
                    {
                        rt.legacy_plaintext = Some(map);
                        rt.locked = true;
                        rt.needs_migration = true;
                        return super::WebVaultInitStatus::LockedPassphrase;
                    }
                }
                rt.locked = true;
                rt.needs_migration = false;
                super::WebVaultInitStatus::LockedPassphrase
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                rt.locked = false;
                rt.needs_migration = false;
                super::WebVaultInitStatus::UnlockedDevice
            }
            Err(e) => {
                log::error!("Failed to inspect desktop fallback vault: {e}");
                rt.locked = true;
                super::WebVaultInitStatus::LockedPassphrase
            }
        }
    }

    /// Persist a headless desktop fallback vault passphrase setup/migration without
    /// discarding `rt.legacy_plaintext` before the durable write succeeds, so a write
    /// error followed by retry never overwrites stored secrets with an empty map.
    pub(super) fn persist_desktop_passphrase_migration<F>(
        rt: &mut DesktopVaultRuntime,
        cache_slot: &mut Option<BTreeMap<String, ZeroizeString>>,
        key: Zeroizing<[u8; 32]>,
        salt: [u8; 16],
        write_fn: F,
    ) -> Result<(), String>
    where
        F: FnOnce(&[u8]) -> Result<(), String>,
    {
        let map = if let Some(ref legacy) = rt.legacy_plaintext {
            legacy.clone()
        } else {
            cache_slot.clone().unwrap_or_default()
        };

        let json = ZeroizeString(
            serde_json::to_string(&map)
                .map_err(|e| format!("Failed to serialize secure vault: {e}"))?,
        );
        let encrypted = encrypt_envelope_with_key(json.as_bytes(), &key, &salt)?;
        write_fn(&encrypted)?;

        // Durable write & fsync succeeded: now promote cache and clear the legacy buffer.
        *cache_slot = Some(map);
        rt.legacy_plaintext = None;
        rt.using_fallback = true;
        rt.initialized = true;
        rt.locked = false;
        rt.needs_migration = false;
        rt.passphrase_key = Some(key);
        rt.salt = Some(salt);
        Ok(())
    }

    /// Set the passphrase on a headless desktop fallback vault (encrypting any
    /// legacy plaintext `vault.secure` in place, or initializing a fresh encrypted file).
    pub fn setup_desktop_passphrase(passphrase: &str) -> Result<(), String> {
        if passphrase.len() < 4 {
            return Err("Please enter a passphrase of at least 4 characters.".to_string());
        }
        let mut salt = [0u8; 16];
        getrandom::getrandom(&mut salt)
            .map_err(|e| format!("CSPRNG failure generating vault salt: {e}"))?;
        let key = derive_key(passphrase, &salt, SCRYPT_LOG_N, SCRYPT_R, SCRYPT_P)?;

        let path = fallback_path();
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }

        // Canonical lock order: acquire `cache()` BEFORE `runtime()` (`P1-07`).
        {
            let mut cache_guard = cache().lock().unwrap_or_else(|e| e.into_inner());
            let mut rt = runtime().lock().unwrap_or_else(|e| e.into_inner());
            persist_desktop_passphrase_migration(&mut rt, &mut cache_guard, key, salt, |bytes| {
                crate::storage::write_private_file(&path, bytes)
                    .map_err(|e| format!("Failed to write encrypted vault file: {e}"))
            })?;
        }
        unlock_notify().notify_waiters();
        Ok(())
    }

    /// Unlock an existing `NBDV2`/`NBDV1`-encrypted headless desktop fallback vault.
    pub fn unlock_desktop_with_passphrase(passphrase: &str) -> Result<(), String> {
        let needs_migration = runtime()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .needs_migration;
        if needs_migration {
            return setup_desktop_passphrase(passphrase);
        }
        let path = fallback_path();
        let raw = std::fs::read(&path)
            .map_err(|e| format!("Failed to read encrypted desktop vault: {e}"))?;
        let (json, key, salt) = decrypt_envelope(&raw, passphrase)?;
        let map = serde_json::from_str::<BTreeMap<String, ZeroizeString>>(&json)
            .map_err(|e| format!("Corrupt encrypted desktop vault JSON: {e}"))?;
        {
            let mut cache_guard = cache().lock().unwrap_or_else(|e| e.into_inner());
            let mut rt = runtime().lock().unwrap_or_else(|e| e.into_inner());
            *cache_guard = Some(map);
            rt.using_fallback = true;
            rt.locked = false;
            rt.needs_migration = false;
            rt.passphrase_key = Some(key);
            rt.salt = Some(salt);
        }
        unlock_notify().notify_waiters();
        Ok(())
    }

    /// Atomically commit a desktop passphrase rotation under `cache() -> runtime()`,
    /// re-encrypting the live in-memory map (when present) so concurrent
    /// `set_secret` / `delete_secret` updates performed while scrypt ran outside
    /// locks are never lost (`P1-07`).
    pub(super) fn commit_desktop_passphrase_rotation<F>(
        cache_slot: &mut Option<BTreeMap<String, ZeroizeString>>,
        rt: &mut DesktopVaultRuntime,
        decrypted_disk_map: BTreeMap<String, ZeroizeString>,
        expected_old_key: &[u8; 32],
        new_key: Zeroizing<[u8; 32]>,
        new_salt: [u8; 16],
        write_fn: F,
    ) -> Result<(), String>
    where
        F: FnOnce(&[u8]) -> Result<(), String>,
    {
        if let Some(ref active_key) = rt.passphrase_key
            && active_key.as_slice() != expected_old_key
        {
            return Err("Vault passphrase was changed concurrently; please retry".to_string());
        }
        let live_map = cache_slot.clone().unwrap_or(decrypted_disk_map);
        let live_json = ZeroizeString(
            serde_json::to_string(&live_map)
                .map_err(|e| format!("Failed to serialize secure vault: {e}"))?,
        );
        let encrypted = encrypt_envelope_with_key(live_json.as_bytes(), &new_key, &new_salt)?;
        write_fn(&encrypted)?;

        *cache_slot = Some(live_map);
        rt.using_fallback = true;
        rt.passphrase_key = Some(new_key);
        rt.salt = Some(new_salt);
        rt.locked = false;
        rt.needs_migration = false;
        Ok(())
    }

    pub fn change_desktop_passphrase(current: &str, next: &str) -> Result<(), String> {
        if next.len() < 4 {
            return Err("New passphrase must be at least 4 characters.".to_string());
        }
        let path = fallback_path();
        let raw = std::fs::read(&path)
            .map_err(|e| format!("Failed to read encrypted desktop vault: {e}"))?;
        let (json, verified_old_key, _) = decrypt_envelope(&raw, current)?;
        let decrypted_disk_map = serde_json::from_str::<BTreeMap<String, ZeroizeString>>(&json)
            .map_err(|e| format!("Corrupt encrypted desktop vault JSON: {e}"))?;

        let mut new_salt = [0u8; 16];
        getrandom::getrandom(&mut new_salt)
            .map_err(|e| format!("CSPRNG failure generating vault salt: {e}"))?;
        let new_key = derive_key(next, &new_salt, SCRYPT_LOG_N, SCRYPT_R, SCRYPT_P)?;

        // Canonical lock order: acquire `cache()` BEFORE `runtime()` and
        // serialize the live `cache()` map so concurrent writes are preserved.
        {
            let mut cache_guard = cache().lock().unwrap_or_else(|e| e.into_inner());
            let mut rt = runtime().lock().unwrap_or_else(|e| e.into_inner());
            if !path.exists() {
                return Err(
                    "Desktop vault file was removed concurrently; please retry".to_string(),
                );
            }
            commit_desktop_passphrase_rotation(
                &mut cache_guard,
                &mut rt,
                decrypted_disk_map,
                &verified_old_key,
                new_key,
                new_salt,
                |bytes| {
                    crate::storage::write_private_file(&path, bytes)
                        .map_err(|e| format!("Failed to re-encrypt desktop vault: {e}"))
                },
            )?;
        }
        unlock_notify().notify_waiters();
        Ok(())
    }

    pub fn reset_desktop_fallback_vault() -> Result<(), String> {
        {
            let mut cache_guard = cache().lock().unwrap_or_else(|e| e.into_inner());
            let mut rt = runtime().lock().unwrap_or_else(|e| e.into_inner());
            let _ = std::fs::remove_file(fallback_path());
            *cache_guard = Some(BTreeMap::new());
            rt.locked = false;
            rt.needs_migration = false;
            rt.passphrase_key = None;
            rt.salt = None;
            rt.legacy_plaintext = None;
        }
        unlock_notify().notify_waiters();
        Ok(())
    }

    /// Smoke-test the active OS keyring (`--keyring-self-test`).
    pub fn keyring_self_test() -> Result<String, String> {
        let entry = keyring::Entry::new(SERVICE_NAME, SELF_TEST_ENTRY)
            .map_err(|e| format!("OS keyring init failed: {e}"))?;
        let probe = format!("nb-probe-{}", crate::timestamp::now_millis());
        entry
            .set_password(&probe)
            .map_err(|e| format!("OS keyring write failed: {e}"))?;
        let read_back = entry
            .get_password()
            .map_err(|e| format!("OS keyring read-back failed: {e}"))?;
        let _ = entry.delete_credential();
        if read_back != probe {
            return Err("OS keyring read-back value mismatch".to_string());
        }
        Ok("OS keyring read/write/delete self-test passed".to_string())
    }

    /// Result of probing the underlying storage backends.
    enum LoadedVault {
        Confirmed(BTreeMap<String, ZeroizeString>),
        HeadlessUnseeded,
    }

    fn load_vault_from_backend(state_changed: &mut bool) -> Result<LoadedVault, String> {
        let locked_fallback = {
            let rt = runtime().lock().unwrap_or_else(|e| e.into_inner());
            rt.using_fallback && rt.locked
        };
        if locked_fallback {
            *state_changed = true;
            return Err(
                "Desktop fallback vault is locked; unlock with your vault passphrase".to_string(),
            );
        }

        let mut keyring_error: Option<keyring::Error> = None;
        let mut keyring_init_error: Option<String> = None;
        match keyring_entry() {
            Ok(entry) => match entry.get_password() {
                Ok(json) => {
                    let json = ZeroizeString(json);
                    let map = serde_json::from_str::<BTreeMap<String, ZeroizeString>>(&json)
                        .map_err(|e| format!("corrupt OS keyring vault JSON: {e}"))?;
                    return Ok(LoadedVault::Confirmed(map));
                }
                Err(keyring::Error::NoEntry) => {}
                Err(e) => {
                    log::warn!("OS keyring read error ({e}); checking encrypted fallback file");
                    keyring_error = Some(e);
                }
            },
            Err(err) => {
                log::warn!("OS keyring init error ({err}); checking encrypted fallback file");
                keyring_init_error = Some(err);
            }
        }
        let path = fallback_path();
        match std::fs::read(&path) {
            Ok(bytes) => {
                if has_encrypted_envelope_magic(&bytes) {
                    let active_key = {
                        let rt = runtime().lock().unwrap_or_else(|e| e.into_inner());
                        if !rt.locked {
                            rt.passphrase_key.as_ref().map(|k| Zeroizing::new(**k))
                        } else {
                            None
                        }
                    };
                    if let Some(key) = active_key
                        && let Ok(json) = decrypt_envelope_with_key(&bytes, &key)
                        && let Ok(map) =
                            serde_json::from_str::<BTreeMap<String, ZeroizeString>>(&json)
                    {
                        return Ok(LoadedVault::Confirmed(map));
                    }
                    {
                        let mut rt = runtime().lock().unwrap_or_else(|e| e.into_inner());
                        rt.using_fallback = true;
                        rt.passphrase_key = None;
                        rt.salt = None;
                        rt.locked = true;
                    }
                    *state_changed = true;
                    return Err(
                        "Desktop fallback vault is locked; unlock with your vault passphrase"
                            .to_string(),
                    );
                }
                // Legacy plaintext file present: refuse silent plaintext use; require migration.
                {
                    let mut rt = runtime().lock().unwrap_or_else(|e| e.into_inner());
                    rt.using_fallback = true;
                    rt.passphrase_key = None;
                    rt.salt = None;
                    rt.locked = true;
                    rt.needs_migration = true;
                    if let Ok(text) = String::from_utf8(bytes)
                        && let Ok(map) = serde_json::from_str::<BTreeMap<String, ZeroizeString>>(
                            &ZeroizeString(text),
                        )
                    {
                        rt.legacy_plaintext = Some(map);
                    }
                }
                *state_changed = true;
                Err("Legacy unencrypted desktop vault requires passphrase encryption".to_string())
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Some(kr_err) = keyring_error {
                    let prior_keyring_vault = keyring_marker_path().exists();
                    let is_headless_no_service =
                        matches!(kr_err, keyring::Error::NoStorageAccess(_));
                    if !allow_encrypted_file_fallback(prior_keyring_vault, is_headless_no_service) {
                        return Err(format!(
                            "OS keyring unavailable ({kr_err}); refusing to treat vault as empty"
                        ));
                    }
                    return Ok(LoadedVault::HeadlessUnseeded);
                }
                if let Some(init_err) = keyring_init_error {
                    if keyring_marker_path().exists() {
                        return Err(format!(
                            "OS keyring unavailable ({init_err}); refusing to treat active keyring vault as empty"
                        ));
                    }
                    return Ok(LoadedVault::HeadlessUnseeded);
                }
                Ok(LoadedVault::Confirmed(BTreeMap::new()))
            }
            Err(e) => Err(format!("failed to read fallback vault file: {e}")),
        }
    }

    fn persist_vault(
        map: &BTreeMap<String, ZeroizeString>,
        state_changed: &mut bool,
    ) -> Result<(), String> {
        let json = ZeroizeString(
            serde_json::to_string(map)
                .map_err(|e| format!("Failed to serialize secure vault: {e}"))?,
        );

        let entry = keyring_entry();
        match entry {
            Ok(entry) => {
                let res = if map.is_empty() {
                    match entry.delete_credential() {
                        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                        Err(e) => Err(e),
                    }
                } else {
                    entry.set_password(&json)
                };
                match res {
                    Ok(()) => {
                        let marker = keyring_marker_path();
                        if map.is_empty() {
                            let _ = std::fs::remove_file(&marker);
                        } else {
                            if let Some(parent) = marker.parent() {
                                let _ = std::fs::create_dir_all(parent);
                            }
                            let _ = crate::storage::write_private_file(&marker, b"1");
                        }
                        let _ = std::fs::remove_file(fallback_path());
                        return Ok(());
                    }
                    Err(e) => {
                        let prior_keyring_vault = keyring_marker_path().exists();
                        let is_headless_no_service =
                            matches!(e, keyring::Error::NoStorageAccess(_));
                        if !allow_encrypted_file_fallback(
                            prior_keyring_vault,
                            is_headless_no_service,
                        ) {
                            return Err(format!(
                                "OS keyring write failed ({e}); refusing to write fallback vault"
                            ));
                        }
                        log::warn!(
                            "No OS keyring service available ({e}); using encrypted desktop fallback vault"
                        );
                    }
                }
            }
            Err(err) => {
                if keyring_marker_path().exists() {
                    return Err(format!(
                        "{err}; refusing to fall back when keyring vault is active"
                    ));
                }
                log::warn!("{err}; using encrypted desktop fallback vault");
            }
        }

        let path = fallback_path();
        if map.is_empty() {
            let _ = std::fs::remove_file(&path);
            return Ok(());
        }

        // NEVER write plaintext JSON to `vault.secure`: require an unlocked AEAD key.
        let key_and_salt = {
            let mut rt = runtime().lock().unwrap_or_else(|e| e.into_inner());
            rt.using_fallback = true;
            match (&rt.passphrase_key, rt.salt) {
                (Some(k), Some(s)) if !rt.locked => Some((Zeroizing::new(**k), s)),
                _ => {
                    rt.passphrase_key = None;
                    rt.salt = None;
                    rt.locked = true;
                    rt.needs_migration = !path.exists();
                    None
                }
            }
        };
        let Some((key_copy, salt)) = key_and_salt else {
            *state_changed = true;
            return Err(
                "No OS keyring service available; unlock or set a local vault passphrase to encrypt secrets at rest"
                    .to_string(),
            );
        };

        let encrypted = encrypt_envelope_with_key(json.as_bytes(), &key_copy, &salt)?;
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        crate::storage::write_private_file(&path, &encrypted)
            .map_err(|e| format!("Failed to write encrypted vault file: {e}"))
    }

    fn with_vault_defer_notify<R>(
        mutate: bool,
        f: impl FnOnce(&mut BTreeMap<String, ZeroizeString>, &mut bool) -> Result<R, String>,
    ) -> (Result<R, String>, bool) {
        let mut state_changed = false;
        let result = {
            let mut guard = cache().lock().unwrap_or_else(|e| e.into_inner());
            if guard.is_none() {
                match load_vault_from_backend(&mut state_changed) {
                    Ok(LoadedVault::Confirmed(map)) => {
                        *guard = Some(map);
                        let map = guard.as_mut().expect("vault initialized above");
                        f(map, &mut state_changed)
                    }
                    Ok(LoadedVault::HeadlessUnseeded) => {
                        if !mutate {
                            let mut ephemeral = BTreeMap::new();
                            f(&mut ephemeral, &mut state_changed)
                        } else {
                            let mut map = BTreeMap::new();
                            match f(&mut map, &mut state_changed) {
                                Ok(res) => {
                                    *guard = Some(map);
                                    Ok(res)
                                }
                                Err(e) => Err(e),
                            }
                        }
                    }
                    Err(e) => Err(e),
                }
            } else {
                let map = guard.as_mut().expect("vault initialized above");
                f(map, &mut state_changed)
            }
        };
        (result, state_changed)
    }

    fn with_vault<R>(
        mutate: bool,
        f: impl FnOnce(&mut BTreeMap<String, ZeroizeString>, &mut bool) -> Result<R, String>,
    ) -> Result<R, String> {
        let (result, state_changed) = with_vault_defer_notify(mutate, f);
        // Invoke state-change callbacks strictly AFTER dropping `cache()` / `runtime()`.
        if state_changed {
            super::notify_vault_state_changed();
        }
        result
    }

    pub(super) fn lookup_secret_defer_notify(key: &str) -> (super::SecretLookup, bool) {
        let (res, changed) =
            with_vault_defer_notify(false, |map, _| Ok(map.get(key).map(|v| v.to_string())));
        let lookup = match res {
            Ok(Some(v)) => super::SecretLookup::Found(v),
            Ok(None) => super::SecretLookup::NotFound,
            Err(e) => super::SecretLookup::Error(e),
        };
        (lookup, changed)
    }

    pub(super) fn set_secret_defer_notify(key: &str, value: &str) -> (Result<(), String>, bool) {
        with_vault_defer_notify(true, |map, state_changed| {
            // Persist BEFORE mutating in-memory VAULT_CACHE so failed disk/keyring
            // writes never leave RAM diverged from durable storage.
            let mut next = map.clone();
            next.insert(key.to_string(), ZeroizeString(value.to_string()));
            persist_vault(&next, state_changed)?;
            *map = next;
            Ok(())
        })
    }

    pub fn lookup_secret(key: &str) -> super::SecretLookup {
        let (lookup, changed) = lookup_secret_defer_notify(key);
        if changed {
            super::notify_vault_state_changed();
        }
        lookup
    }

    pub fn set_secret(key: &str, value: &str) -> Result<(), String> {
        let (res, changed) = set_secret_defer_notify(key, value);
        if changed {
            super::notify_vault_state_changed();
        }
        res
    }

    pub fn delete_secret(key: &str) -> Result<(), String> {
        with_vault(true, |map, state_changed| {
            if !map.contains_key(key) {
                return Ok(());
            }
            let mut next = map.clone();
            next.remove(key);
            persist_vault(&next, state_changed)?;
            *map = next;
            Ok(())
        })
    }
}

#[cfg(feature = "mobile_platform")]
mod backend {
    use jni::objects::JValue;

    use crate::android_jni::{
        jni_err, main_activity_class, read_optional_java_string, with_attached_env,
    };

    pub fn is_distinct_from_plain_storage() -> bool {
        true
    }

    pub fn clear_memory_cache() {}

    pub fn lookup_secret(key: &str) -> super::SecretLookup {
        let raw = with_attached_env(|env, context| {
            let cls = main_activity_class(env, context)?;
            let j_key = env.new_string(key).map_err(|e| jni_err(env, e))?;
            let obj = env
                .call_static_method(
                    cls,
                    "secureStorageLookup",
                    "(Landroid/content/Context;Ljava/lang/String;)Ljava/lang/String;",
                    &[JValue::Object(context), JValue::Object(&j_key)],
                )
                .map_err(|e| jni_err(env, e))?
                .l()
                .map_err(|e| jni_err(env, e))?;
            read_optional_java_string(env, &obj)?
                .ok_or_else(|| "null return from secureStorageLookup".to_string())
        });
        match raw {
            Ok(ref s) if s == "not_found" => super::SecretLookup::NotFound,
            Ok(ref s) if s.starts_with("ok:") => super::SecretLookup::Found(s[3..].to_string()),
            Ok(ref s) if s.starts_with("error:") => super::SecretLookup::Error(s[6..].to_string()),
            Ok(other) => {
                super::SecretLookup::Error(format!("unexpected lookup response: {other}"))
            }
            Err(err) => super::SecretLookup::Error(err),
        }
    }

    pub fn set_secret(key: &str, value: &str) -> Result<(), String> {
        let ok = with_attached_env(|env, context| {
            let cls = main_activity_class(env, context)?;
            let j_key = env.new_string(key).map_err(|e| jni_err(env, e))?;
            let j_val = env.new_string(value).map_err(|e| jni_err(env, e))?;
            env.call_static_method(
                cls,
                "secureStorageSet",
                "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;)Z",
                &[
                    JValue::Object(context),
                    JValue::Object(&j_key),
                    JValue::Object(&j_val),
                ],
            )
            .map_err(|e| jni_err(env, e))?
            .z()
            .map_err(|e| jni_err(env, e))
        })?;
        if ok {
            Ok(())
        } else {
            Err("Android Keystore secureStorageSet failed".to_string())
        }
    }

    pub fn delete_secret(key: &str) -> Result<(), String> {
        with_attached_env(|env, context| {
            let cls = main_activity_class(env, context)?;
            let j_key = env.new_string(key).map_err(|e| jni_err(env, e))?;
            env.call_static_method(
                cls,
                "secureStorageDelete",
                "(Landroid/content/Context;Ljava/lang/String;)V",
                &[JValue::Object(context), JValue::Object(&j_key)],
            )
            .map_err(|e| jni_err(env, e))?;
            Ok(())
        })
    }
}

#[cfg(all(feature = "web", target_arch = "wasm32"))]
mod backend {
    pub fn is_distinct_from_plain_storage() -> bool {
        super::web_vault::is_distinct_from_plain_storage()
    }

    pub fn clear_memory_cache() {
        // Web account switching reads per-account credentials immediately after
        // logout(). Active session secrets are deleted explicitly via
        // `delete_secret`, and users who opt into passphrase/PIN lock can lock
        // the vault explicitly via `lock_web_vault_now()`.
    }

    pub fn lookup_secret(key: &str) -> super::SecretLookup {
        super::web_vault::lookup_secret(key)
    }

    pub fn set_secret(key: &str, value: &str) -> Result<(), String> {
        super::web_vault::set_secret(key, value)
    }

    pub fn delete_secret(key: &str) -> Result<(), String> {
        super::web_vault::delete_secret(key)
    }
}

#[cfg(all(feature = "web", not(target_arch = "wasm32")))]
mod backend {
    pub fn is_distinct_from_plain_storage() -> bool {
        false
    }

    pub fn clear_memory_cache() {}

    pub fn lookup_secret(key: &str) -> super::SecretLookup {
        match crate::storage::get_string(key)
            .or_else(|| crate::storage::get::<String>(key).ok())
        {
            Some(v) => super::SecretLookup::Found(v),
            None => super::SecretLookup::NotFound,
        }
    }

    pub fn set_secret(key: &str, value: &str) -> Result<(), String> {
        crate::storage::set_string(key, value)
    }

    pub fn delete_secret(key: &str) -> Result<(), String> {
        crate::storage::delete(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_secret_key_classifier_matches_credentials_only() {
        assert!(is_legacy_secret_storage_key("nostr_app_keys"));
        assert!(is_legacy_secret_storage_key("nwc_uri"));
        assert!(is_legacy_secret_storage_key("nwc_uri_v1/abcdef"));
        assert!(is_legacy_secret_storage_key("mostro_mnemonic"));
        assert!(is_legacy_secret_storage_key("mostro_mnemonic_abcdef"));
        assert!(is_legacy_secret_storage_key("funds_mnemonic_abcdef"));
        assert!(is_legacy_secret_storage_key("legacy_cashu_p2pk_privkeys_abcdef"));
        assert!(is_legacy_secret_storage_key("legacy_cashu_seeds_abcdef"));
        assert!(is_legacy_secret_storage_key("legacy_scruple_mnemonics"));
        assert!(is_legacy_secret_storage_key("legacy_scruple_mnemonics_abcdef"));
        assert!(is_legacy_secret_storage_key("nostr_blue_ai_provider_state"));
        assert!(is_legacy_secret_storage_key("pending_offline_tokens/abcdef"));
        assert!(is_legacy_secret_storage_key("dm_unwrap_index_key_v1:abcdef"));
        assert!(is_legacy_secret_storage_key("marmot_kp_ref_abcdef"));
        assert!(is_legacy_secret_storage_key("account_abcdef_ncryptsec"));
        assert!(is_legacy_secret_storage_key("account_abcdef_app_keys"));
        // Non-secret preferences must stay in normal storage.
        assert!(!is_legacy_secret_storage_key("theme"));
        assert!(!is_legacy_secret_storage_key("nostr_npub"));
        assert!(!is_legacy_secret_storage_key("nostr_login_method"));
        assert!(!is_legacy_secret_storage_key("nostr_blue_account_roster_v1"));
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn desktop_keyring_fallback_fails_closed_when_marker_exists_or_error_is_transient() {
        assert!(backend::allow_encrypted_file_fallback(false, true));
        assert!(!backend::allow_encrypted_file_fallback(true, true));
        assert!(!backend::allow_encrypted_file_fallback(false, false));
        assert!(!backend::allow_encrypted_file_fallback(true, false));
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn desktop_fallback_envelope_encrypts_and_rejects_wrong_passphrase() {
        let salt = [0x42u8; 16];
        let key = backend::derive_key("correct horse battery", &salt, 14, 8, 1)
            .expect("derive key");
        let plaintext = r#"{"nwc_uri":"nostr+walletconnect://secret"}"#;
        let encrypted = backend::encrypt_envelope_with_key(plaintext.as_bytes(), &key, &salt)
            .expect("encrypt envelope");
        assert!(encrypted.starts_with(b"NBDV2"));
        assert!(!encrypted
            .windows(b"walletconnect".len())
            .any(|w| w == b"walletconnect"));

        // Re-encrypt with default params to verify decrypt_envelope round-trip.
        let key_def = backend::derive_key("correct horse battery", &salt, 15, 8, 1)
            .expect("derive default key");
        let enc_def = backend::encrypt_envelope_with_key(plaintext.as_bytes(), &key_def, &salt)
            .expect("encrypt default envelope");
        let (decrypted, _, out_salt) =
            backend::decrypt_envelope(&enc_def, "correct horse battery").expect("decrypt");
        assert_eq!(&*decrypted, plaintext);
        assert_eq!(out_salt, salt);
        assert!(backend::decrypt_envelope(&enc_def, "wrong passphrase").is_err());

        // Direct key-based decryption succeeds with matching key and fails with wrong key.
        let decrypted_direct =
            backend::decrypt_envelope_with_key(&enc_def, &key_def).expect("decrypt with key");
        assert_eq!(&*decrypted_direct, plaintext);
        let wrong_key = [0x99u8; 32];
        assert!(backend::decrypt_envelope_with_key(&enc_def, &wrong_key).is_err());
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn desktop_fallback_nbdv2_authenticates_header_aad_and_reads_legacy_nbdv1() {
        use chacha20poly1305::aead::{Aead, KeyInit};
        use chacha20poly1305::{ChaCha20Poly1305, Nonce};

        let salt = [0x55u8; 16];
        let key = backend::derive_key("vault-aad-passphrase", &salt, 15, 8, 1)
            .expect("derive key");
        let plaintext = r#"{"secret":"value"}"#;
        let enc_v2 = backend::encrypt_envelope_with_key(plaintext.as_bytes(), &key, &salt)
            .expect("encrypt v2");
        assert!(enc_v2.starts_with(b"NBDV2"));

        // Tampering with header metadata (log_n, r, p, salt, or magic downgrade to NBDV1)
        // must fail AEAD verification under both key-based and passphrase-based decrypt.
        for tamper_idx in [4usize, 5, 6, 10, 14] {
            let mut tampered = enc_v2.clone();
            tampered[tamper_idx] ^= 0x01;
            assert!(
                backend::decrypt_envelope_with_key(&tampered, &key).is_err(),
                "tampered header byte {tamper_idx} must fail key decrypt"
            );
            assert!(
                backend::decrypt_envelope(&tampered, "vault-aad-passphrase").is_err(),
                "tampered header byte {tamper_idx} must fail passphrase decrypt"
            );
        }

        // Legacy NBDV1 envelopes (encrypted without AAD) remain readable for migration.
        let nonce_bytes = [0x11u8; 12];
        let cipher = ChaCha20Poly1305::new(key.as_ref().into());
        let legacy_ct = cipher
            .encrypt(Nonce::from_slice(&nonce_bytes), plaintext.as_bytes())
            .expect("encrypt legacy v1");
        let mut legacy = Vec::new();
        legacy.extend_from_slice(b"NBDV1");
        legacy.push(15u8);
        legacy.extend_from_slice(&8u32.to_le_bytes());
        legacy.extend_from_slice(&1u32.to_le_bytes());
        legacy.extend_from_slice(&salt);
        legacy.extend_from_slice(&nonce_bytes);
        legacy.extend_from_slice(&legacy_ct);

        let dec_key = backend::decrypt_envelope_with_key(&legacy, &key)
            .expect("legacy NBDV1 key decrypt");
        assert_eq!(&*dec_key, plaintext);
        let (dec_pw, _, dec_salt) = backend::decrypt_envelope(&legacy, "vault-aad-passphrase")
            .expect("legacy NBDV1 passphrase decrypt");
        assert_eq!(&*dec_pw, plaintext);
        assert_eq!(dec_salt, salt);
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn desktop_fallback_rejects_excessive_scrypt_params_before_kdf() {
        assert!(backend::validate_scrypt_params(15, 8, 1).is_ok());
        assert!(backend::validate_scrypt_params(0, 8, 1).is_err());
        assert!(backend::validate_scrypt_params(21, 8, 1).is_err());
        assert!(backend::validate_scrypt_params(15, 0, 1).is_err());
        assert!(backend::validate_scrypt_params(15, 33, 1).is_err());
        assert!(backend::validate_scrypt_params(15, 8, 0).is_err());
        assert!(backend::validate_scrypt_params(15, 8, 17).is_err());
        // Within per-field caps, but 128 * 32 * 2^20 = 4 GiB > 256 MiB memory cap.
        assert!(backend::validate_scrypt_params(20, 32, 1).is_err());

        // Crafted NBDV2 envelope with huge log_n=30 fails immediately without running scrypt.
        let mut crafted = Vec::new();
        crafted.extend_from_slice(b"NBDV2");
        crafted.push(30u8);
        crafted.extend_from_slice(&8u32.to_le_bytes());
        crafted.extend_from_slice(&1u32.to_le_bytes());
        crafted.extend_from_slice(&[0u8; 16]);
        crafted.extend_from_slice(&[0u8; 12]);
        crafted.extend_from_slice(&[0u8; 32]);
        let err = backend::decrypt_envelope(&crafted, "any-passphrase")
            .expect_err("excessive log_n must be rejected before KDF");
        assert!(err.contains("KDF"), "unexpected error: {err}");
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn desktop_fallback_logout_zeroizes_master_key_and_locks_when_file_exists() {
        let mut rt = backend::DesktopVaultRuntime {
            initialized: true,
            using_fallback: true,
            locked: false,
            needs_migration: false,
            passphrase_key: Some(zeroize::Zeroizing::new([0xABu8; 32])),
            salt: Some([0xCDu8; 16]),
            legacy_plaintext: Some(std::collections::BTreeMap::new()),
        };

        // When an encrypted fallback file exists on disk, logout wipes the
        // master key + salt + legacy buffer and marks the fallback vault locked.
        rt.clear_fallback_key_for_logout(true);
        assert!(rt.passphrase_key.is_none());
        assert!(rt.salt.is_none());
        assert!(rt.legacy_plaintext.is_none());
        assert!(rt.locked);

        // When no fallback file exists on disk, key material is still wiped
        // without stranding the vault locked.
        rt.passphrase_key = Some(zeroize::Zeroizing::new([0x11u8; 32]));
        rt.salt = Some([0x22u8; 16]);
        rt.locked = false;
        rt.clear_fallback_key_for_logout(false);
        assert!(rt.passphrase_key.is_none());
        assert!(rt.salt.is_none());
        assert!(!rt.locked);
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn desktop_legacy_migration_preserves_secrets_on_write_failure_and_succeeds_on_retry() {
        let mut legacy = std::collections::BTreeMap::new();
        legacy.insert(
            "nostr_nsec".to_string(),
            nostrblue_protocol::zeroize_string::ZeroizeString("nsec1secretvalue".to_string()),
        );
        let mut rt = backend::DesktopVaultRuntime {
            initialized: true,
            using_fallback: true,
            locked: true,
            needs_migration: true,
            passphrase_key: None,
            salt: None,
            legacy_plaintext: Some(legacy),
        };
        let mut cache_slot = None;
        let salt = [0x33u8; 16];
        let key = zeroize::Zeroizing::new([0x77u8; 32]);

        // First write fails (e.g. disk full / transient I/O error): legacy secrets MUST survive.
        let err = backend::persist_desktop_passphrase_migration(
            &mut rt,
            &mut cache_slot,
            zeroize::Zeroizing::new(*key),
            salt,
            |_bytes| Err("simulated disk full".to_string()),
        )
        .unwrap_err();
        assert!(err.contains("disk full"));
        assert!(rt.needs_migration);
        assert!(rt.locked);
        assert!(cache_slot.is_none());
        assert_eq!(
            rt.legacy_plaintext
                .as_ref()
                .and_then(|m| m.get("nostr_nsec"))
                .map(|s| -> &str { s }),
            Some("nsec1secretvalue")
        );

        // Retry succeeds: encrypted payload contains the preserved legacy secrets, and
        // legacy_plaintext is only cleared after the durable write completes.
        let mut persisted = Vec::new();
        backend::persist_desktop_passphrase_migration(
            &mut rt,
            &mut cache_slot,
            zeroize::Zeroizing::new(*key),
            salt,
            |bytes| {
                persisted = bytes.to_vec();
                Ok(())
            },
        )
        .expect("retry migration succeeds");
        assert!(rt.legacy_plaintext.is_none());
        assert!(!rt.needs_migration);
        assert!(!rt.locked);
        let decrypted =
            backend::decrypt_envelope_with_key(&persisted, &key).expect("decrypt migrated vault");
        assert!(decrypted.contains("nsec1secretvalue"));
        assert_eq!(
            cache_slot
                .as_ref()
                .and_then(|m| m.get("nostr_nsec"))
                .map(|s| -> &str { s }),
            Some("nsec1secretvalue")
        );
    }

    #[cfg(feature = "desktop")]
    struct TestDesktopVaultSandbox {
        dir: std::path::PathBuf,
        _serial: std::sync::MutexGuard<'static, ()>,
    }

    #[cfg(feature = "desktop")]
    impl TestDesktopVaultSandbox {
        fn new(label: &str) -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};
            static TEST_SANDBOX_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
            static TEST_SANDBOX_SEQ: AtomicU64 = AtomicU64::new(0);

            let serial = TEST_SANDBOX_SERIAL
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let seq = TEST_SANDBOX_SEQ.fetch_add(1, Ordering::SeqCst);
            let dir = std::env::temp_dir().join(format!(
                "nostrblue-sec-test-{}-{}-{}",
                std::process::id(),
                label,
                seq
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create test vault dir");
            let blob_dir = dir.join("mls_vault");
            std::fs::create_dir_all(&blob_dir).expect("create test blob dir");
            backend::configure_test_sandbox(Some(dir.clone()), true);
            blob_backend::set_test_blob_dir(Some(blob_dir));
            Self {
                dir,
                _serial: serial,
            }
        }
    }

    #[cfg(feature = "desktop")]
    impl Drop for TestDesktopVaultSandbox {
        fn drop(&mut self) {
            backend::configure_test_sandbox(None, false);
            blob_backend::set_test_blob_dir(None);
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn desktop_change_passphrase_rotation_preserves_live_cache_and_rejects_stale_key() {
        let old_key = [0x11u8; 32];
        let new_key = zeroize::Zeroizing::new([0x22u8; 32]);
        let new_salt = [0x33u8; 16];

        // Disk snapshot read before concurrent `set_secret("concurrent_key", "v1")`.
        let mut stale_disk = std::collections::BTreeMap::new();
        stale_disk.insert(
            "before".to_string(),
            ZeroizeString("v0".to_string()),
        );
        let mut live_cache = stale_disk.clone();
        live_cache.insert(
            "concurrent_key".to_string(),
            ZeroizeString("v1".to_string()),
        );
        let mut cache_slot = Some(live_cache);
        let mut rt = backend::DesktopVaultRuntime {
            initialized: true,
            using_fallback: true,
            locked: false,
            needs_migration: false,
            passphrase_key: Some(zeroize::Zeroizing::new(old_key)),
            salt: Some([0x44u8; 16]),
            legacy_plaintext: None,
        };

        let mut persisted = Vec::new();
        backend::commit_desktop_passphrase_rotation(
            &mut cache_slot,
            &mut rt,
            stale_disk.clone(),
            &old_key,
            zeroize::Zeroizing::new(*new_key),
            new_salt,
            |bytes| {
                persisted = bytes.to_vec();
                Ok(())
            },
        )
        .expect("rotation succeeds");

        // Both live cache and encrypted disk payload preserve the concurrent write.
        let decrypted =
            backend::decrypt_envelope_with_key(&persisted, &new_key).expect("decrypt rotated");
        assert!(decrypted.contains("concurrent_key"));
        assert!(decrypted.contains("before"));
        assert_eq!(
            cache_slot
                .as_ref()
                .and_then(|m| m.get("concurrent_key"))
                .map(|s| -> &str { s }),
            Some("v1")
        );

        // A second stale rotation referencing `old_key` must fail closed.
        let err = backend::commit_desktop_passphrase_rotation(
            &mut cache_slot,
            &mut rt,
            stale_disk,
            &old_key,
            zeroize::Zeroizing::new([0x55u8; 32]),
            [0x66u8; 16],
            |_| Ok(()),
        )
        .expect_err("stale concurrent rotation must fail closed");
        assert!(err.contains("concurrently"), "unexpected error: {err}");
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn desktop_concurrent_setup_and_secret_ops_do_not_deadlock() {
        use std::sync::{Arc, Barrier, mpsc};
        use std::time::Duration;

        let _sandbox = TestDesktopVaultSandbox::new("no-deadlock");
        backend::setup_desktop_passphrase("seed-pass").expect("initial passphrase setup");

        let (done_tx, done_rx) = mpsc::channel();
        let barrier = Arc::new(Barrier::new(4));

        let b0 = Arc::clone(&barrier);
        let t_setup = std::thread::spawn(move || {
            b0.wait();
            for i in 0..3 {
                let pass = format!("setup-pass-{i}");
                let _ = backend::setup_desktop_passphrase(&pass);
            }
        });

        let mut workers = vec![t_setup];
        for tid in 0..3 {
            let b = Arc::clone(&barrier);
            workers.push(std::thread::spawn(move || {
                b.wait();
                for j in 0..25 {
                    let key = format!("k-{tid}-{j}");
                    let _ = set_secret(&key, "val");
                    let _ = lookup_secret(&key);
                    let _ = backend::desktop_vault_info();
                    let _ = delete_secret(&key);
                }
            }));
        }

        let joiner = std::thread::spawn(move || {
            for w in workers {
                w.join().expect("worker thread must not panic");
            }
            let _ = done_tx.send(());
        });

        done_rx
            .recv_timeout(Duration::from_secs(20))
            .expect("concurrent desktop setup + secret ops deadlocked");
        joiner.join().expect("joiner completes");
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn desktop_change_passphrase_preserves_concurrent_set_secret() {
        use std::sync::{Arc, Barrier};
        use std::time::Duration;

        let _sandbox = TestDesktopVaultSandbox::new("passphrase-race");
        backend::setup_desktop_passphrase("initial-pass").expect("setup initial passphrase");
        set_secret("before", "v0").expect("write initial secret");

        let barrier = Arc::new(Barrier::new(2));
        let b_rot = Arc::clone(&barrier);
        let rot_thread = std::thread::spawn(move || {
            b_rot.wait();
            backend::change_desktop_passphrase("initial-pass", "rotated-pass")
        });

        barrier.wait();
        // Land the concurrent write right while `change_desktop_passphrase`
        // runs its scrypt derivations outside locks.
        std::thread::sleep(Duration::from_millis(5));
        set_secret("concurrent_key", "v1").expect("concurrent set_secret must succeed");

        rot_thread
            .join()
            .expect("rotation thread completes")
            .expect("passphrase rotation succeeds");

        assert_eq!(lookup_secret("before"), SecretLookup::Found("v0".to_string()));
        assert_eq!(
            lookup_secret("concurrent_key"),
            SecretLookup::Found("v1".to_string())
        );

        // Reload from the re-encrypted disk file to confirm durable persistence.
        clear_memory_cache();
        backend::unlock_desktop_with_passphrase("rotated-pass")
            .expect("unlock with rotated passphrase");
        assert_eq!(lookup_secret("before"), SecretLookup::Found("v0".to_string()));
        assert_eq!(
            lookup_secret("concurrent_key"),
            SecretLookup::Found("v1".to_string())
        );
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn desktop_notify_vault_state_changed_runs_with_all_locks_dropped() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        static PROBE_ACTIVE: AtomicBool = AtomicBool::new(false);
        static PROBE_CALLS: AtomicUsize = AtomicUsize::new(0);

        fn verify_locks_dropped_hook() {
            if !PROBE_ACTIVE.load(Ordering::SeqCst) {
                return;
            }
            assert!(
                BLOB_MASTER_KEY_LOCK.try_lock().is_ok(),
                "BLOB_MASTER_KEY_LOCK must not be held during notify_vault_state_changed()"
            );
            backend::assert_desktop_locks_unheld();
            PROBE_CALLS.fetch_add(1, Ordering::SeqCst);
        }

        struct ProbeReset;
        impl Drop for ProbeReset {
            fn drop(&mut self) {
                PROBE_ACTIVE.store(false, Ordering::SeqCst);
            }
        }

        let _sandbox = TestDesktopVaultSandbox::new("notify-outside-locks");
        register_vault_state_change_hook(verify_locks_dropped_hook);
        PROBE_CALLS.store(0, Ordering::SeqCst);
        PROBE_ACTIVE.store(true, Ordering::SeqCst);
        let _probe_reset = ProbeReset;

        // 1. Trigger `get_or_create_blob_master_key()` on a fresh unseeded
        // headless sandbox so `create_blob_master_key_locked` holds
        // `BLOB_MASTER_KEY_LOCK` when `persist_vault` sets `state_changed`,
        // proving notification is deferred until `BLOB_MASTER_KEY_LOCK`,
        // `cache()`, and `runtime()` are ALL dropped.
        assert!(get_or_create_blob_master_key().is_err());
        assert!(PROBE_CALLS.load(Ordering::SeqCst) >= 1);

        // 2. Trigger `load_vault_from_backend` locked-fallback notification.
        let before = PROBE_CALLS.load(Ordering::SeqCst);
        assert!(set_secret("needs_passphrase", "val").is_err());
        assert!(PROBE_CALLS.load(Ordering::SeqCst) > before);

        // 3. Trigger `lock_desktop_vault_now()` notification.
        let before_lock = PROBE_CALLS.load(Ordering::SeqCst);
        backend::lock_desktop_vault_now();
        assert!(PROBE_CALLS.load(Ordering::SeqCst) > before_lock);
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn native_concurrent_first_write_blobs_share_single_master_key() {
        use std::sync::{Arc, Barrier};

        let _sandbox = TestDesktopVaultSandbox::new("blob-master-key-race");
        backend::setup_desktop_passphrase("blob-test-pass").expect("setup passphrase");
        assert!(
            get_existing_blob_master_key()
                .expect("read absent key")
                .is_none()
        );

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .expect("build test tokio runtime");

        rt.block_on(async {
            const N: usize = 8;
            let barrier = Arc::new(Barrier::new(N));
            let mut handles = Vec::with_capacity(N);
            for i in 0..N {
                let b = Arc::clone(&barrier);
                handles.push(tokio::task::spawn_blocking(move || {
                    b.wait();
                    let key = get_or_create_blob_master_key().expect("get or create master key");
                    let blob_key = format!("concurrent_blob_{i}");
                    let plain = format!("secret-payload-{i}");
                    let sealed =
                        nostrblue_protocol::local_blob::seal_local_blob(&key, &blob_key, &plain)
                            .expect("seal blob");
                    blob_backend::write_raw_sync(&blob_key, &sealed).expect("write blob");
                    (*key, blob_key, plain)
                }));
            }

            let mut observed_keys = Vec::with_capacity(N);
            let mut expected_blobs = Vec::with_capacity(N);
            for h in handles {
                let (k, blob_key, plain) = h.await.expect("blob writer task completes");
                observed_keys.push(k);
                expected_blobs.push((blob_key, plain));
            }

            for k in &observed_keys[1..] {
                assert_eq!(
                    k, &observed_keys[0],
                    "all concurrent first-write blob tasks must observe the exact same master key"
                );
            }

            for (blob_key, expected_plain) in expected_blobs {
                assert_eq!(
                    lookup_blob(&blob_key).await,
                    BlobLookup::Found(expected_plain),
                    "blob `{blob_key}` must decrypt cleanly with the shared master key"
                );
            }
        });
    }
}
