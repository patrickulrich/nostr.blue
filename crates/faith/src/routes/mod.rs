//! Unified Faith Hub (`/faith`)
//!
//! Dynamically adapts its title, icon, atmosphere, and navigation to the user's
//! chosen tradition(s) in `SETTINGS.faith`:
//! - **Bible only**: Christian Bible study feel (warm amber/gold accents, zero Quran UI)
//! - **Quran only**: Serene Quranic study feel (emerald/gold accents, zero Bible UI)
//! - **Both**: Calm `[ Today | Bible | Quran | Community | Journal | Topics ]` switcher
use nostrblue_protocol::CompactSortExt;
mod bible_chapter;
mod bible_search;
mod community;
mod journal;
mod quran_search;
mod quran_surah;

pub use bible_chapter::FaithBibleChapter;
pub use bible_search::FaithBibleSearch;
pub use quran_search::FaithQuranSearch;
pub use quran_surah::FaithQuranSurah;

use crate::components::icons::{
    BibleIcon, BookOpenIcon, HighlighterIcon, ImageAltIcon, QuranIcon, SearchCircleIcon,
    SparklesIcon,
};
use crate::components::PublishQueueIndicator;
use nostrblue_shared_ui::ports::MobileMenuAvatarTrigger;
use crate::components::scripture::{
    ChipStanding, ScriptureHighlightDraft, ScriptureHighlightModal, TranslationChip,
    TranslationChipGroup, VerseCardModal,
};
use crate::components::quran_edition_picker_modal::QuranEditionPickerModal;
use crate::components::translation_picker_modal::TranslationPickerModal;
use crate::components::HighlightCard;
use crate::hooks::use_stale_guard;
use crate::route_paths;
use crate::services::bible_api::{
    bible_book_display_name, parse_bible_reference, verse_to_plain_text, VerseCategoryDetail,
    VerseCategoryVerse, VerseOfTheDayPick,
};
use crate::services::quran_api::{parse_quran_reference, pick_daily_ayah, DailyAyahRef};
use crate::stores::bible_store::{
    self, split_books_by_testament, Book, ChapterContent, ALL_TRANSLATIONS,
    BIBLE_STORE_INITIALIZED, CURRENT_BOOKS, CURRENT_TRANSLATION, DOWNLOADED_TRANSLATIONS,
    FAVORITE_TRANSLATIONS, LOADING_BOOKS, LOADING_TRANSLATIONS, RECOMMENDED_TRANSLATIONS,
};
use crate::stores::faith_store::{self, VOTD_CATEGORIES, VOTD_DATASET};
use crate::stores::quran_store::{
    self, split_surahs_by_revelation, DOWNLOADED_EDITIONS, FAVORITE_EDITIONS, LOADING_EDITIONS,
    QURAN_STORE_INITIALIZED, RECOMMENDED_TRANSLATIONS as QURAN_RECOMMENDED, SURAH_LIST,
    TRANSLATION_EDITIONS,
};
use crate::stores::settings_store::{
    self, AppSettingsStoreExt, FaithSettings, FaithTradition, SETTINGS,
};
use crate::utils::format::safe_slice;
use crate::utils::nip84::{self, Highlight};
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::time::Duration;

