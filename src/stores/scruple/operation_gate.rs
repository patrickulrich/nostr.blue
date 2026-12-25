//! Single-flight async operation serializer for Scruple wallet state mutations
//! and Winterfell FRI STARK proving.

use dioxus::prelude::*;
use std::sync::LazyLock;
use tokio::sync::{Mutex, OwnedMutexGuard};

use super::signals::{ScrupleWalletStoreStoreExt, SCRUPLE_WALLET};

static WALLET_OP_LOCK: LazyLock<std::sync::Arc<Mutex<()>>> =
    LazyLock::new(|| std::sync::Arc::new(Mutex::new(())));

/// RAII guard holding exclusive mutation access to the Scruple wallet engines
/// and updating `SCRUPLE_WALLET.active_operation` cleanly on acquire/drop.
pub struct OperationGuard {
    _guard: OwnedMutexGuard<()>,
}

impl Drop for OperationGuard {
    fn drop(&mut self) {
        SCRUPLE_WALLET.resolve().active_operation().set(None);
    }
}

/// Acquire exclusive access to execute a Scruple wallet operation.
pub async fn acquire_operation(label: impl Into<String>) -> OperationGuard {
    let guard = WALLET_OP_LOCK.clone().lock_owned().await;
    SCRUPLE_WALLET
        .resolve()
        .active_operation()
        .set(Some(label.into()));
    OperationGuard { _guard: guard }
}

/// Non-blocking attempt to acquire exclusive access for background monitors.
/// Returns `None` if a user-initiated or sibling wallet operation is already running.
pub fn try_acquire_operation(label: impl Into<String>) -> Option<OperationGuard> {
    let guard = WALLET_OP_LOCK.clone().try_lock_owned().ok()?;
    SCRUPLE_WALLET
        .resolve()
        .active_operation()
        .set(Some(label.into()));
    Some(OperationGuard { _guard: guard })
}

/// Update the STARK proving progress indicator without losing the current operation label.
pub fn set_proving_in_progress(active: bool) {
    SCRUPLE_WALLET.resolve().proving_in_progress().set(active);
}

/// Update the visible operation label while already holding an [`OperationGuard`].
pub fn update_operation_label(label: impl Into<String>) {
    SCRUPLE_WALLET
        .resolve()
        .active_operation()
        .set(Some(label.into()));
}
