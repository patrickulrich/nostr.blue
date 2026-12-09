//! Quran Routes Module
//! Routes for the Quran reading app
mod surah;
mod search;

use crate::components::scripture::{ChipStanding, TranslationChip, TranslationChipGroup};
use crate::stores::quran_store::{
    self, split_surahs_by_revelation, CURRENT_TRANSLATION, FAVORITE_EDITIONS,
    TRANSLATION_EDITIONS, DOWNLOADED_EDITIONS, QURAN_STORE_INITIALIZED, LOADING_EDITIONS,
    RECOMMENDED_TRANSLATIONS,
};
pub use surah::QuranSurah;
pub use search::QuranSearch;
use dioxus::prelude::*;

/// The translation chips of the Quran: its translation editions that are
/// downloaded, favorited or recommended, each once, where it stands.
fn translation_chips() -> Vec<TranslationChip> {
    let favorites = FAVORITE_EDITIONS.read();
    let downloaded = DOWNLOADED_EDITIONS.read();
    TRANSLATION_EDITIONS
        .read()
        .iter()
        .filter_map(|edition| {
            let standing = if downloaded.contains(&edition.identifier) {
                ChipStanding::Downloaded
            } else if favorites.contains(&edition.identifier) {
                ChipStanding::Favorite
            } else if RECOMMENDED_TRANSLATIONS.contains(&edition.identifier.as_str()) {
                ChipStanding::Plain
            } else {
                return None;
            };
            Some(TranslationChip {
                id: edition.identifier.clone(),
                label: chip_label(&edition.english_name),
                standing,
            })
        })
        .collect()
}

/// A name as a chip has room for it: seventeen characters, and an ellipsis
/// where the rest was.
fn chip_label(name: &str) -> String {
    match name.char_indices().nth(17) {
        Some((cut, _)) => format!("{}...", &name[..cut]),
        None => name.to_string(),
    }
}

