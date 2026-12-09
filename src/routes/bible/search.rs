//! Bible Search Page
//! Search through the chapters read so far
use crate::components::scripture::{HighlightedSnippet, ScriptureSearchLayout};
use crate::routes::Route;
use crate::stores::bible_store::{cached_chapter_count, search_cached_verses, BibleSearchResult};
use dioxus::prelude::*;

/// Bible Search Page
#[component]
pub fn BibleSearch() -> Element {
    let query = use_signal(String::new);
    let results = use_signal(Vec::<BibleSearchResult>::new);
    let has_searched = use_signal(|| false);
    // What the results were found for, so the marks stay on them while the
    // box is typed in.
    let searched_for = use_signal(String::new);
    let cached_count = cached_chapter_count();

    let on_search = use_callback(move |()| {
        let mut results = results;
        let mut has_searched = has_searched;
        let mut searched_for = searched_for;
        let q = query.read().trim().to_string();
        if q.chars().count() >= 3 {
            results.set(search_cached_verses(&q, 50));
            searched_for.set(q);
            has_searched.set(true);
        } else {
            results.set(Vec::new());
            has_searched.set(false);
            searched_for.set(String::new());
        }
    });

    rsx! {
        ScriptureSearchLayout {
            title: "Search Bible".to_string(),
            back_to: Route::BibleHome {},
            placeholder: "Search verses... (min 3 characters)".to_string(),
            query,
            on_search,
            hint: rsx! {
                if cached_count == 0 {
                    p { "No chapters cached yet. Browse some chapters first to enable search." }
                } else {
                    p {
                        "Searching {cached_count} cached chapters. "
                        span { class: "text-xs", "Browse more chapters to expand searchable content." }
                    }
                }
            },
            has_searched: *has_searched.read(),
            result_count: results.read().len(),
            empty: rsx! {
                div { class: "text-center py-12",
                    p { class: "text-muted-foreground font-medium", "No results found" }
                    p { class: "text-sm text-muted-foreground mt-1",
                        "Try a different search term or browse more chapters."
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

/// Search result card
#[component]
fn SearchResultCard(result: BibleSearchResult, query: String) -> Element {
    let reference = format!(
        "{} {}:{} ({})",
        result.book_name, result.chapter, result.verse, result.translation,
    );
    rsx! {
        Link {
            to: Route::BibleChapter {
                translation: result.translation.clone(),
                book: result.book.clone(),
                chapter: result.chapter,
            },
            class: "block p-4 bg-card border border-border rounded-lg hover:border-primary/50 transition",
            p { class: "font-medium text-sm text-primary mb-1", "{reference}" }
            p { class: "text-sm text-muted-foreground line-clamp-3",
                HighlightedSnippet { text: result.text.clone(), query }
            }
        }
    }
}
