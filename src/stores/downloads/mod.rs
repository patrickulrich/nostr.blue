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

pub use nostrblue_events_places::stores::downloads::maps;
#[allow(unused_imports)]
pub use nostrblue_audio::stores::downloads::{identity, model, progress, store};

#[cfg(feature = "native")]
#[allow(unused_imports)]
pub use nostrblue_audio::stores::downloads::{db, manager, resolver, server, sync};
#[cfg(feature = "web")]
#[allow(unused_imports)]
pub use nostrblue_audio::stores::downloads::web_media;
