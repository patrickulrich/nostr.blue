//! Cross-platform encrypted blob persistence & clock adapters for `nostrblue-bch`.
//!
//! All payloads arriving here are already ChaCha20-Poly1305 AEAD-sealed (`NBB1`):
//! - **Web WASM**: `IdbKvDb` (`nostrblue_bch_v1`, store `"vault"`) storing base64 ciphertext.
//! - **Native (Desktop & FOSS Android)**: atomic `.enc.tmp` -> `.enc` + `.bak` files inside
//!   `platform::storage::data_dir().join("bch")` (`0o600` on Unix) via `spawn_blocking`.

use async_trait::async_trait;
use nostrblue_bch::{BchClock, BchResult, BchStorage};

/// Platform-dispatched `BchStorage` implementation.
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
    let _ = backend::delete_account_blobs(&base).await;
}

#[cfg(all(feature = "web", target_arch = "wasm32"))]
mod backend {
    use base64::engine::general_purpose::STANDARD as BASE64_STD;
    use base64::Engine;
    use nostrblue_bch::{BchError, BchResult};

    use crate::platform::indexeddb::IdbKvDb;

    const DB_NAME: &str = "nostrblue_bch_v1";
    const STORE_NAME: &str = "vault";

    async fn open_db() -> BchResult<IdbKvDb> {
        IdbKvDb::open(DB_NAME, 1, &[STORE_NAME], &[])
            .await
            .map_err(BchError::Storage)
    }

    pub async fn load_blob(key: &str) -> BchResult<Option<Vec<u8>>> {
        let db = open_db().await?;
        let Some(b64) = db.get(STORE_NAME, key).await.map_err(BchError::Storage)? else {
            return Ok(None);
        };
        let bytes = BASE64_STD
            .decode(b64.as_bytes())
            .map_err(|e| BchError::Storage(format!("invalid base64 BCH vault blob: {e}")))?;
        Ok(Some(bytes))
    }

    pub async fn save_blob(key: &str, data: &[u8]) -> BchResult<()> {
        let db = open_db().await?;
        let b64 = BASE64_STD.encode(data);
        db.put(STORE_NAME, key, &b64)
            .await
            .map_err(BchError::Storage)
    }

    pub async fn delete_blob(key: &str) -> BchResult<()> {
        let db = open_db().await?;
        db.delete(STORE_NAME, key)
            .await
            .map_err(BchError::Storage)
    }

    pub async fn delete_account_blobs(base_prefix: &str) -> BchResult<()> {
        let db = open_db().await?;
        let keys = db.get_all_keys(STORE_NAME).await.map_err(BchError::Storage)?;
        let scoped_prefix = format!("{base_prefix}_");
        for k in keys {
            if k == base_prefix || k.starts_with(&scoped_prefix) {
                let _ = db.delete(STORE_NAME, &k).await;
            }
        }
        Ok(())
    }
}

#[cfg(feature = "native")]
mod backend {
    use std::path::PathBuf;

    use nostrblue_bch::{BchError, BchResult};

    use super::sanitize_blob_key;

    fn blob_paths(key: &str) -> (PathBuf, PathBuf, PathBuf) {
        let dir = crate::platform::storage::data_dir().join("bch");
        let safe = sanitize_blob_key(key);
        let main = dir.join(format!("{safe}.enc"));
        let tmp = dir.join(format!("{safe}.enc.tmp"));
        let bak = dir.join(format!("{safe}.enc.bak"));
        (main, tmp, bak)
    }

    pub async fn load_blob(key: &str) -> BchResult<Option<Vec<u8>>> {
        let key = key.to_string();
        tokio::task::spawn_blocking(move || {
            let (main, _, bak) = blob_paths(&key);
            if main.exists() {
                match std::fs::read(&main) {
                    Ok(bytes) if !bytes.is_empty() => return Ok(Some(bytes)),
                    Ok(_) => {}
                    Err(e) => {
                        log::warn!("bch storage: read {} failed ({e}); trying .bak", main.display());
                    }
                }
            }
            if bak.exists() {
                let bytes = std::fs::read(&bak)
                    .map_err(|e| BchError::Storage(format!("read backup {}: {e}", bak.display())))?;
                if !bytes.is_empty() {
                    return Ok(Some(bytes));
                }
            }
            Ok(None)
        })
        .await
        .map_err(|e| BchError::Storage(format!("storage load task failed: {e}")))?
    }

    pub async fn save_blob(key: &str, data: &[u8]) -> BchResult<()> {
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
                .map_err(|e| BchError::Storage(format!("atomic rename BCH vault: {e}")))?;
            Ok(())
        })
        .await
        .map_err(|e| BchError::Storage(format!("storage save task failed: {e}")))?
    }

    pub async fn delete_blob(key: &str) -> BchResult<()> {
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

    pub async fn delete_account_blobs(base_prefix: &str) -> BchResult<()> {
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
}

#[cfg(all(not(feature = "native"), not(target_arch = "wasm32")))]
mod backend {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};

    use nostrblue_bch::BchResult;

    static MEM_VAULT: LazyLock<Mutex<HashMap<String, Vec<u8>>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));

    pub async fn load_blob(key: &str) -> BchResult<Option<Vec<u8>>> {
        Ok(MEM_VAULT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .cloned())
    }

    pub async fn save_blob(key: &str, data: &[u8]) -> BchResult<()> {
        MEM_VAULT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.to_string(), data.to_vec());
        Ok(())
    }

    pub async fn delete_blob(key: &str) -> BchResult<()> {
        MEM_VAULT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key);
        Ok(())
    }

    pub async fn delete_account_blobs(base_prefix: &str) -> BchResult<()> {
        let scoped_prefix = format!("{base_prefix}_");
        MEM_VAULT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|k, _| k != base_prefix && !k.starts_with(&scoped_prefix));
        Ok(())
    }
}

#[async_trait(?Send)]
impl BchStorage for PlatformBchStorage {
    async fn load_blob(&self, key: &str) -> BchResult<Option<Vec<u8>>> {
        backend::load_blob(&sanitize_blob_key(key)).await
    }

    async fn save_blob(&self, key: &str, data: &[u8]) -> BchResult<()> {
        backend::save_blob(&sanitize_blob_key(key), data).await
    }

    async fn delete_blob(&self, key: &str) -> BchResult<()> {
        backend::delete_blob(&sanitize_blob_key(key)).await
    }
}
