//! Fast in-header Book/Chapter (Bible) & Surah (Quran) Jump Modals.
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::Modal;
use crate::routes::Route;
use crate::services::bible_api::parse_bible_reference;
use crate::services::quran_api::parse_quran_reference;
use crate::stores::bible_store::{self, split_books_by_testament, CURRENT_BOOKS};
use crate::stores::quran_store;
use dioxus::prelude::*;

/// Jump directly to any Bible book, chapter, or typed reference (`John 3:16`)
/// without leaving the chapter reader.
#[component]
pub fn BibleJumpModal(
    translation: String,
    current_book: String,
    on_close: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    let mut query = use_signal(String::new);
    let mut active_tab = use_signal(|| "ot");
    let mut picked_book = use_signal(|| Some(current_book.clone()));
    let navigator = use_navigator();

    let books = CURRENT_BOOKS.read().clone();
    let testaments = split_books_by_testament(&books);
    let q_val = query.read().clone();
    let parsed_ref = parse_bible_reference(&q_val);

    let filtered_books: Vec<_> = {
        let q_lower = q_val.trim().to_ascii_lowercase();
        if !q_lower.is_empty() {
            books
                .iter()
                .filter(|b| {
                    b.common_name.to_ascii_lowercase().contains(&q_lower)
                        || b.id.to_ascii_lowercase().contains(&q_lower)
                })
                .cloned()
                .collect()
        } else {
            match *active_tab.read() {
                "nt" => testaments.new_testament,
                "apoc" => testaments.apocrypha,
                _ => testaments.old_testament,
            }
        }
    };

    let selected_book_obj = picked_book
        .read()
        .as_deref()
        .and_then(|id| books.iter().find(|b| b.id == id))
        .cloned();

    rsx! {
        Modal {
            open,
            size: ModalSize::Lg,
            class: "max-h-[82vh] overflow-hidden flex flex-col".to_string(),
            on_close: Some(EventHandler::new(move |_| on_close.call(()))),
            div { class: "flex items-center justify-between p-4 border-b border-border shrink-0",
                DialogTitle { class: "text-lg font-bold", "Go to Passage" }
                button {
                    r#type: "button",
                    class: "p-1 hover:bg-accent rounded-lg transition",
                    aria_label: "Close",
                    onclick: move |_| on_close.call(()),
                    crate::components::icons::XMarkAlt2Icon { class: "w-5 h-5".to_string() }
                }
            }
            div { class: "p-4 space-y-3 border-b border-border shrink-0",
                input {
                    class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary",
                    placeholder: "Type a reference (e.g. John 3:16, Ps 23) or filter books...",
                    value: "{query}",
                    oninput: move |evt| query.set(evt.value()),
                }
                if let Some(ref pref) = parsed_ref {
                    {
                        let target = Route::FaithBibleChapter {
                            translation: translation.clone(),
                            book: pref.book_id.to_string(),
                            chapter: pref.chapter,
                            verse: pref.verse,
                        };
                        let label = pref.display();
                        rsx! {
                            button {
                                r#type: "button",
                                class: "w-full flex items-center justify-between px-4 py-2.5 rounded-xl bg-primary text-primary-foreground text-sm font-semibold hover:bg-primary/90 transition",
                                onclick: move |_| {
                                    on_close.call(());
                                    navigator.push(target.clone());
                                },
                                span { "Jump to {label} ({translation})" }
                                span { "→" }
                            }
                        }
                    }
                }
                if q_val.trim().is_empty() {
                    div { class: "flex gap-1.5",
                        for (id, label) in [("ot", "Old Testament"), ("nt", "New Testament")] {
                            button {
                                key: "{id}",
                                r#type: "button",
                                class: if *active_tab.read() == id {
                                    "px-3 py-1.5 rounded-lg bg-primary/15 text-primary text-xs font-semibold"
                                } else {
                                    "px-3 py-1.5 rounded-lg bg-muted text-muted-foreground text-xs font-medium hover:text-foreground"
                                },
                                onclick: move |_| active_tab.set(id),
                                "{label}"
                            }
                        }
                        if !bible_store::split_books_by_testament(&books).apocrypha.is_empty() {
                            button {
                                r#type: "button",
                                class: if *active_tab.read() == "apoc" {
                                    "px-3 py-1.5 rounded-lg bg-primary/15 text-primary text-xs font-semibold"
                                } else {
                                    "px-3 py-1.5 rounded-lg bg-muted text-muted-foreground text-xs font-medium hover:text-foreground"
                                },
                                onclick: move |_| active_tab.set("apoc"),
                                "Apocrypha"
                            }
                        }
                    }
                }
            }
            div { class: "flex-1 overflow-y-auto scrollbar-styled p-4 grid grid-cols-1 md:grid-cols-2 gap-4",
                div { class: "space-y-1 max-h-80 overflow-y-auto scrollbar-styled pr-1",
                    for b in filtered_books {
                        {
                            let bid = b.id.clone();
                            let is_sel = picked_book.read().as_deref() == Some(bid.as_str());
                            rsx! {
                                button {
                                    key: "{b.id}",
                                    r#type: "button",
                                    class: if is_sel {
                                        "w-full flex items-center justify-between px-3 py-2 rounded-lg bg-primary/15 text-primary font-semibold text-sm text-left"
                                    } else {
                                        "w-full flex items-center justify-between px-3 py-2 rounded-lg hover:bg-muted text-sm text-left transition"
                                    },
                                    onclick: move |_| picked_book.set(Some(bid.clone())),
                                    span { class: "truncate", "{b.common_name}" }
                                    span { class: "text-xs text-muted-foreground shrink-0", "{b.number_of_chapters} ch" }
                                }
                            }
                        }
                    }
                }
                div { class: "space-y-2",
                    if let Some(book) = selected_book_obj {
                        p { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                            "{book.common_name} — Chapters"
                        }
                        div { class: "grid grid-cols-5 sm:grid-cols-6 gap-1.5 max-h-72 overflow-y-auto scrollbar-styled",
                            for ch in 1..=book.number_of_chapters {
                                Link {
                                    key: "{book.id}-{ch}",
                                    to: Route::FaithBibleChapter {
                                        translation: translation.clone(),
                                        book: book.id.clone(),
                                        chapter: ch,
                                        verse: None,
                                    },
                                    onclick: move |_| on_close.call(()),
                                    class: "h-9 flex items-center justify-center rounded-lg bg-muted/60 hover:bg-primary hover:text-primary-foreground text-sm font-medium transition",
                                    "{ch}"
                                }
                            }
                        }
                    } else {
                        p { class: "text-sm text-muted-foreground py-8 text-center",
                            "Select a book to pick a chapter"
                        }
                    }
                }
            }
        }
    }
}

