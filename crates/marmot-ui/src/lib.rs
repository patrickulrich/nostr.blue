//! Standalone Marmot / MLS encrypted messaging vertical (`/marmot/*`) and
//! embedded Marmot chat workspace for `/dms`.
//!
//! Strictly isolated from root `Route`, `marmot_store`, and OpenMLS/MDK engine
//! crates: communicates with the host shell solely via `nostrblue_core::lifecycle`
//! (`MarmotUiPort`, `MARMOT_GROUPS`, `MARMOT_MESSAGES`, `MARMOT_PENDING_WELCOMES`,
//! `UNIFIED_CHAT_INDEX`, `UNIFIED_CHAT_ROWS`) and `nostrblue_core::route_paths`.

pub mod components;
pub mod routes;

/// Unique sentinel verified by `scripts/check-wasm-size.sh` to confirm the
/// `marmot` `wasm-split` chunk never leaks back into `main.wasm`.
pub const MARMOT_CHUNK_SENTINEL: &str = "marmot-mls-diagnostics-sentinel-v1";

/// Idempotent vertical initialization hook called when `chunk:marmot` mounts.
pub fn init() {
    let _ = MARMOT_CHUNK_SENTINEL;
}
