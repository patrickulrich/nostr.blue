//! Audio vertical (`nostrblue-audio`):
//! Music, Podcasts 2.0, Radio, persistent audio player, V4V streaming/boosts,
//! and unified offline media downloads.

#![allow(non_snake_case)]

use std::sync::Once;

pub use nostrblue_core::{error, hooks, lifecycle, map_query, platform, route_paths};

pub mod components;
pub mod routes;
pub mod services;
pub mod stores;
pub mod utils;

static INIT: Once = Once::new();

/// Idempotently register `nostrblue-audio` runtime hooks.
pub fn init() {
    INIT.call_once(|| {});
}
