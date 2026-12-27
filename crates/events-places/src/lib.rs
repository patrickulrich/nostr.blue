//! NIP-52 Calendar Events, Places, DeFlock, and Maps vertical
//! (`nostrblue-events-places`).

#![allow(non_snake_case)]

use std::sync::Once;

use dioxus::prelude::*;

pub use nostrblue_core::stores::relay;
pub use nostrblue_core::{error, hooks, lifecycle, map_query, platform, route_paths};

pub mod components;
pub mod routes;
pub mod services;
pub mod stores;
pub mod utils;

static INIT: Once = Once::new();

pub fn init() {
    INIT.call_once(|| {
        nostrblue_shared_ui::register_mini_map_renderer(|props| {
            rsx! {
                components::map::MiniMap {
                    point: props.point,
                    label: props.label,
                    query: props.query,
                }
            }
        });
    });
}