#[derive(Clone, Debug, PartialEq)]
struct LoadedDailyVerse {
    pick: VerseOfTheDayPick,
    translation: String,
    reference: String,
    verses: Vec<u32>,
    text: String,
    reflection_count: usize,
    allows_derivatives: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct LoadedDailyAyah {
    daily: DailyAyahRef,
    surah_name: String,
    edition: String,
    reference: String,
    ayahs: Vec<u32>,
    arabic: String,
    translation: String,
    reflection_count: usize,
}

#[component]
pub fn FaithHome(#[props(default)] tab: Option<String>) -> Element {
    let faith = SETTINGS.resolve().faith().cloned();
    let unconfigured = !faith.enabled && !faith.has_bible() && !faith.has_quran();
    let show_bible = if unconfigured { true } else { faith.has_bible() };
    let show_quran = if unconfigured { true } else { faith.has_quran() };
    let has_both = show_bible && show_quran;
    let bible_only = show_bible && !show_quran;
    let quran_only = !show_bible && show_quran;

    let mut active_tab = use_signal(|| "today".to_string());
    let mut quick_jump = use_signal(String::new);
    let mut dismiss_enable_banner = use_signal(|| false);

    // Sync query-param `?tab=...` into active_tab
    use_effect(use_reactive(&tab, move |tab_opt| {
        if let Some(t) = tab_opt {
            let normalized = t.trim().to_ascii_lowercase();
            if matches!(
                normalized.as_str(),
                "today" | "read" | "bible" | "quran" | "community" | "journal" | "topics"
            ) {
                active_tab.set(normalized);
            }
        }
    }));

    // Initialize enabled scripture stores + private highlights
    use_effect(use_reactive((&show_bible, &show_quran), move |(sb, sq)| {
        if sb && !*BIBLE_STORE_INITIALIZED.read() {
            spawn(async move {
                let _ = bible_store::initialize().await;
            });
        }
        if sq && !*QURAN_STORE_INITIALIZED.read() {
            spawn(async move {
                let _ = quran_store::initialize().await;
            });
        }
        if !*faith_store::PRIVATE_HIGHLIGHTS_LOADED.read() {
            spawn(async move {
                let _ = faith_store::load_private_highlights().await;
            });
        }
    }));

    // Determine effective tab label & accent colors based on tradition
    let (page_title, page_subtitle, accent_border, accent_pill) = if bible_only {
        (
            tr("faith.bible"),
            "Scripture, Study & Fellowship",
            "border-amber-500",
            "bg-amber-600 text-white",
        )
    } else if quran_only {
        (
            tr("faith.quran"),
            "Recitation, Reflection & Study",
            "border-emerald-500",
            "bg-emerald-600 text-white",
        )
    } else {
        (
            tr("nav.faith"),
            "Scripture Study, Reflections & Journal",
            "border-primary",
            "bg-primary text-primary-foreground",
        )
    };

    let tabs: Vec<(&'static str, String)> = if bible_only {
        vec![
            ("today", "Today".to_string()),
            ("bible", "Read".to_string()),
            ("community", "Community".to_string()),
            ("journal", "Journal".to_string()),
            ("topics", "Topics".to_string()),
        ]
    } else if quran_only {
        vec![
            ("today", "Today".to_string()),
            ("quran", "Read".to_string()),
            ("community", "Community".to_string()),
            ("journal", "Journal".to_string()),
        ]
    } else {
        vec![
            ("today", "Today".to_string()),
            ("bible", tr("faith.bible")),
            ("quran", tr("faith.quran")),
            ("community", "Community".to_string()),
            ("journal", "Journal".to_string()),
            ("topics", "Topics".to_string()),
        ]
    };

    let current_tab = {
        let raw = active_tab.read().clone();
        if raw == "read" {
            if quran_only {
                "quran".to_string()
            } else {
                "bible".to_string()
            }
        } else if !tabs.iter().any(|(id, _)| *id == raw.as_str()) {
            "today".to_string()
        } else {
            raw
        }
    };

    let nav = use_navigator();
    let current_bible_trans = CURRENT_TRANSLATION.read().clone();
    let jump_val = quick_jump.read().clone();
    let parsed_bible = if show_bible {
        parse_bible_reference(&jump_val)
    } else {
        None
    };
    let parsed_quran = if show_quran && parsed_bible.is_none() {
        parse_quran_reference(&jump_val)
    } else {
        None
    };

    let search_route = if quran_only {
        route_paths::faith_quran_search()
    } else {
        route_paths::faith_bible_search()
    };

    rsx! {
        div { class: "min-h-screen",
            div { class: "lg:hidden sticky top-0 pt-safe-top z-20 bg-background/85 backdrop-blur-xl border-b border-border",
                div { class: "px-4 h-[52px] flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2.5 min-w-0",
                        MobileMenuAvatarTrigger {}
                        div {
                            class: if bible_only {
                                "w-7 h-7 rounded-full bg-amber-500/15 text-amber-700 dark:text-amber-300 flex items-center justify-center shrink-0"
                            } else if quran_only {
                                "w-7 h-7 rounded-full bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 flex items-center justify-center shrink-0"
                            } else {
                                "w-7 h-7 rounded-full bg-primary/12 text-primary flex items-center justify-center shrink-0"
                            },
                            if bible_only {
                                BibleIcon { class: "w-4 h-4".to_string() }
                            } else if quran_only {
                                QuranIcon { class: "w-4 h-4".to_string() }
                            } else {
                                BookOpenIcon { class: "w-4 h-4".to_string() }
                            }
                        }
                        span { class: "text-base font-bold text-foreground truncate", "{page_title}" }
                    }
                    PublishQueueIndicator {}
                }
            }
            div { class: "max-w-5xl mx-auto px-4 py-5 pb-24 space-y-6",
            // Activation prompt if user arrived directly without enabling Faith yet
            if !faith.enabled && !*dismiss_enable_banner.read() {
                div { class: "p-4 rounded-2xl bg-gradient-to-r from-amber-500/10 via-primary/5 to-emerald-500/10 border border-border flex flex-col sm:flex-row sm:items-center justify-between gap-3",
                    div { class: "space-y-0.5",
                        p { class: "text-sm font-semibold text-foreground",
                            "Add Scripture to your sidebar & personalize your study space"
                        }
                        p { class: "text-xs text-muted-foreground",
                            "Choose your tradition — the sidebar and layout adapt automatically."
                        }
                    }
                    div { class: "flex flex-wrap items-center gap-2 shrink-0",
                        button {
                            r#type: "button",
                            class: "px-3 py-1.5 rounded-lg bg-amber-600 text-white hover:bg-amber-700 text-xs font-semibold transition",
                            onclick: move |_| {
                                spawn(async move {
                                    settings_store::enable_faith_with_traditions(vec![
                                        FaithTradition::Bible,
                                    ])
                                    .await;
                                });
                            },
                            {tr("faith.bible")}
                        }
                        button {
                            r#type: "button",
                            class: "px-3 py-1.5 rounded-lg bg-emerald-600 text-white hover:bg-emerald-700 text-xs font-semibold transition",
                            onclick: move |_| {
                                spawn(async move {
                                    settings_store::enable_faith_with_traditions(vec![
                                        FaithTradition::Quran,
                                    ])
                                    .await;
                                });
                            },
                            {tr("faith.quran")}
                        }
                        button {
                            r#type: "button",
                            class: "px-3 py-1.5 rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 text-xs font-semibold transition",
                            onclick: move |_| {
                                spawn(async move {
                                    settings_store::enable_faith_with_traditions(vec![
                                        FaithTradition::Bible,
                                        FaithTradition::Quran,
                                    ])
                                    .await;
                                });
                            },
                            "Both"
                        }
                        button {
                            r#type: "button",
                            class: "px-2 py-1.5 rounded-lg text-xs text-muted-foreground hover:text-foreground",
                            onclick: move |_| dismiss_enable_banner.set(true),
                            "Dismiss"
                        }
                    }
                }
            }

            // Adaptive Header + Quick Reference Jump
            div { class: "flex flex-col md:flex-row md:items-center justify-between gap-4",
                div { class: "flex items-center gap-3",
                    div {
                        class: if bible_only {
                            "w-11 h-11 rounded-2xl bg-amber-500/15 text-amber-700 dark:text-amber-300 border border-amber-500/25 flex items-center justify-center shrink-0"
                        } else if quran_only {
                            "w-11 h-11 rounded-2xl bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 border border-emerald-500/25 flex items-center justify-center shrink-0"
                        } else {
                            "w-11 h-11 rounded-2xl bg-primary/12 text-primary border border-primary/20 flex items-center justify-center shrink-0"
                        },
                        if bible_only {
                            BibleIcon { class: "w-6 h-6".to_string() }
                        } else if quran_only {
                            QuranIcon { class: "w-6 h-6".to_string() }
                        } else {
                            BookOpenIcon { class: "w-6 h-6".to_string() }
                        }
                    }
                    div {
                        h1 { class: "text-2xl sm:text-3xl font-bold tracking-tight text-foreground",
                            "{page_title}"
                        }
                        p { class: "text-xs sm:text-sm text-muted-foreground", "{page_subtitle}" }
                    }
                }

                // Quick Jump + Search
                div { class: "flex items-center gap-2 w-full md:w-auto",
                    div { class: "relative flex-1 md:w-64",
                        input {
                            r#type: "text",
                            placeholder: if quran_only {
                                "Jump to \"2:255\" or Surah..."
                            } else if has_both {
                                "Jump to \"John 3:16\" or \"2:255\"..."
                            } else {
                                "Jump to \"John 3:16\", \"Ps 23\"..."
                            },
                            class: "w-full px-3.5 py-2 rounded-xl border border-border bg-card text-sm focus:outline-none focus:ring-2 focus:ring-primary",
                            value: "{quick_jump}",
                            oninput: move |evt| quick_jump.set(evt.value()),
                            onkeydown: {
                                let pb = parsed_bible.clone();
                                let pq = parsed_quran.clone();
                                let bt = current_bible_trans.clone();
                                move |evt: KeyboardEvent| {
                                    if evt.key() == Key::Enter {
                                        if let Some(ref b) = pb {
                                            nav.push(route_paths::faith_bible_chapter(
                                                &bt,
                                                b.book_id,
                                                b.chapter,
                                                b.verse,
                                            ));
                                        } else if let Some(ref q) = pq {
                                            nav.push(route_paths::faith_quran_surah(
                                                q.surah,
                                                q.ayah,
                                            ));
                                        }
                                    }
                                }
                            },
                        }
                        if let Some(ref b) = parsed_bible {
                            Link {
                                to: route_paths::faith_bible_chapter(
                                    &current_bible_trans,
                                    b.book_id,
                                    b.chapter,
                                    b.verse,
                                ),
                                class: "absolute right-1.5 top-1/2 -translate-y-1/2 px-2 py-1 rounded-lg bg-amber-600 text-white text-[11px] font-semibold hover:bg-amber-700 transition",
                                "Go: {b.display()}"
                            }
                        } else if let Some(ref q) = parsed_quran {
                            Link {
                                to: route_paths::faith_quran_surah(q.surah, q.ayah),
                                class: "absolute right-1.5 top-1/2 -translate-y-1/2 px-2 py-1 rounded-lg bg-emerald-600 text-white text-[11px] font-semibold hover:bg-emerald-700 transition",
                                if let Some(a) = q.ayah {
                                    "Go: {q.surah}:{a}"
                                } else {
                                    "Go: Surah {q.surah}"
                                }
                            }
                        }
                    }

                    Link {
                        to: search_route,
                        class: "px-3.5 py-2 rounded-xl bg-muted hover:bg-muted/80 text-foreground transition text-sm font-medium inline-flex items-center gap-1.5 shrink-0",
                        SearchCircleIcon { class: "w-4 h-4".to_string() }
                        span { class: "hidden sm:inline", "Search" }
                    }
                    if has_both {
                        Link {
                            to: route_paths::faith_quran_search(),
                            class: "px-3 py-2 rounded-xl bg-emerald-500/10 hover:bg-emerald-500/20 text-emerald-800 dark:text-emerald-300 transition text-xs font-semibold shrink-0",
                            "Quran Search"
                        }
                    }
                }
            }

            // Primary Navigation Tabs
            div { class: "flex gap-1 overflow-x-auto scrollbar-hide border-b border-border",
                for (id, label) in tabs {
                    button {
                        key: "{id}",
                        r#type: "button",
                        class: if current_tab == id {
                            "px-4 py-2.5 text-sm font-semibold border-b-2 {accent_border} text-foreground whitespace-nowrap transition"
                        } else {
                            "px-4 py-2.5 text-sm font-medium text-muted-foreground hover:text-foreground whitespace-nowrap transition"
                        },
                        onclick: move |_| active_tab.set(id.to_string()),
                        "{label}"
                    }
                }
            }

            // Tab Views
            if current_tab == "today" {
                FaithTodayPanel {
                    faith: faith.clone(),
                    on_open_community: move |_| active_tab.set("community".to_string()),
                    on_open_read_bible: move |_| active_tab.set("bible".to_string()),
                    on_open_read_quran: move |_| active_tab.set("quran".to_string()),
                }
            } else if current_tab == "bible" {
                BibleBrowsePanel {}
            } else if current_tab == "quran" {
                QuranBrowsePanel {}
            } else if current_tab == "community" {
                community::FaithCommunityPanel { faith: faith.clone() }
            } else if current_tab == "journal" {
                journal::FaithJournalPanel { faith: faith.clone() }
            } else if current_tab == "topics" {
                BibleTopicsPanel { accent_pill }
            }
            }
        }
    }
}

