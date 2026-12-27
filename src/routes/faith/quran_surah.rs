//! Faith Quran Surah Reader
//!
//! Serene Quranic reading surface with:
//! - In-header Surah jump modal (`QuranJumpModal`), `Aa` Typography Modal, & Audio Reciters
//! - Persisted Arabic / Translation / Both display mode + Reflections community tab
//! - Multi-color Public (NIP-84) + Private (Encrypted NIP-78) highlight ribbons
//! - Per-ayah Community Reflections Sheet (`VerseSocialSheet`) & Visual Verse Card generator
//! - `?ayah=N` deep-link scroll-and-highlight
use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{
    ChevronDownIcon, ChevronLeftAlt2Icon, ChevronRightAltIcon, QuranIcon,
};
use crate::components::scripture::{
    reader_typography_classes, PassageDialogs, PassageSelectionToolbar, QuranJumpModal,
    ReaderDisplayModal, ReadingVoice, ScriptureAudioMenu, ScriptureHighlightDraft,
    ScriptureHighlightModal, VerseCardModal, VerseSocialSheet,
};
use crate::components::{HighlightCard, ShareKind, ShareTarget};
use crate::hooks::{use_passage_actions, use_stale_guard};
use crate::routes::Route;
use crate::services::quran_api::{format_ayah_reference, get_audio_url};
use crate::stores::audio::music_player::{self, MusicPlayerStateStoreExt, MusicTrack};
use crate::stores::audio::nostr_music::TrackSource;
use crate::stores::quran_store::{self, CachedSurah};
use crate::stores::settings_store::{self, AppSettingsStoreExt, SETTINGS};
use crate::stores::{auth_store, faith_store, nostr_client};
use crate::utils::nip84;
use dioxus::html::input_data::keyboard_types::Key;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::collections::{BTreeSet, HashSet};
use std::time::Duration;

type Selection = BTreeSet<u32>;

fn build_quran_track(
    surah: u32,
    surah_name: &str,
    reciter: &str,
    ayah: &crate::services::quran_api::Ayah,
) -> MusicTrack {
    let url = ayah
        .audio
        .as_deref()
        .filter(|u| !u.is_empty() && u.contains(reciter))
        .map(String::from)
        .or_else(|| {
            ayah.audio_secondary
                .as_ref()
                .and_then(|list| list.iter().find(|u| !u.is_empty() && u.contains(reciter)))
                .cloned()
        })
        .unwrap_or_else(|| get_audio_url(reciter, ayah.number));
    MusicTrack {
        id: format!("quran-{surah}-{reciter}-{}", ayah.number),
        title: format!("{surah_name} {surah}:{}", ayah.number_in_surah),
        artist: reciter.to_string(),
        album: Some(format!("Surah {surah_name}")),
        media_url: url,
        album_art_url: None,
        artist_art_url: None,
        duration: None,
        artist_id: None,
        album_id: None,
        artist_npub: None,
        source: TrackSource::Quran {
            reciter: reciter.to_string(),
            surah,
            ayah: Some(ayah.number_in_surah),
        },
        msat_total: None,
        created_at: None,
        is_podcast: true,
        is_live_stream: false,
        value_block: None,
        chapters_url: None,
        transcripts: Vec::new(),
        description: None,
        alternate_enclosures: Vec::new(),
    }
}

fn play_quran_surah_audio(
    surah: u32,
    surah_name: &str,
    reciter: &str,
    ayahs: &[crate::services::quran_api::Ayah],
) {
    play_quran_surah_from_ayah(surah, surah_name, reciter, ayahs, 0);
}

fn play_quran_surah_from_ayah(
    surah: u32,
    surah_name: &str,
    reciter: &str,
    ayahs: &[crate::services::quran_api::Ayah],
    start_index: usize,
) {
    if ayahs.is_empty() {
        return;
    }
    let idx = start_index.min(ayahs.len() - 1);
    let queue: Vec<MusicTrack> = ayahs
        .iter()
        .map(|a| build_quran_track(surah, surah_name, reciter, a))
        .collect();
    let target = queue[idx].clone();
    {
        let mut state = music_player::MUSIC_PLAYER.write();
        state.stop_at_end = true;
    }
    if idx == 0 {
        music_player::play_or_toggle_track(target, Some(queue), Some(0));
    } else {
        music_player::play_track(target, Some(queue), Some(idx));
    }
}

const POPULAR_RECITERS: &[&str] = &[
    crate::services::quran_api::DEFAULT_AUDIO_RECITER,
    "ar.husary",
    "ar.minshawi",
    "ar.abdurrahmaansudais",
    "ar.abdulbasitmurattal",
    "ar.mahermuaiqly",
    "ar.shaatree",
    "ar.ahmedajamy",
];

fn reciter_voices() -> Vec<ReadingVoice> {
    let mut voices: Vec<ReadingVoice> = quran_store::AUDIO_EDITIONS
        .read()
        .iter()
        .filter(|edition| edition.edition_type == "versebyverse")
        .map(|edition| ReadingVoice {
            id: edition.identifier.clone(),
            label: edition.english_name.clone(),
        })
        .collect();
    voices.sort_compact_by(|a, b| {
        let rank_a = POPULAR_RECITERS
            .iter()
            .position(|&p| p == a.id)
            .unwrap_or(usize::MAX);
        let rank_b = POPULAR_RECITERS
            .iter()
            .position(|&p| p == b.id)
            .unwrap_or(usize::MAX);
        rank_a.cmp(&rank_b).then_with(|| a.label.cmp(&b.label))
    });
    voices
}

