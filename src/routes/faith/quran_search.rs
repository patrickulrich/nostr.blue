//! Faith Quran Search & Instant Surah/Ayah Jump
//!
//! Combines:
//! 1. Live direct reference jump (`2:255`, `Al-Baqara 255`, `Surah 36`)
//! 2. Offline downloaded editions + cached surahs + Al Quran Cloud API fallback
use crate::components::scripture::{HighlightedSnippet, ScriptureSearchLayout};
use crate::hooks::use_stale_guard;
use crate::routes::Route;
use crate::services::quran_api::parse_quran_reference;
use crate::stores::quran_store::{
    self, cached_surah_count, QuranSearchResult, CURRENT_TRANSLATION, DOWNLOADED_EDITIONS,
};
use dioxus::prelude::*;

#[component]
pub fn FaithQuranSearch() -> Element {
    let query = use_signal(String::new);
    let mut results = use_signal(Vec::<QuranSearchResult>::new);
    let mut has_searched = use_signal(|| false);
    let mut searching = use_signal(|| false);
    let mut searched_for = use_signal(String::new);
    let stale = use_stale_guard();

    let downloaded = DOWNLOADED_EDITIONS.read().clone();
    let cached_count = cached_surah_count();
    let live_q = query.read().clone();
    let parsed_ref = parse_quran_reference(&live_q);

    let on_search = use_callback(move |()| {
        let q = query.read().trim().to_string();
        if q.chars().count() < 3 {
            results.set(Vec::new());
            has_searched.set(false);
            searched_for.set(String::new());
            return;
        }
        let edition = CURRENT_TRANSLATION.read().clone();
        let stamp = stale.bump();
        searching.set(true);
        spawn(async move {
            let mut found = quran_store::search_all_ayahs(&q, None, 60).await;
            if found.is_empty()
                && let Ok(data) =
                    crate::services::quran_api::fetch_search(&q, "all", &edition).await
            {
                found = data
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
                    .collect();
            }
            if stale.is_stale(stamp) {
                return;
            }
            searched_for.set(q);
            results.set(found);
            has_searched.set(true);
            searching.set(false);
        });
    });

    rsx! {
        ScriptureSearchLayout {
            title: "Search Quran".to_string(),
            back_to: Route::FaithHome { tab: None },
            placeholder: "Jump to \"2:255\" or search ayahs (min 3 chars)...".to_string(),
            query,
            on_search,
            hint: rsx! {
                div { class: "space-y-2.5",
                    if let Some(ref parsed) = parsed_ref {
                        {
                            let s_name = quran_store::get_surah_ref(parsed.surah)
                                .map(|s| s.english_name.clone())
                                .unwrap_or_else(|| format!("Surah {}", parsed.surah));
                            let label = if let Some(a) = parsed.ayah {
                                format!("{s_name} ({}:{a})", parsed.surah)
                            } else {
                                format!("Surah {} · {s_name}", parsed.surah)
                            };
                            rsx! {
                                Link {
                                    to: Route::FaithQuranSurah {
                                        surah: parsed.surah,
                                        ayah: parsed.ayah,
                                    },
                                    class: "flex items-center justify-between gap-3 p-3 rounded-xl bg-emerald-500/12 border border-emerald-500/30 hover:bg-emerald-500/20 transition text-foreground",
                                    div {
                                        p { class: "text-[11px] uppercase tracking-wide font-semibold text-emerald-800 dark:text-emerald-300",
                                            "Jump directly to passage"
                                        }
                                        p { class: "font-semibold text-sm", "{label}" }
                                    }
                                    span { class: "text-xs font-semibold text-emerald-800 dark:text-emerald-300 shrink-0",
                                        "Open →"
                                    }
                                }
                            }
                        }
                    }

                    if *searching.read() {
                        p { "Searching Quran..." }
                    } else if !downloaded.is_empty() {
                        p {
                            "Searching {downloaded.len()} downloaded edition(s), {cached_count} cached surah(s), + API fallback."
                        }
                    } else {
                        p {
                            "Searching {cached_count} cached surah(s) + Al Quran Cloud API."
                        }
                    }
                }
            },
            has_searched: *has_searched.read(),
            result_count: results.read().len(),
            empty: rsx! {
                div { class: "text-center py-12 text-muted-foreground space-y-1",
                    p { class: "font-medium", "No matching ayahs found" }
                    p { class: "text-xs",
                        "Try different keywords or jump directly by Surah:Ayah (e.g. \"2:255\")."
                    }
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
            to: Route::FaithQuranSurah {
                surah: result.surah,
                ayah: Some(result.ayah_in_surah),
            },
            class: "block p-4 bg-card border border-border rounded-xl hover:border-emerald-500/50 hover:bg-accent/30 transition",
            div { class: "flex items-center gap-2 text-xs font-semibold text-emerald-800 dark:text-emerald-300 mb-1",
                span { "{result.surah_name}" }
                span { "·" }
                span { "{result.surah}:{result.ayah_in_surah}" }
            }
            div { class: "text-sm leading-relaxed text-foreground/90",
                HighlightedSnippet { text: result.text.clone(), query }
            }
        }
    }
}