// ── TODAY DEVOTIONAL HUB ───────────────────────────────────────────────────

#[component]
fn FaithTodayPanel(
    faith: FaithSettings,
    on_open_community: EventHandler<()>,
    on_open_read_bible: EventHandler<()>,
    on_open_read_quran: EventHandler<()>,
) -> Element {
    let unconfigured = !faith.enabled && !faith.has_bible() && !faith.has_quran();
    let show_bible = if unconfigured { true } else { faith.has_bible() };
    let show_quran = if unconfigured { true } else { faith.has_quran() };
    let primary_is_quran = faith.effective_primary() == FaithTradition::Quran && show_quran;
    let toast = consume_toast();

    let mut daily_bible = use_signal(|| None::<LoadedDailyVerse>);
    let mut loading_bible_daily = use_signal(|| show_bible);
    let mut daily_quran = use_signal(|| None::<LoadedDailyAyah>);
    let mut loading_quran_daily = use_signal(|| show_quran);
    let mut recent_community = use_signal(Vec::<Highlight>::new);

    // Quick Highlight & Verse Card modals launched directly from Today hero
    let mut hl_modal_target =
        use_signal(|| None::<(&'static str, String, Vec<u32>, String, String, u32, String, String)>);
    // (tradition, chapter_key, verses, translation, book_or_surah, chapter_num, reference, text)
    let mut saving_hl = use_signal(|| false);
    // (text, reference, share_url, is_quran)
    let mut card_target = use_signal(|| None::<(String, String, String, bool)>);

    let bible_trans = CURRENT_TRANSLATION.read().clone();
    let quran_edition = quran_store::CURRENT_TRANSLATION.read().clone();
    let stale_bible = use_stale_guard();
    let stale_quran = use_stale_guard();

    // Load Bible Verse of the Day + live reflection count
    use_effect(use_reactive!(|show_bible, bible_trans| {
        if !show_bible {
            return;
        }
        let stamp = stale_bible.bump();
        let trans = bible_trans.clone();
        loading_bible_daily.set(true);
        spawn(async move {
            let dataset = match faith_store::ensure_votd_dataset().await {
                Ok(d) => d,
                Err(e) => {
                    log::warn!("VOTD dataset unavailable: {e}");
                    if !stale_bible.is_stale(stamp) {
                        loading_bible_daily.set(false);
                    }
                    return;
                }
            };
            let Some(pick) = faith_store::pick_today_votd(&dataset) else {
                if !stale_bible.is_stale(stamp) {
                    loading_bible_daily.set(false);
                }
                return;
            };
            let book_id = pick.verse.book.clone();
            let ch = pick.verse.chapter;
            let v_start = pick.verse.verse;
            let v_end = pick.verse.end_verse.unwrap_or(v_start).max(v_start);
            let verses: Vec<u32> = (v_start..=v_end).collect();
            let book_name = bible_book_display_name(&book_id).to_string();
            let reference = if v_end > v_start {
                format!("{book_name} {ch}:{v_start}-{v_end} ({trans})")
            } else {
                format!("{book_name} {ch}:{v_start} ({trans})")
            };

            let (text, allows_derivatives) =
                match bible_store::load_chapter_plain_text(&trans, &book_id, ch).await {
                    Ok(resp) => {
                        let mut parts = Vec::new();
                        for c in &resp.chapter.content {
                            if let ChapterContent::Verse { number, content } = c
                                && verses.contains(number)
                            {
                                parts.push(verse_to_plain_text(content));
                            }
                        }
                        (parts.join(" "), resp.translation.allows_derivatives())
                    }
                    Err(_) => (String::new(), true),
                };

            let ext_ids = vec![nip84::bible_verse_i_tag(&book_id, ch, v_start)];
            let refl_count =
                nip84::fetch_highlights_by_external_ids_and_urls(&ext_ids, &[], 50)
                    .await
                    .map(|v| v.len())
                    .unwrap_or(0);

            if !stale_bible.is_stale(stamp) {
                daily_bible.set(Some(LoadedDailyVerse {
                    pick,
                    translation: trans,
                    reference,
                    verses,
                    text,
                    reflection_count: refl_count,
                    allows_derivatives,
                }));
                loading_bible_daily.set(false);
            }
        });
    }));

    // Load Quran Daily Ayah + live reflection count
    use_effect(use_reactive!(|show_quran, quran_edition| {
        if !show_quran {
            return;
        }
        let stamp = stale_quran.bump();
        let edition = quran_edition.clone();
        loading_quran_daily.set(true);
        spawn(async move {
            let (y, m, d) = crate::services::bible_api::date_parts_from_unix_secs(
                crate::platform::timestamp::now_secs(),
            );
            let daily = pick_daily_ayah(y, m, d);
            let end_a = daily.end_ayah.unwrap_or(daily.ayah).max(daily.ayah);
            let ayahs: Vec<u32> = (daily.ayah..=end_a).collect();
            let surah_name = quran_store::get_surah_ref(daily.surah)
                .map(|s| s.english_name.clone())
                .unwrap_or_else(|| format!("Surah {}", daily.surah));
            let reference = if end_a > daily.ayah {
                format!(
                    "{surah_name} {}:{}-{} ({edition})",
                    daily.surah, daily.ayah, end_a
                )
            } else {
                format!("{surah_name} {}:{} ({edition})", daily.surah, daily.ayah)
            };

            let (arabic, trans_text) = match quran_store::load_surah(daily.surah, &edition).await {
                Ok(cached) => {
                    let ar = cached
                        .arabic
                        .ayahs
                        .iter()
                        .filter(|a| ayahs.contains(&a.number_in_surah))
                        .map(|a| a.text.as_str())
                        .collect::<Vec<_>>()
                        .join(" ");
                    let tr = cached
                        .translation
                        .as_ref()
                        .map(|t| {
                            t.ayahs
                                .iter()
                                .filter(|a| ayahs.contains(&a.number_in_surah))
                                .map(|a| a.text.as_str())
                                .collect::<Vec<_>>()
                                .join(" ")
                        })
                        .unwrap_or_default();
                    (ar, tr)
                }
                Err(_) => (String::new(), String::new()),
            };

            let ext_ids = vec![nip84::quran_ayah_i_tag(daily.surah, daily.ayah)];
            let refl_count =
                nip84::fetch_highlights_by_external_ids_and_urls(&ext_ids, &[], 50)
                    .await
                    .map(|v| v.len())
                    .unwrap_or(0);

            if !stale_quran.is_stale(stamp) {
                daily_quran.set(Some(LoadedDailyAyah {
                    daily,
                    surah_name,
                    edition,
                    reference,
                    ayahs,
                    arabic,
                    translation: trans_text,
                    reflection_count: refl_count,
                }));
                loading_quran_daily.set(false);
            }
        });
    }));

    // Load 3 recent community reflections matching the user's tradition(s)
    use_effect(use_reactive!(|show_bible, show_quran| {
        let trad_tags: &'static [&'static str] = match (show_bible, show_quran) {
            (true, false) => &["bible"],
            (false, true) => &["quran"],
            _ => &["bible", "quran", "faith"],
        };
        spawn(async move {
            if let Ok(items) =
                nip84::fetch_scripture_highlights_feed(trad_tags, None, None, 6, None).await
            {
                recent_community.set(items.into_iter().take(3).collect());
            }
        });
    }));

    let bible_recent = bible_store::RECENT_POSITIONS.read().clone();
    let quran_recent = quran_store::RECENT_POSITIONS.read().clone();

    let bible_hero = show_bible.then(|| {
        rsx! {
            if let Some(votd) = daily_bible.read().clone() {
                {
                    let book_id = votd.pick.verse.book.clone();
                    let ch = votd.pick.verse.chapter;
                    let first_v = votd.pick.verse.verse;
                    let trans = votd.translation.clone();
                    let text_for_hl = votd.text.clone();
                    let ref_for_hl = votd.reference.clone();
                    let verses_for_hl = votd.verses.clone();
                    let book_for_hl = book_id.clone();
                    let trans_for_hl = trans.clone();
                    let text_for_card = votd.text.clone();
                    let ref_for_card = votd.reference.clone();
                    let url_for_card = bible_store::get_nostr_blue_bible_verse_url(
                        &trans,
                        &book_id,
                        ch,
                        Some(first_v),
                    );
                    rsx! {
                        div { class: "relative overflow-hidden rounded-2xl border border-amber-500/25 bg-gradient-to-br from-amber-50/90 via-card to-orange-50/40 dark:from-amber-950/35 dark:via-card dark:to-stone-900/60 p-6 sm:p-7 shadow-xs space-y-4",
                            div { class: "flex items-center justify-between gap-2 flex-wrap",
                                div { class: "flex items-center gap-2",
                                    span { class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-amber-500/15 text-amber-800 dark:text-amber-300 text-xs font-semibold",
                                        SparklesIcon { class: "w-3.5 h-3.5".to_string() }
                                        {tr("faith.verse_of_the_day")}
                                    }
                                    if let Some(ref holiday) = votd.pick.holiday {
                                        span { class: "px-2.5 py-1 rounded-full bg-amber-600 text-white text-xs font-semibold",
                                            "{holiday.name}"
                                        }
                                    }
                                }
                                if votd.reflection_count > 0 {
                                    button {
                                        r#type: "button",
                                        class: "text-xs font-medium text-amber-800 dark:text-amber-300 hover:underline",
                                        onclick: move |_| on_open_community.call(()),
                                        "{votd.reflection_count} community reflections"
                                    }
                                }
                            }

                            if !votd.text.is_empty() {
                                blockquote { class: "font-serif text-xl sm:text-2xl leading-relaxed text-foreground",
                                    "“{votd.text}”"
                                }
                            }

                            p { class: "text-sm font-semibold text-amber-900/80 dark:text-amber-200/90",
                                "— {votd.reference}"
                            }

                            div { class: "flex flex-wrap items-center gap-2 pt-2",
                                Link {
                                    to: route_paths::faith_bible_chapter(&trans, &book_id, ch, Some(first_v)),
                                    class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl bg-amber-600 hover:bg-amber-700 text-white text-xs sm:text-sm font-semibold transition",
                                    BookOpenIcon { class: "w-4 h-4".to_string() }
                                    "Read Chapter"
                                }
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl bg-background/80 hover:bg-background border border-border text-xs sm:text-sm font-medium text-foreground transition",
                                    onclick: move |_| {
                                        let ch_key = nip84::bible_chapter_i_tag(&book_for_hl, ch);
                                        hl_modal_target.set(Some((
                                            "bible",
                                            ch_key,
                                            verses_for_hl.clone(),
                                            trans_for_hl.clone(),
                                            book_for_hl.clone(),
                                            ch,
                                            ref_for_hl.clone(),
                                            text_for_hl.clone(),
                                        )));
                                    },
                                    HighlighterIcon { class: "w-4 h-4 text-amber-600 dark:text-amber-400".to_string() }
                                    "Highlight & Reflect"
                                }
                                if votd.allows_derivatives {
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl bg-background/80 hover:bg-background border border-border text-xs sm:text-sm font-medium text-foreground transition",
                                        onclick: move |_| {
                                            card_target.set(Some((
                                                text_for_card.clone(),
                                                ref_for_card.clone(),
                                                url_for_card.clone(),
                                                false,
                                            )));
                                        },
                                        ImageAltIcon { class: "w-4 h-4".to_string() }
                                        "Verse Card"
                                    }
                                }
                            }
                        }
                    }
                }
            } else if *loading_bible_daily.read() {
                div { class: "rounded-2xl border border-border bg-card p-6 animate-pulse space-y-3",
                    div { class: "h-4 bg-muted rounded w-32" }
                    div { class: "h-6 bg-muted rounded w-full" }
                    div { class: "h-6 bg-muted rounded w-4/5" }
                    div { class: "h-4 bg-muted rounded w-40" }
                }
            }
        }
    });

    let quran_hero = show_quran.then(|| {
        rsx! {
            if let Some(da) = daily_quran.read().clone() {
                {
                    let surah_num = da.daily.surah;
                    let first_a = da.daily.ayah;
                    let edition = da.edition.clone();
                    let text_for_hl = if da.translation.is_empty() {
                        da.arabic.clone()
                    } else {
                        format!("{}\n{}", da.arabic, da.translation)
                    };
                    let ref_for_hl = da.reference.clone();
                    let ayahs_for_hl = da.ayahs.clone();
                    let card_text = if da.translation.is_empty() {
                        da.arabic.clone()
                    } else {
                        da.translation.clone()
                    };
                    let card_ref = da.reference.clone();
                    let url_for_card =
                        quran_store::get_nostr_blue_quran_faith_url(surah_num, Some(first_a));
                    rsx! {
                        div { class: "relative overflow-hidden rounded-2xl border border-emerald-500/25 bg-gradient-to-br from-emerald-50/90 via-card to-teal-50/40 dark:from-emerald-950/40 dark:via-card dark:to-teal-950/30 p-6 sm:p-7 shadow-xs space-y-4",
                            div { class: "flex items-center justify-between gap-2 flex-wrap",
                                div { class: "flex items-center gap-2",
                                    span { class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-emerald-500/15 text-emerald-800 dark:text-emerald-300 text-xs font-semibold",
                                        QuranIcon { class: "w-3.5 h-3.5".to_string() }
                                        "Daily Ayah"
                                    }
                                    span { class: "px-2.5 py-1 rounded-full bg-muted text-muted-foreground text-xs font-medium",
                                        "{da.daily.theme}"
                                    }
                                }
                                if da.reflection_count > 0 {
                                    button {
                                        r#type: "button",
                                        class: "text-xs font-medium text-emerald-800 dark:text-emerald-300 hover:underline",
                                        onclick: move |_| on_open_community.call(()),
                                        "{da.reflection_count} community reflections"
                                    }
                                }
                            }

                            if !da.arabic.is_empty() {
                                p {
                                    class: "text-2xl sm:text-3xl leading-[2.2] text-right text-foreground",
                                    dir: "rtl",
                                    "{da.arabic}"
                                }
                            }
                            if !da.translation.is_empty() {
                                blockquote { class: "font-serif text-lg sm:text-xl leading-relaxed text-foreground/90",
                                    "“{da.translation}”"
                                }
                            }

                            p { class: "text-sm font-semibold text-emerald-900/80 dark:text-emerald-200/90",
                                "— {da.reference}"
                            }

                            div { class: "flex flex-wrap items-center gap-2 pt-2",
                                Link {
                                    to: route_paths::faith_quran_surah(surah_num, Some(first_a)),
                                    class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl bg-emerald-600 hover:bg-emerald-700 text-white text-xs sm:text-sm font-semibold transition",
                                    BookOpenIcon { class: "w-4 h-4".to_string() }
                                    "Read Surah"
                                }
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl bg-background/80 hover:bg-background border border-border text-xs sm:text-sm font-medium text-foreground transition",
                                    onclick: move |_| {
                                        let ch_key = nip84::quran_surah_i_tag(surah_num);
                                        hl_modal_target.set(Some((
                                            "quran",
                                            ch_key,
                                            ayahs_for_hl.clone(),
                                            edition.clone(),
                                            surah_num.to_string(),
                                            surah_num,
                                            ref_for_hl.clone(),
                                            text_for_hl.clone(),
                                        )));
                                    },
                                    HighlighterIcon { class: "w-4 h-4 text-emerald-600 dark:text-emerald-400".to_string() }
                                    "Highlight & Reflect"
                                }
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl bg-background/80 hover:bg-background border border-border text-xs sm:text-sm font-medium text-foreground transition",
                                    onclick: move |_| {
                                        card_target.set(Some((
                                            card_text.clone(),
                                            card_ref.clone(),
                                            url_for_card.clone(),
                                            true,
                                        )));
                                    },
                                    ImageAltIcon { class: "w-4 h-4".to_string() }
                                    "Ayah Card"
                                }
                            }
                        }
                    }
                }
            } else if *loading_quran_daily.read() {
                div { class: "rounded-2xl border border-border bg-card p-6 animate-pulse space-y-3",
                    div { class: "h-4 bg-muted rounded w-32" }
                    div { class: "h-7 bg-muted rounded w-full" }
                    div { class: "h-5 bg-muted rounded w-4/5" }
                }
            }
        }
    });

    rsx! {
        div { class: "space-y-6",
            // Hero daily cards in user's preferred primary order
            if primary_is_quran {
                {quran_hero}
                {bible_hero}
            } else {
                {bible_hero}
                {quran_hero}
            }

            // Continue Reading (multi-reading history) & Quick Start Cards
            {
                #[derive(Clone)]
                enum ReadingItem {
                    Bible(bible_store::BibleReadingPosition),
                    Quran(quran_store::QuranReadingPosition),
                }
                let mut trails: Vec<(u64, ReadingItem)> = Vec::new();
                if show_bible {
                    for pos in bible_recent.iter() {
                        trails.push((pos.updated_at, ReadingItem::Bible(pos.clone())));
                    }
                }
                if show_quran {
                    for pos in quran_recent.iter() {
                        trails.push((pos.updated_at, ReadingItem::Quran(pos.clone())));
                    }
                }
                trails.sort_compact_by_key(|(ts, _)| std::cmp::Reverse(*ts));
                trails.truncate(4);

                let has_bible_trail = show_bible && !bible_recent.is_empty();
                let has_quran_trail = show_quran && !quran_recent.is_empty();

                rsx! {
                    if !trails.is_empty() {
                        section { class: "space-y-2.5",
                            h2 { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                                "Continue Reading"
                            }
                            div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                                for (_, item) in trails {
                                    match item {
                                        ReadingItem::Bible(pos) => {
                                            let rm_t = pos.translation.clone();
                                            let rm_b = pos.book.clone();
                                            rsx! {
                                                div {
                                                    key: "cont-bible-{pos.translation}-{pos.book}",
                                                    class: "p-4 rounded-xl bg-card border border-border flex items-center justify-between gap-2.5",
                                                    div { class: "min-w-0",
                                                        p { class: "text-[11px] uppercase tracking-wide font-semibold text-amber-700/80 dark:text-amber-400/90",
                                                            "Bible · {pos.translation}"
                                                        }
                                                        p { class: "font-semibold text-base truncate mt-0.5",
                                                            "{pos.book_name} {pos.chapter}"
                                                        }
                                                    }
                                                    div { class: "flex items-center gap-1.5 shrink-0",
                                                        Link {
                                                            to: route_paths::faith_bible_chapter(
                                                                &pos.translation,
                                                                &pos.book,
                                                                pos.chapter,
                                                                None,
                                                            ),
                                                            class: "px-3.5 py-2 rounded-lg bg-amber-600 hover:bg-amber-700 text-white text-xs font-semibold transition",
                                                            "Resume"
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            title: "Remove from Continue Reading",
                                                            aria_label: "Remove {pos.book_name} from Continue Reading",
                                                            class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-muted transition",
                                                            onclick: move |_| {
                                                                bible_store::remove_reading_position(&rm_t, &rm_b);
                                                            },
                                                            crate::components::icons::XMarkAlt2Icon { class: "w-3.5 h-3.5".to_string() }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        ReadingItem::Quran(pos) => {
                                            let surah_num = pos.surah;
                                            let surah_name = quran_store::get_surah_ref(surah_num)
                                                .map(|s| s.english_name.clone())
                                                .unwrap_or_else(|| format!("Surah {surah_num}"));
                                            rsx! {
                                                div {
                                                    key: "cont-quran-{surah_num}",
                                                    class: "p-4 rounded-xl bg-card border border-border flex items-center justify-between gap-2.5",
                                                    div { class: "min-w-0",
                                                        p { class: "text-[11px] uppercase tracking-wide font-semibold text-emerald-700/80 dark:text-emerald-400/90",
                                                            "Quran · {pos.edition}"
                                                        }
                                                        p { class: "font-semibold text-base truncate mt-0.5",
                                                            "{surah_num}. {surah_name}"
                                                        }
                                                    }
                                                    div { class: "flex items-center gap-1.5 shrink-0",
                                                        Link {
                                                            to: route_paths::faith_quran_surah(surah_num, None),
                                                            class: "px-3.5 py-2 rounded-lg bg-emerald-600 hover:bg-emerald-700 text-white text-xs font-semibold transition",
                                                            "Resume"
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            title: "Remove from Continue Reading",
                                                            aria_label: "Remove {surah_name} from Continue Reading",
                                                            class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-muted transition",
                                                            onclick: move |_| {
                                                                quran_store::remove_reading_position(surah_num);
                                                            },
                                                            crate::components::icons::XMarkAlt2Icon { class: "w-3.5 h-3.5".to_string() }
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

                    // Show Quick Start card for any enabled tradition without active reading trails yet
                    if (show_bible && !has_bible_trail) || (show_quran && !has_quran_trail) {
                        div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                            if show_bible && !has_bible_trail {
                                div { class: "p-4 rounded-xl bg-card border border-border flex items-center justify-between gap-3",
                                    div {
                                        p { class: "text-[11px] uppercase tracking-wide font-semibold text-muted-foreground",
                                            "Start Reading · Bible"
                                        }
                                        p { class: "font-semibold text-base mt-0.5", "Browse all 66 books" }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-3.5 py-2 rounded-lg bg-amber-600 hover:bg-amber-700 text-white text-xs font-semibold shrink-0 transition",
                                        onclick: move |_| on_open_read_bible.call(()),
                                        "Open Bible"
                                    }
                                }
                            }
                            if show_quran && !has_quran_trail {
                                div { class: "p-4 rounded-xl bg-card border border-border flex items-center justify-between gap-3",
                                    div {
                                        p { class: "text-[11px] uppercase tracking-wide font-semibold text-muted-foreground",
                                            "Start Reading · Quran"
                                        }
                                        p { class: "font-semibold text-base mt-0.5", "Browse 114 Surahs & 30 Juz" }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-3.5 py-2 rounded-lg bg-emerald-600 hover:bg-emerald-700 text-white text-xs font-semibold shrink-0 transition",
                                        onclick: move |_| on_open_read_quran.call(()),
                                        "Open Quran"
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Recent Community Reflections Preview
            if !recent_community.read().is_empty() {
                section { class: "space-y-3",
                    div { class: "flex items-center justify-between",
                        h2 { class: "text-base font-bold text-foreground",
                            "Recent Community Reflections"
                        }
                        button {
                            r#type: "button",
                            class: "text-xs font-semibold text-primary hover:underline",
                            onclick: move |_| on_open_community.call(()),
                            "View all →"
                        }
                    }
                    div { class: "space-y-3",
                        for hl in recent_community.read().iter() {
                            HighlightCard {
                                key: "{hl.event.id}",
                                event: hl.event.clone(),
                            }
                        }
                    }
                }
            }

            // Highlight Modal launched from Today hero
            if let Some((trad, ch_key, verses, trans, book_or_surah, ch_num, reference, text)) =
                hl_modal_target.read().clone()
            {
                ScriptureHighlightModal {
                    content: text.clone(),
                    reference: reference.clone(),
                    submitting: *saving_hl.read(),
                    on_cancel: move |_| hl_modal_target.set(None),
                    on_confirm: move |draft: ScriptureHighlightDraft| {
                        let toast_c = toast;
                        let ch_key = ch_key.clone();
                        let verses = verses.clone();
                        let trans = trans.clone();
                        let book_or_surah = book_or_surah.clone();
                        let reference = reference.clone();
                        let text = text.clone();
                        saving_hl.set(true);
                        spawn(async move {
                            let res = if draft.is_private {
                                faith_store::save_private_highlight(
                                    trad,
                                    &ch_key,
                                    verses,
                                    &trans,
                                    &book_or_surah,
                                    ch_num,
                                    &reference,
                                    &text,
                                    draft.note.clone(),
                                    draft.color,
                                    draft.tags.clone(),
                                )
                                .await
                                .map(|_| ())
                            } else if trad == "bible" {
                                bible_store::create_rich_highlight(
                                    &text,
                                    &reference,
                                    &trans,
                                    &book_or_surah,
                                    ch_num,
                                    &verses,
                                    draft.note.as_deref(),
                                    draft.color,
                                    draft.tags.clone(),
                                    draft.also_post_note,
                                )
                                .await
                                .map(|_| ())
                            } else {
                                quran_store::create_rich_highlight(
                                    &text,
                                    &reference,
                                    ch_num,
                                    &verses,
                                    draft.note.as_deref(),
                                    draft.color,
                                    draft.tags.clone(),
                                    draft.also_post_note,
                                )
                                .await
                                .map(|_| ())
                            };
                            saving_hl.set(false);
                            match res {
                                Ok(()) => {
                                    hl_modal_target.set(None);
                                    toast_c.success(
                                        if draft.is_private {
                                            "Saved privately (encrypted)".to_string()
                                        } else {
                                            "Highlight published to Nostr".to_string()
                                        },
                                        ToastOptions::new().duration(Duration::from_secs(3)),
                                    );
                                }
                                Err(e) => {
                                    toast_c.error(
                                        "Failed to save highlight".to_string(),
                                        ToastOptions::new().description(e),
                                    );
                                }
                            }
                        });
                    },
                }
            }

            if let Some((text, reference, share_url, is_quran)) = card_target.read().clone() {
                VerseCardModal {
                    verse_text: text,
                    reference,
                    share_url: Some(share_url),
                    is_quran,
                    on_close: move |_| card_target.set(None),
                }
            }
        }
    }
}

// ── BIBLE BROWSE PANEL ─────────────────────────────────────────────────────

#[component]
fn BibleBrowsePanel() -> Element {
    let mut selected_translation = use_signal(|| CURRENT_TRANSLATION.read().clone());
    let mut show_picker = use_signal(|| false);
    let mut active_testament = use_signal(|| "ot");

    use_effect(move || {
        let translation = selected_translation.read().clone();
        let store_initialized = *BIBLE_STORE_INITIALIZED.read();
        let current_translation = CURRENT_TRANSLATION.read().clone();
        let books_loaded = !CURRENT_BOOKS.read().is_empty();
        if !store_initialized || (translation == current_translation && books_loaded) {
            return;
        }
        spawn(async move {
            if let Err(e) = bible_store::load_books(&translation).await {
                log::error!("Failed to load books: {e}");
            }
        });
    });

    let total_count = ALL_TRANSLATIONS.read().len();
    let chips = bible_translation_chips();
    let books = CURRENT_BOOKS.read();
    let loading_translations = *LOADING_TRANSLATIONS.read();
    let loading_books = *LOADING_BOOKS.read();
    let testaments = split_books_by_testament(&books);

    rsx! {
        div { class: "space-y-6",
            div { class: "space-y-2",
                label { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                    "Translation"
                }
                if loading_translations {
                    div { class: "h-10 bg-muted animate-pulse rounded-lg" }
                } else {
                    TranslationChipGroup {
                        chips,
                        selected: selected_translation.read().clone(),
                        on_select: move |id: String| selected_translation.set(id),
                        trailing: rsx! {
                            button {
                                r#type: "button",
                                class: "px-3 py-2 rounded-lg text-xs sm:text-sm font-medium transition bg-muted/30 hover:bg-muted text-muted-foreground border border-dashed border-border",
                                onclick: move |_| show_picker.set(true),
                                "Browse all {total_count} translations..."
                            }
                        },
                    }
                }
            }

            div { class: "flex gap-2 border-b border-border",
                button {
                    r#type: "button",
                    class: if *active_testament.read() == "ot" {
                        "px-4 py-2 text-sm font-semibold border-b-2 border-amber-500 text-foreground"
                    } else {
                        "px-4 py-2 text-sm font-medium text-muted-foreground hover:text-foreground"
                    },
                    onclick: move |_| active_testament.set("ot"),
                    "Old Testament"
                }
                button {
                    r#type: "button",
                    class: if *active_testament.read() == "nt" {
                        "px-4 py-2 text-sm font-semibold border-b-2 border-amber-500 text-foreground"
                    } else {
                        "px-4 py-2 text-sm font-medium text-muted-foreground hover:text-foreground"
                    },
                    onclick: move |_| active_testament.set("nt"),
                    "New Testament"
                }
                if !testaments.apocrypha.is_empty() {
                    button {
                        r#type: "button",
                        class: if *active_testament.read() == "apoc" {
                            "px-4 py-2 text-sm font-semibold border-b-2 border-amber-500 text-foreground"
                        } else {
                            "px-4 py-2 text-sm font-medium text-muted-foreground hover:text-foreground"
                        },
                        onclick: move |_| active_testament.set("apoc"),
                        "Apocrypha"
                    }
                }
            }

            if loading_books {
                div { class: "grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 gap-3",
                    for i in 0..20 {
                        div {
                            key: "{i}",
                            class: "h-20 bg-muted animate-pulse rounded-xl",
                        }
                    }
                }
            } else {
                div { class: "grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 gap-3",
                    {
                        let books_to_show = if *active_testament.read() == "ot" {
                            &testaments.old_testament
                        } else if *active_testament.read() == "apoc" {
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

fn bible_translation_chips() -> Vec<TranslationChip> {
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
                label: bible_chip_label(translation),
                standing,
            })
        })
        .collect()
}

fn bible_chip_label(translation: &bible_store::Translation) -> String {
    let language = if translation.language != "eng" {
        format!(" ({})", translation.language)
    } else {
        String::new()
    };
    format!("{}{}", safe_slice(translation.display_short_name(), 6), language)
}

#[component]
fn BookCard(book: Book, translation: String) -> Element {
    let mut expanded = use_signal(|| false);
    rsx! {
        div { class: "relative",
            button {
                r#type: "button",
                class: "w-full p-3 bg-card border border-border rounded-xl hover:border-amber-500/50 hover:bg-accent/40 transition text-left",
                onclick: move |_| {
                    let current = *expanded.read();
                    expanded.set(!current);
                },
                div { class: "font-semibold text-sm truncate", "{book.common_name}" }
                div { class: "text-xs text-muted-foreground mt-1",
                    "{book.number_of_chapters} chapters"
                }
            }
            if *expanded.read() {
                div { class: "absolute top-full left-0 right-0 mt-1 p-2 bg-card border border-border rounded-xl shadow-lg z-20 max-h-48 overflow-y-auto scrollbar-hide",
                    div { class: "grid grid-cols-4 sm:grid-cols-5 gap-1",
                        for ch in book.chapter_range() {
                            {
                                let book_id = book.id.clone();
                                let trans = translation.clone();
                                rsx! {
                                    Link {
                                        key: "{ch}",
                                        to: route_paths::faith_bible_chapter(&trans, &book_id, ch, None),
                                        class: "w-8 h-8 flex items-center justify-center text-xs rounded-lg hover:bg-amber-600 hover:text-white transition",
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

// ── QURAN BROWSE PANEL ─────────────────────────────────────────────────────

#[component]
fn QuranBrowsePanel() -> Element {
    let mut active_tab = use_signal(|| "all");
    let mut show_picker = use_signal(|| false);
    let surah_list = SURAH_LIST.read().clone();
    let selected_translation = quran_store::CURRENT_TRANSLATION.read().clone();
    let total_editions = quran_store::ALL_EDITIONS
        .read()
        .iter()
        .filter(|e| e.format == "text" && e.edition_type == "translation")
        .count();
    let chips = quran_translation_chips();
    let loading_editions = *LOADING_EDITIONS.read();
    let (meccan, medinan) = split_surahs_by_revelation(&surah_list);

    rsx! {
        div { class: "space-y-6",
            div { class: "space-y-2",
                label { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                    "Translation Edition"
                }
                if loading_editions {
                    div { class: "h-10 bg-muted animate-pulse rounded-lg" }
                } else {
                    TranslationChipGroup {
                        chips,
                        selected: selected_translation,
                        on_select: move |id: String| *quran_store::CURRENT_TRANSLATION.write() = id,
                        trailing: rsx! {
                            button {
                                r#type: "button",
                                class: "px-3 py-2 rounded-lg text-xs sm:text-sm font-medium transition bg-muted/30 hover:bg-muted text-muted-foreground border border-dashed border-border cursor-pointer",
                                onclick: move |_| show_picker.set(true),
                                "Browse all {total_editions} editions & offline..."
                            }
                        },
                    }
                }
            }
            if *show_picker.read() {
                QuranEditionPickerModal {
                    show: show_picker,
                    on_select: move |id: String| {
                        *quran_store::CURRENT_TRANSLATION.write() = id;
                        show_picker.set(false);
                    },
                }
            }

            div { class: "flex gap-2 border-b border-border",
                for (id, label) in [
                    ("all", "All"),
                    ("meccan", "Meccan"),
                    ("medinan", "Medinan"),
                    ("juz", "Juz"),
                ] {
                    button {
                        key: "{id}",
                        r#type: "button",
                        class: if *active_tab.read() == id {
                            "px-4 py-2 text-sm font-semibold border-b-2 border-emerald-500 text-foreground"
                        } else {
                            "px-4 py-2 text-sm font-medium text-muted-foreground hover:text-foreground"
                        },
                        onclick: move |_| active_tab.set(id),
                        "{label}"
                    }
                }
            }

            if *active_tab.read() == "juz" {
                div { class: "grid grid-cols-2 sm:grid-cols-3 md:grid-cols-5 lg:grid-cols-6 gap-3",
                    for juz in 1..=30 {
                        JuzCard { key: "{juz}", juz }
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
                                SurahCard {
                                    key: "{surah.number}",
                                    surah: surah.clone(),
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn quran_translation_chips() -> Vec<TranslationChip> {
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
            } else if QURAN_RECOMMENDED.contains(&edition.identifier.as_str()) {
                ChipStanding::Plain
            } else {
                return None;
            };
            Some(TranslationChip {
                id: edition.identifier.clone(),
                label: quran_chip_label(&edition.english_name),
                standing,
            })
        })
        .collect()
}

fn quran_chip_label(name: &str) -> String {
    match name.char_indices().nth(17) {
        Some((cut, _)) => format!("{}...", &name[..cut]),
        None => name.to_string(),
    }
}

#[component]
fn SurahCard(surah: crate::services::quran_api::SurahRef) -> Element {
    rsx! {
        Link {
            to: route_paths::faith_quran_surah(surah.number, None),
            class: "w-full p-3 bg-card border border-border rounded-xl hover:border-emerald-500/50 hover:bg-accent/40 transition text-left",
            div { class: "flex items-start justify-between",
                span { class: "text-xs font-semibold text-emerald-700 dark:text-emerald-400",
                    "{surah.number}"
                }
                span { class: "text-[11px] text-muted-foreground", "{surah.number_of_ayahs} ayahs" }
            }
            div { class: "font-semibold text-sm mt-1 truncate", "{surah.english_name}" }
            div {
                class: "text-base text-right mt-1 leading-relaxed truncate",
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
    let label = first_surah.unwrap_or_else(|| format!("Juz {juz}"));
    rsx! {
        Link {
            to: route_paths::faith_quran_surah(surah_info.first().map(|s| s.0).unwrap_or(1), None),
            class: "w-full p-3 bg-card border border-border rounded-xl hover:border-emerald-500/50 hover:bg-accent/40 transition text-left",
            div { class: "text-xs font-semibold text-emerald-700 dark:text-emerald-400",
                "Juz {juz}"
            }
            div { class: "font-semibold text-sm mt-1 truncate", "{label}" }
        }
    }
}

// ── BIBLE TOPICAL CATEGORIES PANEL (750+ PASSAGES) ─────────────────────────

/// Whether a topical Bible passage is active in `current_year` according to
/// the Free Use Bible API `addedIn` / `removedIn` year lifecycle fields.
fn is_topic_verse_active(verse: &VerseCategoryVerse, current_year: i32) -> bool {
    verse.added_in.is_none_or(|added| added <= current_year)
        && verse.removed_in.is_none_or(|removed| current_year < removed)
}

fn filter_active_topic_verses(
    verses: &[VerseCategoryVerse],
    current_year: i32,
) -> Vec<&VerseCategoryVerse> {
    verses
        .iter()
        .filter(|v| is_topic_verse_active(v, current_year))
        .collect()
}

#[component]
fn BibleTopicsPanel(accent_pill: &'static str) -> Element {
    let mut selected_cat = use_signal(|| None::<String>);
    let mut cat_detail = use_signal(|| None::<Result<VerseCategoryDetail, String>>);
    let mut loading_cat = use_signal(|| false);
    let stale = use_stale_guard();

    use_effect(move || {
        if VOTD_CATEGORIES.peek().is_empty() {
            spawn(async move {
                let _ = faith_store::ensure_votd_categories().await;
            });
        }
        if VOTD_DATASET.peek().is_none() {
            spawn(async move {
                let _ = faith_store::ensure_votd_dataset().await;
            });
        }
    });

    let categories = VOTD_CATEGORIES.read().clone();
    let current_trans = CURRENT_TRANSLATION.read().clone();

    // Auto-select the first category once loaded
    use_effect(use_reactive(&categories, move |cats| {
        if selected_cat.peek().is_none()
            && let Some(first) = cats.first()
        {
            selected_cat.set(Some(first.id.clone()));
        }
    }));

    let active_cat_id = selected_cat.read().clone();
    use_effect(use_reactive(&active_cat_id, move |cat_opt| {
        let Some(cat_id) = cat_opt else {
            return;
        };
        let stamp = stale.bump();
        loading_cat.set(true);
        spawn(async move {
            let res = faith_store::load_votd_category_detail(&cat_id).await;
            if !stale.is_stale(stamp) {
                cat_detail.set(Some(res));
                loading_cat.set(false);
            }
        });
    }));

    rsx! {
        div { class: "space-y-5",
            div {
                h2 { class: "text-lg font-bold text-foreground", "Scripture by Topic" }
                p { class: "text-xs text-muted-foreground",
                    "Curated Bible passages for life's seasons, prayers, and study."
                }
            }

            if categories.is_empty() {
                div { class: "flex flex-wrap gap-2 animate-pulse",
                    for i in 0..12 {
                        div { key: "{i}", class: "h-8 w-24 rounded-full bg-muted" }
                    }
                }
            } else {
                div { class: "flex flex-wrap gap-2",
                    for cat in categories.iter() {
                        {
                            let is_active = active_cat_id.as_deref() == Some(cat.id.as_str());
                            let id = cat.id.clone();
                            rsx! {
                                button {
                                    key: "{cat.id}",
                                    r#type: "button",
                                    class: if is_active {
                                        "px-3 py-1.5 rounded-full text-xs font-semibold transition {accent_pill}"
                                    } else {
                                        "px-3 py-1.5 rounded-full text-xs font-medium bg-muted/70 hover:bg-muted text-foreground transition"
                                    },
                                    onclick: move |_| selected_cat.set(Some(id.clone())),
                                    "{cat.name} ({cat.number_of_verses})"
                                }
                            }
                        }
                    }
                }
            }

            if *loading_cat.read() {
                div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-3 animate-pulse",
                    for i in 0..6 {
                        div { key: "{i}", class: "h-20 rounded-xl bg-muted" }
                    }
                }
            } else if let Some(Ok(detail)) = cat_detail.read().as_ref() {
                {
                    let (current_year, _, _) =
                        crate::services::bible_api::date_parts_from_unix_secs(
                            crate::platform::timestamp::now_secs(),
                        );
                    let active_verses = filter_active_topic_verses(&detail.verses, current_year);
                    rsx! {
                        div { class: "space-y-3",
                            if !detail.description.is_empty() {
                                p { class: "text-sm text-muted-foreground", "{detail.description}" }
                            }
                            if active_verses.is_empty() {
                                p { class: "text-sm text-muted-foreground",
                                    "No active passages in this topic."
                                }
                            } else {
                                div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-3",
                                    for (idx, v) in active_verses.into_iter().enumerate() {
                                        {
                                            let b_name = bible_book_display_name(&v.book);
                                            let ref_label = match v.end_verse {
                                                Some(ev) if ev > v.verse => {
                                                    format!("{b_name} {}:{}-{ev}", v.chapter, v.verse)
                                                }
                                                _ => format!("{b_name} {}:{}", v.chapter, v.verse),
                                            };
                                            rsx! {
                                                Link {
                                                    key: "{detail.id}-{idx}",
                                                    to: route_paths::faith_bible_chapter(
                                                        &current_trans,
                                                        &v.book,
                                                        v.chapter,
                                                        Some(v.verse),
                                                    ),
                                                    class: "p-3.5 rounded-xl bg-card border border-border hover:border-amber-500/50 hover:bg-accent/30 transition flex items-center justify-between gap-2",
                                                    div {
                                                        p { class: "font-semibold text-sm text-foreground",
                                                            "{ref_label}"
                                                        }
                                                        p { class: "text-xs text-muted-foreground mt-0.5",
                                                            "Read in {current_trans}"
                                                        }
                                                    }
                                                    span { class: "text-xs font-semibold text-amber-700 dark:text-amber-400 shrink-0",
                                                        "Open →"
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
            } else if let Some(Err(e)) = cat_detail.read().as_ref() {
                p { class: "text-sm text-destructive", "Could not load topic passages: {e}" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quran_chip_label_cuts_at_char_boundary() {
        assert_eq!(quran_chip_label("Short"), "Short");
        assert_eq!(
            quran_chip_label("Sahih International"),
            "Sahih Internation..."
        );
        let accented = "é".repeat(20);
        assert_eq!(
            quran_chip_label(&accented),
            format!("{}...", "é".repeat(17))
        );
    }

    #[test]
    fn filter_active_topic_verses_respects_removed_in_and_added_in() {
        let mk = |book: &str, verse: u32, added_in: Option<i32>, removed_in: Option<i32>| {
            VerseCategoryVerse {
                book: book.to_string(),
                chapter: 1,
                verse,
                end_verse: None,
                added_in,
                removed_in,
            }
        };
        let verses = vec![
            mk("PSA", 1, None, None),             // always active
            mk("PSA", 2, Some(2024), None),       // active since 2024
            mk("PSA", 3, Some(2024), Some(2025)), // removed in 2025
            mk("PSA", 4, Some(2024), Some(2026)), // removed in 2026 (inactive in 2026)
            mk("PSA", 5, Some(2024), Some(2027)), // still active in 2026
            mk("PSA", 6, Some(2027), None),       // not yet added in 2026
        ];
        let active_2026: Vec<u32> = filter_active_topic_verses(&verses, 2026)
            .into_iter()
            .map(|v| v.verse)
            .collect();
        assert_eq!(active_2026, vec![1, 2, 5]);
    }
}
