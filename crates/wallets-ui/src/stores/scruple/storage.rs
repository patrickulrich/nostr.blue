//! Cross-platform encrypted blob persistence adapter for `nostrblue-scruple`.
//!
//! All payloads arriving here are already XChaCha20-Poly1305 AEAD-sealed by
//! `nostrblue_scruple::crypto_envelope`:
//! - **Web WASM**: `IdbKvDb` (`nostrblue_scruple_v1`, store `"vault"`) atomically writing
//!   `[(key, new_b64), (bak_key, prev_b64), (rev_key, new_rev)]` in one IndexedDB transaction,
//!   plus `BroadcastChannel` sync pings and `navigator.storage.persist()` guard.
//! - **Native (Desktop & FOSS Android)**: crash-safe `.enc.tmp` (`0o600` + `sync_all`) ->
//!   atomic `.enc.bak.tmp` -> `.enc.bak` rotation -> `rename(.enc.tmp, .enc)` + parent dir `fsync`,
//!   guarded by an exclusive OS lockfile (`std::fs::File::try_lock()`).

use async_trait::async_trait;
use nostrblue_scruple::{ScrupleResult, ScrupleStorage};

/// Platform-dispatched `ScrupleStorage` implementation.
#[derive(Debug, Clone, Default)]
pub struct PlatformScrupleStorage;

