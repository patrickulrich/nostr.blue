use std::time::Duration;

/// Sleep for the given duration (async, cross-platform).
///
/// Gated on target architecture, not feature: the `web` feature also compiles
/// on native hosts (unit tests), where the gloo/wasm-bindgen backends are
/// non-functional stubs that panic.
#[allow(clippy::disallowed_methods, reason = "this module is the timer every other module goes through")]
pub async fn sleep(duration: Duration) {
    #[cfg(target_arch = "wasm32")]
    {
        gloo_timers::future::sleep(duration).await;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        tokio::time::sleep(duration).await;
    }
}

/// Sleep for the given number of milliseconds (async, cross-platform).
#[allow(clippy::disallowed_methods, reason = "this module is the timer every other module goes through")]
pub async fn sleep_ms(ms: u32) {
    #[cfg(target_arch = "wasm32")]
    {
        gloo_timers::future::TimeoutFuture::new(ms).await;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        tokio::time::sleep(Duration::from_millis(ms as u64)).await;
    }
}

/// Callback-style one-shot timer on WASM that cancels itself on drop.
///
/// Used by `Debouncer` where a callback timer must run without requiring an
/// active async runtime.
#[cfg(all(feature = "web", target_arch = "wasm32"))]
pub struct Timeout {
    _inner: gloo_timers::callback::Timeout,
}

#[cfg(all(feature = "web", target_arch = "wasm32"))]
impl Timeout {
    #[allow(
        clippy::disallowed_methods,
        reason = "this module is the timer every other module goes through"
    )]
    pub fn new<F>(millis: u32, callback: F) -> Self
    where
        F: FnOnce() + 'static,
    {
        Self {
            _inner: gloo_timers::callback::Timeout::new(millis, callback),
        }
    }
}

/// `Send`-compatible async sleep for trait methods whose boxed futures require
/// `+ Send` even on `wasm32` (such as `nostr_sdk::policy::AdmitPolicy`).
#[allow(clippy::disallowed_methods, reason = "this module is the timer every other module goes through")]
pub async fn sleep_send(duration: Duration) {
    #[cfg(target_arch = "wasm32")]
    {
        use futures::FutureExt;
        let (mut tx, rx) = tokio::sync::oneshot::channel::<()>();
        wasm_bindgen_futures::spawn_local(async move {
            let fired = {
                let sleep_fut = gloo_timers::future::sleep(duration).fuse();
                let cancel_fut = tx.closed().fuse();
                futures::pin_mut!(sleep_fut, cancel_fut);
                futures::select! {
                    _ = sleep_fut => true,
                    _ = cancel_fut => false,
                }
            };
            if fired {
                let _ = tx.send(());
            }
        });
        let _ = rx.await;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        tokio::time::sleep(duration).await;
    }
}
