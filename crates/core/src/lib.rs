//! Core Nostr client, relay pool, auth/session, reactive stores, shared
//! services, hooks, typed route paths, and runtime lifecycle hook registries
//! for `nostr.blue`.

#![allow(non_snake_case)]

pub use nostrblue_platform as platform;

pub mod error;
pub mod feed_definition;
pub mod hooks;
pub mod lifecycle;
pub mod map_query;
pub mod prefs_types;
pub mod route_paths;
pub mod services;
pub mod stores;
pub mod utils;

pub use error::{NostrBlueError, Result};
pub use map_query::{MapQuery, Parameters};
pub use route_paths::RoutePath;