fn sanitize_blob_key(key: &str) -> String {
    key.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Single authoritative helper removing all Scruple auxiliary `platform::storage` keys for
/// `pubkey_hex`, shared by both `storage::purge_account_blobs` and `account_reset.rs`.
pub fn clear_scruple_auxiliary_storage_keys(pubkey_hex: &str) {
    let pk_lower = pubkey_hex.trim().to_ascii_lowercase();
    if pk_lower.is_empty() {
        return;
    }
    for key in [
        format!("nostr_blue_scruple_blocked_quotes_{pk_lower}"),
        format!("nostr_blue_scruple_paid_deposits_{pk_lower}"),
        format!("nostr_blue_unsent_scruple_tips_{pk_lower}"),
        format!("nostr_blue_scruple_tip_cursor_{pk_lower}"),
        format!("nostr_blue_scruple_verified_cms_{pk_lower}"),
        format!("nostr_blue_scruple_claimed_cms_{pk_lower}"),
        format!("nostr_blue_scruple_pending_tips_{pk_lower}"),
        format!("nostr_blue_scruple_restore_commit_{pk_lower}"),
        format!("scruple_terms_accepted/{pk_lower}"),
    ] {
        let _ = crate::platform::storage::delete(&key);
    }
}

/// Delete all encrypted Scruple wallet blobs and auxiliary storage keys belonging to `pubkey_hex`
/// (used when removing an account).
pub async fn purge_account_blobs(pubkey_hex: &str) {
    let pk = pubkey_hex.trim().to_ascii_lowercase();
    for suffix in ["ecash", "onchain", "ecash_restore_stage", "onchain_restore_stage"] {
        let key = format!("scruple_{suffix}_{pk}");
        let _ = backend::delete_blob(&key).await;
    }
    clear_scruple_auxiliary_storage_keys(&pk);
}

fn restore_commit_marker_key(pubkey_hex: &str) -> String {
    format!(
        "nostr_blue_scruple_restore_commit_{}",
        pubkey_hex.trim().to_ascii_lowercase()
    )
}

/// Atomically promote verified staged restore blobs into the live vault keys (`P1-6`):
/// 1. Reads both verified staged blobs from storage.
/// 2. Persists a crash-recovery commit marker.
/// 3. Saves staged blobs into live keys (automatically preserving pre-restore `.bak`!).
/// 4. Deletes staging blobs and commit marker last.
pub(crate) async fn promote_staged_vault_blobs(
    pubkey_hex: &str,
    ecash_live_key: &str,
    ecash_stage_key: &str,
    onchain_live_key: &str,
    onchain_stage_key: &str,
) -> Result<(), String> {
    let ecash_bytes = backend::load_blob(&sanitize_blob_key(ecash_stage_key))
        .await
        .map_err(|e| format!("Failed to load staged eCash vault: {e}"))?
        .ok_or_else(|| "Staged eCash restore blob missing".to_string())?;
    let onchain_bytes = backend::load_blob(&sanitize_blob_key(onchain_stage_key))
        .await
        .map_err(|e| format!("Failed to load staged L1 vault: {e}"))?
        .ok_or_else(|| "Staged L1 restore blob missing".to_string())?;

    let marker_key = restore_commit_marker_key(pubkey_hex);
    let _ = crate::platform::storage::set(&marker_key, &true);

    backend::save_blob(&sanitize_blob_key(ecash_live_key), &ecash_bytes)
        .await
        .map_err(|e| format!("Failed to commit restored eCash vault: {e}"))?;
    backend::save_blob(&sanitize_blob_key(onchain_live_key), &onchain_bytes)
        .await
        .map_err(|e| format!("Failed to commit restored L1 vault: {e}"))?;

    cleanup_staged_restore_blobs(pubkey_hex, ecash_stage_key, onchain_stage_key).await;
    Ok(())
}

/// Remove staging blobs and commit marker (never deletes live `.enc` or `.bak`).
pub(crate) async fn cleanup_staged_restore_blobs(
    pubkey_hex: &str,
    ecash_stage_key: &str,
    onchain_stage_key: &str,
) {
    let _ = backend::delete_blob(&sanitize_blob_key(ecash_stage_key)).await;
    let _ = backend::delete_blob(&sanitize_blob_key(onchain_stage_key)).await;
    let _ = crate::platform::storage::delete(&restore_commit_marker_key(pubkey_hex));
}

/// Startup reconciliation for any interrupted restore (`P1-6`):
/// - If a commit marker was written before a crash and staged blobs still exist, completes the
///   promotion cleanly while preserving `.bak`.
/// - Otherwise removes uncommitted staging blobs without ever touching live `.enc` or `.bak`.
pub(crate) async fn reconcile_orphaned_restore_staging(pubkey_hex: &str) {
    let pk = pubkey_hex.trim().to_ascii_lowercase();
    if pk.is_empty() {
        return;
    }
    let ecash_live = format!("scruple_ecash_{pk}");
    let ecash_stage = format!("scruple_ecash_restore_stage_{pk}");
    let onchain_live = format!("scruple_onchain_{pk}");
    let onchain_stage = format!("scruple_onchain_restore_stage_{pk}");

    let marker_key = restore_commit_marker_key(&pk);
    let committed: bool = crate::platform::storage::get(&marker_key).unwrap_or(false);
    if committed {
        if let Err(e) = promote_staged_vault_blobs(
            &pk,
            &ecash_live,
            &ecash_stage,
            &onchain_live,
            &onchain_stage,
        )
        .await
        {
            log::warn!("Scruple startup restore-staging promotion skipped: {e}");
            let _ = crate::platform::storage::delete(&marker_key);
        }
    } else {
        cleanup_staged_restore_blobs(&pk, &ecash_stage, &onchain_stage).await;
    }
}

/// Held exclusively by an active `ScrupleEnginePair` on native platforms to prevent two
/// Desktop instances from corrupting the same account's encrypted vault files concurrently.
#[cfg(feature = "native")]
pub struct VaultLockHandle {
    _file: std::fs::File,
}

#[cfg(not(feature = "native"))]
pub struct VaultLockHandle;

/// Acquire a non-blocking exclusive OS lockfile for `pubkey_hex` on native builds.
/// Returns a clear user-facing error if another instance already owns the lock.
#[cfg(feature = "native")]
pub fn try_acquire_vault_lock(pubkey_hex: &str) -> Result<VaultLockHandle, String> {
    use std::fs::OpenOptions;

    let safe = sanitize_blob_key(&pubkey_hex.trim().to_ascii_lowercase());
    let dir = crate::platform::storage::data_dir().join("scruple");
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("Failed to create Scruple vault directory: {e}"))?;
    let lock_path = dir.join(format!("{safe}.scruple.lock"));
    if let Ok(meta) = std::fs::symlink_metadata(&lock_path)
        && meta.file_type().is_symlink()
    {
        return Err(format!(
            "Refusing to open symlinked Scruple lockfile at {}",
            lock_path.display()
        ));
    }

    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts
        .open(&lock_path)
        .map_err(|e| format!("Failed to open Scruple lockfile: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
    }
    match file.try_lock() {
        Ok(()) => Ok(VaultLockHandle { _file: file }),
        Err(std::fs::TryLockError::WouldBlock) => Err(
            "Another nostr.blue instance currently holds the Scruple wallet lock for this account. Close the other window before making Scruple wallet changes."
                .to_string(),
        ),
        Err(std::fs::TryLockError::Error(e)) => {
            log::warn!("scruple storage: OS file lock unavailable ({e}); continuing with in-process lock");
            Ok(VaultLockHandle { _file: file })
        }
    }
}

#[cfg(not(feature = "native"))]
pub fn try_acquire_vault_lock(_pubkey_hex: &str) -> Result<VaultLockHandle, String> {
    Ok(VaultLockHandle)
}

/// Check whether another Web browser tab incremented the IndexedDB revision counter for
/// `pubkey_hex`'s eCash or L1 vault since this tab last loaded or saved it.
#[cfg(all(feature = "web", target_arch = "wasm32"))]
pub async fn has_external_vault_revision_bump(pubkey_hex: &str) -> bool {
    let pk = pubkey_hex.trim().to_ascii_lowercase();
    for suffix in ["ecash", "onchain"] {
        let key = sanitize_blob_key(&format!("scruple_{suffix}_{pk}"));
        if backend::is_revision_newer_than_local(&key).await {
            return true;
        }
    }
    false
}

#[cfg(not(all(feature = "web", target_arch = "wasm32")))]
pub async fn has_external_vault_revision_bump(_pubkey_hex: &str) -> bool {
    false
}

/// Request persistent browser storage (`navigator.storage.persist()`) on Web WASM so the OS /
/// ITP does not silently evict the encrypted Scruple vault. Returns `Some(true/false)` on Web,
/// or `None` when unsupported or on native platforms.
#[cfg(all(feature = "web", target_arch = "wasm32"))]
pub async fn request_web_persistent_storage() -> Option<bool> {
    use js_sys::{Function, Promise, Reflect};
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::JsFuture;

    let window = web_sys::window()?;
    let navigator = window.navigator();
    let storage = Reflect::get(navigator.as_ref(), &JsValue::from_str("storage")).ok()?;
    if storage.is_undefined() || storage.is_null() {
        return None;
    }
    let persist_fn = Reflect::get(&storage, &JsValue::from_str("persist"))
        .ok()?
        .dyn_into::<Function>()
        .ok()?;
    let promise = persist_fn
        .call0(&storage)
        .ok()?
        .dyn_into::<Promise>()
        .ok()?;
    JsFuture::from(promise).await.ok()?.as_bool()
}

#[cfg(not(all(feature = "web", target_arch = "wasm32")))]
pub async fn request_web_persistent_storage() -> Option<bool> {
    None
}

#[cfg(all(feature = "web", target_arch = "wasm32"))]
mod backend {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};

    use base64::engine::general_purpose::STANDARD as BASE64_STD;
    use base64::Engine;
    use nostrblue_scruple::{ScrupleError, ScrupleResult};

    use crate::platform::indexeddb::IdbKvDb;

    const DB_NAME: &str = "nostrblue_scruple_v1";
    const STORE_NAME: &str = "vault";
    const BROADCAST_CHANNEL_NAME: &str = "nostrblue_scruple_vault_sync_v1";

    static TAB_KNOWN_REVS: LazyLock<Mutex<HashMap<String, u64>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));

    fn bak_key(key: &str) -> String {
        format!("{key}__bak")
    }

    fn rev_key(key: &str) -> String {
        format!("{key}__rev")
    }

    async fn open_db() -> ScrupleResult<IdbKvDb> {
        IdbKvDb::open(DB_NAME, 1, &[STORE_NAME], &[])
            .await
            .map_err(ScrupleError::Storage)
    }

    fn record_local_rev(key: &str, rev: u64) {
        TAB_KNOWN_REVS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.to_string(), rev);
    }

    fn broadcast_vault_ping(key: &str, rev: u64) {
        use js_sys::{Array, Function, Reflect};
        use wasm_bindgen::{JsCast, JsValue};

        let Some(window) = web_sys::window() else {
            return;
        };
        let Ok(ctor) = Reflect::get(window.as_ref(), &JsValue::from_str("BroadcastChannel")) else {
            return;
        };
        let Ok(ctor_fn) = ctor.dyn_into::<Function>() else {
            return;
        };
        let args = Array::of1(&JsValue::from_str(BROADCAST_CHANNEL_NAME));
        let Ok(channel) = Reflect::construct(&ctor_fn, &args) else {
            return;
        };
        if let Ok(post_fn) = Reflect::get(&channel, &JsValue::from_str("postMessage"))
            .and_then(|v| v.dyn_into::<Function>().map_err(|_| JsValue::NULL))
        {
            let msg = format!("{key}:{rev}");
            let _ = post_fn.call1(&channel, &JsValue::from_str(&msg));
        }
        if let Ok(close_fn) = Reflect::get(&channel, &JsValue::from_str("close"))
            .and_then(|v| v.dyn_into::<Function>().map_err(|_| JsValue::NULL))
        {
            let _ = close_fn.call0(&channel);
        }
    }

    pub async fn is_revision_newer_than_local(key: &str) -> bool {
        let Ok(db) = open_db().await else {
            return false;
        };
        let rk = rev_key(key);
        let stored_rev = db
            .get(STORE_NAME, &rk)
            .await
            .ok()
            .flatten()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let local_rev = TAB_KNOWN_REVS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .copied()
            .unwrap_or(0);
        stored_rev > local_rev
    }

    pub async fn load_blob(key: &str) -> ScrupleResult<Option<Vec<u8>>> {
        let db = open_db().await?;
        let rk = rev_key(key);
        if let Ok(Some(rev_str)) = db.get(STORE_NAME, &rk).await
            && let Ok(rev) = rev_str.parse::<u64>()
        {
            record_local_rev(key, rev);
        }
        let Some(b64) = db.get(STORE_NAME, key).await.map_err(ScrupleError::Storage)? else {
            return Ok(None);
        };
        let bytes = BASE64_STD
            .decode(b64.as_bytes())
            .map_err(|e| ScrupleError::Storage(format!("invalid base64 vault blob: {e}")))?;
        Ok(Some(bytes))
    }

    pub async fn load_backup_blob(key: &str) -> ScrupleResult<Option<Vec<u8>>> {
        let db = open_db().await?;
        let bk = bak_key(key);
        let Some(b64) = db.get(STORE_NAME, &bk).await.map_err(ScrupleError::Storage)? else {
            return Ok(None);
        };
        let bytes = BASE64_STD
            .decode(b64.as_bytes())
            .map_err(|e| ScrupleError::Storage(format!("invalid base64 backup vault blob: {e}")))?;
        Ok(Some(bytes))
    }

    pub async fn save_blob(key: &str, data: &[u8]) -> ScrupleResult<()> {
        let db = open_db().await?;
        let bk = bak_key(key);
        let rk = rev_key(key);
        let prev_b64 = db.get(STORE_NAME, key).await.ok().flatten();
        let prev_rev = db
            .get(STORE_NAME, &rk)
            .await
            .ok()
            .flatten()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let next_rev = prev_rev.saturating_add(1);
        let next_rev_str = next_rev.to_string();
        let new_b64 = BASE64_STD.encode(data);

        if let Some(ref prev) = prev_b64 {
            db.put_many(
                STORE_NAME,
                &[
                    (key, new_b64.as_str()),
                    (bk.as_str(), prev.as_str()),
                    (rk.as_str(), next_rev_str.as_str()),
                ],
            )
            .await
            .map_err(ScrupleError::Storage)?;
        } else {
            db.put_many(
                STORE_NAME,
                &[(key, new_b64.as_str()), (rk.as_str(), next_rev_str.as_str())],
            )
            .await
            .map_err(ScrupleError::Storage)?;
        }
        record_local_rev(key, next_rev);
        broadcast_vault_ping(key, next_rev);
        Ok(())
    }

    pub async fn repair_primary_blob(key: &str, data: &[u8]) -> ScrupleResult<()> {
        let db = open_db().await?;
        let rk = rev_key(key);
        let prev_rev = db
            .get(STORE_NAME, &rk)
            .await
            .ok()
            .flatten()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let next_rev = prev_rev.saturating_add(1);
        let next_rev_str = next_rev.to_string();
        let new_b64 = BASE64_STD.encode(data);
        db.put_many(
            STORE_NAME,
            &[(key, new_b64.as_str()), (rk.as_str(), next_rev_str.as_str())],
        )
        .await
        .map_err(ScrupleError::Storage)?;
        record_local_rev(key, next_rev);
        Ok(())
    }

    pub async fn delete_blob(key: &str) -> ScrupleResult<()> {
        let db = open_db().await?;
        let _ = db.delete(STORE_NAME, &bak_key(key)).await;
        let _ = db.delete(STORE_NAME, &rev_key(key)).await;
        TAB_KNOWN_REVS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key);
        db.delete(STORE_NAME, key)
            .await
            .map_err(ScrupleError::Storage)
    }
}

