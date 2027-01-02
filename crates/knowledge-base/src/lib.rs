//! Knowledge Base vertical (`nostrblue-knowledge-base`):
//! NIP-23 long-form articles, NIP-54 Wiki, NKBIP-01/08 Publications,
//! NKBIP-03 Citations, NKBIP-04 Directories, semantic embeddings, and the
//! 8-family Protocol Specs directory (`/nips`).

#![allow(non_snake_case)]

use std::sync::Once;

pub use nostrblue_core::{error, hooks, lifecycle, platform, route_paths, utils};

pub mod components;
pub mod routes;
pub mod services;
pub mod stores;

static INIT: Once = Once::new();

/// Idempotently register `nostrblue-knowledge-base` runtime hooks.
pub fn init() {
    INIT.call_once(|| {});
}
