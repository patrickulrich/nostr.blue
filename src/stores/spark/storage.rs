//! Cross-platform encrypted blob persistence adapter for `nostrblue-spark`.
//!
//! All payloads arriving here are already ChaCha20-Poly1305 AEAD-sealed (`NBS1`):
//! - **Web WASM**: `/spark-worker.js` reads/writes directly to IndexedDB
//!   (`nostrblue_spark_v1`, store `"vault"`), and `purge_account_blobs` removes
//!   account entries from that exact same database on account removal.
//! - **Native (Desktop & FOSS Android, `feature = "spark_native"`)**:
//!   `PlatformSparkBlobStore` writes atomic `.enc.tmp` -> `.enc` + `.bak` files
//!   inside `platform::storage::data_dir().join("spark")` (`0o600` on Unix).

#[cfg(feature = "spark_native")]
use nostrblue_spark::{SparkBlobStore, SparkResult};

/// Platform-dispatched `SparkBlobStore` implementation for native targets.
#[cfg(feature = "spark_native")]
#[derive(Debug, Clone, Default)]
pub struct PlatformSparkBlobStore;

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

/// Delete all encrypted Spark wallet & session blobs belonging to `pubkey_hex`
/// (called when removing an account from the local multi-account roster).
pub async fn purge_account_blobs(pubkey_hex: &str) {
    let pk = pubkey_hex.trim().to_ascii_lowercase();
    if pk.is_empty() {
        return;
    }
    let prefix = sanitize_blob_key(&format!("spark_wallet_{pk}_"));
    backend::delete_blobs_with_prefix(&prefix).await;
}

#[cfg(all(feature = "web", target_arch = "wasm32"))]
mod backend {
    use crate::platform::indexeddb::IdbKvDb;

    const DB_NAME: &str = "nostrblue_spark_v1";
    const STORE_NAME: &str = "vault";

    pub async fn delete_blobs_with_prefix(prefix: &str) {
        let Ok(db) = IdbKvDb::open(DB_NAME, 1, &[STORE_NAME], &[]).await else {
            return;
        };
        let Ok(keys) = db.get_all_keys(STORE_NAME).await else {
            return;
        };
        for key in keys {
            if key.starts_with(prefix) {
                let _ = db.delete(STORE_NAME, &key).await;
            }
        }
    }
}

#[cfg(feature = "spark_native")]
mod backend {
    use std::path::PathBuf;

    use nostrblue_spark::{SparkError, SparkResult};

    use super::sanitize_blob_key;

    fn spark_dir() -> PathBuf {
        crate::platform::storage::data_dir().join("spark")
    }

    fn blob_paths(key: &str) -> (PathBuf, PathBuf, PathBuf) {
        let dir = spark_dir();
        let safe = sanitize_blob_key(key);
        let main = dir.join(format!("{safe}.enc"));
        let tmp = dir.join(format!("{safe}.enc.tmp"));
        let bak = dir.join(format!("{safe}.enc.bak"));
        (main, tmp, bak)
    }

    pub async fn load_blob(key: &str) -> SparkResult<Option<Vec<u8>>> {
        let key = key.to_string();
        tokio::task::spawn_blocking(move || {
            let (main, _, bak) = blob_paths(&key);
            if main.exists() {
                match std::fs::read(&main) {
                    Ok(bytes) if !bytes.is_empty() => return Ok(Some(bytes)),
                    Ok(_) => {}
                    Err(e) => {
                        log::warn!(
                            "spark storage: read {} failed ({e}); trying .bak",
                            main.display()
                        );
                    }
                }
            }
            if bak.exists() {
                let bytes = std::fs::read(&bak).map_err(|e| {
                    SparkError::Storage(format!("read backup {}: {e}", bak.display()))
                })?;
                if !bytes.is_empty() {
                    return Ok(Some(bytes));
                }
            }
            Ok(None)
        })
        .await
        .map_err(|e| SparkError::Storage(format!("storage load task failed: {e}")))?
    }

    pub async fn save_blob(key: &str, data: &[u8]) -> SparkResult<()> {
        let key = key.to_string();
        let data = data.to_vec();
        tokio::task::spawn_blocking(move || {
            let (main, tmp, bak) = blob_paths(&key);
            if let Some(parent) = main.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| SparkError::Storage(format!("create spark dir: {e}")))?;
            }
            std::fs::write(&tmp, &data)
                .map_err(|e| SparkError::Storage(format!("write tmp Spark vault: {e}")))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
            }
            if main.exists() {
                let _ = std::fs::copy(&main, &bak);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&bak, std::fs::Permissions::from_mode(0o600));
                }
            }
            std::fs::rename(&tmp, &main)
                .map_err(|e| SparkError::Storage(format!("atomic rename Spark vault: {e}")))?;
            Ok(())
        })
        .await
        .map_err(|e| SparkError::Storage(format!("storage save task failed: {e}")))?
    }

    pub async fn delete_blob(key: &str) -> SparkResult<()> {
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
        .map_err(|e| SparkError::Storage(format!("storage delete task failed: {e}")))?
    }

    pub async fn delete_blobs_with_prefix(prefix: &str) {
        let prefix = prefix.to_string();
        let _ = tokio::task::spawn_blocking(move || {
            let dir = spark_dir();
            let Ok(entries) = std::fs::read_dir(&dir) else {
                return;
            };
            for entry in entries.flatten() {
                let name = entry.file_name();
                if let Some(name_str) = name.to_str()
                    && name_str.starts_with(&prefix)
                {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        })
        .await;
    }
}

#[cfg(all(not(feature = "spark_native"), not(target_arch = "wasm32")))]
mod backend {
    pub async fn delete_blobs_with_prefix(_prefix: &str) {}
}

#[cfg(feature = "spark_native")]
#[async_trait::async_trait]
impl SparkBlobStore for PlatformSparkBlobStore {
    async fn load_blob(&self, key: &str) -> SparkResult<Option<Vec<u8>>> {
        backend::load_blob(&sanitize_blob_key(key)).await
    }

    async fn save_blob(&self, key: &str, data: &[u8]) -> SparkResult<()> {
        backend::save_blob(&sanitize_blob_key(key), data).await
    }

    async fn delete_blob(&self, key: &str) -> SparkResult<()> {
        backend::delete_blob(&sanitize_blob_key(key)).await
    }
}
