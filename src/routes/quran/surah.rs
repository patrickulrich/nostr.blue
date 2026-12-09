use crate::components::scripture::{
    PassageDialogs, PassageSelectionToolbar, ReadingVoice, ScriptureAudioMenu,
};
use crate::components::{ShareKind, ShareTarget};
use crate::hooks::{use_passage_actions, use_stale_guard};
use crate::routes::Route;
use crate::services::quran_api::{format_ayah_reference, get_audio_url};
use crate::stores::audio::music_player::{self, MusicTrack};
use crate::stores::audio::nostr_music::TrackSource;
use crate::stores::quran_store::{self, CachedSurah};
use crate::stores::auth_store;
use dioxus::html::input_data::keyboard_types::Key;
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use std::collections::BTreeSet;

/// The ayahs selected on the page, in the order they are read.
type Selection = BTreeSet<u32>;

fn build_quran_track(
    surah: u32,
    surah_name: &str,
    reciter: &str,
    ayah_number: u32,
    ayah_in_surah: u32,
) -> MusicTrack {
    let url = get_audio_url(reciter, ayah_number);
    MusicTrack {
        id: format!("quran-{}-{}-{}", surah, reciter, ayah_number),
        title: format!("{} {}:{}", surah_name, surah, ayah_in_surah),
        artist: reciter.to_string(),
        album: Some(format!("Surah {}", surah_name)),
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
        },
        msat_total: None,
        created_at: None,
        is_podcast: true,
        is_live_stream: false,
        value_block: None,
        chapters_url: None,
        transcripts: Vec::new(),
    }
}

fn play_quran_surah_audio(
    surah: u32,
    surah_name: &str,
    reciter: &str,
    ayahs: &[crate::services::quran_api::Ayah],
) {
    if ayahs.is_empty() {
        return;
    }
    let first = &ayahs[0];
    let track = build_quran_track(surah, surah_name, reciter, first.number, first.number_in_surah);
    let mut state = music_player::MUSIC_PLAYER.write();
    state.stop_at_end = true;
    drop(state);
    music_player::play_or_toggle_track(track, None, None);

    if ayahs.len() > 1 {
        let rest: Vec<MusicTrack> = ayahs[1..]
            .iter()
            .map(|a| build_quran_track(surah, surah_name, reciter, a.number, a.number_in_surah))
            .collect();
        music_player::append_to_playlist(rest);
    }
}

/// The reciters the surah can be played in, verse by verse.
fn reciter_voices() -> Vec<ReadingVoice> {
    quran_store::AUDIO_EDITIONS
        .read()
        .iter()
        .filter(|edition| edition.edition_type == "versebyverse")
        .take(8)
        .map(|edition| ReadingVoice {
            id: edition.identifier.clone(),
            label: edition.english_name.clone(),
        })
        .collect()
}

/// Plays the surah, in the translation the reader has chosen, in `reciter`'s
/// voice — from the copy that was loaded; there is nothing to play by when
/// the surah is not on the page.
fn play_cached_surah(surah: u32, surah_name: &str, reciter: &str) {
    let translation = quran_store::CURRENT_TRANSLATION.read().clone();
    if let Some(data) = quran_store::get_cached_surah(surah, &translation) {
        play_quran_surah_audio(surah, surah_name, reciter, &data.arabic.ayahs);
    }
}

