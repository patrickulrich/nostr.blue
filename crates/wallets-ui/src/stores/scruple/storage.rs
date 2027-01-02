//! Cross-platform encrypted blob persistence adapter for Scruple (`XSL`).
//!
//! - **Native (`feature = "scruple_native"`)**: crash-safe `.enc.tmp` (`0o600` + `sync_all`) ->
//!   atomic `.enc.bak.tmp` -> `.enc.bak` rotation -> `rename(.enc.tmp, .enc)` + parent dir `fsync`,
//!   guarded by an exclusive OS lockfile (`std::fs::File::try_lock()`).
//! - **Web WASM (`target_arch = "wasm32"`)**: encrypted vault I/O runs inside `/scruple-worker.js`
//!   against IndexedDB `nostrblue_scruple_v1` / `"vault"`; this module keeps lightweight
//!   `purge_account_blobs` (directly deleting IDB keys without spawning the worker),
//!   `clear_scruple_auxiliary_storage_keys`, and `request_web_persistent_storage`.

/// Sanitize a vault blob key to safe ASCII identifier characters.
#[cfg(any(feature = "scruple_native", target_arch = "wasm32"))]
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
        format!(
            "{}{pk_lower}",
            crate::stores::onboarding::SCRUPLE_IMPORTED_COMPARTMENTS_STORAGE_PREFIX
        ),
        format!("scruple_terms_accepted/{pk_lower}"),
    ] {
        let _ = crate::platform::storage::delete(&key);
    }
    // Also remove all namespace-scoped SIP-0003 restore commit markers (`_sub*`, `_imp_*`).
    let _ = crate::platform::storage::delete_by_prefix(&format!(
        "nostr_blue_scruple_restore_commit_{pk_lower}_"
    ));
}

/// Load non-secret metadata for imported SIP-0003 `xslsubA...` compartments belonging to `pubkey_hex`.
pub fn load_imported_compartments(
    pubkey_hex: &str,
) -> Vec<nostrblue_protocol::scruple_types::ScrupleCompartmentMeta> {
    let pk_lower = pubkey_hex.trim().to_ascii_lowercase();
    if pk_lower.is_empty() {
        return Vec::new();
    }
    let key = format!(
        "{}{pk_lower}",
        crate::stores::onboarding::SCRUPLE_IMPORTED_COMPARTMENTS_STORAGE_PREFIX
    );
    crate::platform::storage::get(&key).unwrap_or_default()
}

/// Persist non-secret metadata for imported SIP-0003 `xslsubA...` compartments belonging to `pubkey_hex`.
/// Raw `xslsubA...` tokens are NEVER stored here (they live strictly in `platform::secure_storage`).
pub fn save_imported_compartments(
    pubkey_hex: &str,
    items: &[nostrblue_protocol::scruple_types::ScrupleCompartmentMeta],
) {
    let pk_lower = pubkey_hex.trim().to_ascii_lowercase();
    if pk_lower.is_empty() {
        return;
    }
    let key = format!(
        "{}{pk_lower}",
        crate::stores::onboarding::SCRUPLE_IMPORTED_COMPARTMENTS_STORAGE_PREFIX
    );
    let _ = crate::platform::storage::set(&key, &items);
}

