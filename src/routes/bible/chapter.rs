//! Bible Chapter Reading View
//! Displays a chapter with verse selection and highlighting
use crate::components::bible_commentary_panel::BibleCommentaryPanel;
use crate::components::bible_cross_ref_panel::BibleCrossRefPanel;
use crate::components::scripture::{
    PassageDialogs, PassageSelectionToolbar, ReadingVoice, ScriptureAudioMenu,
};
use crate::components::{ShareKind, ShareTarget};
use crate::hooks::{use_passage_actions, use_stale_guard};
use crate::services::bible_api::format_selected_verses_reference;
use crate::services::bible_api::verse_to_plain_text;
use crate::services::bible_api::ChapterResponse;
use crate::stores::audio::music_player::{self, MusicTrack};
use crate::stores::audio::nostr_music::TrackSource;
use crate::stores::bible_store::{self, ChapterContent, VerseContent};
use crate::stores::auth_store;
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use std::collections::HashMap;

/// Build a HashMap mapping verse numbers to plain text for efficient lookup
fn build_verse_text_map(content: &[ChapterContent]) -> HashMap<u32, String> {
    content
        .iter()
        .filter_map(|c| {
            if let ChapterContent::Verse {
                number,
                content: verse_content,
            } = c
            {
                Some((*number, verse_to_plain_text(verse_content)))
            } else {
                None
            }
        })
        .collect()
}

fn format_bible_context_for_ai(
    reference: &str,
    verses: &[u32],
    verse_text_map: &HashMap<u32, String>,
) -> String {
    let verse_lines = verses
        .iter()
        .filter_map(|verse| {
            verse_text_map
                .get(verse)
                .map(|text| format!("{verse} {text}"))
        })
        .collect::<Vec<_>>();

    if verse_lines.is_empty() {
        format!("Bible passage: {reference}")
    } else {
        format!("Bible passage: {reference}\n\n{}", verse_lines.join("\n"))
    }
}

/// Parse a Bible API link to extract translation, book, and chapter
/// Format: https://bible.helloao.org/api/{translation}/{book}/{chapter}.json
fn parse_chapter_api_link(api_link: &str) -> Option<(String, String, u32)> {
    let path = api_link.strip_suffix(".json")?;
    let parts: Vec<&str> = path.split('/').collect();
    if parts.len() < 3 {
        return None;
    }
    let chapter_str = parts[parts.len() - 1];
    let book = parts[parts.len() - 2];
    let translation = parts[parts.len() - 3];
    let chapter = chapter_str.parse::<u32>().ok()?;
    Some((
        urlencoding::decode(translation).ok()?.into_owned(),
        urlencoding::decode(book).ok()?.into_owned(),
        chapter,
    ))
}
/// The chapter's audio, as the menu's voices: a reader for each audio
/// version, in name order.
fn audio_voices(links: &HashMap<String, String>) -> Vec<ReadingVoice> {
    let mut voices: Vec<ReadingVoice> = links
        .keys()
        .map(|reader| ReadingVoice {
            id: reader.clone(),
            label: reader.clone(),
        })
        .collect();
    voices.sort_by(|a, b| a.label.cmp(&b.label));
    voices
}

