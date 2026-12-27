//! Spawn a detached async task that runs independently.
//!
//! On web, uses `wasm_bindgen_futures::spawn_local`.
//! On native (desktop/mobile), uses `tokio::spawn`.
//!
//! Prefer `dioxus::prelude::spawn` when inside a Dioxus component context —
//! but NEVER inside `use_drop`: the task is bound to the component's scope,
//! which is being torn down, so it is dropped before it is ever polled and
//! the cleanup silently never runs. Use `spawn_forever_catch_unwind` there
//! (root scope).
//! Use this for fire-and-forget tasks outside of component scope.

#[cfg(feature = "native")]
pub fn spawn_detached<F>(future: F)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    tokio::spawn(future);
}

#[cfg(feature = "web")]
pub fn spawn_detached<F>(future: F)
where
    F: std::future::Future<Output = ()> + 'static,
{
    wasm_bindgen_futures::spawn_local(future);
}

#[allow(
    clippy::disallowed_methods,
    reason = "a caught panic must not depend on the app's storage layer: if that is what panicked, the report would be lost with it"
)]
fn log_caught_panic(name: &str, panic: Box<dyn std::any::Any>) {
    let msg = panic
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "<non-string panic>".to_string());
    let full = format!("CAUGHT PANIC in task '{}': {}", name, msg);
    #[cfg(feature = "web")]
    {
        let js_val: wasm_bindgen::JsValue = full.clone().into();
        web_sys::console::error_1(&js_val);
        web_sys::console::log_1(&full.as_str().into());
        if let Some(window) = web_sys::window()
            && let Ok(Some(storage)) = window.local_storage() {
                let _ = storage.set_item("__rust_panic__", &full);
            }
    }
    #[cfg(not(feature = "web"))]
    {
        log::error!("{}", full);
    }
}

#[inline(never)]
fn spawn_catch_unwind_boxed(
    name: &'static str,
    future: std::pin::Pin<Box<dyn std::future::Future<Output = ()>>>,
) -> dioxus::core::Task {
    dioxus::prelude::spawn(async move {
        use futures::FutureExt;
        use std::panic::AssertUnwindSafe;
        if let Err(p) = AssertUnwindSafe(future).catch_unwind().await {
            log_caught_panic(name, p);
        }
    })
}

pub fn spawn_catch_unwind<F>(name: &'static str, future: F) -> dioxus::core::Task
where
    F: std::future::Future<Output = ()> + 'static,
{
    spawn_catch_unwind_boxed(name, Box::pin(future))
}

#[cfg(target_arch = "wasm32")]
#[inline(never)]
fn spawn_local_catch_unwind_boxed(
    name: &'static str,
    future: std::pin::Pin<Box<dyn std::future::Future<Output = ()>>>,
) {
    wasm_bindgen_futures::spawn_local(async move {
        use futures::FutureExt;
        use std::panic::AssertUnwindSafe;
        if let Err(p) = AssertUnwindSafe(future).catch_unwind().await {
            log_caught_panic(name, p);
        }
    });
}

#[cfg(target_arch = "wasm32")]
pub fn spawn_local_catch_unwind<F>(name: &'static str, future: F)
where
    F: std::future::Future<Output = ()> + 'static,
{
    spawn_local_catch_unwind_boxed(name, Box::pin(future));
}

#[inline(never)]
fn spawn_forever_catch_unwind_boxed(
    name: &'static str,
    future: std::pin::Pin<Box<dyn std::future::Future<Output = ()>>>,
) {
    use dioxus::core as dioxus_core;
    dioxus_core::spawn_forever(async move {
        use futures::FutureExt;
        use std::panic::AssertUnwindSafe;
        if let Err(p) = AssertUnwindSafe(future).catch_unwind().await {
            log_caught_panic(name, p);
        }
    });
}

pub fn spawn_forever_catch_unwind<F>(name: &'static str, future: F)
where
    F: std::future::Future<Output = ()> + 'static,
{
    spawn_forever_catch_unwind_boxed(name, Box::pin(future));
}

/// Spawn a runtime-free async cleanup task from `Drop` guards without panicking
/// when dropped outside a Dioxus `VirtualDom` runtime (e.g. Tokio tasks, host
/// unit tests, or shutdown teardown).
///
/// The cleanup future MUST NOT read or write Dioxus `GlobalSignal`/`GlobalStore`
/// values because on fallback paths it runs outside the Dioxus runtime.
#[cfg(feature = "native")]
pub fn spawn_cleanup_catch_unwind<F>(name: &'static str, future: F)
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    if dioxus_core::Runtime::try_current().is_some() {
        spawn_forever_catch_unwind(name, future);
    } else if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async move {
            use futures::FutureExt;
            use std::panic::AssertUnwindSafe;
            if let Err(p) = AssertUnwindSafe(future).catch_unwind().await {
                log_caught_panic(name, p);
            }
        });
    } else {
        log::debug!(
            "Skipping async cleanup task '{}': no active Dioxus or Tokio runtime",
            name
        );
    }
}

/// Web/non-native variant of [`spawn_cleanup_catch_unwind`].
///
/// Uses Dioxus root scope when mounted, falls back to `wasm_bindgen_futures::spawn_local`
/// on `wasm32`, and logs a harmless no-op in host `--features web` unit tests where
/// `wasm-bindgen` imports would panic.
#[cfg(not(feature = "native"))]
pub fn spawn_cleanup_catch_unwind<F>(name: &'static str, future: F)
where
    F: std::future::Future<Output = ()> + 'static,
{
    if dioxus_core::Runtime::try_current().is_some() {
        spawn_forever_catch_unwind(name, future);
    } else {
        #[cfg(target_arch = "wasm32")]
        {
            spawn_local_catch_unwind(name, future);
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            drop(future);
            log::debug!(
                "Skipping async cleanup task '{}': no active Dioxus runtime on non-wasm host",
                name
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spawn_cleanup_catch_unwind_does_not_panic_without_runtime() {
        spawn_cleanup_catch_unwind("test_no_runtime_cleanup", async {});
    }
}
