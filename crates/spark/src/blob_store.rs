//! SDK-free encrypted blob persistence trait (`SparkBlobStore`) and in-memory
//! reference store (`InMemorySparkBlobStore`).

use std::collections::BTreeMap;
use std::sync::Mutex as StdMutex;

use crate::error::SparkResult;

/// Cross-platform encrypted blob persistence abstraction implemented by
/// `src/stores/spark/storage.rs` (Web `IdbKvDb` / Native atomic `.enc` + `.bak`)
/// and `crates/spark-wasm` (Web Worker IndexedDB adapter).
#[cfg_attr(
    not(all(target_family = "wasm", target_os = "unknown")),
    async_trait::async_trait
)]
#[cfg_attr(
    all(target_family = "wasm", target_os = "unknown"),
    async_trait::async_trait(?Send)
)]
pub trait SparkBlobStore: Send + Sync {
    async fn load_blob(&self, key: &str) -> SparkResult<Option<Vec<u8>>>;
    async fn save_blob(&self, key: &str, data: &[u8]) -> SparkResult<()>;
    async fn delete_blob(&self, key: &str) -> SparkResult<()>;
}

/// In-memory `SparkBlobStore` for unit tests and ephemeral legacy-key sweeps.
#[derive(Debug, Default)]
pub struct InMemorySparkBlobStore {
    blobs: StdMutex<BTreeMap<String, Vec<u8>>>,
}

impl InMemorySparkBlobStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn raw_blob(&self, key: &str) -> Option<Vec<u8>> {
        self.blobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .cloned()
    }
}

#[cfg_attr(
    not(all(target_family = "wasm", target_os = "unknown")),
    async_trait::async_trait
)]
#[cfg_attr(
    all(target_family = "wasm", target_os = "unknown"),
    async_trait::async_trait(?Send)
)]
impl SparkBlobStore for InMemorySparkBlobStore {
    async fn load_blob(&self, key: &str) -> SparkResult<Option<Vec<u8>>> {
        Ok(self
            .blobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .cloned())
    }

    async fn save_blob(&self, key: &str, data: &[u8]) -> SparkResult<()> {
        self.blobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.to_string(), data.to_vec());
        Ok(())
    }

    async fn delete_blob(&self, key: &str) -> SparkResult<()> {
        self.blobs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key);
        Ok(())
    }
}
