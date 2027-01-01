//! Marmot MLS encrypted group messaging engine powered directly by MDK
//! (`cgka-engine`, `transport-nostr-peeler`, `marmot-pairing`) over a unified
//! pure-Rust dirty-partition [`mdk_storage::MarmotEngineStorage`].
//!
//! Runs inside a lazy Web Worker (`/marmot-worker.js`) on Web WASM and inside
//! `tokio::task::spawn_blocking` backed by encrypted workspace SQLite
//! ([`native_store::NativeMarmotStore`]) on native Desktop & Android targets.

pub mod facade;
pub mod mdk_facade;
pub mod mdk_storage;
#[cfg(not(target_arch = "wasm32"))]
pub mod native_store;
pub mod push_v2;
pub mod worker_dispatch;

pub use nostrblue_protocol::local_blob::{open_local_blob, seal_local_blob};
pub use nostrblue_protocol::marmot_media;
pub use nostrblue_protocol::marmot_types;
