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

/// Record recent scroll activity so cooperative WASM ingestion yielding uses a
/// tighter main-thread frame budget while the user is actively scrolling.
#[inline]
pub fn mark_scroll_activity() {
    #[cfg(target_arch = "wasm32")]
    {
        wasm_budget::mark_scroll_activity();
    }
}

/// Cooperatively yield to the browser macrotask queue on `wasm32` when
/// continuous background ingestion (event verification, admission, SQLite
/// writes, or gossip updates) has consumed more than a frame-slice budget.
///
/// Concurrent callers hitting the budget threshold coalesce onto a single
/// macrotask yield so 20+ outbox relay tasks do not queue 20 separate timers
/// while still handing the main thread back to the browser for scroll input,
/// `requestAnimationFrame`, layout, and paint.
///
/// Compiles to an inline no-op on native multi-threaded targets.
#[inline]
pub async fn yield_frame_budget_send() {
    #[cfg(target_arch = "wasm32")]
    {
        wasm_budget::yield_if_budget_exceeded().await;
    }
}

#[cfg(target_arch = "wasm32")]
mod wasm_budget {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{LazyLock, Mutex};
    use std::time::Duration;
    use universal_time::Instant;

    /// Normal main-thread ingestion slice before yielding to the browser loop.
    const IDLE_BUDGET: Duration = Duration::from_millis(6);
    /// Tighter slice while the user is actively scrolling so scroll frames
    /// stay well within a 16.6ms (60 Hz) / 8.3ms (120 Hz) budget.
    const SCROLL_BUDGET: Duration = Duration::from_millis(3);
    /// Window after the latest scroll event during which `SCROLL_BUDGET` applies.
    const SCROLL_ACTIVE_WINDOW: Duration = Duration::from_millis(150);

    static LAST_YIELD_AT: LazyLock<Mutex<Instant>> =
        LazyLock::new(|| Mutex::new(Instant::now()));
    static LAST_SCROLL_AT: LazyLock<Mutex<Option<Instant>>> =
        LazyLock::new(|| Mutex::new(None));
    static YIELD_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
    static YIELD_NOTIFY: LazyLock<tokio::sync::Notify> =
        LazyLock::new(tokio::sync::Notify::new);

    pub fn mark_scroll_activity() {
        *LAST_SCROLL_AT.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    }

    fn current_budget() -> Duration {
        let scrolling = LAST_SCROLL_AT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some_and(|t| t.elapsed() < SCROLL_ACTIVE_WINDOW);
        if scrolling {
            SCROLL_BUDGET
        } else {
            IDLE_BUDGET
        }
    }

    /// RAII guard guaranteeing waiters are always woken even if the task
    /// driving the shared macrotask yield is dropped/cancelled mid-await.
    struct YieldOwnerGuard;

    impl Drop for YieldOwnerGuard {
        fn drop(&mut self) {
            *LAST_YIELD_AT.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
            YIELD_IN_FLIGHT.store(false, Ordering::Release);
            YIELD_NOTIFY.notify_waiters();
        }
    }

    pub async fn yield_if_budget_exceeded() {
        let budget = current_budget();
        let elapsed = LAST_YIELD_AT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .elapsed();
        if elapsed < budget {
            return;
        }

        // Arm the waiter BEFORE checking `YIELD_IN_FLIGHT` to avoid lost wakeups.
        let notified = YIELD_NOTIFY.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();

        if !YIELD_IN_FLIGHT.swap(true, Ordering::AcqRel) {
            let _owner_guard = YieldOwnerGuard;
            super::sleep_send(Duration::ZERO).await;
        } else {
            notified.await;
        }
    }
}
