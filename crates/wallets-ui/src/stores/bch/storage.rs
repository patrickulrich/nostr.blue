//! Cross-platform encrypted blob persistence & clock adapters for Bitcoin Cash (`/bchwallet`).
//!
//! All payloads arriving here are already ChaCha20-Poly1305 AEAD-sealed (`NBB1`):
//! - **Web WASM**: IndexedDB (`nostrblue_bch_v1`, store `"vault"`) inside `/bch-worker.js`.
//! - **Native (Desktop & FOSS Android)**: atomic `.enc.tmp` -> `.enc` + `.bak` files inside
//!   `platform::storage::data_dir().join("bch")` (`0o600` on Unix) via `spawn_blocking`.

#[cfg(not(feature = "bch_native"))]
use nostrblue_protocol::bch_types::BchWorkerRequest;

pub(crate) fn sanitize_blob_key(key: &str) -> String {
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

/// Legacy pubkey-only storage key (pre-seed-fingerprint schema).
pub fn legacy_bch_wallet_storage_key(pubkey_hex: &str) -> String {
    let pk = pubkey_hex.trim().to_ascii_lowercase();
    format!("bch_wallet_{pk}")
}

/// Seed-fingerprint-scoped storage key so Funding Key upgrades (12w -> 24w)
/// or rotations never collide with or brick decryption of a prior seed's NBB1 blob.
pub fn bch_wallet_storage_key(pubkey_hex: &str, seed_fp_hex: &str) -> String {
    let pk = pubkey_hex.trim().to_ascii_lowercase();
    format!("bch_wallet_{pk}_{seed_fp_hex}")
}

/// Delete all encrypted BCH wallet blobs belonging to `pubkey_hex` (both legacy and
/// seed-fingerprinted blobs, called on account deletion).
pub async fn purge_account_blobs(pubkey_hex: &str) {
    let base = sanitize_blob_key(&legacy_bch_wallet_storage_key(pubkey_hex));
    #[cfg(feature = "bch_native")]
    {
        let _ = native_impl::delete_account_blobs_native(&base).await;
    }
    #[cfg(not(feature = "bch_native"))]
    {
        let _ = super::engine_client::call_bch_engine(BchWorkerRequest::PurgeAccountBlobs {
            base_prefix: base,
        })
        .await;
    }
}

#[cfg(feature = "bch_native")]
pub use native_impl::{
    delete_account_blobs_native, NativeFileHeaderStorage, PlatformBchClock, PlatformBchStorage,
};

#[cfg(feature = "bch_native")]
mod native_impl {
    use std::io::Write;
    use std::path::PathBuf;

    use async_trait::async_trait;
    use nostrblue_bch::{BchClock, BchError, BchHeaderStorage, BchResult, BchStorage};

    use super::sanitize_blob_key;

    /// Platform-dispatched `BchStorage` implementation for native Desktop & FOSS Android.
    #[derive(Debug, Clone, Default)]
    pub struct PlatformBchStorage;

    /// Platform-dispatched `BchClock` backed by `platform::timestamp::now_secs()`.
    #[derive(Debug, Clone, Default)]
    pub struct PlatformBchClock;

    impl BchClock for PlatformBchClock {
        fn now_secs(&self) -> u64 {
            crate::platform::timestamp::now_secs()
        }
    }

    fn blob_paths(key: &str) -> (PathBuf, PathBuf, PathBuf) {
        let dir = crate::platform::storage::data_dir().join("bch");
        let safe = sanitize_blob_key(key);
        let main = dir.join(format!("{safe}.enc"));
        let tmp = dir.join(format!("{safe}.enc.tmp"));
        let bak = dir.join(format!("{safe}.enc.bak"));
        (main, tmp, bak)
    }

    pub async fn delete_account_blobs_native(base_prefix: &str) -> BchResult<()> {
        let base_prefix = base_prefix.to_string();
        tokio::task::spawn_blocking(move || {
            let dir = crate::platform::storage::data_dir().join("bch");
            if let Ok(entries) = std::fs::read_dir(&dir) {
                let legacy_dot = format!("{base_prefix}.");
                let scoped_prefix = format!("{base_prefix}_");
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    let name_str = name.to_string_lossy();
                    if name_str.starts_with(&legacy_dot) || name_str.starts_with(&scoped_prefix) {
                        let _ = std::fs::remove_file(entry.path());
                    }
                }
            }
            Ok(())
        })
        .await
        .map_err(|e| BchError::Storage(format!("storage purge task failed: {e}")))?
    }

    #[async_trait(?Send)]
    impl BchStorage for PlatformBchStorage {
        async fn load_blob(&self, key: &str) -> BchResult<Option<Vec<u8>>> {
            let key = key.to_string();
            tokio::task::spawn_blocking(move || {
                let (main, _, bak) = blob_paths(&key);
                if main.exists() {
                    match std::fs::read(&main) {
                        Ok(bytes) if !bytes.is_empty() => return Ok(Some(bytes)),
                        Ok(_) => {}
                        Err(e) => {
                            log::warn!(
                                "bch storage: read {} failed ({e}); trying .bak",
                                main.display()
                            );
                        }
                    }
                }
                if bak.exists() {
                    let bytes = std::fs::read(&bak).map_err(|e| {
                        BchError::Storage(format!("read backup {}: {e}", bak.display()))
                    })?;
                    if !bytes.is_empty() {
                        return Ok(Some(bytes));
                    }
                }
                Ok(None)
            })
            .await
            .map_err(|e| BchError::Storage(format!("storage load task failed: {e}")))?
        }

        async fn save_blob(&self, key: &str, data: &[u8]) -> BchResult<()> {
            let key = key.to_string();
            let data = data.to_vec();
            tokio::task::spawn_blocking(move || {
                let (main, tmp, bak) = blob_paths(&key);
                if let Some(parent) = main.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| BchError::Storage(format!("create bch dir: {e}")))?;
                }
                std::fs::write(&tmp, &data)
                    .map_err(|e| BchError::Storage(format!("write tmp BCH vault: {e}")))?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ =
                        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
                }
                if main.exists() {
                    let _ = std::fs::copy(&main, &bak);
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let _ =
                            std::fs::set_permissions(&bak, std::fs::Permissions::from_mode(0o600));
                    }
                }
                std::fs::rename(&tmp, &main)
                    .map_err(|e| BchError::Storage(format!("atomic rename BCH vault: {e}")))?;
                Ok(())
            })
            .await
            .map_err(|e| BchError::Storage(format!("storage save task failed: {e}")))?
        }

        async fn delete_blob(&self, key: &str) -> BchResult<()> {
            let key = key.to_string();
            tokio::task::spawn_blocking(move || {
                let (main, tmp, bak) = blob_paths(&key);
                for path in [main, tmp, bak] {
                    if path.exists() {
                        let _ = std::fs::remove_file(path);
                    }
                }
                Ok(())
            })
            .await
            .map_err(|e| BchError::Storage(format!("storage delete task failed: {e}")))?
        }
    }

    /// Unencrypted chunked binary SPV header store under `data_dir()/bch/headers_mainnet/`.
    ///
    /// Strictly isolated from encrypted per-account `NBB1` wallet blobs (`delete_account_blobs_native`
    /// never touches this subdirectory), writing raw binary files atomically via `.tmp` + `sync_all` + rename.
    #[derive(Debug, Clone, Default)]
    pub struct NativeFileHeaderStorage;

    fn headers_dir() -> PathBuf {
        crate::platform::storage::data_dir()
            .join("bch")
            .join("headers_mainnet")
    }

    fn header_paths(key: &str) -> (PathBuf, PathBuf) {
        let dir = headers_dir();
        let safe = sanitize_blob_key(key);
        let main = dir.join(format!("{safe}.bin"));
        let tmp = dir.join(format!("{safe}.bin.tmp"));
        (main, tmp)
    }

    #[async_trait(?Send)]
    impl BchHeaderStorage for NativeFileHeaderStorage {
        async fn load_bytes(&self, key: &str) -> BchResult<Option<Vec<u8>>> {
            let key = key.to_string();
            tokio::task::spawn_blocking(move || {
                let (main, _) = header_paths(&key);
                match std::fs::read(&main) {
                    Ok(bytes) => Ok(Some(bytes)),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                    Err(e) => Err(BchError::Storage(format!(
                        "read BCH header file {}: {e}",
                        main.display()
                    ))),
                }
            })
            .await
            .map_err(|e| BchError::Storage(format!("header load task failed: {e}")))?
        }

        async fn save_bytes(&self, key: &str, data: &[u8]) -> BchResult<()> {
            let key = key.to_string();
            let data = data.to_vec();
            tokio::task::spawn_blocking(move || {
                let (main, tmp) = header_paths(&key);
                if let Some(parent) = main.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| BchError::Storage(format!("create bch headers dir: {e}")))?;
                }
                let mut file = std::fs::File::create(&tmp)
                    .map_err(|e| BchError::Storage(format!("create tmp BCH header file: {e}")))?;
                file.write_all(&data)
                    .map_err(|e| BchError::Storage(format!("write tmp BCH header file: {e}")))?;
                file.sync_all()
                    .map_err(|e| BchError::Storage(format!("sync tmp BCH header file: {e}")))?;
                drop(file);
                std::fs::rename(&tmp, &main).map_err(|e| {
                    BchError::Storage(format!("atomic rename BCH header file: {e}"))
                })?;
                Ok(())
            })
            .await
            .map_err(|e| BchError::Storage(format!("header save task failed: {e}")))?
        }

        async fn delete_bytes(&self, key: &str) -> BchResult<()> {
            let key = key.to_string();
            tokio::task::spawn_blocking(move || {
                let (main, tmp) = header_paths(&key);
                for path in [main, tmp] {
                    if path.exists() {
                        let _ = std::fs::remove_file(path);
                    }
                }
                Ok(())
            })
            .await
            .map_err(|e| BchError::Storage(format!("header delete task failed: {e}")))?
        }

        async fn clear_prefix(&self, prefix: &str) -> BchResult<()> {
            let safe_prefix = sanitize_blob_key(prefix);
            tokio::task::spawn_blocking(move || {
                let dir = headers_dir();
                if let Ok(entries) = std::fs::read_dir(&dir) {
                    for entry in entries.flatten() {
                        let name = entry.file_name();
                        let name_str = name.to_string_lossy();
                        if safe_prefix.is_empty() || name_str.starts_with(&safe_prefix) {
                            let _ = std::fs::remove_file(entry.path());
                        }
                    }
                }
                Ok(())
            })
            .await
            .map_err(|e| BchError::Storage(format!("header clear_prefix task failed: {e}")))?
        }
    }
}
