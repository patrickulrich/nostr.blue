//! Mostro P2P Exchange UI vertical (`nostrblue-mostro-ui`).
//!
//! Keeps `crates/mostro` pure 0-Dioxus protocol while owning all Mostro UI
//! components, routes, reactive stores, push/deeplink services, and hooks.
//! Excluded from `playstore` builds.

#![allow(non_snake_case)]

use std::sync::{Arc, Once};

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

struct MostroKeySyncImpl;

impl lifecycle::MostroKeySyncPort for MostroKeySyncImpl {
    fn has_dedicated_mostro_mnemonic(&self) -> bool {
        stores::mostro::keys::has_dedicated_mostro_mnemonic()
    }

    fn stored_mnemonic(&self) -> Option<String> {
        stores::mostro::keys::stored_mnemonic()
    }

    fn restore_mnemonic(&self, words: &str) -> Result<(), String> {
        stores::mostro::keys::restore_mnemonic(words)
    }

    fn import_mnemonic(&self, words: &str) -> Result<(), String> {
        stores::mostro::keys::import_mnemonic(words)
    }
}

/// Idempotently register `nostrblue-mostro-ui` runtime hooks (including the
/// P2P relay provider for `nostrblue-core`'s relay pool, Mostro key sync, and
/// app-wide terms propagation).
pub fn init() {
    INIT.call_once(|| {
        nostrblue_core::lifecycle::register_p2p_relays_provider(|| {
            stores::mostro::try_get_node_config()
                .map(|cfg| cfg.relays)
                .unwrap_or_default()
        });
        nostrblue_core::lifecycle::register_mostro_key_sync_port(Arc::new(MostroKeySyncImpl));
        nostrblue_core::lifecycle::register_app_terms_accepted_hook(|_pk| {
            *stores::mostro::nip78::P2P_TERMS_ACCEPTED.write() = Some(true);
            *stores::mostro::nip78::P2P_TERMS_VERSION_ACCEPTED.write() =
                Some(stores::mostro::nip78::P2P_TERMS_VERSION);
        });
    });
}
