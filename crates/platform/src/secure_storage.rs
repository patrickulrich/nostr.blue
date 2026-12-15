//! Encrypted-at-rest secret storage for sensitive credentials (`nostr_app_keys`,
//! `nwc_uri`, `mostro_mnemonic`).
//!
//! Platform backends:
//! - **Desktop** (`feature = "desktop"`): OS keyring (`keyring` crate) storing
//!   one JSON map under a single `vault-v1` entry so desktop keyrings never
//!   prompt per-key; falls back cleanly to an owner-only (`0o600`) file in
//!   `storage::data_dir()` when no keyring daemon is running (headless/CI).
//! - **Android** (`feature = "mobile_platform"`): Android Keystore
//!   (`AES/GCM/NoPadding`) via `MainActivity.secureStorage{Get,Set,Delete}`.
//! - **Web** (`feature = "web"`): browser storage (the browser has no native
//!   keystore; user private keys are separately NIP-49 passphrase-encrypted).

/// Outcome of looking up a secret in platform secure storage.
///
/// Distinguishes genuine absence ([`SecretLookup::NotFound`]) from transient
/// backend/keystore failures ([`SecretLookup::Error`]) so callers like
/// `get_or_create_blob_master_key()` never regenerate and overwrite an existing
/// master key during a temporary OS keyring / Android Keystore glitch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SecretLookup {
    Found(String),
    NotFound,
    Error(String),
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

/// Read `key` from secure storage; if absent, check legacy `platform::storage`
/// (both JSON-encoded string and raw string), migrate it into secure storage,
/// and delete the legacy plaintext entry.
pub fn get_or_migrate(key: &str) -> Option<String> {
    if let Some(val) = get_secret(key) {
        return Some(val);
    }
    let legacy = crate::storage::get::<String>(key)
        .ok()
        .or_else(|| crate::storage::get_string(key));
    if let Some(val) = legacy {
        if set_secret(key, &val).is_ok() {
            // Only purge the legacy plaintext copy on native/mobile where
            // secure storage is distinct from `platform::storage`.
            #[cfg(not(feature = "web"))]
            {
                let _ = crate::storage::delete(key);
            }
        }
        return Some(val);
    }
    None
}

/// Async wrapper around [`set_secret`] that offloads blocking OS keyring / JNI /
/// filesystem I/O onto `tokio::task::spawn_blocking` on native targets.
pub async fn set_secret_async(key: &str, value: &str) -> Result<(), String> {
    #[cfg(feature = "native")]
    {
        let key = key.to_string();
        let value = value.to_string();
        tokio::task::spawn_blocking(move || set_secret(&key, &value))
            .await
            .map_err(|e| format!("secure_storage::set_secret task failed: {e}"))?
    }
    #[cfg(not(feature = "native"))]
    {
        set_secret(key, value)
    }
}

/// Async wrapper around [`delete_secret`] that offloads blocking I/O on native targets.
pub async fn delete_secret_async(key: &str) -> Result<(), String> {
    #[cfg(feature = "native")]
    {
        let key = key.to_string();
        tokio::task::spawn_blocking(move || delete_secret(&key))
            .await
            .map_err(|e| format!("secure_storage::delete_secret task failed: {e}"))?
    }
    #[cfg(not(feature = "native"))]
    {
        delete_secret(key)
    }
}

/// Async wrapper around [`get_or_migrate`] that offloads blocking I/O on native targets.
pub async fn get_or_migrate_async(key: &str) -> Option<String> {
    #[cfg(feature = "native")]
    {
        let key = key.to_string();
        tokio::task::spawn_blocking(move || get_or_migrate(&key))
            .await
            .ok()
            .flatten()
    }
    #[cfg(not(feature = "native"))]
    {
        get_or_migrate(key)
    }
}

