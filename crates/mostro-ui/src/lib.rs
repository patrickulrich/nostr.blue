//! Mostro P2P Exchange UI vertical (`nostrblue-mostro-ui`).
//!
//! Keeps `crates/mostro` pure 0-Dioxus protocol while owning all Mostro UI
//! components, routes, reactive stores, push/deeplink services, and hooks.
//! Excluded from `playstore` builds.

#![allow(non_snake_case)]

use std::sync::Once;

pub use nostrblue_core::stores::relay;
pub use nostrblue_core::{error, lifecycle, map_query, platform, route_paths};

pub mod components;
pub mod hooks;
pub mod routes;
pub mod services;
pub mod stores;

pub mod utils {
    pub use nostrblue_core::utils::*;

    pub mod nips {
        pub use nostrblue_core::utils::nips::*;
        pub use nostrblue_mostro::nip69;
    }
    pub use nostrblue_mostro::nip69;
}

static INIT: Once = Once::new();

/// Idempotently register `nostrblue-mostro-ui` runtime hooks (including the
/// P2P relay provider for `nostrblue-core`'s relay pool).
pub fn init() {
    INIT.call_once(|| {
        nostrblue_core::lifecycle::register_p2p_relays_provider(|| {
            stores::mostro::try_get_node_config()
                .map(|cfg| cfg.relays)
                .unwrap_or_default()
        });
    });
}