/// Fast Surah & Ayah jump modal for the Quran reader.
#[component]
pub fn QuranJumpModal(
    current_surah: u32,
    on_close: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    let mut query = use_signal(String::new);
    let navigator = use_navigator();

    let surahs = quran_store::SURAH_LIST.read().clone();
    let q_val = query.read().clone();
    let parsed_ref = parse_quran_reference(&q_val);
    let q_lower = q_val.trim().to_ascii_lowercase();
    let filtered: Vec<_> = surahs
        .into_iter()
        .filter(|s| {
            q_lower.is_empty()
                || s.english_name.to_ascii_lowercase().contains(&q_lower)
                || s.english_name_translation.to_ascii_lowercase().contains(&q_lower)
                || s.number.to_string() == q_lower
        })
        .collect();

    rsx! {
        Modal {
            open,
            size: ModalSize::Md,
            class: "max-h-[82vh] overflow-hidden flex flex-col".to_string(),
            on_close: Some(EventHandler::new(move |_| on_close.call(()))),
            div { class: "flex items-center justify-between p-4 border-b border-border shrink-0",
                DialogTitle { class: "text-lg font-bold", "Go to Surah or Ayah" }
                button {
                    r#type: "button",
                    class: "p-1 hover:bg-accent rounded-lg transition",
                    aria_label: "Close",
                    onclick: move |_| on_close.call(()),
                    crate::components::icons::XMarkAlt2Icon { class: "w-5 h-5".to_string() }
                }
            }
            div { class: "p-4 space-y-2.5 border-b border-border shrink-0",
                input {
                    class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary",
                    placeholder: "Type 2:255, Surah 36, or search Surah name...",
                    value: "{query}",
                    oninput: move |evt| query.set(evt.value()),
                }
                if let Some(ref pref) = parsed_ref {
                    {
                        let target = Route::FaithQuranSurah {
                            surah: pref.surah,
                            ayah: pref.ayah,
                        };
                        let label = pref.display();
                        rsx! {
                            button {
                                r#type: "button",
                                class: "w-full flex items-center justify-between px-4 py-2.5 rounded-xl bg-emerald-600 text-white text-sm font-semibold hover:bg-emerald-700 transition",
                                onclick: move |_| {
                                    on_close.call(());
                                    navigator.push(target.clone());
                                },
                                span { "Jump to {label}" }
                                span { "→" }
                            }
                        }
                    }
                }
            }
            div { class: "flex-1 overflow-y-auto scrollbar-styled p-3 space-y-1",
                for s in filtered {
                    {
                        let is_cur = s.number == current_surah;
                        rsx! {
                            Link {
                                key: "{s.number}",
                                to: Route::FaithQuranSurah { surah: s.number, ayah: None },
                                onclick: move |_| on_close.call(()),
                                class: if is_cur {
                                    "flex items-center justify-between px-3 py-2.5 rounded-xl bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 font-semibold transition"
                                } else {
                                    "flex items-center justify-between px-3 py-2.5 rounded-xl hover:bg-muted transition"
                                },
                                div { class: "flex items-center gap-3 min-w-0",
                                    span { class: "text-xs font-mono text-muted-foreground w-7", "{s.number}." }
                                    div { class: "min-w-0",
                                        p { class: "text-sm font-medium truncate", "{s.english_name}" }
                                        p { class: "text-[11px] text-muted-foreground truncate", "{s.english_name_translation} · {s.number_of_ayahs} ayahs" }
                                    }
                                }
                                span { class: "text-base font-serif shrink-0", dir: "rtl", "{s.name}" }
                            }
                        }
                    }
                }
            }
        }
    }
}
