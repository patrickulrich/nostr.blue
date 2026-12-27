//! Faith & Scripture vertical (`nostrblue-faith`): Bible & Quran readers,
//! scripture search, journal, community highlights, audio recitation, and verse cards.

#![allow(non_snake_case)]

use std::sync::Once;

use dioxus::prelude::*;

pub use nostrblue_core::{error, lifecycle, map_query, platform, route_paths, utils};

pub mod components;
pub mod hooks;
pub mod routes;
pub mod services;
pub mod stores;

static INIT: Once = Once::new();

/// Idempotently register `nostrblue-faith`'s runtime hooks (account reset &
/// `VerseCardModal` port) with `nostrblue-core` / `nostrblue-shared-ui`.
pub fn init() {
    INIT.call_once(|| {
        nostrblue_shared_ui::register_verse_card_modal_renderer(|props| {
            rsx! {
                components::scripture::VerseCardModal {
                    verse_text: props.verse_text,
                    reference: props.reference,
                    initial_reflection: props.initial_reflection,
                    share_url: props.share_url,
                    is_quran: props.is_quran,
                    on_close: props.on_close,
                }
            }
        });
    });
}