#[cfg(feature = "native")]
mod backend {
    use std::io::Write;
    use std::path::{Path, PathBuf};

    use nostrblue_scruple::{ScrupleError, ScrupleResult};

    use super::sanitize_blob_key;

    fn blob_paths(key: &str) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
        let dir = crate::platform::storage::data_dir().join("scruple");
        let safe = sanitize_blob_key(key);
        let main = dir.join(format!("{safe}.enc"));
        let tmp = dir.join(format!("{safe}.enc.tmp"));
        let bak = dir.join(format!("{safe}.enc.bak"));
        let bak_tmp = dir.join(format!("{safe}.enc.bak.tmp"));
        (main, tmp, bak, bak_tmp)
    }

    fn write_synced_file(path: &Path, data: &[u8]) -> ScrupleResult<()> {
        if let Ok(meta) = std::fs::symlink_metadata(path)
            && meta.file_type().is_symlink()
        {
            return Err(ScrupleError::Storage(format!(
                "refusing to write symlinked vault file {}",
                path.display()
            )));
        }
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(path)
            .map_err(|e| ScrupleError::Storage(format!("open {}: {e}", path.display())))?;
        file.write_all(data)
            .map_err(|e| ScrupleError::Storage(format!("write {}: {e}", path.display())))?;
        file.sync_all()
            .map_err(|e| ScrupleError::Storage(format!("fsync {}: {e}", path.display())))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    fn fsync_parent_dir(path: &Path) {
        #[cfg(unix)]
        if let Some(parent) = path.parent()
            && let Ok(dir) = std::fs::File::open(parent)
        {
            let _ = dir.sync_all();
        }
        #[cfg(not(unix))]
        let _ = path;
    }

    pub async fn load_blob(key: &str) -> ScrupleResult<Option<Vec<u8>>> {
        let key = key.to_string();
        tokio::task::spawn_blocking(move || {
            let (main, _, _, _) = blob_paths(&key);
            if !main.exists() {
                return Ok(None);
            }
            let bytes = std::fs::read(&main)
                .map_err(|e| ScrupleError::Storage(format!("read {}: {e}", main.display())))?;
            if bytes.is_empty() {
                Ok(None)
            } else {
                Ok(Some(bytes))
            }
        })
        .await
        .map_err(|e| ScrupleError::Storage(format!("storage load task failed: {e}")))?
    }

    pub async fn load_backup_blob(key: &str) -> ScrupleResult<Option<Vec<u8>>> {
        let key = key.to_string();
        tokio::task::spawn_blocking(move || {
            let (_, _, bak, _) = blob_paths(&key);
            if !bak.exists() {
                return Ok(None);
            }
            let bytes = std::fs::read(&bak)
                .map_err(|e| ScrupleError::Storage(format!("read backup {}: {e}", bak.display())))?;
            if bytes.is_empty() {
                Ok(None)
            } else {
                Ok(Some(bytes))
            }
        })
        .await
        .map_err(|e| ScrupleError::Storage(format!("storage backup load task failed: {e}")))?
    }

    pub async fn save_blob(key: &str, data: &[u8]) -> ScrupleResult<()> {
        let key = key.to_string();
        let data = data.to_vec();
        tokio::task::spawn_blocking(move || {
            let (main, tmp, bak, bak_tmp) = blob_paths(&key);
            if let Some(parent) = main.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| ScrupleError::Storage(format!("create scruple dir: {e}")))?;
            }
            write_synced_file(&tmp, &data)?;

            // Rotate existing valid primary blob into `.bak` atomically via `.bak.tmp` + fsync + rename
            // (never non-atomic `fs::copy`, which can corrupt `.bak` on power loss).
            if main.exists()
                && let Ok(prev_bytes) = std::fs::read(&main)
                && prev_bytes.len() >= 4
                && (&prev_bytes[..4] == b"NBS1" || &prev_bytes[..4] == b"NBS2")
                && write_synced_file(&bak_tmp, &prev_bytes).is_ok()
            {
                let _ = std::fs::rename(&bak_tmp, &bak);
                fsync_parent_dir(&bak);
            }

            std::fs::rename(&tmp, &main)
                .map_err(|e| ScrupleError::Storage(format!("atomic rename vault: {e}")))?;
            fsync_parent_dir(&main);
            Ok(())
        })
        .await
        .map_err(|e| ScrupleError::Storage(format!("storage save task failed: {e}")))?
    }

    pub async fn repair_primary_blob(key: &str, data: &[u8]) -> ScrupleResult<()> {
        let key = key.to_string();
        let data = data.to_vec();
        tokio::task::spawn_blocking(move || {
            let (main, tmp, _, _) = blob_paths(&key);
            if let Some(parent) = main.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| ScrupleError::Storage(format!("create scruple dir: {e}")))?;
            }
            write_synced_file(&tmp, &data)?;
            std::fs::rename(&tmp, &main)
                .map_err(|e| ScrupleError::Storage(format!("atomic repair vault: {e}")))?;
            fsync_parent_dir(&main);
            Ok(())
        })
        .await
        .map_err(|e| ScrupleError::Storage(format!("storage repair task failed: {e}")))?
    }

    pub async fn delete_blob(key: &str) -> ScrupleResult<()> {
        let key = key.to_string();
        tokio::task::spawn_blocking(move || {
            let (main, tmp, bak, bak_tmp) = blob_paths(&key);
            for path in [main, tmp, bak, bak_tmp] {
                if path.exists() {
                    let _ = std::fs::remove_file(path);
                }
            }
            Ok(())
        })
        .await
        .map_err(|e| ScrupleError::Storage(format!("storage delete task failed: {e}")))?
    }
}

