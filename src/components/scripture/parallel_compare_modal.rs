//! Parallel Verse Comparison Modal — compares selected Bible verse(s) across
//! the reader's favorite, downloaded, and flagship English translations side-by-side.
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::Modal;
use crate::hooks::use_stale_guard;
use crate::routes::Route;
use crate::services::bible_api::{verse_to_plain_text, ChapterContent};
use crate::stores::bible_store::{
    self, DOWNLOADED_TRANSLATIONS, FAVORITE_TRANSLATIONS, RECOMMENDED_TRANSLATIONS,
};
use dioxus::prelude::*;

#[derive(Clone, Debug, PartialEq)]
struct ComparisonRow {
    translation_id: String,
    translation_name: String,
    verses: Vec<(u32, String)>,
}

#[component]
pub fn ParallelCompareModal(
    current_translation: String,
    book: String,
    book_name: String,
    chapter: u32,
    verses: Vec<u32>,
    on_close: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    let mut rows = use_signal(Vec::<ComparisonRow>::new);
    let mut loading = use_signal(|| true);
    let stale = use_stale_guard();

    use_effect(use_reactive(
        (&current_translation, &book, &chapter, &verses),
        move |(cur_t, b, ch, vs)| {
            let stamp = stale.bump();
            loading.set(true);
            rows.set(Vec::new());
            // Pick up to 6 distinct translations: current, favorites, downloaded, recommended.
            let mut ids = vec![cur_t.clone()];
            for id in FAVORITE_TRANSLATIONS
                .peek()
                .iter()
                .chain(DOWNLOADED_TRANSLATIONS.peek().iter())
            {
                if !ids.contains(id) {
                    ids.push(id.clone());
                }
            }
            for &rec in RECOMMENDED_TRANSLATIONS {
                if !ids.iter().any(|x| x == rec) {
                    ids.push(rec.to_string());
                }
            }
            ids.truncate(6);

            spawn(async move {
                let mut loaded = Vec::new();
                for tid in ids {
                    if stale.is_stale(stamp) {
                        return;
                    }
                    if let Ok(resp) = bible_store::load_chapter(&tid, &b, ch).await {
                        let mut extracted = Vec::new();
                        for &vnum in &vs {
                            if let Some(ChapterContent::Verse { content, .. }) =
                                resp.chapter.content.iter().find(|c| c.verse_number() == Some(vnum))
                            {
                                extracted.push((vnum, verse_to_plain_text(content)));
                            }
                        }
                        if !extracted.is_empty() {
                            loaded.push(ComparisonRow {
                                translation_id: tid,
                                translation_name: resp.translation.english_name,
                                verses: extracted,
                            });
                        }
                    }
                }
                if !stale.is_stale(stamp) {
                    rows.set(loaded);
                    loading.set(false);
                }
            });
        },
    ));

    let ref_label = crate::services::bible_api::format_selected_verses_reference(
        &book_name,
        chapter,
        &verses,
        "Parallel",
    );

    rsx! {
        Modal {
            open,
            size: ModalSize::Lg,
            class: "max-h-[82vh] overflow-hidden flex flex-col".to_string(),
            on_close: Some(EventHandler::new(move |_| on_close.call(()))),
            div { class: "flex items-center justify-between p-4 border-b border-border shrink-0",
                div {
                    DialogTitle { class: "text-lg font-bold", "Compare Translations" }
                    p { class: "text-xs text-muted-foreground", "{ref_label}" }
                }
                button {
                    r#type: "button",
                    class: "p-1 hover:bg-accent rounded-lg transition",
                    aria_label: "Close",
                    onclick: move |_| on_close.call(()),
                    crate::components::icons::XMarkAlt2Icon { class: "w-5 h-5".to_string() }
                }
            }
            div { class: "p-4 overflow-y-auto scrollbar-styled space-y-3",
                if *loading.read() {
                    div { class: "space-y-3 animate-pulse",
                        for i in 0..4 {
                            div { key: "{i}", class: "h-24 bg-muted rounded-xl" }
                        }
                    }
                } else if rows.read().is_empty() {
                    p { class: "text-center py-8 text-sm text-muted-foreground",
                        "Could not load parallel translations for this passage."
                    }
                } else {
                    for row in rows.read().iter() {
                        {
                            let is_current = row.translation_id == current_translation;
                            let first_v = verses.first().copied();
                            rsx! {
                                div {
                                    key: "{row.translation_id}",
                                    class: if is_current {
                                        "p-4 rounded-xl border-2 border-primary/50 bg-primary/5 space-y-2"
                                    } else {
                                        "p-4 rounded-xl border border-border bg-card space-y-2"
                                    },
                                    div { class: "flex items-center justify-between gap-2",
                                        div { class: "flex items-center gap-2 min-w-0",
                                            span { class: "px-2 py-0.5 rounded bg-muted font-mono text-xs font-semibold",
                                                "{row.translation_id}"
                                            }
                                            span { class: "text-xs text-muted-foreground truncate",
                                                "{row.translation_name}"
                                            }
                                        }
                                        if !is_current {
                                            Link {
                                                to: Route::FaithBibleChapter {
                                                    translation: row.translation_id.clone(),
                                                    book: book.clone(),
                                                    chapter,
                                                    verse: first_v,
                                                },
                                                onclick: move |_| on_close.call(()),
                                                class: "text-xs font-medium text-primary hover:underline shrink-0",
                                                "Read in {row.translation_id} →"
                                            }
                                        }
                                    }
                                    p { class: "font-serif text-base leading-relaxed text-foreground",
                                        for (vnum, vtext) in row.verses.iter() {
                                            span { key: "{row.translation_id}-{vnum}",
                                                sup { class: "text-[11px] text-amber-700 dark:text-amber-400 mr-1 font-sans", "{vnum}" }
                                                "{vtext} "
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
