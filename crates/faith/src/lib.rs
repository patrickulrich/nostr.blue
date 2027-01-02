//! Faith & Scripture vertical (`nostrblue-faith`): Bible & Quran readers,
//! scripture search, journal, community highlights, audio recitation, and verse cards.

#![allow(non_snake_case)]

use std::sync::{Arc, Once};

use dioxus::prelude::*;

pub use nostrblue_core::{error, lifecycle, map_query, platform, route_paths, utils};

pub mod components;
pub mod hooks;
pub mod routes;
pub mod services;
pub mod stores;

static INIT: Once = Once::new();

struct FaithScripturePlacesPort;

impl lifecycle::ScripturePlacesPort for FaithScripturePlacesPort {
    fn load_chapter_places(
        &self,
        book: String,
        chapter: u32,
    ) -> lifecycle::LocalBoxFuture<'static, Result<Vec<lifecycle::ScripturePlaceSummary>, String>>
    {
        Box::pin(async move {
            let context = stores::faith_store::load_chapter_context(&book, chapter).await?;
            Ok(context
                .chapter
                .places
                .into_iter()
                .filter_map(|p| {
                    Some(lifecycle::ScripturePlaceSummary {
                        id: p.id,
                        name: p.name,
                        latitude: p.latitude?,
                        longitude: p.longitude?,
                        verses: p.verses,
                    })
                })
                .collect())
        })
    }
}

/// Idempotently register `nostrblue-faith`'s runtime hooks (account reset &
/// `VerseCardModal` / `ScripturePlacesPort` ports) with `nostrblue-core` / `nostrblue-shared-ui`.
pub fn init() {
    INIT.call_once(|| {
        lifecycle::register_scripture_places_port(Arc::new(FaithScripturePlacesPort));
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
