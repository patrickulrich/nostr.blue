//! Single-flight async operation serializer for Bitcoin Cash wallet mutations
//! (`init`, `sync`, `send`, `consolidate`, `sweep`).

use std::sync::LazyLock;

use dioxus::prelude::*;
use tokio::sync::{Mutex, OwnedMutexGuard};

use super::signals::{BchWalletStoreStoreExt, BCH_WALLET};

static BCH_OP_LOCK: LazyLock<std::sync::Arc<Mutex<()>>> =
    LazyLock::new(|| std::sync::Arc::new(Mutex::new(())));

/// RAII guard holding exclusive mutation access to the BCH wallet engine.
pub struct BchOperationGuard {
    _guard: OwnedMutexGuard<()>,
}

impl Drop for BchOperationGuard {
    fn drop(&mut self) {
        if dioxus::core::Runtime::try_current().is_some() {
            BCH_WALLET.resolve().active_operation().set(None);
        }
    }
}

/// Acquire exclusive access to execute a user-initiated BCH wallet operation.
pub async fn acquire_operation(label: impl Into<String>) -> BchOperationGuard {
    let guard = BCH_OP_LOCK.clone().lock_owned().await;
    if dioxus::core::Runtime::try_current().is_some() {
        BCH_WALLET
            .resolve()
            .active_operation()
            .set(Some(label.into()));
    }
    BchOperationGuard { _guard: guard }
}

/// Non-blocking attempt to acquire exclusive access for background push/monitor syncs.
pub fn try_acquire_operation(label: impl Into<String>) -> Option<BchOperationGuard> {
    let guard = BCH_OP_LOCK.clone().try_lock_owned().ok()?;
    if dioxus::core::Runtime::try_current().is_some() {
        BCH_WALLET
            .resolve()
            .active_operation()
            .set(Some(label.into()));
    }
    Some(BchOperationGuard { _guard: guard })
}