#[component]
pub fn QuranSurah(surah: u32) -> Element {
    let surah_ref = quran_store::get_surah_ref(surah);
    let surah_name = surah_ref
        .as_ref()
        .map(|s| s.english_name.clone())
        .unwrap_or_else(|| format!("Surah {}", surah));
    let surah_name_arabic = surah_ref.as_ref().map(|s| s.name.clone()).unwrap_or_default();

    // Hooks come first; a surah out of range returns after them.
    let mut surah_data = use_signal(|| None::<Result<CachedSurah, String>>);
    let mut active_tab = use_signal(|| "translation");
    let mut selected_ayahs = use_signal(Selection::new);
    let mut show_toolbar = use_signal(|| false);
    let actions = use_passage_actions();
    let is_authenticated = auth_store::is_authenticated();
    let toast = consume_toast();
    let load = use_stale_guard();
    let retry = use_stale_guard();

    // The surah, in the translation the reader has chosen; loaded again when
    // either changes or the reader asks for it again. A load that lands
    // after that is dropped as the previous one's.
    use_effect(use_reactive(&surah, move |surah| {
        if !(1..=114).contains(&surah) {
            return;
        }
        let translation = quran_store::CURRENT_TRANSLATION.read().clone();
        retry.track();
        let stamp = load.bump();
        selected_ayahs.set(Selection::new());
        show_toolbar.set(false);
        surah_data.set(None);
        spawn(async move {
            let loaded = quran_store::load_surah(surah, &translation).await;
            if let Err(e) = &loaded {
                log::error!("Failed to load surah {}: {}", surah, e);
            }
            if load.is_stale(stamp) {
                return;
            }
            let on_the_page = loaded.is_ok();
            surah_data.set(Some(loaded));
            // Highlights are for a surah that is on the page.
            if on_the_page {
                let surah_highlights = quran_store::fetch_surah_highlights(surah);
                let user_highlights = async {
                    if auth_store::is_authenticated() {
                        if let Ok(pubkey) = crate::stores::nostr_client::get_cached_pubkey() {
                            let _ = quran_store::fetch_user_highlights(&pubkey).await;
                        }
                    }
                };
                let _ = futures::join!(surah_highlights, user_highlights);
            }
        });
    }));

    if !(1..=114).contains(&surah) {
        return rsx! {
            div { class: "flex flex-col items-center justify-center h-full gap-4",
                h2 { class: "text-xl font-bold text-destructive", "Surah Not Found" }
                p { class: "text-muted-foreground",
                    "Surah {surah} does not exist. There are 114 surahs in the Quran."
                }
                Link {
                    to: Route::QuranHome {},
                    class: "px-4 py-3 bg-primary text-primary-foreground rounded-lg",
                    "Back to Quran"
                }
            }
        };
    }

    let edition_label = quran_store::CURRENT_TRANSLATION.read().clone();
    // Each handler that names the passage holds its own copy of its names.
    let surah_name_for_play = surah_name.clone();
    let surah_name_for_copy = surah_name.clone();
    let surah_name_for_ai = surah_name.clone();
    let surah_name_for_highlight = surah_name.clone();
    let surah_name_for_share = surah_name.clone();
    let edition_label_for_copy = edition_label.clone();
    let edition_label_for_ai = edition_label.clone();
    let edition_label_for_highlight = edition_label.clone();
    let edition_label_for_share = edition_label.clone();

    let mut handle_ayah_click = move |ayah_num: u32| {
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

    let copy_ayahs = {
        let selected_ayahs_for_copy = selected_ayahs;
        let mut selected_ayahs_for_clear = selected_ayahs;
        let mut show_toolbar_for_clear = show_toolbar;
        move |_| {
            if let Some(Ok(data)) = surah_data.read().as_ref() {
                let selected: Vec<u32> = selected_ayahs_for_copy.read().iter().copied().collect();
                if selected.is_empty() {
                    return;
                }
                let text = build_selected_text(data, &selected, &surah_name_for_copy);
                let reference = format_selected_ayahs_reference(
                    &surah_name_for_copy,
                    &selected,
                    &edition_label_for_copy,
                );
                let full_text = format!("{}\n\u{2014} {}", text, reference);
                let toast_inner = toast;
                spawn(async move {
                    if let Err(e) = crate::platform::clipboard::copy_to_clipboard(&full_text).await {
                        log::error!("Clipboard write failed: {:?}", e);
                        toast_inner.error(
                            "Failed to copy to clipboard".to_string(),
                            ToastOptions::new(),
                        );
                        return;
                    }
                    selected_ayahs_for_clear.set(Selection::new());
                    show_toolbar_for_clear.set(false);
                });
            }
        }
    };

    let selected_count = selected_ayahs.read().len();

    rsx! {
        div { class: "flex flex-col h-full",
            // Sticky header
            div { class: "sticky top-0 bg-background/95 backdrop-blur z-10 border-b border-border",
                div { class: "max-w-3xl mx-auto p-4",
                    div { class: "flex items-center justify-between gap-4",
                        // Back arrow
                        Link {
                            to: Route::QuranHome {},
                            class: "p-2 hover:bg-muted rounded-lg transition",
                            svg {
                                xmlns: "http://www.w3.org/2000/svg",
                                class: "w-5 h-5",
                                fill: "none",
                                view_box: "0 0 24 24",
                                stroke: "currentColor",
                                stroke_width: "2",
                                path {
                                    stroke_linecap: "round",
                                    stroke_linejoin: "round",
                                    d: "M15 19l-7-7 7-7",
                                }
                            }
                        }
                        // Center title
                        div { class: "text-center flex-1",
                            h1 { class: "text-xl font-bold", "{surah_name}" }
                            p { class: "text-sm text-muted-foreground", "{surah_name_arabic} · {edition_label}" }
                        }
                        // Right: Audio + Prev/Next arrows
                        div { class: "flex gap-1 items-center",
                            ScriptureAudioMenu {
                                heading: "Audio Reciters".to_string(),
                                voices: reciter_voices(),
                                on_pick: move |reciter: String| {
                                    play_cached_surah(surah, &surah_name_for_play, &reciter);
                                },
                            }
                            if surah > 1 {
                                Link {
                                    to: Route::QuranSurah { surah: surah - 1 },
                                    class: "p-2 hover:bg-muted rounded-lg transition",
                                    aria_label: "Previous surah",
                                    svg {
                                        xmlns: "http://www.w3.org/2000/svg",
                                        class: "w-5 h-5",
                                        fill: "none",
                                        view_box: "0 0 24 24",
                                        stroke: "currentColor",
                                        stroke_width: "2",
                                        path {
                                            stroke_linecap: "round",
                                            stroke_linejoin: "round",
                                            d: "M15 19l-7-7 7-7",
                                        }
                                    }
                                }
                            }
                            if surah < 114 {
                                Link {
                                    to: Route::QuranSurah { surah: surah + 1 },
                                    class: "p-2 hover:bg-muted rounded-lg transition",
                                    aria_label: "Next surah",
                                    svg {
                                        xmlns: "http://www.w3.org/2000/svg",
                                        class: "w-5 h-5",
                                        fill: "none",
                                        view_box: "0 0 24 24",
                                        stroke: "currentColor",
                                        stroke_width: "2",
                                        path {
                                            stroke_linecap: "round",
                                            stroke_linejoin: "round",
                                            d: "M9 5l7 7-7 7",
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Tab bar
            div { class: "flex gap-1 border-b border-border px-4 max-w-3xl mx-auto",
                button {
                    class: if *active_tab.read() == "arabic" { "px-3 py-2 text-sm font-medium border-b-2 border-primary text-primary" } else { "px-3 py-2 text-sm font-medium text-muted-foreground hover:text-foreground" },
                    onclick: move |_| active_tab.set("arabic"),
                    "Arabic"
                }
                button {
                    class: if *active_tab.read() == "translation" { "px-3 py-2 text-sm font-medium border-b-2 border-primary text-primary" } else { "px-3 py-2 text-sm font-medium text-muted-foreground hover:text-foreground" },
                    onclick: move |_| active_tab.set("translation"),
                    "Translation"
                }
                button {
                    class: if *active_tab.read() == "both" { "px-3 py-2 text-sm font-medium border-b-2 border-primary text-primary" } else { "px-3 py-2 text-sm font-medium text-muted-foreground hover:text-foreground" },
                    onclick: move |_| active_tab.set("both"),
                    "Both"
                }
            }

            // Scrollable content
            div { class: "flex-1 overflow-y-auto",
                div { class: "max-w-3xl mx-auto p-4 pb-32",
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
                            div { class: "text-center py-16",
                                div { class: "text-destructive font-medium", "Error loading surah" }
                                p { class: "text-sm text-muted-foreground mt-2", "{err}" }
                                button {
                                    class: "mt-4 px-4 py-2 bg-primary text-primary-foreground rounded-lg",
                                    onclick: move |_| {
                                        retry.bump();
                                    },
                                    "Try Again"
                                }
                            }
                        },
                        Some(Ok(data)) => {
                            let current_tab = active_tab.read().clone();
                            let show_arabic = current_tab == "arabic" || current_tab == "both";
                            let show_translation = current_tab == "translation" || current_tab == "both";
                            rsx! {
                                // Bismillah
                                if surah != 9 && surah != 1 {
                                    div {
                                        class: "text-center text-2xl leading-loose py-4",
                                        dir: "rtl",
                                        "بِسْمِ ٱللَّهِ ٱلرَّحْمَـٰنِ ٱلرَّحِيمِ"
                                    }
                                }

                                // Ayah list
                                div { class: "prose prose-lg dark:prose-invert max-w-none leading-relaxed",
                                    for ayah in &data.arabic.ayahs {
                                        {
                                            let ayah_num = ayah.number_in_surah;
                                            let is_selected = selected_ayahs.read().contains(&ayah_num);
                                            let translation_text = data.translation.as_ref().and_then(|t| {
                                                t.ayahs.iter().find(|a| a.number_in_surah == ayah_num).map(|a| a.text.clone())
                                            });
                                            let is_highlighted = quran_store::is_ayah_highlighted(surah, ayah.number);
                                            let highlight_count = quran_store::get_ayah_highlight_count(ayah.number_in_surah);
                                            let sajda = ayah.sajda.is_sajda();

                                            rsx! {
                                                div {
                                                    key: "{ayah_num}",
                                                    tabindex: 0,
                                                    role: "button",
                                                    aria_pressed: "{is_selected}",
                                                    class: "cursor-pointer rounded px-0.5 transition-colors block focus:outline-hidden focus:ring-2 focus:ring-primary mb-3",
                                                    class: if is_selected { "bg-primary/20 ring-2 ring-primary" } else if is_highlighted { "bg-yellow-100 dark:bg-yellow-900/30" } else { "" },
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
                                                        sup { class: "text-xs text-cyan-500 mr-1 select-none", "{ayah_num}" }
                                                        div { class: "flex-1 min-w-0 space-y-1",
                                                            if show_arabic {
                                                                div {
                                                                    class: "text-xl leading-loose",
                                                                    dir: "rtl",
                                                                    "{ayah.text}"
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
                                                        if highlight_count > 0 && !is_selected {
                                                            span {
                                                                class: "ml-1 text-xs text-muted-foreground opacity-60",
                                                                title: "{highlight_count} highlights",
                                                                "{highlight_count}"
                                                            }
                                                        }
                                                        if sajda {
                                                            span {
                                                                class: "text-xs text-orange-500",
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
                        }
                    }
                }
            }

            // Floating toolbar
            if *show_toolbar.read() && selected_count > 0 {
                PassageSelectionToolbar {
                    count: selected_count,
                    unit: "ayahs",
                    on_copy: copy_ayahs,
                    on_ask_ai: move |_| {
                        if let Some(Ok(data)) = surah_data.read().as_ref() {
                            let selected: Vec<u32> = selected_ayahs.read().iter().copied().collect();
                            if selected.is_empty() {
                                return;
                            }
                            let reference = format_selected_ayahs_reference(&surah_name_for_ai, &selected, &edition_label_for_ai);
                            let text = build_selected_text(data, &selected, &surah_name_for_ai);
                            let message = format!("Quran passage: {}\n\n{}", reference, text);
                            actions.ask_ai("quran", reference, message);
                        }
                    },
                    on_highlight: is_authenticated.then_some(EventHandler::new(move |_| {
                        if let Some(Ok(data)) = surah_data.read().as_ref() {
                            let selected: Vec<u32> = selected_ayahs.read().iter().copied().collect();
                            if selected.is_empty() {
                                return;
                            }
                            let text = build_selected_text(data, &selected, &surah_name_for_highlight);
                            let reference = format_selected_ayahs_reference(&surah_name_for_highlight, &selected, &edition_label_for_highlight);
                            actions.highlight(text, reference);
                        }
                    })),
                    on_share: is_authenticated.then_some(EventHandler::new(move |_| {
                        if let Some(Ok(data)) = surah_data.read().as_ref() {
                            let selected: Vec<u32> = selected_ayahs.read().iter().copied().collect();
                            if selected.is_empty() {
                                return;
                            }
                            let text = build_selected_text(data, &selected, &surah_name_for_share);
                            let reference = format_selected_ayahs_reference(&surah_name_for_share, &selected, &edition_label_for_share);
                            actions.share(ShareTarget::content(
                                    reference,
                                    format!("https://nostr.blue/quran/{}", surah),
                                    ShareKind::QuranAyah,
                                    None,
                                    Some(text),
                                ));
                            }
                    })),
                    on_clear: clear_selection,
                }
            }

            PassageDialogs {
                actions,
                on_highlight: move |comment: Option<String>| {
                    let Some((text, reference)) = actions.take_highlight() else { return };
                    // The highlight points at the first of the selected
                    // ayahs, so the reader's own highlights light it up.
                    let first = selected_ayahs.read().iter().next().copied().unwrap_or(1);
                    spawn(async move {
                        let outcome = quran_store::create_highlight(
                            &text,
                            &reference,
                            surah,
                            first,
                            comment.as_deref(),
                        )
                        .await
                        .map(|_| ());
                        actions.highlight_outcome(outcome);
                    });
                    selected_ayahs.set(Selection::new());
                    show_toolbar.set(false);
                },
            }
        }
    }
}

fn build_selected_text(
    data: &CachedSurah,
    ayah_nums: &[u32],
    surah_name: &str,
) -> String {
    let mut lines = Vec::new();
    for &num in ayah_nums {
        if let Some(ayah) = data.arabic.ayahs.iter().find(|a| a.number_in_surah == num) {
            let translation_text = data.translation.as_ref().and_then(|t| {
                t.ayahs
                    .iter()
                    .find(|a| a.number_in_surah == num)
                    .map(|a| a.text.clone())
            });
            let mut line = format!("{}:{} ", surah_name, num);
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

fn format_selected_ayahs_reference(
    surah_name: &str,
    ayah_nums: &[u32],
    edition: &str,
) -> String {
    if ayah_nums.len() == 1 {
        format_ayah_reference(surah_name, ayah_nums[0], edition)
    } else if let (Some(&first), Some(&last)) = (ayah_nums.first(), ayah_nums.last()) {
        format!(
            "{}:{}-{} ({})",
            surah_name, first, last, edition
        )
    } else {
        format!("{} ({})", surah_name, edition)
    }
}
