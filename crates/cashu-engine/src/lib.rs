//! Cashu CDK 0.18 engine, IndexedDB / redb localstore, and JSON-RPC host.
//!
//! Shared between:
//! - Native Desktop / FOSS Android (`feature = "native"`): invoked in-process
//!   by `nostrblue-wallets-ui::stores::cashu::engine_client`.
//! - Web WASM (`feature = "web"`): compiled exclusively into the standalone
//!   lazy Web Worker sidecar `crates/cashu-wasm` (`/cashu-worker.js`) so the
//!   main Web WASM bundle never links `cdk`, `cdk-common`, `cashu`, or
//!   `lightning`.

pub mod host;
pub mod idb;
pub mod localstore;
#[cfg(feature = "native")]
pub mod ws_native;

#[cfg(all(test, feature = "native"))]
mod database_conformance;
#[cfg(all(test, target_arch = "wasm32", feature = "web", not(feature = "native")))]
mod database_conformance_wasm;

/// Current Unix timestamp in seconds using `universal-time` (works identically
/// on native targets and inside Web Workers where `std::time::SystemTime` panics).
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
pub(crate) fn now_secs() -> u64 {
    universal_time::SystemTime::now()
        .duration_since(universal_time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