// ---------------------------------------------------------------------------
// Encrypted large-blob storage (for MLS keystores & decrypted message logs)
// ---------------------------------------------------------------------------
//
// Keeps only a tiny 32-byte master key inside `secure_storage` (OS keyring /
// Android Keystore / dedicated key slot), while storing arbitrarily large
// ChaCha20-Poly1305-encrypted payloads in:
// - **Web**: IndexedDB (`nostrblue_mls_vault` / `blobs`) — avoids localStorage's
//   ~5 MiB quota and plaintext exposure.
// - **Desktop / Android**: owner-only `0o600` files under
//   `storage::data_dir()/mls_vault/` — avoids OS keyring entry size caps and
//   per-message JNI/keyring rewrites.

const BLOB_MASTER_KEY_SLOT: &str = "nb_mls_blob_master_key_v1";

fn get_existing_blob_master_key() -> Result<Option<[u8; 32]>, String> {
    match lookup_secret(BLOB_MASTER_KEY_SLOT) {
        SecretLookup::Found(existing_hex) => {
            let bytes = hex::decode(existing_hex.trim())
                .map_err(|e| format!("corrupt blob master key hex: {e}"))?;
            if bytes.len() != 32 {
                return Err(format!(
                    "corrupt blob master key length: expected 32 bytes, got {}",
                    bytes.len()
                ));
            }
            let mut key = [0u8; 32];
            key.copy_from_slice(&bytes);
            Ok(Some(key))
        }
        SecretLookup::NotFound => Ok(None),
        SecretLookup::Error(e) => Err(format!(
            "secure storage temporarily unavailable while reading blob master key: {e}"
        )),
    }
}

fn get_or_create_blob_master_key() -> Result<[u8; 32], String> {
    if let Some(key) = get_existing_blob_master_key()? {
        return Ok(key);
    }
    let mut key = [0u8; 32];
    getrandom::getrandom(&mut key).map_err(|e| format!("generate blob master key: {e}"))?;
    set_secret(BLOB_MASTER_KEY_SLOT, &hex::encode(key))?;
    Ok(key)
}

/// Read an encrypted large blob by `key`, transparently migrating any legacy
/// copy previously saved directly in `secure_storage` (`localStorage` / keyring).
pub async fn get_blob(key: &str) -> Option<String> {
    #[cfg(feature = "native")]
    {
        let key_owned = key.to_string();
        tokio::task::spawn_blocking(move || {
            if let Some(raw_enc) = blob_backend::read_raw_sync(&key_owned) {
                match get_existing_blob_master_key() {
                    Ok(Some(master_key)) => {
                        match nostrblue_protocol::local_blob::open_local_blob(
                            &master_key,
                            &key_owned,
                            &raw_enc,
                        ) {
                            Ok(plain) => return Some(plain),
                            Err(e) => {
                                log::warn!("Failed to decrypt local vault blob `{key_owned}`: {e}");
                            }
                        }
                    }
                    Ok(None) => {
                        log::warn!(
                            "Vault blob `{key_owned}` exists on disk but blob master key is absent"
                        );
                    }
                    Err(e) => {
                        log::warn!("Cannot decrypt local vault blob `{key_owned}`: {e}");
                    }
                }
            }
            if let Some(legacy) = get_secret(&key_owned)
                && !legacy.is_empty()
            {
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
                return Some(legacy);
            }
            None
        })
        .await
        .ok()
        .flatten()
    }
    #[cfg(not(feature = "native"))]
    {
        if let Some(raw_enc) = blob_backend::read_raw(key).await {
            match get_existing_blob_master_key() {
                Ok(Some(master_key)) => {
                    match nostrblue_protocol::local_blob::open_local_blob(
                        &master_key,
                        key,
                        &raw_enc,
                    ) {
                        Ok(plain) => return Some(plain),
                        Err(e) => {
                            log::warn!("Failed to decrypt local vault blob `{key}`: {e}");
                        }
                    }
                }
                Ok(None) => {
                    log::warn!("Vault blob `{key}` exists on disk but blob master key is absent");
                }
                Err(e) => {
                    log::warn!("Cannot decrypt local vault blob `{key}`: {e}");
                }
            }
        }
        // One-time transparent migration from legacy `get_secret(key)`.
        if let Some(legacy) = get_secret(key)
            && !legacy.is_empty()
        {
            if set_blob(key, &legacy).await.is_ok() {
                let _ = delete_secret(key);
            }
            return Some(legacy);
        }
        None
    }
}

