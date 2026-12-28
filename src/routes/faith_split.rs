//! Faith & Scripture vertical route wrappers and coarse `wasm-split` boundary.
//!
//! All `nostrblue_faith` routes, stores, and RSX templates live behind
//! `FAITH_LOADER` so first-visit `main.wasm` pays zero bytes for Bible/Quran
//! readers and scripture tools until the user navigates to `/faith*` or opens a
//! scripture verse card / chapter places lookup.

use std::sync::Once;

use dioxus::prelude::*;

use crate::components::lazy_vertical::LazyVerticalBoundary;
use crate::define_vertical_loader;

#[derive(Clone, PartialEq)]
pub enum FaithChunkArgs {
    Home {
        tab: Option<String>,
    },
    BibleChapter {
        translation: String,
        book: String,
        chapter: u32,
        verse: Option<u32>,
    },
    BibleSearch,
    QuranSearch,
    QuranSurah {
        surah: u32,
        ayah: Option<u32>,
    },
    VerseCardModal {
        verse_text: String,
        reference: String,
        initial_reflection: Option<String>,
        share_url: Option<String>,
        is_quran: bool,
        on_close: EventHandler<()>,
    },
    EnsureInit,
}

static FAITH_CHUNK_INIT: Once = Once::new();

fn clear_faith_stores() {
    nostrblue_faith::stores::bible_store::clear_store();
    nostrblue_faith::stores::quran_store::clear_store();
    nostrblue_faith::stores::faith_store::clear_store();
}

fn ensure_faith_chunk_initialized() {
    FAITH_CHUNK_INIT.call_once(|| {
        nostrblue_faith::init();
        nostrblue_core::lifecycle::register_vertical_signal_reset_hook(clear_faith_stores);
    });
}

#[cfg(test)]
pub(crate) fn ensure_faith_chunk_initialized_for_test() {
    ensure_faith_chunk_initialized();
}

#[component]
fn FaithChunkRoot(args: FaithChunkArgs) -> Element {
    ensure_faith_chunk_initialized();
    match args {
        FaithChunkArgs::Home { tab } => rsx! {
            nostrblue_faith::routes::FaithHome { tab }
        },
        FaithChunkArgs::BibleChapter {
            translation,
            book,
            chapter,
            verse,
        } => rsx! {
            nostrblue_faith::routes::FaithBibleChapter {
                translation,
                book,
                chapter,
                verse,
            }
        },
        FaithChunkArgs::BibleSearch => rsx! {
            nostrblue_faith::routes::FaithBibleSearch {}
        },
        FaithChunkArgs::QuranSearch => rsx! {
            nostrblue_faith::routes::FaithQuranSearch {}
        },
        FaithChunkArgs::QuranSurah { surah, ayah } => rsx! {
            nostrblue_faith::routes::FaithQuranSurah { surah, ayah }
        },
        FaithChunkArgs::VerseCardModal {
            verse_text,
            reference,
            initial_reflection,
            share_url,
            is_quran,
            on_close,
        } => rsx! {
            nostrblue_faith::components::scripture::VerseCardModal {
                verse_text,
                reference,
                initial_reflection,
                share_url,
                is_quran,
                on_close,
            }
        },
        FaithChunkArgs::EnsureInit => rsx! {},
    }
}

fn render_faith_chunk(args: FaithChunkArgs) -> Element {
    if matches!(args, FaithChunkArgs::EnsureInit) {
        ensure_faith_chunk_initialized();
        return rsx! {};
    }
    rsx! { FaithChunkRoot { args } }
}

define_vertical_loader!(
    pub static FAITH_LOADER: FaithChunkArgs,
    module = "faith",
    entry = render_faith_chunk
);

/// Ensure the `faith` split chunk is downloaded and `nostrblue_faith::init()`
/// has registered its runtime ports (e.g. `ScripturePlacesPort`).
pub async fn ensure_faith_loaded() -> bool {
    if !FAITH_LOADER.load().await {
        return false;
    }
    FAITH_LOADER.try_call(FaithChunkArgs::EnsureInit).is_some()
}

#[component]
pub fn FaithHome(tab: Option<String>) -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: FAITH_LOADER,
            args: FaithChunkArgs::Home { tab },
            label: "Faith & Scripture".to_string(),
        }
    }
}

#[component]
pub fn FaithBibleChapter(
    translation: String,
    book: String,
    chapter: u32,
    verse: Option<u32>,
) -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: FAITH_LOADER,
            args: FaithChunkArgs::BibleChapter {
                translation,
                book,
                chapter,
                verse,
            },
            label: "Bible".to_string(),
        }
    }
}

#[component]
pub fn FaithBibleSearch() -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: FAITH_LOADER,
            args: FaithChunkArgs::BibleSearch,
            label: "Bible Search".to_string(),
        }
    }
}

#[component]
pub fn FaithQuranSearch() -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: FAITH_LOADER,
            args: FaithChunkArgs::QuranSearch,
            label: "Quran Search".to_string(),
        }
    }
}

#[component]
pub fn FaithQuranSurah(surah: u32, ayah: Option<u32>) -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: FAITH_LOADER,
            args: FaithChunkArgs::QuranSurah { surah, ayah },
            label: "Quran".to_string(),
        }
    }
}

#[component]
pub fn VerseCardModalLazy(
    verse_text: String,
    reference: String,
    initial_reflection: Option<String>,
    share_url: Option<String>,
    is_quran: bool,
    on_close: EventHandler<()>,
) -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: FAITH_LOADER,
            args: FaithChunkArgs::VerseCardModal {
                verse_text,
                reference,
                initial_reflection,
                share_url,
                is_quran,
                on_close,
            },
            label: "Verse Card".to_string(),
            compact: true,
        }
    }
}
