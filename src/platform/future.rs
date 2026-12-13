//! Platform-aware future type aliases
//!
//! On native (desktop/mobile): futures must be `Send` (multi-threaded tokio)
//! On WASM (web): futures don't need `Send` (single-threaded)
//!
//! Follows the pattern from nostr-sdk:
//! - `target_arch = "wasm32"` + `target_os = "unknown"` = browser WASM
//! - This excludes wasi, emscripten, etc.

use std::future::Future;
use std::pin::Pin;

/// Boxed future with platform-appropriate Send bound
///
/// - Native (desktop/mobile): `Pin<Box<dyn Future + Send>>`
/// - WASM (web): `Pin<Box<dyn Future>>` (no Send required)
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub type BoxedFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Boxed future without Send bound (WASM is single-threaded)
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub type BoxedFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

/// Run `fut` under a deadline: `Ok` with its output, or `Err` once `ms`
/// has elapsed (the future is then dropped).
///
/// Built on `futures::future::select` over the platform sleep, so it works
/// on wasm (no tokio time) and native alike. Use it around signer calls,
/// which may never resolve when a prompt is dismissed or a remote signer
/// goes silent.
pub async fn with_timeout_ms<T>(fut: impl Future<Output = T>, ms: u32) -> Result<T, String> {
    use futures::future::Either;
    match futures::future::select(
        Box::pin(fut),
        Box::pin(crate::platform::timer::sleep_ms(ms)),
    )
    .await
    {
        Either::Left((value, _)) => Ok(value),
        Either::Right(_) => Err(format!("timed out after {ms} ms")),
    }
}