/// Encrypt and persist a large blob under `key`.
pub async fn set_blob(key: &str, plaintext: &str) -> Result<(), String> {
    #[cfg(feature = "native")]
    {
        let key_owned = key.to_string();
        let plaintext_owned = plaintext.to_string();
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
    #[cfg(not(feature = "native"))]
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
    #[cfg(not(feature = "native"))]
    {
        let _ = delete_secret(key);
        blob_backend::delete_raw(key).await
    }
}

#[cfg(feature = "web")]
mod blob_backend {
    use crate::indexeddb::IdbKvDb;

    const DB_NAME: &str = "nostrblue_mls_vault";
    const DB_VERSION: u32 = 1;
    const STORE_NAME: &str = "blobs";

    async fn open_db() -> Result<IdbKvDb, String> {
        IdbKvDb::open(DB_NAME, DB_VERSION, &[STORE_NAME], &[]).await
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

    fn blob_path(key: &str) -> PathBuf {
        // Safe deterministic filename without leaking key characters or path separators.
        let safe_name: String = key
            .bytes()
            .map(|b| match b {
                b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' => b as char,
                _ => '_',
            })
            .collect();
        crate::storage::data_dir()
            .join("mls_vault")
            .join(format!("{safe_name}.enc"))
    }

    pub fn read_raw_sync(key: &str) -> Option<String> {
        let path = blob_path(key);
        std::fs::read_to_string(path).ok()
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
        let path = blob_path(key);
        match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("Failed to delete encrypted vault blob: {e}")),
        }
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
    use std::collections::BTreeMap;
    use std::sync::{Mutex, OnceLock};

    const SERVICE_NAME: &str = "nostr.blue";
    const VAULT_ENTRY: &str = "vault-v1";
    const FALLBACK_FILE: &str = "vault.secure";
    const KEYRING_MARKER_FILE: &str = "vault.keyring_active";

    static VAULT_CACHE: OnceLock<Mutex<Option<BTreeMap<String, String>>>> = OnceLock::new();

    fn cache() -> &'static Mutex<Option<BTreeMap<String, String>>> {
        VAULT_CACHE.get_or_init(|| Mutex::new(None))
    }

    fn keyring_entry() -> Result<keyring::Entry, String> {
        keyring::Entry::new(SERVICE_NAME, VAULT_ENTRY)
            .map_err(|e| format!("keyring init error: {e}"))
    }

    fn fallback_path() -> std::path::PathBuf {
        crate::storage::data_dir().join(FALLBACK_FILE)
    }

    fn keyring_marker_path() -> std::path::PathBuf {
        crate::storage::data_dir().join(KEYRING_MARKER_FILE)
    }

    /// Result of probing the underlying storage backends.
    enum LoadedVault {
        /// Confirmed vault contents (may be cached in `VAULT_CACHE`).
        Confirmed(BTreeMap<String, String>),
        /// Headless environment with no secret service (`NoStorageAccess`) and
        /// no fallback file or prior keyring marker: empty for now, must NOT
        /// be cached as a confirmed empty vault in case a keyring becomes
        /// available later.
        HeadlessUnseeded,
    }

    fn load_vault_from_backend() -> Result<LoadedVault, String> {
        let mut keyring_error: Option<keyring::Error> = None;
        if let Ok(entry) = keyring_entry() {
            match entry.get_password() {
                Ok(json) => {
                    let map = serde_json::from_str::<BTreeMap<String, String>>(&json)
                        .map_err(|e| format!("corrupt OS keyring vault JSON: {e}"))?;
                    return Ok(LoadedVault::Confirmed(map));
                }
                Err(keyring::Error::NoEntry) => {
                    // Check if fallback file has entries from a prior headless run.
                }
                Err(e) => {
                    log::warn!("OS keyring read error ({e}); checking 0600 fallback file");
                    keyring_error = Some(e);
                }
            }
        }
        let path = fallback_path();
        match std::fs::read_to_string(&path) {
            Ok(json) => serde_json::from_str::<BTreeMap<String, String>>(&json)
                .map(LoadedVault::Confirmed)
                .map_err(|e| format!("corrupt fallback vault file: {e}")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Some(kr_err) = keyring_error {
                    let prior_keyring_vault = keyring_marker_path().exists();
                    let is_headless_no_service =
                        matches!(kr_err, keyring::Error::NoStorageAccess(_));
                    if prior_keyring_vault || !is_headless_no_service {
                        return Err(format!(
                            "OS keyring unavailable ({kr_err}); refusing to treat vault as empty"
                        ));
                    }
                    return Ok(LoadedVault::HeadlessUnseeded);
                }
                Ok(LoadedVault::Confirmed(BTreeMap::new()))
            }
            Err(e) => Err(format!("failed to read fallback vault file: {e}")),
        }
    }

    fn persist_vault(map: &BTreeMap<String, String>) -> Result<(), String> {
        let json = serde_json::to_string(map)
            .map_err(|e| format!("Failed to serialize secure vault: {e}"))?;

        if let Ok(entry) = keyring_entry() {
            let res = if map.is_empty() {
                match entry.delete_credential() {
                    Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                    Err(e) => Err(e),
                }
            } else {
                entry.set_password(&json)
            };
            if res.is_ok() {
                // Record that secrets live in the OS keyring so a future
                // transient D-Bus/keyring failure always fails closed.
                let marker = keyring_marker_path();
                if map.is_empty() {
                    let _ = std::fs::remove_file(&marker);
                } else {
                    if let Some(parent) = marker.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    let _ = crate::storage::write_private_file(&marker, b"1");
                }
                // Remove any fallback file once persisted in the OS keyring.
                let _ = std::fs::remove_file(fallback_path());
                return Ok(());
            } else if let Err(e) = res {
                log::warn!(
                    "OS keyring write failed ({e}); falling back to owner-only 0600 vault file"
                );
            }
        }

        let path = fallback_path();
        if map.is_empty() {
            let _ = std::fs::remove_file(&path);
            return Ok(());
        }
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        crate::storage::write_private_file(&path, json.as_bytes())
            .map_err(|e| format!("Failed to write secure vault file: {e}"))
    }

    fn with_vault<R>(
        mutate: bool,
        f: impl FnOnce(&mut BTreeMap<String, String>) -> Result<R, String>,
    ) -> Result<R, String> {
        let mut guard = cache().lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            match load_vault_from_backend()? {
                LoadedVault::Confirmed(map) => {
                    *guard = Some(map);
                }
                LoadedVault::HeadlessUnseeded => {
                    if !mutate {
                        let mut ephemeral = BTreeMap::new();
                        return f(&mut ephemeral);
                    }
                    let mut map = BTreeMap::new();
                    let res = f(&mut map)?;
                    *guard = Some(map);
                    return Ok(res);
                }
            }
        }
        let map = guard.as_mut().expect("vault initialized above");
        f(map)
    }

    pub fn lookup_secret(key: &str) -> super::SecretLookup {
        match with_vault(false, |map| Ok(map.get(key).cloned())) {
            Ok(Some(v)) => super::SecretLookup::Found(v),
            Ok(None) => super::SecretLookup::NotFound,
            Err(e) => super::SecretLookup::Error(e),
        }
    }

    pub fn set_secret(key: &str, value: &str) -> Result<(), String> {
        with_vault(true, |map| {
            // Persist BEFORE mutating in-memory VAULT_CACHE so failed disk/keyring
            // writes never leave RAM diverged from durable storage.
            let mut next = map.clone();
            next.insert(key.to_string(), value.to_string());
            persist_vault(&next)?;
            *map = next;
            Ok(())
        })
    }

    pub fn delete_secret(key: &str) -> Result<(), String> {
        with_vault(true, |map| {
            if !map.contains_key(key) {
                return Ok(());
            }
            let mut next = map.clone();
            next.remove(key);
            persist_vault(&next)?;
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

#[cfg(feature = "web")]
mod backend {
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