#[cfg(all(not(feature = "native"), not(target_arch = "wasm32")))]
mod backend {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};

    use nostrblue_scruple::ScrupleResult;

    static MEM_VAULT: LazyLock<Mutex<HashMap<String, Vec<u8>>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    static MEM_BAK: LazyLock<Mutex<HashMap<String, Vec<u8>>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));

    pub async fn load_blob(key: &str) -> ScrupleResult<Option<Vec<u8>>> {
        Ok(MEM_VAULT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .cloned())
    }

    pub async fn load_backup_blob(key: &str) -> ScrupleResult<Option<Vec<u8>>> {
        Ok(MEM_BAK
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .cloned())
    }

    pub async fn save_blob(key: &str, data: &[u8]) -> ScrupleResult<()> {
        let mut prim = MEM_VAULT.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(prev) = prim.get(key).cloned() {
            MEM_BAK
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(key.to_string(), prev);
        }
        prim.insert(key.to_string(), data.to_vec());
        Ok(())
    }

    pub async fn repair_primary_blob(key: &str, data: &[u8]) -> ScrupleResult<()> {
        MEM_VAULT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.to_string(), data.to_vec());
        Ok(())
    }

    pub async fn delete_blob(key: &str) -> ScrupleResult<()> {
        MEM_VAULT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key);
        MEM_BAK
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key);
        Ok(())
    }
}

#[async_trait(?Send)]
impl ScrupleStorage for PlatformScrupleStorage {
    async fn load_blob(&self, key: &str) -> ScrupleResult<Option<Vec<u8>>> {
        backend::load_blob(&sanitize_blob_key(key)).await
    }

    async fn load_backup_blob(&self, key: &str) -> ScrupleResult<Option<Vec<u8>>> {
        backend::load_backup_blob(&sanitize_blob_key(key)).await
    }

    async fn save_blob(&self, key: &str, data: &[u8]) -> ScrupleResult<()> {
        backend::save_blob(&sanitize_blob_key(key), data).await
    }

    async fn repair_primary_blob(&self, key: &str, data: &[u8]) -> ScrupleResult<()> {
        backend::repair_primary_blob(&sanitize_blob_key(key), data).await
    }

    async fn delete_blob(&self, key: &str) -> ScrupleResult<()> {
        backend::delete_blob(&sanitize_blob_key(key)).await
    }
}
