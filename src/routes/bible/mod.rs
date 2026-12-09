//! Bible Routes Module
//! Routes for the Bible reading app
mod chapter;
mod search;
use crate::components::scripture::{ChipStanding, TranslationChip, TranslationChipGroup};
use crate::components::translation_picker_modal::TranslationPickerModal;
use crate::stores::bible_store::{
    self, split_books_by_testament, Book, BIBLE_STORE_INITIALIZED, CURRENT_BOOKS,
    CURRENT_TRANSLATION, DOWNLOADED_TRANSLATIONS, FAVORITE_TRANSLATIONS, ALL_TRANSLATIONS,
    LOADING_BOOKS, LOADING_TRANSLATIONS, RECOMMENDED_TRANSLATIONS,
};
use crate::utils::format::safe_slice;
pub use chapter::BibleChapter;
use dioxus::prelude::*;
pub use search::BibleSearch;

#[component]
pub fn BibleHome() -> Element {
    let mut selected_translation = use_signal(|| bible_store::DEFAULT_TRANSLATION.to_string());
    let mut show_picker = use_signal(|| false);
    let mut active_tab = use_signal(|| "ot");

    use_effect(move || {
        if !*BIBLE_STORE_INITIALIZED.read() {
            spawn(async move {
                if let Err(e) = bible_store::initialize().await {
                    log::error!("Failed to initialize Bible store: {}", e);
                }
            });
        }
    });

    use_effect(move || {
        let translation = selected_translation.read().clone();
        let store_initialized = *BIBLE_STORE_INITIALIZED.read();
        let current_translation = CURRENT_TRANSLATION.read().clone();
        let books_loaded = !CURRENT_BOOKS.read().is_empty();
        if !store_initialized
            || translation == current_translation
            || (translation == bible_store::DEFAULT_TRANSLATION && books_loaded)
        {
            return;
        }
        spawn(async move {
            if let Err(e) = bible_store::load_books(&translation).await {
                log::error!("Failed to load books: {}", e);
            }
        });
    });

    let total_count = ALL_TRANSLATIONS.read().len();
    let chips = translation_chips();
    let books = CURRENT_BOOKS.read();
    let loading_translations = *LOADING_TRANSLATIONS.read();
    let loading_books = *LOADING_BOOKS.read();
    let testaments = split_books_by_testament(&books);

    rsx! {
        div { class: "max-w-5xl mx-auto p-4 space-y-6",
            div { class: "flex flex-col sm:flex-row sm:items-center sm:justify-between gap-4",
                h1 { class: "text-3xl font-bold", "Bible" }
                Link {
                    to: crate::routes::Route::BibleSearch {},
                    class: "px-4 py-2 bg-muted text-muted-foreground rounded-lg hover:bg-muted/80 transition text-sm font-medium inline-flex items-center gap-2",
                    svg {
                        xmlns: "http://www.w3.org/2000/svg",
                        class: "w-4 h-4",
                        fill: "none",
                        view_box: "0 0 24 24",
                        stroke: "currentColor",
                        stroke_width: "2",
                        path {
                            stroke_linecap: "round",
                            stroke_linejoin: "round",
                            d: "M21 21l-6-6m2-5a7 7 0 11-14 0 7 7 0 0114 0z",
                        }
                    }
                    "Search"
                }
            }

            div { class: "space-y-2",
                label { class: "text-sm font-medium text-muted-foreground", "Translation" }
                if loading_translations {
                    div { class: "h-10 bg-muted animate-pulse rounded-lg" }
                } else {
                    TranslationChipGroup {
                        chips,
                        selected: selected_translation.read().clone(),
                        on_select: move |id: String| selected_translation.set(id),
                        trailing: rsx! {
                            button {
                                class: "px-3 py-2 rounded-lg text-sm font-medium transition bg-muted/30 hover:bg-muted text-muted-foreground border border-dashed border-border",
                                onclick: move |_| show_picker.set(true),
                                "Browse all {total_count} translations..."
                            }
                        },
                    }
                }
            }

            div { class: "flex gap-2 border-b border-border",
                button {
                    class: if *active_tab.read() == "ot" { "px-4 py-2 font-medium border-b-2 border-primary text-primary" } else { "px-4 py-2 font-medium text-muted-foreground hover:text-foreground" },
                    onclick: move |_| active_tab.set("ot"),
                    "Old Testament"
                }
                button {
                    class: if *active_tab.read() == "nt" { "px-4 py-2 font-medium border-b-2 border-primary text-primary" } else { "px-4 py-2 font-medium text-muted-foreground hover:text-foreground" },
                    onclick: move |_| active_tab.set("nt"),
                    "New Testament"
                }
                if !testaments.apocrypha.is_empty() {
                    button {
                        class: if *active_tab.read() == "apoc" { "px-4 py-2 font-medium border-b-2 border-primary text-primary" } else { "px-4 py-2 font-medium text-muted-foreground hover:text-foreground" },
                        onclick: move |_| active_tab.set("apoc"),
                        "Apocrypha"
                    }
                }
            }

            if loading_books {
                div { class: "grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 gap-3",
                    for i in 0..20 {
                        div {
                            key: "{i}",
                            class: "h-20 bg-muted animate-pulse rounded-lg",
                        }
                    }
                }
            } else {
                div { class: "grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 gap-3",
                    {
                        let books_to_show = if *active_tab.read() == "ot" {
                            &testaments.old_testament
                        } else if *active_tab.read() == "apoc" {
                            &testaments.apocrypha
                        } else {
                            &testaments.new_testament
                        };
                        let current_translation = selected_translation.read().clone();
                        rsx! {
                            for book in books_to_show.iter() {
                                BookCard {
                                    key: "{book.id}",
                                    book: book.clone(),
                                    translation: current_translation.clone(),
                                }
                            }
                        }
                    }
                }
            }

            if let Some((last_trans, last_book, last_book_name, last_chapter)) = bible_store::LAST_POSITION
                .read()
                .clone()
            {
                div { class: "mt-8 p-4 bg-muted/50 rounded-lg",
                    div { class: "flex items-center justify-between",
                        div {
                            p { class: "text-sm text-muted-foreground", "Continue Reading" }
                            p { class: "font-medium",
                                {format!("{} {} ({})", last_book_name, last_chapter, last_trans)}
                            }
                        }
                        Link {
                            to: crate::routes::Route::BibleChapter {
                                translation: last_trans,
                                book: last_book,
                                chapter: last_chapter,
                            },
                            class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition text-sm font-medium",
                            "Continue"
                        }
                    }
                }
            }
        }

        if *show_picker.read() {
            TranslationPickerModal {
                show: show_picker,
                on_select: move |id: String| {
                    selected_translation.set(id);
                    show_picker.set(false);
                },
            }
        }
    }
}

