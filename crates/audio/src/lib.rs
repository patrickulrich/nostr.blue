//! Audio vertical (`nostrblue-audio`):
//! Music, Podcasts 2.0, Radio, persistent audio player, V4V streaming/boosts,
//! and unified offline media downloads.

#![allow(non_snake_case)]

use std::sync::{Arc, Once};

use dioxus::prelude::ReadableExt;

pub use nostrblue_core::{error, hooks, lifecycle, map_query, platform, route_paths};

pub mod components;
pub mod routes;
pub mod services;
pub mod stores;
pub mod utils;

static INIT: Once = Once::new();

struct AudioDownloadsRuntimePort;

impl lifecycle::DownloadsRuntimePort for AudioDownloadsRuntimePort {
    #[cfg(feature = "native")]
    fn local_url_for_rel(&self, rel: &str) -> Option<String> {
        stores::downloads::server::local_url_for_rel(rel)
    }

    #[cfg(feature = "native")]
    fn media_dir(&self) -> std::path::PathBuf {
        stores::downloads::resolver::media_dir()
    }

    fn is_wifi_only(&self) -> bool {
        stores::downloads::store::DOWNLOADS.peek().settings.wifi_only
    }
}

/// Idempotently register `nostrblue-audio` runtime hooks.
pub fn init() {
    INIT.call_once(|| {
        lifecycle::register_downloads_runtime_port(Arc::new(AudioDownloadsRuntimePort));
    });
}
