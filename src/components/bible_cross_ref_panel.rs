//! Bible Cross-References Panel — powered by OpenBible `open-cross-ref`
//! (344,799 scored cross-references) with direct verse-jump links into `/faith`.
use crate::hooks::use_stale_guard;
use crate::routes::Route;
use crate::services::bible_api::{
    bible_book_display_name, fetch_cross_references, normalize_bible_book_id,
    CrossRefChapterResponse,
};
use dioxus::prelude::*;
use std::collections::HashSet;

fn format_ref(book: &str, chapter: u32, verse: u32, end_verse: Option<u32>) -> String {
    let name = bible_book_display_name(book);
    match end_verse {
        Some(ev) if ev > verse => format!("{name} {chapter}:{verse}-{ev}"),
        _ => format!("{name} {chapter}:{verse}"),
    }
}

fn ref_to_route(translation: &str, book: &str, chapter: u32, verse: u32) -> Route {
    let canonical_book = normalize_bible_book_id(book).unwrap_or(book);
    Route::FaithBibleChapter {
        translation: translation.to_string(),
        book: canonical_book.to_string(),
        chapter,
        verse: Some(verse),
    }
}

#[component]
pub fn BibleCrossRefPanel(
    translation: String,
    book: String,
    chapter: u32,
    #[props(default)] filter_verses: Vec<u32>,
) -> Element {
    let mut cross_ref_data: Signal<Option<Result<CrossRefChapterResponse, String>>> =
        use_signal(|| None);
    let mut loading = use_signal(|| false);
    let mut expanded_verses: Signal<HashSet<u32>> = use_signal(HashSet::new);
    let stale = use_stale_guard();

    use_effect(use_reactive((&book, &chapter), move |(b, ch)| {
        let stamp = stale.bump();
        loading.set(true);
        cross_ref_data.set(None);
        expanded_verses.write().clear();
        spawn(async move {
            let result = fetch_cross_references(&b, ch).await;
            if stale.is_stale(stamp) {
                return;
            }
            cross_ref_data.set(Some(result));
            loading.set(false);
        });
    }));

    rsx! {
        div { class: "space-y-4",
            if *loading.read() {
                div { class: "space-y-4 animate-pulse",
                    for i in 0..5 {
                        div {
                            key: "{i}",
                            class: "h-16 bg-muted rounded-lg",
                        }
                    }
                }
            } else {
                match &*cross_ref_data.read() {
                    None => rsx! {
                        div { class: "text-center py-8 text-muted-foreground text-sm",
                            "Loading cross-references..."
                        }
                    },
                    Some(Err(err)) => rsx! {
                        div { class: "text-center py-8",
                            p { class: "text-destructive text-sm font-medium", "Failed to load cross-references" }
                            p { class: "text-xs text-muted-foreground mt-1", "{err}" }
                        }
                    },
                    Some(Ok(data)) => {
                        let verses: Vec<_> = data
                            .chapter
                            .content
                            .iter()
                            .filter(|v| {
                                filter_verses.is_empty() || filter_verses.contains(&v.verse)
                            })
                            .collect();
                        let total_refs: usize = verses.iter().map(|v| v.references.len()).sum();
                        rsx! {
                            p { class: "text-xs text-muted-foreground",
                                "{total_refs} cross-references across {verses.len()} verse(s) — tap any reference to jump directly to that verse."
                            }
                            if verses.is_empty() {
                                div { class: "text-center py-8 text-sm text-muted-foreground",
                                    "No cross-references found for the selected verse(s)."
                                }
                            } else {
                                for verse in verses {
                                    {
                                        let verse_num = verse.verse;
                                        let refs = &verse.references;
                                        let is_expanded = expanded_verses.read().contains(&verse_num);
                                        let shown_count = if is_expanded { refs.len() } else { 6.min(refs.len()) };
                                        let has_more = refs.len() > 6;
                                        rsx! {
                                            div {
                                                key: "xref-{verse_num}",
                                                class: "p-3 rounded-xl bg-card border border-border/70 space-y-2",
                                                div { class: "flex items-center justify-between",
                                                    h4 { class: "text-xs font-semibold uppercase tracking-wide text-amber-700 dark:text-amber-400",
                                                        "Verse {verse_num}"
                                                    }
                                                    span { class: "text-[11px] text-muted-foreground",
                                                        "{refs.len()} refs"
                                                    }
                                                }
                                                div { class: "flex flex-wrap gap-1.5",
                                                    for xref in refs.iter().take(shown_count) {
                                                        {
                                                            let score = xref.score.unwrap_or(0);
                                                            let chip_class = if score > 500 {
                                                                "inline-block px-2.5 py-1 text-xs font-medium rounded-lg bg-amber-500/15 text-amber-900 dark:text-amber-200 hover:bg-amber-500/25 transition"
                                                            } else if score > 200 {
                                                                "inline-block px-2.5 py-1 text-xs rounded-lg bg-muted/70 text-foreground hover:bg-muted transition"
                                                            } else {
                                                                "inline-block px-2.5 py-1 text-xs rounded-lg bg-muted/40 text-muted-foreground hover:bg-muted hover:text-foreground transition"
                                                            };
                                                            let label = format_ref(&xref.book, xref.chapter, xref.verse, xref.end_verse);
                                                            let route = ref_to_route(&translation, &xref.book, xref.chapter, xref.verse);
                                                            rsx! {
                                                                Link {
                                                                    to: route,
                                                                    class: "{chip_class}",
                                                                    "{label}"
                                                                }
                                                            }
                                                        }
                                                    }
                                                    if has_more && !is_expanded {
                                                        {
                                                            let more_count = refs.len() - 6;
                                                            rsx! {
                                                                button {
                                                                    r#type: "button",
                                                                    class: "px-2.5 py-1 text-xs rounded-lg border border-dashed border-border hover:bg-muted transition text-muted-foreground",
                                                                    onclick: move |_| {
                                                                        expanded_verses.write().insert(verse_num);
                                                                    },
                                                                    "+{more_count} more"
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
