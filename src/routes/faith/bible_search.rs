//! Faith Bible Search & Instant Reference Jump
//!
//! Combines:
//! 1. Live direct reference jump (`John 3:16`, `1 Cor 13:4-7`, `Ps 23`)
//! 2. Full-Bible offline search across downloaded translations + in-memory cached chapters
use crate::components::scripture::{HighlightedSnippet, ScriptureSearchLayout};
use crate::hooks::use_stale_guard;
use crate::routes::Route;
use crate::services::bible_api::parse_bible_reference;
use crate::stores::bible_store::{
    self, cached_chapter_count, BibleSearchResult, CURRENT_TRANSLATION, DOWNLOADED_TRANSLATIONS,
    DOWNLOAD_IN_PROGRESS,
};
use dioxus::prelude::*;

#[component]
pub fn FaithBibleSearch() -> Element {
    let query = use_signal(String::new);
    let mut results = use_signal(Vec::<BibleSearchResult>::new);
    let mut has_searched = use_signal(|| false);
    let mut searching = use_signal(|| false);
    let mut searched_for = use_signal(String::new);
    let stale = use_stale_guard();

    let downloaded = DOWNLOADED_TRANSLATIONS.read().clone();
    let cached_count = cached_chapter_count();
    let current_translation = CURRENT_TRANSLATION.read().clone();
    let downloading = DOWNLOAD_IN_PROGRESS.read().clone();

    let live_q = query.read().clone();
    let parsed_ref = parse_bible_reference(&live_q);

    let on_search = use_callback(move |()| {
        let q = query.read().trim().to_string();
        if q.chars().count() < 3 {
            results.set(Vec::new());
            has_searched.set(false);
            searched_for.set(String::new());
            return;
        }
        let stamp = stale.bump();
        searching.set(true);
        spawn(async move {
            let found = bible_store::search_all_verses(&q, None, 80).await;
            if stale.is_stale(stamp) {
                return;
            }
            results.set(found);
            searched_for.set(q);
            has_searched.set(true);
            searching.set(false);
        });
    });

    let dl_trans = current_translation.clone();

    rsx! {
        ScriptureSearchLayout {
            title: "Search Bible".to_string(),
            back_to: Route::FaithHome { tab: None },
            placeholder: "Jump to \"John 3:16\" or search verses (min 3 chars)...".to_string(),
            query,
            on_search,
            hint: rsx! {
                div { class: "space-y-2.5",
                    if let Some(ref parsed) = parsed_ref {
                        Link {
                            to: Route::FaithBibleChapter {
                                translation: current_translation.clone(),
                                book: parsed.book_id.to_string(),
                                chapter: parsed.chapter,
                                verse: parsed.verse,
                            },
                            class: "flex items-center justify-between gap-3 p-3 rounded-xl bg-amber-500/12 border border-amber-500/30 hover:bg-amber-500/20 transition text-foreground",
                            div {
                                p { class: "text-[11px] uppercase tracking-wide font-semibold text-amber-800 dark:text-amber-300",
                                    "Jump directly to passage"
                                }
                                p { class: "font-semibold text-sm",
                                    "{parsed.display()} ({current_translation})"
                                }
                            }
                            span { class: "text-xs font-semibold text-amber-800 dark:text-amber-300 shrink-0",
                                "Open →"
                            }
                        }
                    }

                    if *searching.read() {
                        p { "Searching downloaded & cached Bible chapters..." }
                    } else if !downloaded.is_empty() {
                        p {
                            "Full-Bible offline search active across {downloaded.len()} downloaded translation(s) + {cached_count} cached chapter(s)."
                        }
                    } else {
                        div { class: "flex flex-wrap items-center justify-between gap-2 p-2.5 rounded-lg bg-muted/50 border border-border/70",
                            p { class: "text-xs",
                                if cached_count == 0 {
                                    "Download {current_translation} for instant offline search across all 66 books."
                                } else {
                                    "Searching {cached_count} cached chapters. Download {current_translation} for full-Bible search."
                                }
                            }
                            button {
                                r#type: "button",
                                disabled: downloading.is_some(),
                                class: "px-3 py-1 rounded-lg bg-primary text-primary-foreground text-xs font-medium hover:bg-primary/90 disabled:opacity-50 transition",
                                onclick: move |_| {
                                    let id = dl_trans.clone();
                                    spawn(async move {
                                        let _ = bible_store::download_translation(&id).await;
                                    });
                                },
                                if downloading.as_deref() == Some(current_translation.as_str()) {
                                    "Downloading..."
                                } else {
                                    "Download {current_translation}"
                                }
                            }
                        }
                    }
                }
            },
            has_searched: *has_searched.read(),
            result_count: results.read().len(),
            empty: rsx! {
                div { class: "text-center py-12 space-y-1.5",
                    p { class: "text-muted-foreground font-medium", "No matching verses found" }
                    p { class: "text-xs text-muted-foreground",
                        "Try another keyword, jump directly by reference (e.g. \"Psalm 23\"), or download a translation for full-Bible offline search."
                    }
                }
            },
            for result in results.read().iter() {
                SearchResultCard {
                    key: "{result.translation}-{result.book}-{result.chapter}-{result.verse}",
                    result: result.clone(),
                    query: searched_for.read().clone(),
                }
            }
        }
    }
}

#[component]
fn SearchResultCard(result: BibleSearchResult, query: String) -> Element {
    let reference = format!(
        "{} {}:{} ({})",
        result.book_name, result.chapter, result.verse, result.translation,
    );
    rsx! {
        Link {
            to: Route::FaithBibleChapter {
                translation: result.translation.clone(),
                book: result.book.clone(),
                chapter: result.chapter,
                verse: Some(result.verse),
            },
            class: "block p-4 bg-card border border-border rounded-xl hover:border-amber-500/50 transition",
            p { class: "font-semibold text-sm text-amber-800 dark:text-amber-300 mb-1",
                "{reference}"
            }
            p { class: "text-sm text-foreground/90 font-serif leading-relaxed line-clamp-3",
                HighlightedSnippet { text: result.text.clone(), query }
            }
        }
    }
}
