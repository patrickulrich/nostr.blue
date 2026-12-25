//! Unified on-device media downloads layer (podcasts, music, scripture)
//! across Native (SQLite WAL v2 on Android + Linux Desktop) and Web WASM
//! (Origin Private File System manual downloads).
//!
//! Structure:
//! - `identity`  — canonical track IDs, normalized feed URLs, legacy migration aliases
//! - `model`     — cross-platform DTOs, `MediaKind::{Podcast,Music,Scripture}`, pure planners
//! - `store`     — reactive global state + cross-platform actions & grouping queries
//! - `progress`  — continue-listening positions (native: SQLite, web: localStorage)
//! - `db`        — pooled SQLite WAL v2 persistence (native only)
//! - `manager`   — download engine: queue, streaming, Range resume, sidecar art/extras (native only)
//! - `resolver`  — remote → local URL rewriting for audio & artwork (native only)
//! - `server`    — embedded localhost HTTP server with Range support (desktop only)
//! - `sync`      — podcast library sync + auto-download + Android Auto mirrors (native only)
//! - `web_media` — browser OPFS manual download bridge (web only)

pub mod identity;
pub mod maps;
pub mod model;
pub mod progress;
pub mod store;

#[cfg(feature = "native")]
pub mod db;
#[cfg(feature = "native")]
pub mod manager;
#[cfg(feature = "native")]
pub mod resolver;
#[cfg(feature = "native")]
pub mod server;
#[cfg(feature = "native")]
pub mod sync;
#[cfg(feature = "web")]
pub mod web_media;
