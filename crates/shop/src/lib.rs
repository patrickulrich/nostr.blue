//! Decentralized Marketplace vertical (`nostrblue-shop`):
//! NIP-99 listings & variation families, Event Markets, read-only NIP-15
//! stalls/auctions, multi-asset checkout (Lightning/Cashu/BCH/Scruple/NIP-A3),
//! encrypted NIP-17 order messaging, and Seller Studio.

#![allow(non_snake_case)]

use std::sync::Once;

pub use nostrblue_core::{error, hooks, lifecycle, map_query, platform, route_paths, services, utils};

pub mod components;
pub mod routes;
pub mod stores;

static INIT: Once = Once::new();

/// Idempotently register `nostrblue-shop`'s runtime hooks.
pub fn init() {
    INIT.call_once(|| {
        crate::stores::shop_store::ensure_shop_reset_hook_registered();
    });
}
