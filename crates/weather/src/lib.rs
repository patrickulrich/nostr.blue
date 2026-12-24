//! Weather dashboard vertical (stores, components, and views) for nostr.blue.
//!
//! Decoupled from the root `Route` enum via `on_navigate_home: EventHandler<()>`
//! on [`WeatherSearchView`], establishing the zero-cycle vertical UI crate pattern.

pub mod components;
pub mod stores;
pub mod views;

pub use stores::{
    apply_synced_prefs, register_prefs_change_hook, reset_account_state, snapshot_syncable_prefs,
    WeatherPrefsData,
};
pub use views::{WeatherDetail, WeatherHome, WeatherSearchView};
