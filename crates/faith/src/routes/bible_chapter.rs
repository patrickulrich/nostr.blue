//! Faith Bible Chapter Reader & Study Suite
//!
//! Full-featured Bible study reader supporting:
//! - In-header Book/Chapter Jump Modal, In-Place Translation Switcher, & `Aa` Typography Modal
//! - Live Audio Follow-Along synced to `.audioTimings.json` + "Listen from here" seek
//! - V1.16 paragraph rendering, red-letter toggle, clickable inline footnotes, `?verse=N` jump
//! - Multi-color Public (NIP-84) + Private (Encrypted NIP-78) highlight ribbons
//! - Per-verse Community Reflections Sheet (`VerseSocialSheet`)
//! - 26 Dynamic Commentaries, Cross-References, Berean Interlinear + STEPBible Lexicon,
//!   Theographic + History Globe Context, Parallel Comparison, and Visual Verse Share Cards
use nostrblue_protocol::CompactSortExt;
use crate::components::bible_commentary_panel::BibleCommentaryPanel;
use crate::components::bible_cross_ref_panel::BibleCrossRefPanel;
use crate::components::icons::{
    BibleIcon, ChevronDownIcon, ChevronLeftAlt2Icon, ChevronRightAltIcon, VolumeIcon,
};
use crate::components::scripture::{
    reader_typography_classes, BibleContextPanel, BibleInterlinearPanel, BibleJumpModal,
    ParallelCompareModal, PassageDialogs, PassageSelectionToolbar, ReaderDisplayModal,
    ReadingVoice, ScriptureAudioMenu, ScriptureHighlightDraft, ScriptureHighlightModal,
    VerseCardModal, VerseSocialSheet,
};
use crate::components::translation_picker_modal::TranslationPickerModal;
use crate::components::{HighlightCard, ShareKind, ShareTarget};
use crate::hooks::{use_passage_actions, use_stale_guard};
use crate::lifecycle::{
    self, AudioSourceMeta, AudioTrackRequest, PlaybackMarker, PlaybackSnapshotStoreExt,
    PLAYBACK_SNAPSHOT,
};
use crate::route_paths;
use crate::services::bible_api::{
    active_verse_for_time_with_numbers, fetch_chapter_by_api_link,
    format_selected_verses_reference, start_time_for_verse, validate_bible_api_url,
    verse_to_plain_text, AudioTimingsResponse, AudioTimingsSource, ChapterFootnote,
    ChapterResponse,
};
use crate::stores::bible_store::{self, ChapterContent, VerseContent};
use crate::stores::settings_store::{self, AppSettingsStoreExt, SETTINGS};
use crate::stores::{auth_store, faith_store, nostr_client};
use crate::utils::nip84;
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

/// Resolved inline marker and popup/footer label for a `ChapterFootnote`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FootnoteDisplay {
    /// Inline superscript marker rendered inside verse/subtitle text.
    /// `None` when USFM/Free Use Bible API `caller == "-"` suppresses inline markers.
    inline_marker: Option<String>,
    /// Human-readable label shown in the popup banner and chapter footer (1-based fallback).
    label: String,
    text: String,
}

fn footnote_fallback_label(note_id: u32) -> String {
    note_id.saturating_add(1).to_string()
}

/// Map a `ChapterFootnote`'s `caller` and 0-based `note_id` to display markers
/// per the Free Use Bible API / USFM specification:
/// - `"-"` hides the inline marker (footer still shows 1-based `note_id + 1`)
/// - `"+"` or absent/blank uses a 1-based automatic caller (`note_id + 1`, never `[0]`)
/// - Any other explicit caller (e.g. `"a"`, `"*"`, `"†"`) is rendered verbatim.
fn resolve_footnote_display(footnote: &ChapterFootnote) -> FootnoteDisplay {
    let fallback = footnote_fallback_label(footnote.note_id);
    let (inline_marker, label) = match footnote.caller.as_deref().map(str::trim) {
        Some("-") => (None, fallback),
        Some("+") | Some("") | None => (Some(fallback.clone()), fallback),
        Some(custom) => (Some(custom.to_string()), custom.to_string()),
    };
    FootnoteDisplay {
        inline_marker,
        label,
        text: footnote.text.clone(),
    }
}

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

#[cfg(feature = "ai_chat")]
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

fn audio_voices(links: &HashMap<String, String>) -> Vec<ReadingVoice> {
    let mut voices: Vec<ReadingVoice> = links
        .keys()
        .map(|reader| ReadingVoice {
            id: reader.clone(),
            label: reader.clone(),
        })
        .collect();
    voices.sort_compact_by(|a, b| a.label.cmp(&b.label));
    voices
}

fn scroll_to_verse(verse: u32) {
    let script = crate::platform::dom::scroll_into_view_script(&format!("verse-{verse}"));
    let _ = document::eval(&script);
}

