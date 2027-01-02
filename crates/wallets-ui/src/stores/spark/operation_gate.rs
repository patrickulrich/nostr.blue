//! Single-flight async operation serializer for Spark wallet mutations
//! (`init`, `sync`, `send`, `withdraw`, `claim`, `optimize`, `switch_key`).

use std::sync::LazyLock;

use dioxus::prelude::*;
use tokio::sync::{Mutex, OwnedMutexGuard};

use super::signals::{SparkWalletStoreStoreExt, SPARK_WALLET};

static SPARK_OP_LOCK: LazyLock<std::sync::Arc<Mutex<()>>> =
    LazyLock::new(|| std::sync::Arc::new(Mutex::new(())));

/// RAII guard holding exclusive mutation access to the Spark wallet engine.
pub struct SparkOperationGuard {
    _guard: OwnedMutexGuard<()>,
}

impl Drop for SparkOperationGuard {
    fn drop(&mut self) {
        if dioxus::core::Runtime::try_current().is_some() {
            SPARK_WALLET.resolve().active_operation().set(None);
        }
    }
}

/// Acquire exclusive access to execute a user-initiated Spark wallet operation.
pub async fn acquire_operation(label: impl Into<String>) -> SparkOperationGuard {
    let guard = SPARK_OP_LOCK.clone().lock_owned().await;
    if dioxus::core::Runtime::try_current().is_some() {
        SPARK_WALLET
            .resolve()
            .active_operation()
            .set(Some(label.into()));
    }
    SparkOperationGuard { _guard: guard }
}

/// Non-blocking attempt to acquire exclusive access for background event-driven refreshes.
pub fn try_acquire_operation(label: impl Into<String>) -> Option<SparkOperationGuard> {
    let guard = SPARK_OP_LOCK.clone().try_lock_owned().ok()?;
    if dioxus::core::Runtime::try_current().is_some() {
        SPARK_WALLET
            .resolve()
            .active_operation()
            .set(Some(label.into()));
    }
    Some(SparkOperationGuard { _guard: guard })
}