#[component]
pub fn QuranHome() -> Element {
    let mut active_tab = use_signal(|| "all");
    let surah_list = quran_store::SURAH_LIST.read().clone();

    use_effect(move || {
        if !*QURAN_STORE_INITIALIZED.read() {
            spawn(async move {
                if let Err(e) = quran_store::initialize().await {
                    log::error!("Failed to initialize Quran store: {}", e);
                }
            });
        }
    });

    // The chip chosen is the reader's translation, the one a surah opens in.
    let selected_translation = CURRENT_TRANSLATION.read().clone();
    let chips = translation_chips();
    let loading_editions = *LOADING_EDITIONS.read();

    let (meccan, medinan) = split_surahs_by_revelation(&surah_list);

    rsx! {
        div { class: "max-w-5xl mx-auto p-4 space-y-6",
            div { class: "flex flex-col sm:flex-row sm:items-center sm:justify-between gap-4",
                h1 { class: "text-3xl font-bold", "Quran" }
                Link {
                    to: crate::routes::Route::QuranSearch {},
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
                if loading_editions {
                    div { class: "h-10 bg-muted animate-pulse rounded-lg" }
                } else {
                    TranslationChipGroup {
                        chips,
                        selected: selected_translation,
                        on_select: move |id: String| *CURRENT_TRANSLATION.write() = id,
                    }
                }
            }

            div { class: "flex gap-2 border-b border-border",
                button {
                    class: if *active_tab.read() == "all" { "px-4 py-2 font-medium border-b-2 border-primary text-primary" } else { "px-4 py-2 font-medium text-muted-foreground hover:text-foreground" },
                    onclick: move |_| active_tab.set("all"),
                    "All"
                }
                button {
                    class: if *active_tab.read() == "meccan" { "px-4 py-2 font-medium border-b-2 border-primary text-primary" } else { "px-4 py-2 font-medium text-muted-foreground hover:text-foreground" },
                    onclick: move |_| active_tab.set("meccan"),
                    "Meccan"
                }
                button {
                    class: if *active_tab.read() == "medinan" { "px-4 py-2 font-medium border-b-2 border-primary text-primary" } else { "px-4 py-2 font-medium text-muted-foreground hover:text-foreground" },
                    onclick: move |_| active_tab.set("medinan"),
                    "Medinan"
                }
                button {
                    class: if *active_tab.read() == "juz" { "px-4 py-2 font-medium border-b-2 border-primary text-primary" } else { "px-4 py-2 font-medium text-muted-foreground hover:text-foreground" },
                    onclick: move |_| active_tab.set("juz"),
                    "Juz"
                }
            }

            if *active_tab.read() == "juz" {
                div { class: "grid grid-cols-2 sm:grid-cols-3 md:grid-cols-5 lg:grid-cols-6 gap-3",
                    for juz in 1..=30 {
                        JuzCard { juz }
                    }
                }
            } else {
                div { class: "grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 gap-3",
                    {
                        let surahs_to_show = if *active_tab.read() == "meccan" {
                            meccan.clone()
                        } else if *active_tab.read() == "medinan" {
                            medinan.clone()
                        } else {
                            surah_list.clone()
                        };
                        rsx! {
                            for surah in surahs_to_show.iter() {
                                // A surah opens in the translation chosen above.
                                SurahCard {
                                    key: "{surah.number}",
                                    surah: surah.clone(),
                                }
                            }
                        }
                    }
                }
            }

            if let Some((last_surah, last_edition)) = quran_store::LAST_POSITION.read().clone() {
                if let Some(surah_ref) = quran_store::get_surah_ref(last_surah) {
                    div { class: "mt-8 p-4 bg-muted/50 rounded-lg",
                        div { class: "flex items-center justify-between",
                            div {
                                p { class: "text-sm text-muted-foreground", "Continue Reading" }
                                p { class: "font-medium",
                                    "{surah_ref.english_name} ({last_edition})"
                                }
                            }
                            Link {
                                to: crate::routes::Route::QuranSurah { surah: last_surah },
                                class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition text-sm font-medium",
                                "Continue"
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn SurahCard(surah: crate::services::quran_api::SurahRef) -> Element {
    rsx! {
        Link {
            to: crate::routes::Route::QuranSurah { surah: surah.number },
            class: "w-full p-3 bg-card border border-border rounded-lg hover:border-primary/50 hover:bg-accent/50 transition text-left",
            div { class: "flex items-start justify-between",
                span { class: "text-sm text-muted-foreground font-medium", "{surah.number}" }
                span { class: "text-xs text-muted-foreground",
                    "{surah.number_of_ayahs} ayahs"
                }
            }
            div { class: "font-medium text-sm mt-1 truncate", "{surah.english_name}" }
            div {
                class: "text-sm text-right mt-1 leading-relaxed truncate",
                dir: "rtl",
                "{surah.name}"
            }
            div { class: "text-xs text-muted-foreground mt-1 truncate",
                "{surah.english_name_translation}"
            }
        }
    }
}

#[component]
fn JuzCard(juz: u32) -> Element {
    let surah_info = quran_store::get_juz_surahs(juz);
    let first_surah = surah_info.first().map(|s| {
        quran_store::get_surah_ref(s.0)
            .map(|sr| sr.english_name.clone())
            .unwrap_or_else(|| format!("Surah {}", s.0))
    });
    let label = first_surah.unwrap_or_else(|| format!("Juz {}", juz));
    rsx! {
        Link {
            to: crate::routes::Route::QuranSurah {
                surah: surah_info.first().map(|s| s.0).unwrap_or(1),
            },
            class: "w-full p-3 bg-card border border-border rounded-lg hover:border-primary/50 hover:bg-accent/50 transition text-left",
            div { class: "text-sm text-muted-foreground font-medium", "Juz {juz}" }
            div { class: "font-medium text-sm mt-1 truncate", "{label}" }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A long name is cut at a character, with an ellipsis; a short one is
    /// whole.
    #[test]
    fn a_chip_label_is_cut_at_a_character() {
        assert_eq!(chip_label("Short"), "Short");
        assert_eq!(chip_label("Sahih International"), "Sahih Internation...");
        let accented = "é".repeat(20);
        assert_eq!(chip_label(&accented), format!("{}...", "é".repeat(17)));
    }
}
