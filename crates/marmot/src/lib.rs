//! Marmot MLS encrypted group messaging and MIP-04 encrypted media crate
//! extracted from `nostrblue-protocol` to isolate OpenMLS pre-release churn
//! and enable fast standalone MLS security/interop testing.

pub mod marmot;
pub mod marmot_media;

pub use nostrblue_protocol::local_blob::{open_local_blob, seal_local_blob};