fn play_cached_surah(surah: u32, surah_name: &str, reciter: &str) {
    let translation = quran_store::CURRENT_TRANSLATION.read().clone();
    if let Some(data) = quran_store::get_cached_surah(surah, &translation) {
        play_quran_surah_audio(surah, surah_name, reciter, &data.arabic.ayahs);
    }
}

fn scroll_to_ayah(ayah: u32) {
    let script = crate::platform::dom::scroll_into_view_script(&format!("ayah-{ayah}"));
    let _ = document::eval(&script);
}

#[component]
pub fn FaithQuranSurah(surah: u32, #[props(default)] ayah: Option<u32>) -> Element {
    let surah_ref = quran_store::get_surah_ref(surah);
    let surah_name = surah_ref
        .as_ref()
        .map(|s| s.english_name.clone())
        .unwrap_or_else(|| format!("Surah {surah}"));
    let surah_name_arabic = surah_ref.as_ref().map(|s| s.name.clone()).unwrap_or_default();

    let mut surah_data = use_signal(|| None::<Result<CachedSurah, String>>);
    let saved_mode = SETTINGS
        .resolve()
        .faith()
        .peek()
        .reader
        .quran_display_mode
        .clone();
    let mut active_tab = use_signal(move || match saved_mode.as_str() {
        "arabic" => "arabic",
        "translation" => "translation",
        _ => "both",
    });
    let mut selected_ayahs = use_signal(Selection::new);
    let mut show_toolbar = use_signal(|| false);
    let mut highlighted_jump_ayah = use_signal(|| ayah);

    // Modals & sheets
    let mut show_jump_modal = use_signal(|| false);
    let mut show_display_modal = use_signal(|| false);
    let mut show_highlight_modal = use_signal(|| None::<(String, String, Vec<u32>)>);
    let mut saving_highlight = use_signal(|| false);
    let mut social_sheet_ayah = use_signal(|| None::<(u32, String, String)>);
    let mut verse_card_target = use_signal(|| None::<(String, String)>);
    let mut followed_pubkeys_sig = use_signal(HashSet::<String>::new);

    let actions = use_passage_actions();
    let is_authenticated = auth_store::is_authenticated();
    let toast = consume_toast();
    let load = use_stale_guard();
    let retry = use_stale_guard();

    use_effect(move || {
        if !*quran_store::QURAN_STORE_INITIALIZED.read() {
            spawn(async move {
                let _ = quran_store::initialize().await;
            });
        }
        if !*faith_store::PRIVATE_HIGHLIGHTS_LOADED.read() {
            spawn(async move {
                let _ = faith_store::load_private_highlights().await;
            });
        }
        if let Some(pk) = auth_store::get_pubkey() {
            spawn(async move {
                if let Ok(list) = nostr_client::fetch_contacts(pk).await {
                    followed_pubkeys_sig.set(
                        list.into_iter()
                            .map(|s| s.to_ascii_lowercase())
                            .collect(),
                    );
                }
            });
        }
    });

    use_effect(use_reactive((&surah, &ayah), move |(surah, target_ayah)| {
        if !(1..=114).contains(&surah) {
            return;
        }
        let translation = quran_store::CURRENT_TRANSLATION.read().clone();
        retry.track();
        let stamp = load.bump();
        selected_ayahs.set(Selection::new());
        show_toolbar.set(false);
        surah_data.set(None);
        highlighted_jump_ayah.set(target_ayah);
        spawn(async move {
            let loaded = quran_store::load_surah(surah, &translation).await;
            if let Err(e) = &loaded {
                log::error!("Failed to load surah {surah}: {e}");
            }
            if load.is_stale(stamp) {
                return;
            }
            if loaded.is_ok() {
                quran_store::record_reading_position(surah, &translation);
            }
            let on_the_page = loaded.is_ok();
            surah_data.set(Some(loaded));
            if on_the_page {
                if let Some(a) = target_ayah {
                    crate::platform::timer::sleep_ms(120).await;
                    if !load.is_stale(stamp) {
                        scroll_to_ayah(a);
                    }
                }
                let surah_highlights = quran_store::fetch_surah_highlights(surah);
                let user_highlights = async {
                    if auth_store::is_authenticated()
                        && let Ok(pubkey) = nostr_client::get_cached_pubkey()
                    {
                        let _ = quran_store::fetch_user_highlights(&pubkey).await;
                    }
                };
                let _ = futures::join!(surah_highlights, user_highlights);
            }
        });
    }));

    if !(1..=114).contains(&surah) {
        return rsx! {
            div { class: "flex flex-col items-center justify-center min-h-[60vh] gap-4 p-4",
                h2 { class: "text-xl font-bold text-destructive", "Surah Not Found" }
                p { class: "text-muted-foreground",
                    "Surah {surah} does not exist. There are 114 surahs in the Quran."
                }
                Link {
                    to: Route::FaithHome { tab: None },
                    class: "px-4 py-2.5 bg-primary text-primary-foreground rounded-lg text-sm font-medium",
                    "Back to Faith"
                }
            }
        };
    }

    let reader_prefs = SETTINGS.resolve().faith().cloned().reader;
    let typography_classes = reader_typography_classes(&reader_prefs);
    let edition_label = quran_store::CURRENT_TRANSLATION.read().clone();

    // Active recited ayah highlight & auto-follow (subscribes only to track switches, never 4 Hz time).
    let player_store = music_player::MUSIC_PLAYER.resolve();
    let current_track = player_store.current_track().cloned();
    let is_playing_audio = *player_store.is_playing().read();
    let active_audio_ayah: Option<u32> = current_track.as_ref().and_then(|t| {
        if let TrackSource::Quran {
            surah: s, ayah: a, ..
        } = &t.source
            && *s == surah
        {
            *a
        } else {
            None
        }
    });
    let mut last_auto_scrolled_ayah = use_signal(|| None::<u32>);
    use_effect(use_reactive(
        (&active_audio_ayah, &reader_prefs.auto_follow_audio, &is_playing_audio),
        move |(ayah_opt, auto_follow, playing)| {
            if playing
                && auto_follow
                && let Some(a) = ayah_opt
                && *last_auto_scrolled_ayah.peek() != Some(a)
            {
                last_auto_scrolled_ayah.set(Some(a));
                scroll_to_ayah(a);
            }
        },
    ));
    let surah_name_for_listen = surah_name.clone();
    let chapter_key = nip84::quran_surah_i_tag(surah);
    let followed_pubkeys = followed_pubkeys_sig.read().clone();
    let surah_highlights_list = quran_store::CURRENT_SURAH_HIGHLIGHTS.read().clone();

    let surah_name_for_play = surah_name.clone();
    let surah_name_for_copy = surah_name.clone();
    #[cfg(feature = "ai_chat")]
    let surah_name_for_ai = surah_name.clone();
    let surah_name_for_hl = surah_name.clone();
    let surah_name_for_share = surah_name.clone();
    let surah_name_for_card = surah_name.clone();
    let surah_name_for_refl = surah_name.clone();
    let edition_for_copy = edition_label.clone();
    #[cfg(feature = "ai_chat")]
    let edition_for_ai = edition_label.clone();
    let edition_for_hl = edition_label.clone();
    let edition_for_share = edition_label.clone();
    let edition_for_card = edition_label.clone();
    let edition_for_refl = edition_label.clone();
    let edition_for_save = edition_label.clone();
    let chapter_key_for_save = chapter_key.clone();

    let mut handle_ayah_click = move |ayah_num: u32| {
        highlighted_jump_ayah.set(None);
        let mut current = selected_ayahs.write();
        if current.contains(&ayah_num) {
            current.remove(&ayah_num);
        } else {
            current.insert(ayah_num);
        }
        let is_empty = current.is_empty();
        drop(current);
        show_toolbar.set(!is_empty);
    };

    let clear_selection = move |_| {
        selected_ayahs.set(Selection::new());
        show_toolbar.set(false);
    };

    let copy_ayahs = move |_| {
        if let Some(Ok(data)) = surah_data.read().as_ref() {
            let selected: Vec<u32> = selected_ayahs.read().iter().copied().collect();
            if selected.is_empty() {
                return;
            }
            let text = build_selected_text(data, &selected, &surah_name_for_copy);
            let reference = format_selected_ayahs_reference(
                &surah_name_for_copy,
                &selected,
                &edition_for_copy,
            );
            let full_text = format!("{text}\n\u{2014} {reference}");
            let toast_c = toast;
            spawn(async move {
                if let Err(e) = crate::platform::clipboard::copy_to_clipboard(&full_text).await {
                    log::error!("Clipboard write failed: {:?}", e);
                    toast_c.error("Failed to copy to clipboard".to_string(), ToastOptions::new());
                    return;
                }
                toast_c.success(
                    "Copied to clipboard".to_string(),
                    ToastOptions::new().duration(Duration::from_secs(2)),
                );
                selected_ayahs.set(Selection::new());
                show_toolbar.set(false);
            });
        }
    };

    let mut set_mode = move |mode: &'static str| {
        active_tab.set(mode);
        if matches!(mode, "arabic" | "translation" | "both") {
            let mut next = SETTINGS.resolve().faith().peek().reader.clone();
            next.quran_display_mode = mode.to_string();
            spawn(async move {
                settings_store::update_faith_reader_prefs(next).await;
            });
        }
    };

    let selected_count = selected_ayahs.read().len();
    let current_tab = *active_tab.read();

    rsx! {
        div { class: "flex flex-col min-h-screen",
            // Sticky Header
            div { class: "sticky top-0 pt-safe-top lg:pt-0 bg-background/85 backdrop-blur-xl z-20 border-b border-border",
                div { class: "max-w-4xl mx-auto px-3 sm:px-4 py-2.5",
                    div { class: "flex items-center justify-between gap-2",
                        Link {
                            to: Route::FaithHome { tab: None },
                            class: "p-2 hover:bg-muted rounded-lg transition shrink-0",
                            title: "Back to Faith",
                            ChevronLeftAlt2Icon { class: "w-5 h-5".to_string() }
                        }

                        button {
                            r#type: "button",
                            class: "text-center flex-1 min-w-0 px-2 py-1 rounded-lg hover:bg-muted transition",
                            title: "Jump to Surah or Ayah",
                            onclick: move |_| show_jump_modal.set(true),
                            div { class: "inline-flex items-center justify-center gap-1 max-w-full",
                                h1 { class: "text-base sm:text-lg font-bold truncate",
                                    "{surah}. {surah_name}"
                                }
                                ChevronDownIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                            }
                            p { class: "text-xs text-muted-foreground truncate",
                                "{surah_name_arabic} · {edition_label}"
                            }
                        }

                        div { class: "flex gap-0.5 sm:gap-1 items-center shrink-0",
                            button {
                                r#type: "button",
                                class: "px-2 py-1.5 rounded-lg hover:bg-muted transition text-sm font-serif font-semibold text-muted-foreground hover:text-foreground",
                                title: "Display & typography settings",
                                onclick: move |_| show_display_modal.set(true),
                                "Aa"
                            }
                            ScriptureAudioMenu {
                                heading: "Audio Reciters".to_string(),
                                voices: reciter_voices(),
                                on_pick: move |reciter: String| {
                                    let r_save = reciter.clone();
                                    let mut next = SETTINGS.resolve().faith().peek().reader.clone();
                                    if next.preferred_quran_reciter.as_deref() != Some(r_save.as_str()) {
                                        next.preferred_quran_reciter = Some(r_save);
                                        spawn(async move {
                                            settings_store::update_faith_reader_prefs(next).await;
                                        });
                                    }
                                    play_cached_surah(surah, &surah_name_for_play, &reciter);
                                },
                            }
                            if surah > 1 {
                                Link {
                                    to: Route::FaithQuranSurah {
                                        surah: surah - 1,
                                        ayah: None,
                                    },
                                    class: "p-1.5 hover:bg-muted rounded-lg transition",
                                    aria_label: "Previous surah",
                                    ChevronLeftAlt2Icon { class: "w-5 h-5".to_string() }
                                }
                            }
                            if surah < 114 {
                                Link {
                                    to: Route::FaithQuranSurah {
                                        surah: surah + 1,
                                        ayah: None,
                                    },
                                    class: "p-1.5 hover:bg-muted rounded-lg transition",
                                    aria_label: "Next surah",
                                    ChevronRightAltIcon { class: "w-5 h-5".to_string() }
                                }
                            }
                        }
                    }
                }

                // Mode & Community Tab Bar
                div { class: "max-w-4xl mx-auto px-3 sm:px-4 flex gap-1 overflow-x-auto scrollbar-hide border-t border-border/50",
                    for (tab_id, label) in [
                        ("both", "Arabic + Translation"),
                        ("arabic", "Arabic"),
                        ("translation", "Translation"),
                        ("community", "Reflections"),
                    ] {
                        button {
                            key: "{tab_id}",
                            r#type: "button",
                            class: if current_tab == tab_id {
                                "px-3 py-2 text-xs sm:text-sm font-semibold border-b-2 border-emerald-500 text-foreground whitespace-nowrap transition"
                            } else {
                                "px-3 py-2 text-xs sm:text-sm font-medium text-muted-foreground hover:text-foreground whitespace-nowrap transition"
                            },
                            onclick: move |_| set_mode(tab_id),
                            "{label}"
                            if tab_id == "community" && !surah_highlights_list.is_empty() {
                                span { class: "ml-1.5 px-1.5 py-0.5 rounded-full bg-emerald-500/15 text-emerald-800 dark:text-emerald-300 text-[10px]",
                                    "{surah_highlights_list.len()}"
                                }
                            }
                        }
                    }
                }
            }

            // Main Content
            div { class: "flex-1",
                div { class: "max-w-3xl mx-auto px-4 sm:px-6 py-6 pb-36",
                    match surah_data.read().as_ref() {
                        None => rsx! {
                            div { class: "space-y-4 animate-pulse",
                                for i in 0..10 {
                                    div {
                                        key: "{i}",
                                        class: "h-4 bg-muted rounded",
                                        style: "width: {70 + (i % 3) * 10}%",
                                    }
                                }
                            }
                        },
                        Some(Err(err)) => rsx! {
                            div { class: "text-center py-16 space-y-3",
                                div { class: "text-destructive font-semibold", "Error loading surah" }
                                p { class: "text-sm text-muted-foreground", "{err}" }
                                button {
                                    r#type: "button",
                                    class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg text-sm font-medium",
                                    onclick: move |_| {
                                        retry.bump();
                                    },
                                    "Try Again"
                                }
                            }
                        },
                        Some(Ok(data)) => {
                            let show_arabic = current_tab == "arabic" || current_tab == "both";
                            let show_translation =
                                current_tab == "translation" || current_tab == "both";
                            let show_numbers = reader_prefs.show_verse_numbers;
                            let show_badges = reader_prefs.show_community_highlights;

                            rsx! {
                                if current_tab == "community" {
                                    div { class: "space-y-4",
                                        div { class: "flex items-center justify-between",
                                            h2 { class: "text-base font-semibold",
                                                "Community Reflections on {surah_name}"
                                            }
                                            span { class: "text-xs text-muted-foreground",
                                                "{surah_highlights_list.len()} shared"
                                            }
                                        }
                                        if surah_highlights_list.is_empty() {
                                            div { class: "text-center py-12 rounded-xl border border-dashed border-border space-y-2",
                                                QuranIcon { class: "w-8 h-8 mx-auto text-muted-foreground/60".to_string() }
                                                p { class: "text-sm font-medium text-foreground",
                                                    "No public reflections on this surah yet"
                                                }
                                                p { class: "text-xs text-muted-foreground",
                                                    "Tap any ayah while reading to save a private note or share a reflection."
                                                }
                                            }
                                        } else {
                                            for hl in surah_highlights_list.iter() {
                                                HighlightCard {
                                                    key: "{hl.event.id}",
                                                    event: hl.event.clone(),
                                                    compact_context: true,
                                                }
                                            }
                                        }
                                    }
                                } else {
                                    // Bismillah
                                    if surah != 9 && surah != 1 {
                                        div {
                                            class: "text-center text-2xl sm:text-3xl leading-loose py-5 mb-4 border-b border-border/50 text-emerald-900 dark:text-emerald-200",
                                            dir: "rtl",
                                            "بِسْمِ ٱللَّهِ ٱلرَّحْمَـٰنِ ٱلرَّحِيمِ"
                                        }
                                    }

                                    // Ayah list
                                    div { class: "space-y-3 {typography_classes}",
                                        for ayah_item in &data.arabic.ayahs {
                                            {
                                                let ayah_num = ayah_item.number_in_surah;
                                                let is_selected = selected_ayahs.read().contains(&ayah_num);
                                                let is_jump_target = *highlighted_jump_ayah.read() == Some(ayah_num);
                                                let is_spoken_ayah = active_audio_ayah == Some(ayah_num);
                                                let translation_text = data.translation.as_ref().and_then(|t| {
                                                    t.ayahs
                                                        .iter()
                                                        .find(|a| a.number_in_surah == ayah_num)
                                                        .map(|a| a.text.clone())
                                                });
                                                let user_hl_style = quran_store::get_user_ayah_highlight_style(
                                                    surah,
                                                    ayah_num,
                                                    ayah_item.number,
                                                );
                                                let highlight_count =
                                                    quran_store::get_ayah_highlight_count(surah, ayah_num);
                                                let sajda = ayah_item.sajda.is_sajda();
                                                let ayah_bg = if is_selected {
                                                    "bg-primary/15 ring-2 ring-primary/70"
                                                } else if is_spoken_ayah {
                                                    "bg-emerald-500/15 ring-1 ring-emerald-500/60"
                                                } else if is_jump_target {
                                                    "bg-emerald-200/45 dark:bg-emerald-500/20 ring-2 ring-emerald-500/70"
                                                } else if let Some((color, _)) = user_hl_style {
                                                    color.ribbon_bg_class()
                                                } else {
                                                    "hover:bg-muted/40"
                                                };
                                                let is_private_hl =
                                                    user_hl_style.is_some_and(|(_, is_priv)| is_priv);
                                                let sheet_text = translation_text
                                                    .clone()
                                                    .unwrap_or_else(|| ayah_item.text.clone());
                                                let sheet_ref = format_ayah_reference(
                                                    &surah_name,
                                                    ayah_num,
                                                    &edition_label,
                                                );

                                                rsx! {
                                                    div {
                                                        key: "ayah-{ayah_num}",
                                                        id: "ayah-{ayah_num}",
                                                        tabindex: 0,
                                                        role: "button",
                                                        aria_pressed: "{is_selected}",
                                                        class: "cursor-pointer rounded-xl px-3.5 py-3 transition-colors border border-transparent focus:outline-hidden focus:ring-2 focus:ring-primary {ayah_bg}",
                                                        onclick: move |_| handle_ayah_click(ayah_num),
                                                        onkeydown: move |evt: KeyboardEvent| {
                                                            match evt.key() {
                                                                Key::Enter => handle_ayah_click(ayah_num),
                                                                Key::Character(ref ch) if ch == " " => {
                                                                    evt.prevent_default();
                                                                    handle_ayah_click(ayah_num);
                                                                }
                                                                _ => {}
                                                            }
                                                        },
                                                        div { class: "flex items-start gap-3",
                                                            if show_numbers {
                                                                span { class: "font-sans text-xs font-semibold text-emerald-700 dark:text-emerald-400 bg-emerald-500/10 rounded-full min-w-7 h-7 px-1.5 flex items-center justify-center shrink-0 mt-1 select-none",
                                                                    "{ayah_num}"
                                                                }
                                                            }
                                                            div { class: "flex-1 min-w-0 space-y-2.5",
                                                                if show_arabic {
                                                                    div {
                                                                        class: "text-2xl sm:text-[1.65rem] leading-[2.2] font-normal text-foreground",
                                                                        dir: "rtl",
                                                                        "{ayah_item.text}"
                                                                    }
                                                                }
                                                                if show_translation {
                                                                    if let Some(ref text) = translation_text {
                                                                        div { class: "text-foreground/90 leading-relaxed",
                                                                            "{text}"
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                            div { class: "flex flex-col items-end gap-1 shrink-0 pt-1",
                                                                if is_private_hl && !is_selected {
                                                                    span {
                                                                        class: "text-muted-foreground opacity-75 inline-flex",
                                                                        title: "Private encrypted highlight",
                                                                        crate::components::icons::LockIcon { class: "w-3.5 h-3.5".to_string() }
                                                                    }
                                                                }
                                                                if show_badges && highlight_count > 0 && !is_selected {
                                                                    button {
                                                                        r#type: "button",
                                                                        class: "px-1.5 py-0.5 rounded-full bg-emerald-500/15 hover:bg-emerald-500/30 text-emerald-800 dark:text-emerald-300 font-sans text-[10px] font-semibold transition",
                                                                        title: "{highlight_count} community reflections",
                                                                        onclick: move |e: MouseEvent| {
                                                                            e.stop_propagation();
                                                                            social_sheet_ayah.set(Some((
                                                                                ayah_num,
                                                                                sheet_ref.clone(),
                                                                                sheet_text.clone(),
                                                                            )));
                                                                        },
                                                                        "{highlight_count}"
                                                                    }
                                                                }
                                                                if sajda {
                                                                    span {
                                                                        class: "text-xs text-amber-600 dark:text-amber-400",
                                                                        title: "Prostration (Sajda)",
                                                                        "۩"
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    // Bottom Prev / Next Surah Navigation
                                    div { class: "mt-10 pt-6 border-t border-border flex items-center justify-between gap-3",
                                        if surah > 1 {
                                            Link {
                                                to: Route::FaithQuranSurah {
                                                    surah: surah - 1,
                                                    ayah: None,
                                                },
                                                class: "inline-flex items-center gap-1.5 px-4 py-2.5 rounded-xl bg-muted/60 hover:bg-muted text-sm font-medium transition",
                                                ChevronLeftAlt2Icon { class: "w-4 h-4".to_string() }
                                                "Previous Surah"
                                            }
                                        } else {
                                            div {}
                                        }
                                        if surah < 114 {
                                            Link {
                                                to: Route::FaithQuranSurah {
                                                    surah: surah + 1,
                                                    ayah: None,
                                                },
                                                class: "inline-flex items-center gap-1.5 px-4 py-2.5 rounded-xl bg-muted/60 hover:bg-muted text-sm font-medium transition",
                                                "Next Surah"
                                                ChevronRightAltIcon { class: "w-4 h-4".to_string() }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Floating Selection Toolbar
            if *show_toolbar.read() && selected_count > 0 {
                PassageSelectionToolbar {
                    count: selected_count,
                    unit: "ayahs",
                    on_copy: copy_ayahs,
                    on_ask_ai: {
                        #[cfg(feature = "ai_chat")]
                        {
                            let surah_name_ai = surah_name_for_ai.clone();
                            let edition_ai = edition_for_ai.clone();
                            Some(EventHandler::new(move |_| {
                                if let Some(Ok(data)) = surah_data.read().as_ref() {
                                    let selected: Vec<u32> =
                                        selected_ayahs.read().iter().copied().collect();
                                    if selected.is_empty() {
                                        return;
                                    }
                                    let reference = format_selected_ayahs_reference(
                                        &surah_name_ai,
                                        &selected,
                                        &edition_ai,
                                    );
                                    let text = build_selected_text(data, &selected, &surah_name_ai);
                                    let min_a = selected.iter().copied().min().unwrap_or(1);
                                    let max_a = selected.iter().copied().max().unwrap_or(min_a);
                                    let surrounding_nums: Vec<u32> = (min_a.saturating_sub(2)..=max_a.saturating_add(2))
                                        .filter(|n| *n > 0 && !selected.contains(n))
                                        .collect();
                                    let surrounding_text = if surrounding_nums.is_empty() {
                                        String::new()
                                    } else {
                                        build_selected_text(data, &surrounding_nums, &surah_name_ai)
                                    };
                                    let mut system_context =
                                        format!("Quran passage: {reference}\n\n{text}");
                                    if !surrounding_text.trim().is_empty() {
                                        system_context.push_str("\n\nSurrounding ayahs for context:\n");
                                        system_context.push_str(&surrounding_text);
                                    }
                                    let payload = crate::stores::ai_chat_seed_store::AiContextPayload {
                                        kind: crate::stores::ai_chat_seed_store::AiContextKind::Quran,
                                        title: reference,
                                        subtitle: Some(format!("Surah {surah} · {edition_ai}")),
                                        excerpt: if text.chars().count() > 280 {
                                            format!("{}…", text.chars().take(280).collect::<String>())
                                        } else {
                                            text
                                        },
                                        system_context,
                                        source_route: Some(Route::FaithQuranSurah {
                                            surah,
                                            ayah: selected.first().copied(),
                                        }),
                                        suggested_prompts: vec![
                                            crate::stores::ai_chat_seed_store::AiQuickPrompt::new(
                                                "Tafsir & context",
                                                "Summarize the classical tafsir and context of revelation for these ayahs.",
                                            ),
                                            crate::stores::ai_chat_seed_store::AiQuickPrompt::new(
                                                "Key themes",
                                                "Explain the main themes and spiritual lessons in these ayahs.",
                                            ),
                                            crate::stores::ai_chat_seed_store::AiQuickPrompt::new(
                                                "Arabic roots",
                                                "Explain key Arabic terms and root words appearing in these ayahs.",
                                            ),
                                            crate::stores::ai_chat_seed_store::AiQuickPrompt::new(
                                                "Related ayahs",
                                                "Reference other closely related ayahs across the Quran.",
                                            ),
                                        ],
                                        auto_prompt: None,
                                    };
                                    actions.ask_ai_context(payload);
                                }
                            }))
                        }
                        #[cfg(not(feature = "ai_chat"))]
                        {
                            None
                        }
                    },
                    on_highlight: Some(EventHandler::new(move |_| {
                        if let Some(Ok(data)) = surah_data.read().as_ref() {
                            let selected: Vec<u32> = selected_ayahs.read().iter().copied().collect();
                            if selected.is_empty() {
                                return;
                            }
                            let text = build_selected_text(data, &selected, &surah_name_for_hl);
                            let reference = format_selected_ayahs_reference(
                                &surah_name_for_hl,
                                &selected,
                                &edition_for_hl,
                            );
                            show_highlight_modal.set(Some((text, reference, selected)));
                        }
                    })),
                    on_reflections: Some(EventHandler::new(move |_| {
                        if let Some(Ok(data)) = surah_data.read().as_ref() {
                            let selected: Vec<u32> = selected_ayahs.read().iter().copied().collect();
                            if let Some(&first) = selected.first() {
                                let text = data
                                    .translation
                                    .as_ref()
                                    .and_then(|t| {
                                        t.ayahs
                                            .iter()
                                            .find(|a| a.number_in_surah == first)
                                            .map(|a| a.text.clone())
                                    })
                                    .or_else(|| {
                                        data.arabic
                                            .ayahs
                                            .iter()
                                            .find(|a| a.number_in_surah == first)
                                            .map(|a| a.text.clone())
                                    })
                                    .unwrap_or_default();
                                let reference = format_ayah_reference(
                                    &surah_name_for_refl,
                                    first,
                                    &edition_for_refl,
                                );
                                social_sheet_ayah.set(Some((first, reference, text)));
                            }
                        }
                    })),
                    on_listen_here: Some(EventHandler::new(move |_| {
                        let first_ayah_opt = selected_ayahs.read().iter().next().copied();
                        if let Some(Ok(data)) = surah_data.read().as_ref()
                            && let Some(first_ayah) = first_ayah_opt
                        {
                            let start_idx = data
                                .arabic
                                .ayahs
                                .iter()
                                .position(|a| a.number_in_surah == first_ayah)
                                .unwrap_or(0);
                            let reciter = SETTINGS
                                .resolve()
                                .faith()
                                .peek()
                                .reader
                                .preferred_quran_reciter
                                .clone()
                                .unwrap_or_else(|| {
                                    crate::services::quran_api::DEFAULT_AUDIO_RECITER.to_string()
                                });
                            play_quran_surah_from_ayah(
                                surah,
                                &surah_name_for_listen,
                                &reciter,
                                &data.arabic.ayahs,
                                start_idx,
                            );
                            selected_ayahs.set(Selection::new());
                            show_toolbar.set(false);
                        }
                    })),
                    on_verse_card: Some(EventHandler::new(move |_| {
                        if let Some(Ok(data)) = surah_data.read().as_ref() {
                            let selected: Vec<u32> = selected_ayahs.read().iter().copied().collect();
                            if selected.is_empty() {
                                return;
                            }
                            let text = build_translation_or_arabic(data, &selected);
                            let reference = format_selected_ayahs_reference(
                                &surah_name_for_card,
                                &selected,
                                &edition_for_card,
                            );
                            verse_card_target.set(Some((text, reference)));
                        }
                    })),
                    on_share: is_authenticated.then_some(EventHandler::new(move |_| {
                        if let Some(Ok(data)) = surah_data.read().as_ref() {
                            let selected: Vec<u32> = selected_ayahs.read().iter().copied().collect();
                            if selected.is_empty() {
                                return;
                            }
                            let text = build_selected_text(data, &selected, &surah_name_for_share);
                            let reference = format_selected_ayahs_reference(
                                &surah_name_for_share,
                                &selected,
                                &edition_for_share,
                            );
                            let url = quran_store::get_nostr_blue_quran_faith_url(
                                surah,
                                selected.first().copied(),
                            );
                            actions.share(ShareTarget::content(
                                reference,
                                url,
                                ShareKind::QuranAyah,
                                None,
                                Some(text),
                            ));
                        }
                    })),
                    on_clear: clear_selection,
                }
            }

            PassageDialogs { actions }

            if *show_jump_modal.read() {
                QuranJumpModal {
                    current_surah: surah,
                    on_close: move |_| show_jump_modal.set(false),
                }
            }

            if *show_display_modal.read() {
                ReaderDisplayModal {
                    is_bible: false,
                    on_close: move |_| show_display_modal.set(false),
                }
            }

            if let Some((hl_text, hl_ref, hl_ayahs)) = show_highlight_modal.read().clone() {
                ScriptureHighlightModal {
                    content: hl_text.clone(),
                    reference: hl_ref.clone(),
                    submitting: *saving_highlight.read(),
                    on_cancel: move |_| show_highlight_modal.set(None),
                    on_confirm: move |draft: ScriptureHighlightDraft| {
                        let text = hl_text.clone();
                        let reference = hl_ref.clone();
                        let ayahs = hl_ayahs.clone();
                        let edition = edition_for_save.clone();
                        let ch_key = chapter_key_for_save.clone();
                        let toast_c = toast;
                        saving_highlight.set(true);
                        spawn(async move {
                            let res = if draft.is_private {
                                faith_store::save_private_highlight(
                                    "quran",
                                    &ch_key,
                                    ayahs,
                                    &edition,
                                    &surah.to_string(),
                                    surah,
                                    &reference,
                                    &text,
                                    draft.note.clone(),
                                    draft.color,
                                    draft.tags.clone(),
                                )
                                .await
                                .map(|_| ())
                            } else {
                                quran_store::create_rich_highlight(
                                    &text,
                                    &reference,
                                    surah,
                                    &ayahs,
                                    draft.note.as_deref(),
                                    draft.color,
                                    draft.tags.clone(),
                                    draft.also_post_note,
                                )
                                .await
                                .map(|_| ())
                            };
                            saving_highlight.set(false);
                            match res {
                                Ok(()) => {
                                    show_highlight_modal.set(None);
                                    selected_ayahs.set(Selection::new());
                                    show_toolbar.set(false);
                                    toast_c.success(
                                        if draft.is_private {
                                            "Saved privately (encrypted)".to_string()
                                        } else {
                                            "Highlight published to Nostr".to_string()
                                        },
                                        ToastOptions::new().duration(Duration::from_secs(3)),
                                    );
                                }
                                Err(err) => {
                                    toast_c.error(
                                        "Failed to save highlight".to_string(),
                                        ToastOptions::new()
                                            .description(err)
                                            .duration(Duration::from_secs(4)),
                                    );
                                }
                            }
                        });
                    },
                }
            }

            if let Some((a_num, a_ref, a_text)) = social_sheet_ayah.read().clone() {
                {
                    let pub_for_ayah = quran_store::get_highlights_for_ayah(surah, a_num);
                    let a_text_for_add = a_text.clone();
                    let a_ref_for_add = a_ref.clone();
                    rsx! {
                        VerseSocialSheet {
                            open: true,
                            reference: a_ref,
                            verse_text: a_text,
                            chapter_key: chapter_key.clone(),
                            verse_num: a_num,
                            public_highlights: pub_for_ayah,
                            followed_pubkeys: followed_pubkeys.clone(),
                            on_add_highlight: move |_| {
                                social_sheet_ayah.set(None);
                                show_highlight_modal.set(Some((
                                    a_text_for_add.clone(),
                                    a_ref_for_add.clone(),
                                    vec![a_num],
                                )));
                            },
                            on_close: move |_| social_sheet_ayah.set(None),
                        }
                    }
                }
            }

            if let Some((card_text, card_ref)) = verse_card_target.read().clone() {
                VerseCardModal {
                    verse_text: card_text,
                    reference: card_ref,
                    share_url: Some(quran_store::get_nostr_blue_quran_faith_url(
                        surah,
                        selected_ayahs.read().iter().next().copied(),
                    )),
                    is_quran: true,
                    on_close: move |_| verse_card_target.set(None),
                }
            }
        }
    }
}

fn build_selected_text(data: &CachedSurah, ayah_nums: &[u32], surah_name: &str) -> String {
    let mut lines = Vec::new();
    for &num in ayah_nums {
        if let Some(ayah) = data.arabic.ayahs.iter().find(|a| a.number_in_surah == num) {
            let translation_text = data.translation.as_ref().and_then(|t| {
                t.ayahs
                    .iter()
                    .find(|a| a.number_in_surah == num)
                    .map(|a| a.text.clone())
            });
            let mut line = format!("{surah_name}:{num} ");
            line.push_str(&ayah.text);
            if let Some(trans) = translation_text {
                line.push('\n');
                line.push_str(&trans);
            }
            lines.push(line);
        }
    }
    lines.join(" ")
}

fn build_translation_or_arabic(data: &CachedSurah, ayah_nums: &[u32]) -> String {
    let mut parts = Vec::new();
    for &num in ayah_nums {
        if let Some(trans) = data.translation.as_ref().and_then(|t| {
            t.ayahs
                .iter()
                .find(|a| a.number_in_surah == num)
                .map(|a| a.text.clone())
        }) {
            parts.push(trans);
        } else if let Some(ar) = data.arabic.ayahs.iter().find(|a| a.number_in_surah == num) {
            parts.push(ar.text.clone());
        }
    }
    parts.join(" ")
}

fn format_selected_ayahs_reference(surah_name: &str, ayah_nums: &[u32], edition: &str) -> String {
    if ayah_nums.len() == 1 {
        format_ayah_reference(surah_name, ayah_nums[0], edition)
    } else if let (Some(&first), Some(&last)) = (ayah_nums.first(), ayah_nums.last()) {
        format!("{surah_name}:{first}-{last} ({edition})")
    } else {
        format!("{surah_name} ({edition})")
    }
}
