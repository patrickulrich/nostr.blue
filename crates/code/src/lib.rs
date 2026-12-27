//! Decentralized Git Code Hosting vertical (`nostrblue-code`):
//! NIP-34 repositories, issues, pull requests, reviews, discussions, bounties,
//! NIP-C0 snippets, GRASP servers, and Pages.

#![allow(non_snake_case)]

use std::sync::Once;

pub use nostrblue_core::{error, lifecycle, platform, route_paths};

pub mod components;
pub mod hooks;
pub mod routes;
pub mod services;
pub mod stores;
pub mod utils;

static INIT: Once = Once::new();

/// Idempotently register `nostrblue-code` runtime hooks.
pub fn init() {
    INIT.call_once(|| {});
}
