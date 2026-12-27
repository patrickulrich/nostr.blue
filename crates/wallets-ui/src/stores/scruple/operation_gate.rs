//! Single-flight async operation serializer for Scruple wallet state mutations
//! and Winterfell FRI STARK proving.
//!
//! - In-process: `WALLET_OP_LOCK` serializes concurrent operations within one tab/process.
//! - Web WASM cross-tab: `acquire_operation` additionally acquires a browser Web Lock
//!   (`navigator.locks.request("nostrblue_scruple_wallet_<pubkey>", ...)`) when available so
//!   two browser tabs cannot overwrite each other's encrypted IndexedDB vault state.

use dioxus::prelude::*;
use std::sync::LazyLock;
use tokio::sync::{Mutex, OwnedMutexGuard};

use super::signals::{ScrupleWalletStoreStoreExt, SCRUPLE_WALLET};

static WALLET_OP_LOCK: LazyLock<std::sync::Arc<Mutex<()>>> =
    LazyLock::new(|| std::sync::Arc::new(Mutex::new(())));

/// RAII guard holding exclusive mutation access to the Scruple wallet engines
/// (plus an optional Web Locks cross-tab lock on Web WASM) and updating
/// `SCRUPLE_WALLET.active_operation` cleanly on acquire/drop.
pub struct OperationGuard {
    _guard: OwnedMutexGuard<()>,
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    web_lock_release: Option<js_sys::Function>,
}

impl Drop for OperationGuard {
    fn drop(&mut self) {
        #[cfg(all(feature = "web", target_arch = "wasm32"))]
        if let Some(release) = self.web_lock_release.take() {
            let _ = release.call0(&wasm_bindgen::JsValue::NULL);
        }
        if dioxus::core::Runtime::try_current().is_some() {
            SCRUPLE_WALLET.resolve().active_operation().set(None);
        }
    }
}

#[cfg(all(feature = "web", target_arch = "wasm32"))]
async fn acquire_web_lock() -> Option<js_sys::Function> {
    use js_sys::{Array, Function, Promise, Reflect};
    use wasm_bindgen::closure::Closure;
    use wasm_bindgen::{JsCast, JsValue};

    let pubkey = crate::stores::auth_store::get_pubkey()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "anon".to_string());
    let lock_name = format!("nostrblue_scruple_wallet_{pubkey}");

    let window = web_sys::window()?;
    let navigator = window.navigator();
    let locks = Reflect::get(navigator.as_ref(), &JsValue::from_str("locks")).ok()?;
    if locks.is_undefined() || locks.is_null() {
        return None;
    }
    let request_fn = Reflect::get(&locks, &JsValue::from_str("request"))
        .ok()?
        .dyn_into::<Function>()
        .ok()?;

    let release_slot: std::rc::Rc<std::cell::RefCell<Option<Function>>> =
        std::rc::Rc::new(std::cell::RefCell::new(None));
    let release_slot_clone = std::rc::Rc::clone(&release_slot);
    let release_promise = Promise::new(&mut |resolve, _reject| {
        *release_slot_clone.borrow_mut() = Some(resolve);
    });
    let release_fn = release_slot.borrow_mut().take()?;
    let release_fn_for_cancel = release_fn.clone();

    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let cb = Closure::once_into_js(move |_lock: JsValue| -> Promise {
        // If the waiting Rust future was cancelled before the Web Lock was granted,
        // immediately resolve `release_promise` so we never deadlock sibling tabs.
        if tx.send(()).is_err() {
            let _ = release_fn_for_cancel.call0(&JsValue::NULL);
        }
        release_promise
    });

    let args = Array::new();
    args.push(&JsValue::from_str(&lock_name));
    args.push(&cb);
    if Reflect::apply(&request_fn, &locks, &args).is_err() {
        let _ = release_fn.call0(&JsValue::NULL);
        return None;
    }
    if rx.await.is_ok() {
        Some(release_fn)
    } else {
        let _ = release_fn.call0(&JsValue::NULL);
        None
    }
}

/// Acquire exclusive access to execute a Scruple wallet operation.
pub async fn acquire_operation(label: impl Into<String>) -> OperationGuard {
    let guard = WALLET_OP_LOCK.clone().lock_owned().await;
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    let web_lock_release = acquire_web_lock().await;
    if dioxus::core::Runtime::try_current().is_some() {
        SCRUPLE_WALLET
            .resolve()
            .active_operation()
            .set(Some(label.into()));
    }
    OperationGuard {
        _guard: guard,
        #[cfg(all(feature = "web", target_arch = "wasm32"))]
        web_lock_release,
    }
}

/// Non-blocking attempt to acquire exclusive access for background monitors.
/// Returns `None` if a user-initiated or sibling wallet operation is already running.
pub fn try_acquire_operation(label: impl Into<String>) -> Option<OperationGuard> {
    let guard = WALLET_OP_LOCK.clone().try_lock_owned().ok()?;
    if dioxus::core::Runtime::try_current().is_some() {
        SCRUPLE_WALLET
            .resolve()
            .active_operation()
            .set(Some(label.into()));
    }
    Some(OperationGuard {
        _guard: guard,
        #[cfg(all(feature = "web", target_arch = "wasm32"))]
        web_lock_release: None,
    })
}

/// Update the STARK proving progress indicator (and optional trace-cliff label) without losing the current operation label.
pub fn set_proving_in_progress_with_detail(active: bool, detail: Option<String>) {
    if dioxus::core::Runtime::try_current().is_some() {
        let store = SCRUPLE_WALLET.resolve();
        store.proving_in_progress().set(active);
        store.proving_detail().set(if active { detail } else { None });
    }
}

/// Update the STARK proving progress indicator without losing the current operation label.
#[allow(dead_code)]
pub fn set_proving_in_progress(active: bool) {
    set_proving_in_progress_with_detail(active, None);
}

/// Update the visible operation label while already holding an [`OperationGuard`].
pub fn update_operation_label(label: impl Into<String>) {
    if dioxus::core::Runtime::try_current().is_some() {
        SCRUPLE_WALLET
            .resolve()
            .active_operation()
            .set(Some(label.into()));
    }
}