/// The Bible's translation chips: its translations that are downloaded,
/// favorited or recommended, each once, where it stands.
fn translation_chips() -> Vec<TranslationChip> {
    let favorites = FAVORITE_TRANSLATIONS.read();
    let downloaded = DOWNLOADED_TRANSLATIONS.read();
    ALL_TRANSLATIONS
        .read()
        .iter()
        .filter_map(|translation| {
            let standing = if downloaded.contains(&translation.id) {
                ChipStanding::Downloaded
            } else if favorites.contains(&translation.id) {
                ChipStanding::Favorite
            } else if RECOMMENDED_TRANSLATIONS.contains(&translation.id.as_str()) {
                ChipStanding::Plain
            } else {
                return None;
            };
            Some(TranslationChip {
                id: translation.id.clone(),
                label: chip_label(translation),
                standing,
            })
        })
        .collect()
}

/// A translation as a chip has room for it: its short name, six bytes at
/// most, and its language where that is not English.
fn chip_label(translation: &bible_store::Translation) -> String {
    let language = if translation.language != "eng" {
        format!(" ({})", translation.language)
    } else {
        String::new()
    };
    format!("{}{}", safe_slice(&translation.short_name, 6), language)
}

#[component]
fn BookCard(book: Book, translation: String) -> Element {
    let mut expanded = use_signal(|| false);
    rsx! {
        div { class: "relative",
            button {
                class: "w-full p-3 bg-card border border-border rounded-lg hover:border-primary/50 hover:bg-accent/50 transition text-left",
                onclick: move |_| {
                    let current = *expanded.read();
                    expanded.set(!current);
                },
                div { class: "font-medium text-sm truncate", "{book.common_name}" }
                div { class: "text-xs text-muted-foreground mt-1", "{book.number_of_chapters} chapters" }
            }
            if *expanded.read() {
                div { class: "absolute top-full left-0 right-0 mt-1 p-2 bg-card border border-border rounded-lg shadow-lg z-20 max-h-48 overflow-y-auto",
                    div { class: "grid grid-cols-3 sm:grid-cols-4 md:grid-cols-5 gap-1",
                        for ch in 1..=book.number_of_chapters {
                            {
                                let book_id = book.id.clone();
                                let trans = translation.clone();
                                rsx! {
                                    Link {
                                        key: "{ch}",
                                        to: crate::routes::Route::BibleChapter {
                                            translation: trans,
                                            book: book_id,
                                            chapter: ch,
                                        },
                                        class: "w-8 h-8 flex items-center justify-center text-xs rounded hover:bg-primary hover:text-primary-foreground transition",
                                        "{ch}"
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