/// Delete all encrypted Scruple wallet blobs (root AND all SIP-0003 `_sub*` / `_imp_*`
/// compartments plus their `.bak` / `.staging` / `.rev` companions) and auxiliary storage keys
/// belonging to `pubkey_hex` (used when removing an account). Always `Send` on native platforms
/// so `lifecycle_wiring` can invoke it inside `Send` futures.
pub async fn purge_account_blobs(pubkey_hex: &str) {
    let pk = pubkey_hex.trim().to_ascii_lowercase();
    #[cfg(feature = "scruple_native")]
    {
        let _ = native_backend::purge_account_dir_blobs(&pk).await;
        for suffix in ["ecash", "onchain", "ecash_restore_stage", "onchain_restore_stage"] {
            let key = format!("scruple_{suffix}_{pk}");
            let _ = native_backend::delete_blob(&key).await;
        }
    }
    #[cfg(all(not(feature = "scruple_native"), target_arch = "wasm32"))]
    {
        if let Ok(db) = crate::platform::indexeddb::IdbKvDb::open(
            "nostrblue_scruple_v1",
            1,
            &["vault"],
            &[],
        )
        .await
        {
            if let Ok(all_keys) = db.get_all_keys("vault").await {
                for key in all_keys {
                    if nostrblue_protocol::scruple_types::matches_scruple_account_blob_key(
                        &key, &pk,
                    ) {
                        let _ = db.delete("vault", &key).await;
                    }
                }
            }
            for suffix in ["ecash", "onchain", "ecash_restore_stage", "onchain_restore_stage"] {
                let key = sanitize_blob_key(&format!("scruple_{suffix}_{pk}"));
                let _ = db.delete("vault", &format!("{key}__bak")).await;
                let _ = db.delete("vault", &format!("{key}__rev")).await;
                let _ = db.delete("vault", &key).await;
            }
        }
    }
    clear_scruple_auxiliary_storage_keys(&pk);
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

#[cfg(feature = "scruple_native")]
pub use native_impl::{try_acquire_vault_lock, PlatformScrupleStorage, VaultLockHandle};

#[cfg(feature = "scruple_native")]
mod native_impl {
    use std::collections::BTreeSet;

    use async_trait::async_trait;
    use nostrblue_protocol::scruple_types::{
        infer_storage_namespace_from_live_key, infer_storage_namespace_from_stage_key,
        scruple_restore_commit_marker_key, scruple_vault_keys, validate_restore_commit_marker,
        ScrupleRestoreCommitMarker,
    };
    use nostrblue_scruple::{ScrupleError, ScrupleResult, ScrupleStorage};

    use super::{native_backend, sanitize_blob_key};

    /// Platform-dispatched native `ScrupleStorage` implementation.
    #[derive(Debug, Clone, Default)]
    pub struct PlatformScrupleStorage;

    /// Held exclusively by an active native `ScrupleEngineHost` to prevent two
    /// Desktop instances from corrupting the same account's encrypted vault files concurrently.
    pub struct VaultLockHandle {
        _file: std::fs::File,
    }

    /// Acquire a non-blocking exclusive OS lockfile for `pubkey_hex` on native builds.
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

    #[async_trait(?Send)]
    impl ScrupleStorage for PlatformScrupleStorage {
        async fn load_blob(&self, key: &str) -> ScrupleResult<Option<Vec<u8>>> {
            native_backend::load_blob(&sanitize_blob_key(key)).await
        }

        async fn load_backup_blob(&self, key: &str) -> ScrupleResult<Option<Vec<u8>>> {
            native_backend::load_backup_blob(&sanitize_blob_key(key)).await
        }

        async fn save_blob(&self, key: &str, data: &[u8]) -> ScrupleResult<()> {
            native_backend::save_blob(&sanitize_blob_key(key), data).await
        }

        async fn repair_primary_blob(&self, key: &str, data: &[u8]) -> ScrupleResult<()> {
            native_backend::repair_primary_blob(&sanitize_blob_key(key), data).await
        }

        async fn delete_blob(&self, key: &str) -> ScrupleResult<()> {
            native_backend::delete_blob(&sanitize_blob_key(key)).await
        }

        async fn promote_staged_vault_blobs(
            &self,
            owner_pubkey: &str,
            ecash_live_key: &str,
            ecash_stage_key: &str,
            onchain_live_key: &str,
            onchain_stage_key: &str,
        ) -> ScrupleResult<()> {
            let pk = owner_pubkey.trim().to_ascii_lowercase();
            let ns_opt = infer_storage_namespace_from_live_key(&pk, ecash_live_key)
                .map_err(|e| ScrupleError::Storage(e.to_string()))?;
            let expected = scruple_vault_keys(&pk, ns_opt.as_deref())
                .map_err(|e| ScrupleError::Storage(e.to_string()))?;
            if ecash_live_key != expected.ecash_key
                || ecash_stage_key != expected.ecash_stage_key
                || onchain_live_key != expected.l1_key
                || onchain_stage_key != expected.l1_stage_key
            {
                return Err(ScrupleError::Storage(
                    "Refusing staged restore promotion: vault key namespace mismatch".into(),
                ));
            }

            let ecash_bytes = native_backend::load_blob(&sanitize_blob_key(ecash_stage_key))
                .await?
                .ok_or_else(|| ScrupleError::Storage("Staged eCash restore blob missing".into()))?;
            let onchain_bytes = native_backend::load_blob(&sanitize_blob_key(onchain_stage_key))
                .await?
                .ok_or_else(|| ScrupleError::Storage("Staged L1 restore blob missing".into()))?;

            let marker_key = scruple_restore_commit_marker_key(&pk, ns_opt.as_deref())
                .map_err(|e| ScrupleError::Storage(e.to_string()))?;
            let marker = ScrupleRestoreCommitMarker {
                storage_namespace: expected.storage_namespace,
                ecash_key: expected.ecash_key,
                l1_key: expected.l1_key,
                ecash_stage_key: Some(expected.ecash_stage_key),
                l1_stage_key: Some(expected.l1_stage_key),
            };
            let _ = crate::platform::storage::set(&marker_key, &marker);

            native_backend::save_blob(&sanitize_blob_key(ecash_live_key), &ecash_bytes).await?;
            native_backend::save_blob(&sanitize_blob_key(onchain_live_key), &onchain_bytes).await?;

            self.cleanup_staged_restore_blobs(&pk, ecash_stage_key, onchain_stage_key)
                .await;
            Ok(())
        }

        async fn cleanup_staged_restore_blobs(
            &self,
            owner_pubkey: &str,
            ecash_stage_key: &str,
            onchain_stage_key: &str,
        ) {
            let pk = owner_pubkey.trim().to_ascii_lowercase();
            let _ = native_backend::delete_blob(&sanitize_blob_key(ecash_stage_key)).await;
            let _ = native_backend::delete_blob(&sanitize_blob_key(onchain_stage_key)).await;
            let ns_opt = infer_storage_namespace_from_stage_key(&pk, ecash_stage_key)
                .or_else(|_| infer_storage_namespace_from_stage_key(&pk, onchain_stage_key));
            if let Ok(ns) = ns_opt
                && let Ok(marker_key) = scruple_restore_commit_marker_key(&pk, ns.as_deref())
            {
                let _ = crate::platform::storage::delete(&marker_key);
            }
        }

        async fn reconcile_orphaned_restore_staging(&self, owner_pubkey: &str) {
            let pk = owner_pubkey.trim().to_ascii_lowercase();
            if pk.is_empty() {
                return;
            }
            let mut candidates: BTreeSet<Option<String>> = BTreeSet::new();
            candidates.insert(None);
            for ns in native_backend::discover_staged_namespaces(&pk).await {
                candidates.insert(ns);
            }

            for ns_opt in candidates {
                let Ok(keys) = scruple_vault_keys(&pk, ns_opt.as_deref()) else {
                    continue;
                };
                let Ok(marker_key) = scruple_restore_commit_marker_key(&pk, ns_opt.as_deref())
                else {
                    continue;
                };
                let raw_marker: Option<serde_json::Value> =
                    crate::platform::storage::get(&marker_key).ok();
                match raw_marker {
                    Some(serde_json::Value::Object(map)) => {
                        match serde_json::from_value::<ScrupleRestoreCommitMarker>(
                            serde_json::Value::Object(map),
                        ) {
                            Ok(marker) => {
                                match validate_restore_commit_marker(
                                    &pk,
                                    ns_opt.as_deref(),
                                    &marker,
                                ) {
                                    Ok(verified) => {
                                        if let Err(e) = self
                                            .promote_staged_vault_blobs(
                                                &pk,
                                                &verified.ecash_key,
                                                &verified.ecash_stage_key,
                                                &verified.l1_key,
                                                &verified.l1_stage_key,
                                            )
                                            .await
                                        {
                                            log::warn!(
                                                "Scruple startup restore-staging promotion skipped: {e}"
                                            );
                                            let _ = crate::platform::storage::delete(&marker_key);
                                        }
                                    }
                                    Err(e) => {
                                        log::warn!(
                                            "Refusing mismatched Scruple restore commit marker: {e}"
                                        );
                                        self.cleanup_staged_restore_blobs(
                                            &pk,
                                            &keys.ecash_stage_key,
                                            &keys.l1_stage_key,
                                        )
                                        .await;
                                    }
                                }
                            }
                            Err(e) => {
                                log::warn!("Ignoring corrupt Scruple restore commit marker: {e}");
                                self.cleanup_staged_restore_blobs(
                                    &pk,
                                    &keys.ecash_stage_key,
                                    &keys.l1_stage_key,
                                )
                                .await;
                            }
                        }
                    }
                    // Legacy pre-Wave-2.2 boolean commit marker (strictly root compartment only).
                    Some(serde_json::Value::Bool(true)) if ns_opt.is_none() => {
                        if let Err(e) = self
                            .promote_staged_vault_blobs(
                                &pk,
                                &keys.ecash_key,
                                &keys.ecash_stage_key,
                                &keys.l1_key,
                                &keys.l1_stage_key,
                            )
                            .await
                        {
                            log::warn!("Scruple startup legacy restore promotion skipped: {e}");
                            let _ = crate::platform::storage::delete(&marker_key);
                        }
                    }
                    _ => {
                        self.cleanup_staged_restore_blobs(
                            &pk,
                            &keys.ecash_stage_key,
                            &keys.l1_stage_key,
                        )
                        .await;
                    }
                }
            }
        }
    }
}

#[cfg(feature = "scruple_native")]
mod native_backend {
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

    fn strip_vault_file_suffix(fname: &str) -> Option<&str> {
        for ext in [".enc.bak.tmp", ".enc.tmp", ".enc.bak", ".enc"] {
            if let Some(stem) = fname.strip_suffix(ext) {
                return Some(stem);
            }
        }
        None
    }

    pub async fn discover_staged_namespaces(owner_pubkey: &str) -> Vec<Option<String>> {
        let pk = owner_pubkey.trim().to_ascii_lowercase();
        if pk.is_empty() {
            return Vec::new();
        }
        tokio::task::spawn_blocking(move || {
            let dir = crate::platform::storage::data_dir().join("scruple");
            let Ok(entries) = std::fs::read_dir(&dir) else {
                return Vec::new();
            };
            let mut found = Vec::new();
            for entry in entries.flatten() {
                let Some(fname) = entry.file_name().to_str().map(str::to_string) else {
                    continue;
                };
                let Some(stem) = strip_vault_file_suffix(&fname) else {
                    continue;
                };
                if let Ok(ns) =
                    nostrblue_protocol::scruple_types::infer_storage_namespace_from_stage_key(
                        &pk, stem,
                    )
                {
                    found.push(ns);
                }
            }
            found
        })
        .await
        .unwrap_or_default()
    }

    pub async fn purge_account_dir_blobs(owner_pubkey: &str) -> ScrupleResult<()> {
        let pk = owner_pubkey.trim().to_ascii_lowercase();
        if pk.is_empty() {
            return Ok(());
        }
        tokio::task::spawn_blocking(move || {
            let dir = crate::platform::storage::data_dir().join("scruple");
            let Ok(entries) = std::fs::read_dir(&dir) else {
                return Ok(());
            };
            for entry in entries.flatten() {
                let Some(fname) = entry.file_name().to_str().map(str::to_string) else {
                    continue;
                };
                let Some(stem) = strip_vault_file_suffix(&fname) else {
                    continue;
                };
                if nostrblue_protocol::scruple_types::matches_scruple_account_blob_key(stem, &pk) {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
            Ok(())
        })
        .await
        .map_err(|e| ScrupleError::Storage(format!("storage purge task failed: {e}")))?
    }
}
