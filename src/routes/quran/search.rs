//! Quran Search Page
//! Search through the surahs read so far, then the API
use crate::components::scripture::{HighlightedSnippet, ScriptureSearchLayout};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::Route;
use crate::stores::quran_store::{
    self, cached_surah_count, search_cached_ayahs, QuranSearchResult,
};
use dioxus::prelude::*;

#[component]
pub fn QuranSearch() -> Element {
    let query = use_signal(String::new);
    let results = use_signal(Vec::<QuranSearchResult>::new);
    let has_searched = use_signal(|| false);
    let searching = use_signal(|| false);
    // What the results were found for, so the marks stay on them while the
    // box is typed in.
    let searched_for = use_signal(String::new);
    let stale = use_stale_guard();
    let cached_count = cached_surah_count();

    // The surahs already read answer at once; the API answers for the rest,
    // in the reader's translation. A search is the current one until the
    // next: an answer that comes back for an earlier one is dropped.
    let on_search = use_callback(move |()| {
        let mut results = results;
        let mut has_searched = has_searched;
        let mut searching = searching;
        let mut searched_for = searched_for;
        let q = query.read().trim().to_string();
        if q.chars().count() < 3 {
            results.set(Vec::new());
            has_searched.set(false);
            return;
        }
        let cached = search_cached_ayahs(&q, 50);
        if !cached.is_empty() {
            searched_for.set(q);
            results.set(cached);
            has_searched.set(true);
            return;
        }
        let edition = quran_store::CURRENT_TRANSLATION.read().clone();
        let stamp = stale.bump();
        spawn(async move {
            searching.set(true);
            let found = match crate::services::quran_api::fetch_search(&q, "all", &edition).await {
                Ok(data) => data
                    .matches
                    .iter()
                    .map(|m| QuranSearchResult {
                        surah: m.surah.number,
                        surah_name: m.surah.english_name.clone(),
                        ayah: m.number,
                        ayah_in_surah: m.number_in_surah,
                        text: m.text.clone(),
                        edition: m.edition.identifier.clone(),
                    })
                    .collect(),
                Err(e) => {
                    log::error!("Quran search failed: {}", e);
                    Vec::new()
                }
            };
            if stale.is_stale(stamp) {
                return;
            }
            searched_for.set(q);
            results.set(found);
            has_searched.set(true);
            searching.set(false);
        });
    });

    let cached_line = format!("Searching {cached_count} cached surahs + API fallback");

    rsx! {
        ScriptureSearchLayout {
            title: "Search Quran".to_string(),
            back_to: Route::QuranHome {},
            placeholder: "Search ayahs... (min 3 characters)".to_string(),
            query,
            on_search,
            hint: rsx! {
                if *searching.read() {
                    p { "Searching..." }
                } else if cached_count == 0 {
                    p { "No surahs cached yet. Search will use the API." }
                } else {
                    p { "{cached_line}" }
                }
            },
            has_searched: *has_searched.read(),
            result_count: results.read().len(),
            empty: rsx! {
                div { class: "text-center py-12 text-muted-foreground",
                    p { "No results found" }
                    p { class: "text-sm mt-1", "Try different keywords or read surahs first to build cache." }
                }
            },
            for result in results.read().iter() {
                SearchResultCard {
                    key: "{result.surah}-{result.ayah_in_surah}-{result.edition}",
                    result: result.clone(),
                    query: searched_for.read().clone(),
                }
            }
        }
    }
}

#[component]
fn SearchResultCard(result: QuranSearchResult, query: String) -> Element {
    rsx! {
        Link {
            to: Route::QuranSurah { surah: result.surah },
            class: "block p-4 bg-card border border-border rounded-lg hover:border-primary/50 hover:bg-accent/50 transition",
            div { class: "flex items-center gap-2 text-sm text-muted-foreground mb-1",
                span { class: "font-medium text-foreground", "{result.surah_name}" }
                span { "·" }
                span { "Ayah {result.ayah_in_surah}" }
            }
            div { class: "text-sm leading-relaxed",
                HighlightedSnippet { text: result.text.clone(), query }
            }
        }
    }
}