/// Bible Chapter Reading View
#[component]
pub fn BibleChapter(translation: String, book: String, chapter: u32) -> Element {
    let mut selected_verses = use_signal(Vec::<u32>::new);
    let mut show_toolbar = use_signal(|| false);
    let actions = use_passage_actions();
    let mut active_tab = use_signal(|| "bible");
    let mut chapter_data = use_signal(|| None::<Result<ChapterResponse, String>>);
    let is_authenticated = auth_store::is_authenticated();
    let toast = consume_toast();
    let load = use_stale_guard();
    let retry = use_stale_guard();

    // The chapter, loaded again when it changes or the reader asks for it
    // again. A load that lands after that is dropped as the previous one's,
    // and the highlights are fetched for a chapter that is on the page.
    use_effect(
        use_reactive((&translation, &book, &chapter), move |(translation, book, chapter)| {
            retry.track();
            let stamp = load.bump();
            selected_verses.set(Vec::new());
            show_toolbar.set(false);
            chapter_data.set(None);
            spawn(async move {
                let result = bible_store::load_chapter(&translation, &book, chapter).await;
                if load.is_stale(stamp) {
                    return;
                }
                let on_the_page = result.is_ok();
                chapter_data.set(Some(result));
                if on_the_page {
                    let chapter_highlights =
                        bible_store::fetch_chapter_highlights(&translation, &book, chapter);
                    let user_highlights = async {
                        if auth_store::is_authenticated() {
                            if let Ok(pubkey) = crate::stores::nostr_client::get_cached_pubkey() {
                                let _ = bible_store::fetch_user_highlights(&pubkey).await;
                            }
                        }
                    };
                    let _ = futures::join!(chapter_highlights, user_highlights);
                }
            });
        }),
    );

    let mut handle_verse_click = move |verse_num: u32| {
        let mut current = selected_verses.read().clone();
        if current.contains(&verse_num) {
            current.retain(|&v| v != verse_num);
        } else {
            current.push(verse_num);
            current.sort();
        }
        selected_verses.set(current.clone());
        show_toolbar.set(!current.is_empty());
    };
    let clear_selection = move |_| {
        selected_verses.set(Vec::new());
        show_toolbar.set(false);
    };
    let copy_verses = {
        let translation = translation.clone();
        let selected_verses_for_copy = selected_verses;
        let mut selected_verses_for_clear = selected_verses;
        let mut show_toolbar_for_clear = show_toolbar;
        move |_| {
            if let Some(Ok(ref data)) = *chapter_data.read() {
                let verses = selected_verses_for_copy.read().clone();
                if verses.is_empty() {
                    return;
                }
                let book_name = &data.book.common_name;
                let mut text_parts = Vec::new();
                let verse_text_map = build_verse_text_map(&data.chapter.content);
                for v in verses.iter() {
                    if let Some(text) = verse_text_map.get(v) {
                        text_parts.push(format!("{} {}", v, text));
                    }
                }
                let reference =
                    format_selected_verses_reference(book_name, chapter, &verses, &translation);
                let full_text = format!("{}\n\u{2014} {}", text_parts.join(" "), reference,);
                spawn(async move {
                    if let Err(e) = crate::platform::clipboard::copy_to_clipboard(&full_text).await
                    {
                        log::error!("Clipboard write failed: {:?}", e);
                        toast.error(
                            "Failed to copy to clipboard".to_string(),
                            ToastOptions::new(),
                        );
                        return;
                    }
                    selected_verses_for_clear.set(Vec::new());
                    show_toolbar_for_clear.set(false);
                });
            }
        }
    };
    let selected_count = selected_verses.read().len();
    // Each handler that names the passage holds its own copy of where it is.
    let translation_for_audio = translation.clone();
    let book_for_audio = book.clone();
    let translation_for_ai = translation.clone();
    let translation_for_highlight = translation.clone();
    let translation_for_share = translation.clone();
    let book_for_share = book.clone();
    let translation_for_publish = translation.clone();
    let book_for_publish = book.clone();

    rsx! {
        div { class: "flex flex-col h-full",
            div { class: "sticky top-0 bg-background/95 backdrop-blur z-10 border-b border-border",
                div { class: "max-w-3xl mx-auto p-4",
                    div { class: "flex items-center justify-between gap-4",
                        Link {
                            to: crate::routes::Route::BibleHome {},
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
                        div { class: "text-center flex-1",
                            match &*chapter_data.read() {
                                Some(Ok(data)) => {
                                    let lang = data.translation.language_english_name.as_deref().unwrap_or("");
                                    let label = if lang == "English" || lang.is_empty() {
                                        data.translation.english_name.clone()
                                    } else {
                                        format!("{} ({})", data.translation.english_name, lang)
                                    };
                                    rsx! {
                                        h1 { class: "text-xl font-bold", "{data.book.common_name} {chapter}" }
                                        p { class: "text-sm text-muted-foreground", "{label}" }
                                    }
                                },
                                _ => rsx! {
                                    h1 { class: "text-xl font-bold", "{book} {chapter}" }
                                },
                            }
                        }
                        div { class: "flex gap-1 items-center",
                            if let Some(Ok(data)) = &*chapter_data.read() {
                                ScriptureAudioMenu {
                                    heading: "Audio Versions".to_string(),
                                    voices: data.this_chapter_audio_links.as_ref()
                                        .map(audio_voices)
                                        .unwrap_or_default(),
                                    on_pick: move |reader: String| {
                                        play_chapter_audio(
                                            chapter_data,
                                            &translation_for_audio,
                                            &book_for_audio,
                                            chapter,
                                            &reader,
                                        );
                                    },
                                }
                                if let Some(ref prev_link) = data.previous_chapter_api_link {
                                    if let Some((prev_trans, prev_book, prev_ch)) = parse_chapter_api_link(prev_link) {
                                        Link {
                                            to: crate::routes::Route::BibleChapter {
                                                translation: prev_trans,
                                                book: prev_book,
                                                chapter: prev_ch,
                                            },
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
                                    }
                                }
                                if let Some(ref next_link) = data.next_chapter_api_link {
                                    if let Some((next_trans, next_book, next_ch)) = parse_chapter_api_link(next_link) {
                                        Link {
                                            to: crate::routes::Route::BibleChapter {
                                                translation: next_trans,
                                                book: next_book,
                                                chapter: next_ch,
                                            },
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
                                                    d: "M9 5l7 7-7 7",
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
            div { class: "flex gap-1 border-b border-border px-4 max-w-3xl mx-auto",
                button {
                    class: if *active_tab.read() == "bible" { "px-3 py-2 text-sm font-medium border-b-2 border-primary text-primary" } else { "px-3 py-2 text-sm font-medium text-muted-foreground hover:text-foreground" },
                    onclick: move |_| active_tab.set("bible"),
                    "Bible"
                }
                button {
                    class: if *active_tab.read() == "commentary" { "px-3 py-2 text-sm font-medium border-b-2 border-primary text-primary" } else { "px-3 py-2 text-sm font-medium text-muted-foreground hover:text-foreground" },
                    onclick: move |_| active_tab.set("commentary"),
                    "Commentary"
                }
                button {
                    class: if *active_tab.read() == "xrefs" { "px-3 py-2 text-sm font-medium border-b-2 border-primary text-primary" } else { "px-3 py-2 text-sm font-medium text-muted-foreground hover:text-foreground" },
                    onclick: move |_| active_tab.set("xrefs"),
                    "Cross-Refs"
                }
            }
            div { class: "flex-1 overflow-y-auto",
                div { class: "max-w-3xl mx-auto p-4 pb-32",
                    match &*chapter_data.read() {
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
                                div { class: "text-destructive font-medium", "Error loading chapter" }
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
                            let highlight_stats = bible_store::get_chapter_highlight_stats();
                            let is_rtl = data.translation.text_direction == "rtl";
                            let dir_class = if is_rtl { "text-right" } else { "" };
                            let current_tab = active_tab.read().clone();
                            rsx! {
                                if current_tab == "bible" {
                                    div { dir: "{data.translation.text_direction}", class: "prose prose-lg dark:prose-invert max-w-none leading-relaxed {dir_class}",
                                    for content in data.chapter.content.iter() {
                                        match content {
                                            ChapterContent::Heading { content: heading_content } => {
                                                let heading = heading_content.join(" ");
                                                rsx! {
                                                    h3 { class: "text-lg font-semibold mt-6 mb-3 text-muted-foreground", "{heading}" }
                                                }
                                            }
                                            ChapterContent::LineBreak => {
                                                rsx! {
                                                    br {}
                                                }
                                            }
                                            ChapterContent::Verse { number, content: verse_content } => {
                                                let verse_num = *number;
                                                let is_selected = selected_verses.read().contains(&verse_num);
                                                let is_highlighted = bible_store::is_verse_highlighted(
                                                    &translation,
                                                    &book,
                                                    chapter,
                                                    verse_num,
                                                );
                                                let highlight_count = *highlight_stats
                                                    .verse_counts
                                                    .get(&verse_num)
                                                    .unwrap_or(&0);
                                                rsx! {
                                                    span {
                                                        key: "verse-{verse_num}",
                                                        tabindex: 0,
                                                        role: "button",
                                                        aria_pressed: "{is_selected}",
                                                        class: "cursor-pointer rounded px-0.5 transition-colors inline focus:outline-hidden focus:ring-2 focus:ring-primary",
                                                        class: if is_selected { "bg-primary/20 ring-2 ring-primary" } else if is_highlighted { "bg-yellow-100 dark:bg-yellow-900/30" } else { "" },
                                                        onclick: move |_| handle_verse_click(verse_num),
                                                        onkeydown: move |evt: KeyboardEvent| {
                                                            match evt.key() {
                                                                Key::Enter => {
                                                                    handle_verse_click(verse_num);
                                                                }
                                                                Key::Character(ref ch) if ch == " " => {
                                                                    evt.prevent_default();
                                                                    handle_verse_click(verse_num);
                                                                }
                                                                _ => {}
                                                            }
                                                        },
                                                        sup { class: "text-xs text-cyan-500 mr-1 select-none", "{verse_num}" }
                                                        for vc in verse_content.iter() {
                                                            {render_verse_content(vc)}
                                                        }
                                                        if highlight_count > 0 && !is_selected {
                                                            span {
                                                                class: "ml-1 text-xs text-muted-foreground opacity-60",
                                                                title: "{highlight_count} highlights",
                                                                "{highlight_count}"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                            ChapterContent::HebrewSubtitle { content: subtitle_content } => {
                                                rsx! {
                                                    div { class: "italic text-muted-foreground my-2",
                                                        for vc in subtitle_content.iter() {
                                                            if let Some(text) = vc.as_text() {
                                                                "{text} "
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    }
                                    if !data.chapter.footnotes.is_empty() {
                                        div { class: "mt-8 pt-4 border-t border-border",
                                            h4 { class: "font-medium mb-2", "Footnotes" }
                                            div { class: "space-y-1 text-sm text-muted-foreground",
                                                for footnote in data.chapter.footnotes.iter() {
                                                    div { key: "fn-{footnote.note_id}",
                                                        span { class: "text-blue-500", "[{footnote.note_id}] " }
                                                        "{footnote.text}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                } else if current_tab == "commentary" {
                                    BibleCommentaryPanel {
                                        translation: translation.clone(),
                                        book: book.clone(),
                                        chapter: chapter,
                                    }
                                } else if current_tab == "xrefs" {
                                    BibleCrossRefPanel {
                                        translation: translation.clone(),
                                        book: book.clone(),
                                        chapter: chapter,
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if *show_toolbar.read() && selected_count > 0 {
                PassageSelectionToolbar {
                    count: selected_count,
                    unit: "verses",
                    on_copy: copy_verses,
                    on_ask_ai: move |_| {
                        if let Some(Ok(ref data)) = *chapter_data.read() {
                            let verses = selected_verses.read().clone();
                            if verses.is_empty() {
                                return;
                            }
                            let book_name = &data.book.common_name;
                            let verse_text_map = build_verse_text_map(&data.chapter.content);
                            let reference = format_selected_verses_reference(
                                book_name,
                                chapter,
                                &verses,
                                &translation_for_ai,
                            );
                            let message =
                                format_bible_context_for_ai(&reference, &verses, &verse_text_map);
                            actions.ask_ai("bible", reference, message);
                        }
                    },
                    on_highlight: is_authenticated.then_some(EventHandler::new(move |_| {
                        if let Some(Ok(ref data)) = *chapter_data.read() {
                            let verses = selected_verses.read().clone();
                            if verses.is_empty() {
                                return;
                            }
                            let book_name = data.book.common_name.clone();
                            let verse_text_map = build_verse_text_map(&data.chapter.content);
                            let mut text_parts = Vec::new();
                            for v in &verses {
                                if let Some(text) = verse_text_map.get(v) {
                                    text_parts.push(text.clone());
                                }
                            }
                            let reference =
                                format_selected_verses_reference(&book_name, chapter, &verses, &translation_for_highlight);
                            actions.highlight(text_parts.join(" "), reference);
                        }
                    })),
                    on_share: is_authenticated.then_some(EventHandler::new(move |_| {
                        if let Some(Ok(ref data)) = *chapter_data.read() {
                            let verses = selected_verses.read().clone();
                            if verses.is_empty() {
                                return;
                            }
                            let book_name = &data.book.common_name;
                            let verse_text_map = build_verse_text_map(&data.chapter.content);
                            let mut text_parts = Vec::new();
                            for v in verses.iter() {
                                if let Some(text) = verse_text_map.get(v) {
                                    text_parts.push(format!("{} {}", v, text));
                                }
                            }
                            let verse_text = text_parts.join(" ");
                            let reference = format_selected_verses_reference(
                                book_name,
                                chapter,
                                &verses,
                                &translation_for_share,
                            );
                            let url = format!(
                                "https://nostr.blue/bible/{}/{}/{}",
                                urlencoding::encode(&translation_for_share),
                                urlencoding::encode(&book_for_share),
                                chapter,
                            );
                            actions.share(ShareTarget::content(
                                reference,
                                url,
                                ShareKind::BibleVerse,
                                None,
                                Some(verse_text),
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
                    // Cloned here, at the call: a handler is `FnMut`, and
                    // cannot hand what it holds to the task it starts.
                    let translation = translation_for_publish.clone();
                    let book = book_for_publish.clone();
                    spawn(async move {
                        let outcome = bible_store::create_highlight(
                            &text,
                            &reference,
                            &translation,
                            &book,
                            chapter,
                            comment.as_deref(),
                        )
                        .await
                        .map(|_| ());
                        actions.highlight_outcome(outcome);
                    });
                    selected_verses.set(Vec::new());
                    show_toolbar.set(false);
                },
            }
        }
    }
}

/// Plays the chapter in `reader`'s version, and lines up the next chapter's
/// — from the copy on the page, which says where each is.
fn play_chapter_audio(
    chapter_data: Signal<Option<Result<ChapterResponse, String>>>,
    translation: &str,
    book: &str,
    chapter: u32,
    reader: &str,
) {
    let loaded = chapter_data.read();
    let Some(Ok(data)) = loaded.as_ref() else {
        return;
    };
    let Some(url) = data
        .this_chapter_audio_links
        .as_ref()
        .and_then(|links| links.get(reader).cloned())
    else {
        return;
    };
    play_bible_chapter_audio(translation, book, &data.book.common_name, chapter, reader, &url);
    if let Some(next_link) = data.next_chapter_api_link.clone() {
        spawn_prefetch_bible_audio(next_link, reader.to_string(), translation.to_string(), 3);
    }
}

fn build_bible_track(
    translation: &str,
    book_id: &str,
    book_name: &str,
    chapter: u32,
    reader: &str,
    url: &str,
) -> MusicTrack {
    MusicTrack {
        id: format!("bible-{}-{}-{}-{}", translation, book_id, chapter, reader),
        title: format!("{} {}", book_name, chapter),
        artist: reader.to_string(),
        album: None,
        media_url: url.to_string(),
        album_art_url: None,
        artist_art_url: None,
        duration: None,
        artist_id: None,
        album_id: None,
        artist_npub: None,
        source: TrackSource::Bible {
            translation: translation.to_string(),
            book: book_id.to_string(),
            chapter,
            reader: reader.to_string(),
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

fn play_bible_chapter_audio(
    translation: &str,
    book_id: &str,
    book_name: &str,
    chapter: u32,
    reader: &str,
    url: &str,
) {
    let track = build_bible_track(translation, book_id, book_name, chapter, reader, url);
    let mut state = music_player::MUSIC_PLAYER.write();
    state.stop_at_end = true;
    drop(state);
    music_player::play_or_toggle_track(track, None, None);
}

fn spawn_prefetch_bible_audio(
    next_api_link: String,
    reader: String,
    translation: String,
    depth: u32,
) {
    if depth == 0 {
        return;
    }
    spawn(async move {
        let url = if next_api_link.starts_with("http") {
            next_api_link.clone()
        } else {
            format!("https://bible.helloao.org{}", next_api_link)
        };
        match crate::platform::http::get_with_timeout(&url, "prefetch the next chapter").await {
            Ok(resp) => match resp.json::<crate::services::bible_api::ChapterResponse>().await {
                Ok(data) => {
                    if let Some(ref audio_links) = data.this_chapter_audio_links {
                        if let Some(mp3_url) = audio_links.get(&reader) {
                            let track = build_bible_track(
                                &translation,
                                &data.book.id,
                                &data.book.common_name,
                                data.chapter.number,
                                &reader,
                                mp3_url,
                            );
                            music_player::append_to_playlist(vec![track]);
                            if let Some(ref next_link) = data.next_chapter_api_link {
                                spawn_prefetch_bible_audio(
                                    next_link.clone(),
                                    reader.clone(),
                                    translation.clone(),
                                    depth - 1,
                                );
                            }
                        }
                    }
                }
                Err(e) => log::warn!("Failed to parse prefetched chapter: {}", e),
            },
            Err(e) => log::warn!("Failed to prefetch next chapter: {}", e),
        }
    });
}

/// Helper function to render verse content
fn render_verse_content(vc: &VerseContent) -> Element {
    match vc {
        VerseContent::Plain(text) => {
            rsx! { "{text} " }
        }
        VerseContent::Formatted(fmt) => {
            let is_jesus = fmt.words_of_jesus.unwrap_or(false);
            let poem_class = match fmt.poem {
                Some(1) => "ml-4 block",
                Some(2) => "ml-8 block",
                Some(_) => "ml-12 block",
                None => "",
            };
            rsx! {
                span {
                    class: if is_jesus { "text-red-600 dark:text-red-400" } else { "" },
                    class: "{poem_class}",
                    "{fmt.text} "
                }
            }
        }
        VerseContent::FootnoteRef(fref) => {
            rsx! {
                sup {
                    class: "text-xs text-blue-500 cursor-help",
                    title: "Footnote {fref.note_id}",
                    "[{fref.note_id}]"
                }
            }
        }
        VerseContent::InlineHeading(ih) => {
            rsx! {
                strong { class: "text-muted-foreground", "{ih.heading} " }
            }
        }
        VerseContent::InlineLineBreak(_) => {
            rsx! {
                br {}
            }
        }
        VerseContent::Unknown(_) => {
            rsx! {}
        }
    }
}


#[cfg(test)]
mod tests {
    use super::format_bible_context_for_ai;
    use std::collections::HashMap;

    #[test]
    fn formats_bible_context_for_ai_with_reference_and_numbered_verses() {
        let mut verse_text_map = HashMap::new();
        verse_text_map.insert(16, "For God so loved the world".to_string());
        verse_text_map.insert(17, "For God did not send His Son".to_string());

        let formatted =
            format_bible_context_for_ai("John 3:16-17 (BSB)", &[16, 17], &verse_text_map);

        assert_eq!(
            formatted,
            "Bible passage: John 3:16-17 (BSB)\n\n16 For God so loved the world\n17 For God did not send His Son"
        );
    }
}