#[component]
pub fn FaithBibleChapter(
    translation: String,
    book: String,
    chapter: u32,
    #[props(default)] verse: Option<u32>,
) -> Element {
    let navigator = use_navigator();
    let toast = consume_toast();
    let actions = use_passage_actions();

    let mut selected_verses = use_signal(Vec::<u32>::new);
    let mut show_toolbar = use_signal(|| false);
    let mut active_tab = use_signal(|| "bible");
    let mut chapter_data = use_signal(|| None::<Result<ChapterResponse, String>>);
    let mut active_footnote = use_signal(|| None::<(String, String)>);
    let mut highlighted_jump_verse = use_signal(|| verse);

    // Modals & sheets
    let mut show_jump_modal = use_signal(|| false);
    let show_translation_picker = use_signal(|| false);
    let mut show_display_modal = use_signal(|| false);
    let mut show_compare_modal = use_signal(|| false);
    let mut show_highlight_modal = use_signal(|| None::<(String, String, Vec<u32>)>); // (text, ref, verses)
    let mut saving_highlight = use_signal(|| false);
    let mut social_sheet_verse = use_signal(|| None::<(u32, String, String)>); // (verse_num, ref, text)
    let mut verse_card_target = use_signal(|| None::<(String, String)>); // (text, ref)

    // Audio timings for live follow-along & "Listen from here"
    let mut audio_timings = use_signal(|| None::<(String, AudioTimingsResponse)>); // (reader, timings)
    let mut last_auto_scrolled_verse = use_signal(|| None::<u32>);
    let mut followed_pubkeys_sig = use_signal(HashSet::<String>::new);

    let load = use_stale_guard();
    let retry = use_stale_guard();
    let timings_guard = use_stale_guard();
    let is_authenticated = auth_store::is_authenticated();

    // Ensure Bible catalog + private highlights + follow list are hydrated
    use_effect(move || {
        if !*bible_store::BIBLE_STORE_INITIALIZED.read() {
            spawn(async move {
                let _ = bible_store::initialize().await;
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

    // Keep `CURRENT_BOOKS` synchronized with the active route translation so
    // the Jump Modal and canon pickers reflect Apocrypha and NT-only translations.
    use_effect(use_reactive(&translation, move |active_translation| {
        let _initialized = *bible_store::BIBLE_STORE_INITIALIZED.read();
        let needs_books = bible_store::CURRENT_BOOKS.peek().is_empty()
            || !bible_store::CURRENT_TRANSLATION
                .peek()
                .eq_ignore_ascii_case(&active_translation);
        if needs_books && !active_translation.is_empty() {
            spawn(async move {
                if let Err(e) = bible_store::load_books(&active_translation).await {
                    log::warn!(
                        "Failed to refresh books for {}: {}",
                        active_translation,
                        e
                    );
                }
            });
        }
    }));

    // Load chapter & community/user highlights whenever route changes
    use_effect(use_reactive(
        (&translation, &book, &chapter, &verse),
        move |(translation, book, chapter, target_verse)| {
            retry.track();
            let stamp = load.bump();
            selected_verses.set(Vec::new());
            show_toolbar.set(false);
            chapter_data.set(None);
            active_footnote.set(None);
            highlighted_jump_verse.set(target_verse);
            audio_timings.set(None);
            last_auto_scrolled_verse.set(None);
            spawn(async move {
                let result = bible_store::load_chapter(&translation, &book, chapter).await;
                if load.is_stale(stamp) {
                    return;
                }
                if let Ok(ref resp) = result {
                    bible_store::record_reading_position(
                        &translation,
                        &book,
                        &resp.book.common_name,
                        chapter,
                    );
                }
                let on_the_page = result.is_ok();
                chapter_data.set(Some(result));
                if on_the_page {
                    if let Some(v) = target_verse {
                        crate::platform::timer::sleep_ms(120).await;
                        if !load.is_stale(stamp) {
                            scroll_to_verse(v);
                        }
                    }
                    let chapter_highlights =
                        bible_store::fetch_chapter_highlights(&translation, &book, chapter);
                    let user_highlights = async {
                        if auth_store::is_authenticated()
                            && let Ok(pubkey) = nostr_client::get_cached_pubkey()
                        {
                            let _ = bible_store::fetch_user_highlights(&pubkey).await;
                        }
                    };
                    let _ = futures::join!(chapter_highlights, user_highlights);
                }
            });
        },
    ));

    // Watch active audio track without subscribing the whole chapter root to 4 Hz `current_time` ticks.
    let player_store = PLAYBACK_SNAPSHOT.resolve();
    let current_track_id = player_store.current_track_id().cloned();
    let current_source = player_store.current_source().cloned();
    let is_playing_audio = *player_store.is_playing().read();

    let playing_this_chapter_reader: Option<String> = match &current_source {
        AudioSourceMeta::Bible {
            translation: tr,
            book: bk,
            chapter: ch,
            reader,
        } if tr.eq_ignore_ascii_case(&translation)
            && bk.eq_ignore_ascii_case(&book)
            && *ch == chapter =>
        {
            Some(reader.clone())
        }
        _ => None,
    };

    // Ordered chapter verse numbers so audio timings index matches actual verses even when verses are omitted.
    let chapter_verse_numbers: Vec<u32> = if let Some(Ok(ref data)) = *chapter_data.read() {
        data.chapter
            .content
            .iter()
            .filter_map(|item| match item {
                ChapterContent::Verse { number, .. } => Some(*number),
                _ => None,
            })
            .collect()
    } else {
        Vec::new()
    };

    // Determine best available reader with timings (active reader, preferred reader, or first available).
    let saved_pref_reader = SETTINGS
        .resolve()
        .faith()
        .peek()
        .reader
        .preferred_bible_reader
        .clone();
    let preferred_timings_reader: Option<(String, AudioTimingsSource)> =
        if let Some(Ok(ref data)) = *chapter_data.read() {
            if let Some(ref timings_map) = data.this_chapter_audio_timings {
                if let Some(ref active_r) = playing_this_chapter_reader {
                    timings_map
                        .get(active_r)
                        .map(|src| (active_r.clone(), src.clone()))
                } else if let Some(ref pref_r) = saved_pref_reader
                    && let Some(src) = timings_map.get(pref_r)
                {
                    Some((pref_r.clone(), src.clone()))
                } else {
                    timings_map
                        .iter()
                        .next()
                        .map(|(r, src)| (r.clone(), src.clone()))
                }
            } else {
                None
            }
        } else {
            None
        };

    use_effect(use_reactive(
        (&translation, &book, &chapter, &preferred_timings_reader),
        move |(tr, bk, ch, reader_opt)| {
            let Some((reader, source)) = reader_opt else {
                return;
            };
            if audio_timings
                .peek()
                .as_ref()
                .is_some_and(|(r, _)| r == &reader)
            {
                return;
            }
            if let AudioTimingsSource::Inline(verses) = source {
                audio_timings.set(Some((
                    reader.clone(),
                    AudioTimingsResponse {
                        translation_id: tr,
                        book_id: bk,
                        chapter_number: ch,
                        reader,
                        audio_link: String::new(),
                        verses,
                    },
                )));
                return;
            }
            let link = source.as_link().map(String::from);
            let stamp = timings_guard.bump();
            spawn(async move {
                if let Ok(resp) = faith_store::load_audio_timings(
                    &tr,
                    &bk,
                    ch,
                    &reader,
                    link.as_deref(),
                )
                .await
                    && !timings_guard.is_stale(stamp)
                {
                    audio_timings.set(Some((reader, resp)));
                }
            });
        },
    ));

    // Memoize the active spoken verse number: this memo subscribes to `current_time`,
    // while the chapter view only re-renders when the active `Option<u32>` verse changes!
    let active_reader_sig = {
        let mut sig = use_signal(|| playing_this_chapter_reader.clone());
        if *sig.peek() != playing_this_chapter_reader {
            sig.set(playing_this_chapter_reader.clone());
        }
        sig
    };
    let verse_numbers_sig = {
        let mut sig = use_signal(|| chapter_verse_numbers.clone());
        if *sig.peek() != chapter_verse_numbers {
            sig.set(chapter_verse_numbers.clone());
        }
        sig
    };
    let active_audio_verse_memo = use_memo(move || {
        let active_r = active_reader_sig.read().clone()?;
        let t_read = audio_timings.read();
        let (_, timings) = t_read.as_ref().filter(|(r, _)| r == &active_r)?;
        let player_time = *PLAYBACK_SNAPSHOT.resolve().current_time().read();
        let nums = verse_numbers_sig.read();
        active_verse_for_time_with_numbers(&timings.verses, &nums, player_time)
    });
    let active_audio_verse: Option<u32> = *active_audio_verse_memo.read();

    let reader_prefs = SETTINGS.resolve().faith().cloned().reader;
    let typography_classes = reader_typography_classes(&reader_prefs);

    // Feed Bible verse timings into the global player's unified chapter/marker layer
    // so PlayerBar & PlayerExpanded display "John 3 · Verse 16 · Hays" and verse ticks.
    {
        let active_track_id = current_track_id.clone();
        let timings_snapshot = audio_timings.read().clone();
        let nums_snapshot = chapter_verse_numbers.clone();
        use_effect(use_reactive(
            (&active_track_id, &playing_this_chapter_reader, &timings_snapshot, &nums_snapshot),
            move |(track_id_opt, active_r_opt, timings_opt, nums)| {
                let (Some(track_id), Some(active_r), Some((timings_r, resp))) =
                    (track_id_opt, active_r_opt, timings_opt)
                else {
                    return;
                };
                if timings_r != active_r || resp.verses.is_empty() {
                    return;
                }
                let markers: Vec<PlaybackMarker> = resp
                    .verses
                    .iter()
                    .enumerate()
                    .filter_map(|(i, &start)| {
                        if !start.is_finite() || start < 0.0 {
                            return None;
                        }
                        let v_num = nums.get(i).copied().unwrap_or((i + 1) as u32);
                        Some(PlaybackMarker {
                            start_time: start,
                            title: format!("Verse {v_num}"),
                            img: None,
                            url: None,
                            is_verse: true,
                        })
                    })
                    .collect();
                if !markers.is_empty()
                    && let Some(port) = lifecycle::playback_port()
                {
                    port.set_active_markers(track_id, markers);
                }
            },
        ));
    }

    // Opt-in: auto-advance the Bible reader when prefetched audio moves to the next chapter.
    {
        let cur_tr = translation.clone();
        let cur_bk = book.clone();
        let auto_adv = reader_prefs.auto_advance_reader_with_audio;
        use_effect(use_reactive(
            (&current_source, &is_playing_audio, &auto_adv),
            move |(source, playing, enabled)| {
                if !enabled || !playing {
                    return;
                }
                if let AudioSourceMeta::Bible {
                    translation: next_tr,
                    book: next_bk,
                    chapter: next_ch,
                    ..
                } = source
                    && (!next_tr.eq_ignore_ascii_case(&cur_tr)
                        || !next_bk.eq_ignore_ascii_case(&cur_bk)
                        || next_ch != chapter)
                {
                    navigator.replace(route_paths::faith_bible_chapter(
                        &next_tr, &next_bk, next_ch, None,
                    ));
                }
            },
        ));
    }

    // Auto-scroll to currently spoken verse when auto-follow is enabled
    use_effect(use_reactive(
        (&active_audio_verse, &reader_prefs.auto_follow_audio, &is_playing_audio),
        move |(spoken, auto_follow, playing)| {
            if playing
                && auto_follow
                && let Some(v) = spoken
                && *last_auto_scrolled_verse.peek() != Some(v)
            {
                last_auto_scrolled_verse.set(Some(v));
                scroll_to_verse(v);
            }
        },
    ));

    let mut handle_verse_click = move |verse_num: u32| {
        highlighted_jump_verse.set(None);
        let mut current = selected_verses.read().clone();
        if current.contains(&verse_num) {
            current.retain(|&v| v != verse_num);
        } else {
            current.push(verse_num);
            current.sort_unstable();
        }
        selected_verses.set(current.clone());
        show_toolbar.set(!current.is_empty());
    };

    let clear_selection = move |_| {
        selected_verses.set(Vec::new());
        show_toolbar.set(false);
    };

    let selected_vec = selected_verses.read().clone();
    let selected_count = selected_vec.len();
    let chapter_key = nip84::bible_chapter_i_tag(&book, chapter);

    let followed_pubkeys = followed_pubkeys_sig.read().clone();

    // Check if audio timings exist for the first selected verse (enables "Listen from here")
    let listen_from_here_target: Option<(String, f64)> = selected_vec.first().and_then(|&v| {
        audio_timings.read().as_ref().and_then(|(reader, t)| {
            start_time_for_verse(&t.verses, &chapter_verse_numbers, v)
                .map(|start| (reader.clone(), start))
        })
    });

    let bible_ctx_ref = use_hook(|| {
        std::rc::Rc::new(std::cell::RefCell::new((
            translation.clone(),
            book.clone(),
            chapter,
            listen_from_here_target.clone(),
            playing_this_chapter_reader.clone(),
        )))
    });
    *bible_ctx_ref.borrow_mut() = (
        translation.clone(),
        book.clone(),
        chapter,
        listen_from_here_target.clone(),
        playing_this_chapter_reader.clone(),
    );

    #[cfg(feature = "ai_chat")]
    let on_ask_ai_cb = {
        let ctx = bible_ctx_ref.clone();
        use_callback(move |_: ()| {
            let (trans_ai, book_ai, chapter, _, _) = ctx.borrow().clone();
            if let Some(Ok(ref data)) = *chapter_data.read() {
                if !data.translation.allows_ai_processing() {
                    return;
                }
                let verses = selected_verses.read().clone();
                if verses.is_empty() {
                    return;
                }
                let verse_text_map = build_verse_text_map(&data.chapter.content);
                let reference = format_selected_verses_reference(
                    &data.book.common_name,
                    chapter,
                    &verses,
                    &trans_ai,
                );
                let selected_lines: Vec<String> = verses
                    .iter()
                    .filter_map(|v| verse_text_map.get(v).map(|t| format!("{v} {t}")))
                    .collect();
                let excerpt = selected_lines.join(" ");

                // Include ±2 surrounding verses for literary context in hidden system grounding.
                let min_v = verses.iter().copied().min().unwrap_or(1);
                let max_v = verses.iter().copied().max().unwrap_or(min_v);
                let surrounding: Vec<String> = (min_v.saturating_sub(2)..=max_v.saturating_add(2))
                    .filter(|v| !verses.contains(v))
                    .filter_map(|v| verse_text_map.get(&v).map(|t| format!("{v} {t}")))
                    .collect();
                let mut system_context =
                    format_bible_context_for_ai(&reference, &verses, &verse_text_map);
                if !surrounding.is_empty() {
                    system_context.push_str("\n\nSurrounding chapter context:\n");
                    system_context.push_str(&surrounding.join("\n"));
                }

                let payload = crate::stores::ai_chat_seed_store::AiContextPayload {
                    kind: crate::stores::ai_chat_seed_store::AiContextKind::Bible,
                    title: reference,
                    subtitle: Some(format!(
                        "{} · Chapter {} ({})",
                        data.book.common_name, chapter, trans_ai
                    )),
                    excerpt: if excerpt.chars().count() > 280 {
                        format!("{}…", excerpt.chars().take(280).collect::<String>())
                    } else {
                        excerpt
                    },
                    system_context,
                    source_path: Some(route_paths::faith_bible_chapter(
                        &trans_ai,
                        &book_ai,
                        chapter,
                        verses.first().copied(),
                    )),
                    suggested_prompts: vec![
                        crate::stores::ai_chat_seed_store::AiQuickPrompt::new(
                            "Historical context",
                            "Give concise historical and literary context for this Bible passage.",
                        ),
                        crate::stores::ai_chat_seed_store::AiQuickPrompt::new(
                            "Cross-references",
                            "List key Old and New Testament cross-references related to this passage.",
                        ),
                        crate::stores::ai_chat_seed_store::AiQuickPrompt::new(
                            "Explain meaning",
                            "Explain the main theological and practical meaning of these verses.",
                        ),
                        crate::stores::ai_chat_seed_store::AiQuickPrompt::new(
                            "Original language",
                            "Explain any notable Hebrew or Greek terms in these verses.",
                        ),
                    ],
                    auto_prompt: None,
                };
                actions.ask_ai_context(payload);
            }
        })
    };

    let on_listen_here_cb = {
        let ctx = bible_ctx_ref.clone();
        use_callback(move |_: ()| {
            let (tr, bk, chapter, target_opt, playing_reader) = ctx.borrow().clone();
            let Some((reader, start_secs)) = target_opt else {
                return;
            };
            let already_playing_same = playing_reader.as_deref() == Some(reader.as_str());
            if already_playing_same {
                if let Some(port) = lifecycle::playback_port() {
                    port.seek_to(start_secs);
                }
            } else {
                play_chapter_audio_at(
                    chapter_data,
                    &tr,
                    &bk,
                    chapter,
                    &reader,
                    Some(start_secs),
                );
            }
        })
    };

    let on_share_cb = {
        let ctx = bible_ctx_ref.clone();
        use_callback(move |_: ()| {
            let (trans_for_share, book_for_share, chapter, _, _) = ctx.borrow().clone();
            if let Some(Ok(ref data)) = *chapter_data.read() {
                let verses = selected_verses.read().clone();
                if verses.is_empty() {
                    return;
                }
                let verse_text_map = build_verse_text_map(&data.chapter.content);
                let text_parts: Vec<String> = verses
                    .iter()
                    .filter_map(|v| verse_text_map.get(v).map(|t| format!("{v} {t}")))
                    .collect();
                let reference = format_selected_verses_reference(
                    &data.book.common_name,
                    chapter,
                    &verses,
                    &trans_for_share,
                );
                let url = bible_store::get_nostr_blue_bible_verse_url(
                    &trans_for_share,
                    &book_for_share,
                    chapter,
                    verses.first().copied(),
                );
                let mut share_excerpt = text_parts.join(" ");
                if let Some(notice) = data.translation.attribution_notice() {
                    share_excerpt.push_str(&format!("\n\n— {notice}"));
                }
                actions.share(ShareTarget::content(
                    reference,
                    url,
                    ShareKind::BibleVerse,
                    None,
                    Some(share_excerpt),
                ));
            }
        })
    };

    let on_verse_card_cb = {
        let ctx = bible_ctx_ref.clone();
        use_callback(move |_: ()| {
            let (trans_for_card, _, chapter, _, _) = ctx.borrow().clone();
            if let Some(Ok(ref data)) = *chapter_data.read() {
                if !data.translation.allows_derivatives() {
                    return;
                }
                let verses = selected_verses.read().clone();
                if verses.is_empty() {
                    return;
                }
                let verse_text_map = build_verse_text_map(&data.chapter.content);
                let text_parts: Vec<String> = verses
                    .iter()
                    .filter_map(|v| verse_text_map.get(v).cloned())
                    .collect();
                let reference = format_selected_verses_reference(
                    &data.book.common_name,
                    chapter,
                    &verses,
                    &trans_for_card,
                );
                verse_card_target.set(Some((text_parts.join(" "), reference)));
            }
        })
    };

    // Resolve active translation license permissions for AI, verse cards, and sharing notices
    let active_translation = chapter_data
        .read()
        .as_ref()
        .and_then(|r| r.as_ref().ok().map(|d| d.translation.clone()))
        .or_else(|| {
            bible_store::ALL_TRANSLATIONS
                .read()
                .iter()
                .find(|t| t.id == translation)
                .cloned()
        });
    #[cfg(feature = "ai_chat")]
    let allows_ai = active_translation
        .as_ref()
        .is_none_or(|t| t.allows_ai_processing());
    let allows_derivatives = active_translation
        .as_ref()
        .is_none_or(|t| t.allows_derivatives());
    let license_notice = active_translation
        .as_ref()
        .and_then(|t| t.license_restriction_summary());

    // Clones for handlers
    let trans_for_copy = translation.clone();
    let trans_for_audio = translation.clone();
    let book_for_audio = book.clone();
    let trans_for_hl = translation.clone();
    let trans_for_reflections = translation.clone();
    let trans_for_picker = translation.clone();
    let book_for_picker = book.clone();
    let trans_for_save = translation.clone();
    let book_for_save = book.clone();
    let chapter_key_for_save = chapter_key.clone();

    let copy_verses = move |_| {
        if let Some(Ok(ref data)) = *chapter_data.read() {
            let verses = selected_verses.read().clone();
            if verses.is_empty() {
                return;
            }
            let verse_text_map = build_verse_text_map(&data.chapter.content);
            let mut text_parts = Vec::new();
            for v in &verses {
                if let Some(text) = verse_text_map.get(v) {
                    text_parts.push(format!("{v} {text}"));
                }
            }
            let reference = format_selected_verses_reference(
                &data.book.common_name,
                chapter,
                &verses,
                &trans_for_copy,
            );
            let mut full_text = format!("{}\n\u{2014} {reference}", text_parts.join(" "));
            if let Some(notice) = data.translation.attribution_notice() {
                full_text.push_str(&format!("\n{notice}"));
            }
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
                selected_verses.set(Vec::new());
                show_toolbar.set(false);
            });
        }
    };

    let current_chapter_highlights = bible_store::CURRENT_CHAPTER_HIGHLIGHTS.read().clone();
    let current_tab = *active_tab.read();
    let book_display_name = match &*chapter_data.read() {
        Some(Ok(data)) => data.book.common_name.clone(),
        _ => crate::services::bible_api::bible_book_display_name(&book).to_string(),
    };

    rsx! {
        div { class: "flex flex-col min-h-screen",
            // Sticky Top Bar
            div { class: "sticky top-0 pt-safe-top lg:pt-0 bg-background/85 backdrop-blur-xl z-20 border-b border-border",
                div { class: "max-w-4xl mx-auto px-3 sm:px-4 py-2.5",
                    div { class: "flex items-center justify-between gap-2",
                        // Back to /faith
                        Link {
                            to: route_paths::faith_home(None),
                            class: "p-2 hover:bg-muted rounded-lg transition shrink-0",
                            title: "Back to Faith",
                            ChevronLeftAlt2Icon { class: "w-5 h-5".to_string() }
                        }

                        // Clickable Book + Chapter jump & Translation pill
                        div { class: "flex items-center justify-center gap-1.5 sm:gap-2 min-w-0 flex-1",
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-lg hover:bg-muted transition font-bold text-base sm:text-lg truncate",
                                title: "Jump to book or chapter",
                                onclick: move |_| show_jump_modal.set(true),
                                span { class: "truncate", "{book_display_name} {chapter}" }
                                ChevronDownIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                            }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-amber-500/12 text-amber-800 dark:text-amber-300 border border-amber-500/25 hover:bg-amber-500/20 transition text-xs font-semibold shrink-0",
                                title: "Switch translation in place",
                                onclick: move |_| {
                                    let mut sig = show_translation_picker;
                                    sig.set(true);
                                },
                                "{translation}"
                                ChevronDownIcon { class: "w-3 h-3".to_string() }
                            }
                        }

                        // Right actions: Typography (Aa), Audio, Prev/Next
                        div { class: "flex items-center gap-0.5 sm:gap-1 shrink-0",
                            button {
                                r#type: "button",
                                class: "px-2 py-1.5 rounded-lg hover:bg-muted transition text-sm font-serif font-semibold text-muted-foreground hover:text-foreground",
                                title: "Display & typography settings",
                                onclick: move |_| show_display_modal.set(true),
                                "Aa"
                            }
                            if let Some(Ok(data)) = &*chapter_data.read() {
                                ScriptureAudioMenu {
                                    heading: "Audio Versions".to_string(),
                                    voices: data
                                        .this_chapter_audio_links
                                        .as_ref()
                                        .map(audio_voices)
                                        .unwrap_or_default(),
                                    on_pick: move |reader: String| {
                                        let r_save = reader.clone();
                                        let mut next = SETTINGS.resolve().faith().peek().reader.clone();
                                        if next.preferred_bible_reader.as_deref() != Some(r_save.as_str()) {
                                            next.preferred_bible_reader = Some(r_save);
                                            spawn(async move {
                                                settings_store::update_faith_reader_prefs(next).await;
                                            });
                                        }
                                        play_chapter_audio(
                                            chapter_data,
                                            &trans_for_audio,
                                            &book_for_audio,
                                            chapter,
                                            &reader,
                                        );
                                    },
                                }
                                if let Some(ref prev_link) = data.previous_chapter_api_link {
                                    if let Some((prev_trans, prev_book, prev_ch)) =
                                        parse_chapter_api_link(prev_link)
                                    {
                                        Link {
                                            to: route_paths::faith_bible_chapter(
                                                &prev_trans,
                                                &prev_book,
                                                prev_ch,
                                                None,
                                            ),
                                            class: "p-1.5 hover:bg-muted rounded-lg transition",
                                            title: "Previous chapter",
                                            ChevronLeftAlt2Icon { class: "w-5 h-5".to_string() }
                                        }
                                    }
                                }
                                if let Some(ref next_link) = data.next_chapter_api_link {
                                    if let Some((next_trans, next_book, next_ch)) =
                                        parse_chapter_api_link(next_link)
                                    {
                                        Link {
                                            to: route_paths::faith_bible_chapter(
                                                &next_trans,
                                                &next_book,
                                                next_ch,
                                                None,
                                            ),
                                            class: "p-1.5 hover:bg-muted rounded-lg transition",
                                            title: "Next chapter",
                                            ChevronRightAltIcon { class: "w-5 h-5".to_string() }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Live Audio Follow-Along Strip
                    if let Some(ref reader_name) = playing_this_chapter_reader {
                        div { class: "mt-2 px-3 py-1.5 rounded-lg bg-amber-500/10 border border-amber-500/20 flex items-center justify-between gap-2 text-xs",
                            div { class: "flex items-center gap-2 min-w-0",
                                VolumeIcon { class: "w-3.5 h-3.5 text-amber-600 dark:text-amber-400 shrink-0".to_string() }
                                span { class: "font-medium text-foreground truncate",
                                    if let Some(v) = active_audio_verse {
                                        "Listening ({reader_name}) · Verse {v}"
                                    } else {
                                        "Listening ({reader_name})"
                                    }
                                }
                            }
                            button {
                                r#type: "button",
                                class: if reader_prefs.auto_follow_audio {
                                    "px-2 py-0.5 rounded bg-amber-500/20 text-amber-800 dark:text-amber-300 font-medium shrink-0"
                                } else {
                                    "px-2 py-0.5 rounded bg-muted text-muted-foreground hover:text-foreground shrink-0"
                                },
                                onclick: move |_| {
                                    let mut next = SETTINGS.resolve().faith().peek().reader.clone();
                                    next.auto_follow_audio = !next.auto_follow_audio;
                                    spawn(async move {
                                        settings_store::update_faith_reader_prefs(next).await;
                                    });
                                },
                                if reader_prefs.auto_follow_audio {
                                    "Auto-follow: On"
                                } else {
                                    "Auto-follow: Off"
                                }
                            }
                        }
                    }
                }

                // Study & Reading Tab Bar
                div { class: "max-w-4xl mx-auto px-3 sm:px-4 flex gap-1 overflow-x-auto scrollbar-hide border-t border-border/50",
                    for (tab_id, label) in [
                        ("bible", "Read"),
                        ("commentary", "Commentary"),
                        ("xrefs", "Cross-Refs"),
                        ("word_study", "Word Study"),
                        ("context", "People & Places"),
                        ("community", "Reflections"),
                    ] {
                        button {
                            key: "{tab_id}",
                            r#type: "button",
                            class: if current_tab == tab_id {
                                "px-3 py-2 text-xs sm:text-sm font-semibold border-b-2 border-amber-500 text-foreground whitespace-nowrap transition"
                            } else {
                                "px-3 py-2 text-xs sm:text-sm font-medium text-muted-foreground hover:text-foreground whitespace-nowrap transition"
                            },
                            onclick: move |_| active_tab.set(tab_id),
                            "{label}"
                            if tab_id == "community" && !current_chapter_highlights.is_empty() {
                                span { class: "ml-1.5 px-1.5 py-0.5 rounded-full bg-amber-500/15 text-amber-800 dark:text-amber-300 text-[10px]",
                                    "{current_chapter_highlights.len()}"
                                }
                            }
                        }
                    }
                }
            }

            // Main Reading / Study Surface
            div { class: "flex-1",
                div { class: "max-w-3xl mx-auto px-4 sm:px-6 py-6 pb-36",
                    match &*chapter_data.read() {
                        None => rsx! {
                            div { class: "space-y-4 animate-pulse",
                                for i in 0..12 {
                                    div {
                                        key: "{i}",
                                        class: "h-4 bg-muted rounded",
                                        style: "width: {68 + (i % 4) * 8}%",
                                    }
                                }
                            }
                        },
                        Some(Err(err)) => rsx! {
                            div { class: "text-center py-16 space-y-3",
                                div { class: "text-destructive font-semibold", "Error loading chapter" }
                                p { class: "text-sm text-muted-foreground", "{err}" }
                                button {
                                    r#type: "button",
                                    class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg text-sm font-medium",
                                    onclick: move |_| {
                                        retry.bump();
                                    },
                                    {tr("common.retry")}
                                }
                            }
                        },
                        Some(Ok(data)) => {
                            let highlight_stats = bible_store::get_chapter_highlight_stats();
                            let is_rtl = data.translation.text_direction == "rtl";
                            let dir_class = if is_rtl { "text-right" } else { "" };
                            let footnotes_map: HashMap<u32, FootnoteDisplay> = data
                                .chapter
                                .footnotes
                                .iter()
                                .map(|f| (f.note_id, resolve_footnote_display(f)))
                                .collect();
                            let verse_text_map_for_sheet =
                                build_verse_text_map(&data.chapter.content);
                            let book_name_for_sheet = data.book.common_name.clone();
                            let trans_for_sheet = translation.clone();
                            let show_numbers = reader_prefs.show_verse_numbers;
                            let red_letter = reader_prefs.show_red_letter;
                            let show_badges = reader_prefs.show_community_highlights;

                            rsx! {
                                if current_tab == "bible" {
                                    // Translation attribution subtitle
                                    div { class: "mb-5 pb-3 border-b border-border/50 flex items-center justify-between gap-2 text-xs text-muted-foreground",
                                        span { "{data.translation.english_name}" }
                                        span { "Tap verses to highlight, study, or reflect" }
                                    }

                                    // Inline footnote popup banner
                                    if let Some((ref fn_label, ref fn_text)) = *active_footnote.read() {
                                        div { class: "mb-4 p-3 rounded-xl bg-amber-500/10 border border-amber-500/25 flex items-start justify-between gap-3 text-sm",
                                            div {
                                                span { class: "font-semibold text-amber-800 dark:text-amber-300 mr-1.5",
                                                    "Footnote [{fn_label}]:"
                                                }
                                                span { class: "text-foreground", "{fn_text}" }
                                            }
                                            button {
                                                r#type: "button",
                                                class: "text-xs text-muted-foreground hover:text-foreground shrink-0",
                                                onclick: move |_| active_footnote.set(None),
                                                "Dismiss"
                                            }
                                        }
                                    }

                                    div {
                                        dir: "{data.translation.text_direction}",
                                        class: "max-w-none text-foreground {typography_classes} {dir_class}",
                                        for (idx, content) in data.chapter.content.iter().enumerate() {
                                            match content {
                                                ChapterContent::Heading { content: heading_content } => {
                                                    let heading = heading_content.join(" ");
                                                    rsx! {
                                                        h3 {
                                                            key: "hd-{idx}",
                                                            class: "text-lg font-semibold font-sans mt-7 mb-3 text-foreground/85 tracking-tight",
                                                            "{heading}"
                                                        }
                                                    }
                                                }
                                                ChapterContent::LineBreak { paragraph } => {
                                                    if paragraph.is_some() {
                                                        rsx! {
                                                            div { key: "pb-{idx}", class: "h-4" }
                                                        }
                                                    } else {
                                                        rsx! {
                                                            br { key: "br-{idx}" }
                                                        }
                                                    }
                                                }
                                                ChapterContent::HebrewSubtitle { content: subtitle_content } => {
                                                    let fn_map = footnotes_map.clone();
                                                    rsx! {
                                                        div {
                                                            key: "sub-{idx}",
                                                            class: "italic text-muted-foreground my-2.5 text-base",
                                                            for (vc_idx, vc) in subtitle_content.iter().enumerate() {
                                                                {render_verse_content(vc, vc_idx, red_letter, &fn_map, active_footnote)}
                                                            }
                                                        }
                                                    }
                                                }
                                                ChapterContent::Verse { number, content: verse_content } => {
                                                    let verse_num = *number;
                                                    let is_selected = selected_vec.contains(&verse_num);
                                                    let is_audio_active = active_audio_verse == Some(verse_num);
                                                    let is_jump_target = *highlighted_jump_verse.read() == Some(verse_num);
                                                    let user_hl_style = bible_store::get_user_verse_highlight_style(
                                                        &translation,
                                                        &book,
                                                        chapter,
                                                        verse_num,
                                                    );
                                                    let highlight_count = *highlight_stats
                                                        .verse_counts
                                                        .get(&verse_num)
                                                        .unwrap_or(&0);
                                                    let verse_bg = if is_selected {
                                                        "bg-primary/20 ring-2 ring-primary/70"
                                                    } else if is_audio_active {
                                                        "bg-amber-300/35 dark:bg-amber-400/25 ring-2 ring-amber-500/70"
                                                    } else if is_jump_target {
                                                        "bg-amber-200/45 dark:bg-amber-400/20 ring-2 ring-amber-400/80"
                                                    } else if let Some((color, _)) = user_hl_style {
                                                        color.ribbon_bg_class()
                                                    } else {
                                                        "hover:bg-muted/50"
                                                    };
                                                    let is_private_hl = user_hl_style.is_some_and(|(_, is_priv)| is_priv);
                                                    let v_text_for_pill = verse_text_map_for_sheet
                                                        .get(&verse_num)
                                                        .cloned()
                                                        .unwrap_or_default();
                                                    let v_ref_for_pill = format!(
                                                        "{book_name_for_sheet} {chapter}:{verse_num} ({trans_for_sheet})"
                                                    );
                                                    let fn_map = footnotes_map.clone();

                                                    rsx! {
                                                        span {
                                                            key: "verse-{verse_num}",
                                                            id: "verse-{verse_num}",
                                                            tabindex: 0,
                                                            role: "button",
                                                            aria_pressed: "{is_selected}",
                                                            class: "cursor-pointer rounded-md px-1 py-0.5 transition-colors inline focus:outline-hidden focus:ring-2 focus:ring-primary {verse_bg}",
                                                            onclick: move |_| handle_verse_click(verse_num),
                                                            onkeydown: move |evt: KeyboardEvent| {
                                                                match evt.key() {
                                                                    Key::Enter => handle_verse_click(verse_num),
                                                                    Key::Character(ref ch) if ch == " " => {
                                                                        evt.prevent_default();
                                                                        handle_verse_click(verse_num);
                                                                    }
                                                                    _ => {}
                                                                }
                                                            },
                                                            if show_numbers {
                                                                sup { class: "font-sans text-[11px] font-semibold text-amber-700 dark:text-amber-400/90 mr-1 select-none",
                                                                    "{verse_num}"
                                                                }
                                                            }
                                                            for (vc_idx, vc) in verse_content.iter().enumerate() {
                                                                {render_verse_content(vc, vc_idx, red_letter, &fn_map, active_footnote)}
                                                            }
                                                            if is_private_hl && !is_selected {
                                                                span {
                                                                    class: "ml-0.5 inline-flex align-middle text-muted-foreground opacity-75 select-none",
                                                                    title: "Private encrypted highlight",
                                                                    crate::components::icons::LockIcon { class: "w-3 h-3".to_string() }
                                                                }
                                                            }
                                                            if show_badges && highlight_count > 0 && !is_selected {
                                                                button {
                                                                    r#type: "button",
                                                                    class: "inline-flex items-center ml-1 px-1.5 py-0.2 rounded-full bg-amber-500/15 hover:bg-amber-500/30 text-amber-800 dark:text-amber-300 font-sans text-[10px] font-semibold align-middle transition",
                                                                    title: "{highlight_count} community reflections — click to read",
                                                                    onclick: move |e: MouseEvent| {
                                                                        e.stop_propagation();
                                                                        social_sheet_verse.set(Some((
                                                                            verse_num,
                                                                            v_ref_for_pill.clone(),
                                                                            v_text_for_pill.clone(),
                                                                        )));
                                                                    },
                                                                    "{highlight_count}"
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    // Footnotes footer
                                    if !data.chapter.footnotes.is_empty() {
                                        div { class: "mt-10 pt-5 border-t border-border/70",
                                            h4 { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground mb-2.5",
                                                "Footnotes"
                                            }
                                            div { class: "space-y-1.5 text-xs sm:text-sm text-muted-foreground",
                                                for footnote in data.chapter.footnotes.iter() {
                                                    {
                                                        let display = resolve_footnote_display(footnote);
                                                        rsx! {
                                                            div { key: "fn-{footnote.note_id}",
                                                                span { class: "text-amber-700 dark:text-amber-400 font-semibold mr-1",
                                                                    "[{display.label}]"
                                                                }
                                                                "{footnote.text}"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    // Translation license / attribution notice
                                    if let Some(ref notice) = license_notice {
                                        p { class: "mt-6 pt-3 border-t border-border/50 text-xs text-muted-foreground",
                                            "{notice}"
                                        }
                                    }

                                    // Bottom Prev / Next Chapter Navigation
                                    div { class: "mt-10 pt-6 border-t border-border flex items-center justify-between gap-3",
                                        if let Some(ref prev_link) = data.previous_chapter_api_link {
                                            if let Some((prev_trans, prev_book, prev_ch)) =
                                                parse_chapter_api_link(prev_link)
                                            {
                                                Link {
                                                    to: route_paths::faith_bible_chapter(
                                                        &prev_trans,
                                                        &prev_book,
                                                        prev_ch,
                                                        None,
                                                    ),
                                                    class: "inline-flex items-center gap-1.5 px-4 py-2.5 rounded-xl bg-muted/60 hover:bg-muted text-sm font-medium transition",
                                                    ChevronLeftAlt2Icon { class: "w-4 h-4".to_string() }
                                                    "Previous Chapter"
                                                }
                                            }
                                        } else {
                                            div {}
                                        }
                                        if let Some(ref next_link) = data.next_chapter_api_link {
                                            if let Some((next_trans, next_book, next_ch)) =
                                                parse_chapter_api_link(next_link)
                                            {
                                                Link {
                                                    to: route_paths::faith_bible_chapter(
                                                        &next_trans,
                                                        &next_book,
                                                        next_ch,
                                                        None,
                                                    ),
                                                    class: "inline-flex items-center gap-1.5 px-4 py-2.5 rounded-xl bg-muted/60 hover:bg-muted text-sm font-medium transition",
                                                    "Next Chapter"
                                                    ChevronRightAltIcon { class: "w-4 h-4".to_string() }
                                                }
                                            }
                                        }
                                    }
                                } else if current_tab == "commentary" {
                                    BibleCommentaryPanel {
                                        translation: translation.clone(),
                                        book: book.clone(),
                                        chapter,
                                        filter_verses: selected_vec.clone(),
                                    }
                                } else if current_tab == "xrefs" {
                                    BibleCrossRefPanel {
                                        translation: translation.clone(),
                                        book: book.clone(),
                                        chapter,
                                        filter_verses: selected_vec.clone(),
                                    }
                                } else if current_tab == "word_study" {
                                    BibleInterlinearPanel {
                                        book: book.clone(),
                                        chapter,
                                        filter_verses: selected_vec.clone(),
                                    }
                                } else if current_tab == "context" {
                                    BibleContextPanel {
                                        translation: translation.clone(),
                                        book: book.clone(),
                                        chapter,
                                        on_jump_verse: move |v: u32| {
                                            active_tab.set("bible");
                                            highlighted_jump_verse.set(Some(v));
                                            spawn(async move {
                                                crate::platform::timer::sleep_ms(100).await;
                                                scroll_to_verse(v);
                                            });
                                        },
                                    }
                                } else {
                                    // Chapter Reflections & Community Highlights tab
                                    div { class: "space-y-4",
                                        div { class: "flex items-center justify-between",
                                            h2 { class: "text-base font-semibold",
                                                "Community Reflections on {book_display_name} {chapter}"
                                            }
                                            span { class: "text-xs text-muted-foreground",
                                                "{current_chapter_highlights.len()} shared"
                                            }
                                        }
                                        if current_chapter_highlights.is_empty() {
                                            div { class: "text-center py-12 rounded-xl border border-dashed border-border space-y-2",
                                                BibleIcon { class: "w-8 h-8 mx-auto text-muted-foreground/60".to_string() }
                                                p { class: "text-sm font-medium text-foreground",
                                                    "No public reflections on this chapter yet"
                                                }
                                                p { class: "text-xs text-muted-foreground",
                                                    "Switch to Read, tap any verse, and share a reflection with the Nostr community."
                                                }
                                            }
                                        } else {
                                            for hl in current_chapter_highlights.iter() {
                                                HighlightCard {
                                                    key: "{hl.event.id}",
                                                    event: hl.event.clone(),
                                                    compact_context: true,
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

            // Floating Passage Selection Toolbar
            if *show_toolbar.read() && selected_count > 0 {
                PassageSelectionToolbar {
                    count: selected_count,
                    unit: "verses",
                    on_copy: copy_verses,
                    on_ask_ai: {
                        #[cfg(feature = "ai_chat")]
                        {
                            allows_ai.then_some(on_ask_ai_cb)
                        }
                        #[cfg(not(feature = "ai_chat"))]
                        {
                            None
                        }
                    },
                    on_highlight: move |_| {
                        if let Some(Ok(ref data)) = *chapter_data.read() {
                            let verses = selected_verses.read().clone();
                            if verses.is_empty() {
                                return;
                            }
                            let verse_text_map = build_verse_text_map(&data.chapter.content);
                            let text_parts: Vec<String> = verses
                                .iter()
                                .filter_map(|v| verse_text_map.get(v).cloned())
                                .collect();
                            let reference = format_selected_verses_reference(
                                &data.book.common_name,
                                chapter,
                                &verses,
                                &trans_for_hl,
                            );
                            show_highlight_modal.set(Some((
                                text_parts.join(" "),
                                reference,
                                verses,
                            )));
                        }
                    },
                    on_reflections: move |_| {
                        if let Some(Ok(ref data)) = *chapter_data.read() {
                            let verses = selected_verses.read().clone();
                            if let Some(&first) = verses.first() {
                                let verse_text_map = build_verse_text_map(&data.chapter.content);
                                let text = verse_text_map.get(&first).cloned().unwrap_or_default();
                                let reference = format!(
                                    "{} {}:{} ({})",
                                    data.book.common_name, chapter, first, trans_for_reflections
                                );
                                social_sheet_verse.set(Some((first, reference, text)));
                            }
                        }
                    },
                    on_compare: move |_| {
                        show_compare_modal.set(true);
                    },
                    on_listen_here: listen_from_here_target.is_some().then_some(on_listen_here_cb),
                    on_verse_card: allows_derivatives.then_some(on_verse_card_cb),
                    on_share: is_authenticated.then_some(on_share_cb),
                    on_clear: clear_selection,
                }
            }

            // Share & AI Confirmation Dialogs
            PassageDialogs { actions }

            // Book / Chapter Jump Modal
            if *show_jump_modal.read() {
                BibleJumpModal {
                    translation: translation.clone(),
                    current_book: book.clone(),
                    on_close: move |_| show_jump_modal.set(false),
                }
            }

            // In-Place Translation Switcher Modal
            if *show_translation_picker.read() {
                TranslationPickerModal {
                    show: show_translation_picker,
                    on_select: move |next_trans: String| {
                        let mut sig = show_translation_picker;
                        sig.set(false);
                        if next_trans != trans_for_picker {
                            navigator.replace(route_paths::faith_bible_chapter(
                                &next_trans,
                                &book_for_picker,
                                chapter,
                                selected_verses.peek().first().copied().or(verse),
                            ));
                        }
                    },
                }
            }

            // Typography & Display Modal (Aa)
            if *show_display_modal.read() {
                ReaderDisplayModal {
                    is_bible: true,
                    on_close: move |_| show_display_modal.set(false),
                }
            }

            // Parallel Translation Comparison Modal
            if *show_compare_modal.read() && !selected_vec.is_empty() {
                ParallelCompareModal {
                    current_translation: translation.clone(),
                    book: book.clone(),
                    book_name: book_display_name.clone(),
                    chapter,
                    verses: selected_vec.clone(),
                    on_close: move |_| show_compare_modal.set(false),
                }
            }

            // Public + Private Highlight & Reflection Modal
            if let Some((hl_text, hl_ref, hl_verses)) = show_highlight_modal.read().clone() {
                ScriptureHighlightModal {
                    content: hl_text.clone(),
                    reference: hl_ref.clone(),
                    submitting: *saving_highlight.read(),
                    on_cancel: move |_| show_highlight_modal.set(None),
                    on_confirm: move |draft: ScriptureHighlightDraft| {
                        let text = hl_text.clone();
                        let reference = hl_ref.clone();
                        let verses = hl_verses.clone();
                        let tr = trans_for_save.clone();
                        let bk = book_for_save.clone();
                        let ch_key = chapter_key_for_save.clone();
                        let toast_c = toast;
                        saving_highlight.set(true);
                        spawn(async move {
                            let res = if draft.is_private {
                                faith_store::save_private_highlight(
                                    "bible",
                                    &ch_key,
                                    verses,
                                    &tr,
                                    &bk,
                                    chapter,
                                    &reference,
                                    &text,
                                    draft.note.clone(),
                                    draft.color,
                                    draft.tags.clone(),
                                )
                                .await
                                .map(|_| ())
                            } else {
                                bible_store::create_rich_highlight(
                                    &text,
                                    &reference,
                                    &tr,
                                    &bk,
                                    chapter,
                                    &verses,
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
                                    selected_verses.set(Vec::new());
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

            // Per-Verse Community & Personal Reflections Sheet
            if let Some((v_num, v_ref, v_text)) = social_sheet_verse.read().clone() {
                {
                    let pub_for_verse = bible_store::get_highlights_for_verse(v_num);
                    let v_text_for_add = v_text.clone();
                    let v_ref_for_add = v_ref.clone();
                    rsx! {
                        VerseSocialSheet {
                            open: true,
                            reference: v_ref,
                            verse_text: v_text,
                            chapter_key: chapter_key.clone(),
                            verse_num: v_num,
                            public_highlights: pub_for_verse,
                            followed_pubkeys: followed_pubkeys.clone(),
                            on_add_highlight: move |_| {
                                social_sheet_verse.set(None);
                                show_highlight_modal.set(Some((
                                    v_text_for_add.clone(),
                                    v_ref_for_add.clone(),
                                    vec![v_num],
                                )));
                            },
                            on_close: move |_| social_sheet_verse.set(None),
                        }
                    }
                }
            }

            // Visual Verse Share Card Generator Modal
            if let Some((card_text, card_ref)) = verse_card_target.read().clone() {
                VerseCardModal {
                    verse_text: card_text,
                    reference: card_ref,
                    share_url: Some(bible_store::get_nostr_blue_bible_verse_url(
                        &translation,
                        &book,
                        chapter,
                        selected_vec.first().copied(),
                    )),
                    on_close: move |_| verse_card_target.set(None),
                }
            }
        }
    }
}

fn play_chapter_audio(
    chapter_data: Signal<Option<Result<ChapterResponse, String>>>,
    translation: &str,
    book: &str,
    chapter: u32,
    reader: &str,
) {
    play_chapter_audio_at(chapter_data, translation, book, chapter, reader, None);
}

fn play_chapter_audio_at(
    chapter_data: Signal<Option<Result<ChapterResponse, String>>>,
    translation: &str,
    book: &str,
    chapter: u32,
    reader: &str,
    start_secs: Option<f64>,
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
    let track = build_bible_track(
        translation,
        book,
        &data.book.common_name,
        chapter,
        reader,
        &url,
    );
    if let Some(port) = lifecycle::playback_port() {
        if let Some(secs) = start_secs {
            port.play_track_at(track, None, None, secs);
        } else {
            port.play_or_toggle(track, None, None);
        }
    }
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
) -> AudioTrackRequest {
    AudioTrackRequest {
        id: format!("bible-{translation}-{book_id}-{chapter}-{reader}"),
        title: format!("{book_name} {chapter}"),
        artist: reader.to_string(),
        album: None,
        audio_url: url.to_string(),
        cover_url: None,
        duration_secs: None,
        source_label: None,
        source: AudioSourceMeta::Bible {
            translation: translation.to_string(),
            book: book_id.to_string(),
            chapter,
            reader: reader.to_string(),
        },
        is_podcast: true,
        stop_at_end: true,
    }
}

pub(crate) fn validate_bible_prefetch_url(next_api_link: &str) -> Option<String> {
    validate_bible_api_url(next_api_link)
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
    if validate_bible_prefetch_url(&next_api_link).is_none() {
        log::warn!("Skipping untrusted Bible audio prefetch link: {next_api_link}");
        return;
    }
    spawn(async move {
        match fetch_chapter_by_api_link(&next_api_link).await {
            Ok(data) => {
                if let Some(ref audio_links) = data.this_chapter_audio_links
                    && let Some(mp3_url) = audio_links.get(&reader)
                {
                    let track = build_bible_track(
                        &translation,
                        &data.book.id,
                        &data.book.common_name,
                        data.chapter.number,
                        &reader,
                        mp3_url,
                    );
                    if let Some(port) = lifecycle::playback_port() {
                        port.append_to_queue(vec![track]);
                    }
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
            Err(e) => log::warn!("Failed to prefetch next chapter: {e}"),
        }
    });
}

fn render_verse_content(
    vc: &VerseContent,
    vc_idx: usize,
    red_letter: bool,
    footnotes_map: &HashMap<u32, FootnoteDisplay>,
    mut active_footnote: Signal<Option<(String, String)>>,
) -> Element {
    match vc {
        VerseContent::Plain(text) => rsx! { "{text} " },
        VerseContent::Formatted(fmt) => {
            let is_jesus = red_letter && fmt.words_of_jesus.unwrap_or(false);
            let poem_class = match fmt.poem {
                Some(1) => "ml-4 block",
                Some(2) => "ml-8 block",
                Some(_) => "ml-12 block",
                None => "",
            };
            rsx! {
                span {
                    key: "vf-{vc_idx}",
                    class: if is_jesus { "text-red-700 dark:text-red-400" } else { "" },
                    class: "{poem_class}",
                    "{fmt.text} "
                }
            }
        }
        VerseContent::FootnoteRef(fref) => {
            let note_id = fref.note_id;
            match footnotes_map.get(&note_id) {
                Some(display) => {
                    if let Some(ref marker) = display.inline_marker {
                        let marker_text = marker.clone();
                        let label = display.label.clone();
                        let text = display.text.clone();
                        rsx! {
                            button {
                                key: "fnr-{vc_idx}",
                                r#type: "button",
                                class: "inline text-[11px] font-sans font-semibold text-amber-700 dark:text-amber-400 hover:underline align-super mx-0.5",
                                title: "Read footnote {label}",
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    active_footnote.set(Some((label.clone(), text.clone())));
                                },
                                "[{marker_text}]"
                            }
                        }
                    } else {
                        rsx! {}
                    }
                }
                None => {
                    let fallback = footnote_fallback_label(note_id);
                    rsx! {
                        span {
                            key: "fnr-{vc_idx}",
                            class: "inline text-[11px] font-sans font-semibold text-amber-700/70 dark:text-amber-400/70 align-super mx-0.5",
                            title: "Footnote {fallback}",
                            "[{fallback}]"
                        }
                    }
                }
            }
        }
        VerseContent::InlineHeading(ih) => rsx! {
            strong { key: "ih-{vc_idx}", class: "font-sans text-muted-foreground", "{ih.heading} " }
        },
        VerseContent::InlineLineBreak(lb) => {
            if lb.paragraph.is_some() {
                rsx! {
                    span { key: "ilb-{vc_idx}", class: "block h-3" }
                }
            } else {
                rsx! {
                    br { key: "ilb-{vc_idx}" }
                }
            }
        }
        VerseContent::Unknown(_) => rsx! {},
    }
}

#[cfg(all(test, feature = "ai_chat"))]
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

#[cfg(test)]
mod footnote_tests {
    use super::*;
    use crate::services::bible_api::FootnoteReference;

    fn sample_footnote(note_id: u32, caller: Option<&str>, text: &str) -> ChapterFootnote {
        ChapterFootnote {
            note_id,
            text: text.to_string(),
            reference: None,
            caller: caller.map(str::to_string),
        }
    }

    #[test]
    fn resolve_footnote_display_handles_callers_and_one_based_fallback() {
        // Explicit custom caller ("a", "†") is rendered verbatim.
        let alpha = resolve_footnote_display(&sample_footnote(0, Some("a"), "Alpha note"));
        assert_eq!(alpha.inline_marker.as_deref(), Some("a"));
        assert_eq!(alpha.label, "a");

        let dagger = resolve_footnote_display(&sample_footnote(2, Some("†"), "Dagger note"));
        assert_eq!(dagger.inline_marker.as_deref(), Some("†"));
        assert_eq!(dagger.label, "†");

        // USFM/API automatic caller "+" uses 1-based numbering (never 0-based "[0]").
        let auto_first = resolve_footnote_display(&sample_footnote(0, Some("+"), "First note"));
        assert_eq!(auto_first.inline_marker.as_deref(), Some("1"));
        assert_eq!(auto_first.label, "1");

        // Absent or blank caller falls back to 1-based note_id + 1.
        let missing_caller = resolve_footnote_display(&sample_footnote(0, None, "No caller"));
        assert_eq!(missing_caller.inline_marker.as_deref(), Some("1"));
        assert_eq!(missing_caller.label, "1");

        let blank_caller = resolve_footnote_display(&sample_footnote(4, Some("   "), "Blank"));
        assert_eq!(blank_caller.inline_marker.as_deref(), Some("5"));
        assert_eq!(blank_caller.label, "5");

        // USFM "-" caller suppresses the inline marker while preserving a 1-based footer label.
        let suppressed = resolve_footnote_display(&sample_footnote(0, Some("-"), "Hidden inline"));
        assert_eq!(suppressed.inline_marker, None);
        assert_eq!(suppressed.label, "1");
    }

    #[test]
    fn hebrew_subtitle_retains_footnote_reference_items() {
        let subtitle = ChapterContent::HebrewSubtitle {
            content: vec![
                VerseContent::Plain("A Psalm of David".to_string()),
                VerseContent::FootnoteRef(FootnoteReference { note_id: 0 }),
            ],
        };
        let ChapterContent::HebrewSubtitle { content } = subtitle else {
            unreachable!();
        };
        assert!(content
            .iter()
            .any(|vc| matches!(vc, VerseContent::FootnoteRef(r) if r.note_id == 0)));
    }

    #[test]
    fn bible_prefetch_url_rejects_foreign_origins_and_protocol_relative_tricks() {
        assert_eq!(
            validate_bible_prefetch_url("/api/BSB/JHN/4.json").as_deref(),
            Some("https://bible.helloao.org/api/BSB/JHN/4.json")
        );
        assert_eq!(
            validate_bible_prefetch_url("https://bible.helloao.org/api/BSB/JHN/4.json").as_deref(),
            Some("https://bible.helloao.org/api/BSB/JHN/4.json")
        );
        assert_eq!(validate_bible_prefetch_url("//evil.example/api/BSB/JHN/4.json"), None);
        assert_eq!(validate_bible_prefetch_url("@evil.example/api/BSB/JHN/4.json"), None);
        assert_eq!(validate_bible_prefetch_url("http://bible.helloao.org/api/BSB/JHN/4.json"), None);
        assert_eq!(validate_bible_prefetch_url("https://evil.example/api/BSB/JHN/4.json"), None);
    }
}
