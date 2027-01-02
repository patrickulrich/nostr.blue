//! Unified on-device media downloads layer (podcasts, music, scripture)
//! across Native (SQLite WAL v2 on Android + Linux Desktop) and Web WASM
//! (Origin Private File System manual downloads).

pub mod identity;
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
