//! Video, Verts, and NIP-53 Live Streaming vertical (`nostrblue-video-live`).

#![allow(non_snake_case)]

pub use nostrblue_core::stores::relay;
pub use nostrblue_core::{error, hooks, lifecycle, map_query, platform, route_paths, utils};

pub mod components;
pub mod routes;
pub mod stores;

pub fn init() {}
