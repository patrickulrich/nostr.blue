//! Marmot MLS encrypted group messaging engine extracted from `nostrblue-protocol`
//! to isolate OpenMLS pre-release churn, run inside a lazy Web Worker on Web WASM,
//! and enable fast standalone MLS security/interop testing.

pub mod marmot;
pub mod worker_dispatch;

pub use nostrblue_protocol::local_blob::{open_local_blob, seal_local_blob};
pub use nostrblue_protocol::marmot_media;
pub use nostrblue_protocol::marmot_types;
