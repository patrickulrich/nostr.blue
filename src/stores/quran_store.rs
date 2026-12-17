//! Quran Store
//! Handles Quran reading state, surah caching, and NIP-84 highlights (Kind 9802)
//!
//! Uses Al Quran Cloud API for content and Nostr for social highlighting features.
#![allow(dead_code)]
pub use crate::services::quran_api::{
    fetch_editions, fetch_surah_list, fetch_surah_multi,
    filter_translations, get_nostr_blue_quran_url,
    group_editions_by_language, sort_editions_by_priority, Edition,
    SurahData, SurahRef, DEFAULT_ARABIC_EDITION,
    DEFAULT_TRANSLATION_EDITION, RECOMMENDED_TRANSLATIONS,
};
use crate::services::scripture_offline::QuranOffline;

pub use crate::utils::nip84::Highlight as QuranHighlight;
use crate::utils::nip84::{
    self, HighlightColor, HighlightSource, RichHighlightParams, ScriptureHighlightRef,
};
use dioxus::prelude::*;
use lru::LruCache;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::num::NonZeroUsize;

type StdResult<T, E> = std::result::Result<T, E>;

const SURAH_CACHE_SIZE: usize = 114;

#[derive(Clone, Debug)]
pub struct CachedSurah {
    pub arabic: SurahData,
    pub translation: Option<SurahData>,
    pub fetched_at: u64,
}

#[derive(Clone, Debug, Default)]
pub struct SurahHighlightStats {
    pub ayah_counts: HashMap<u32, usize>,
    pub total: usize,
}

pub static SURAH_LIST: GlobalSignal<Vec<SurahRef>> = GlobalSignal::new(Vec::new);
pub static ALL_EDITIONS: GlobalSignal<Vec<Edition>> = GlobalSignal::new(Vec::new);
pub static TRANSLATION_EDITIONS: GlobalSignal<Vec<Edition>> = GlobalSignal::new(Vec::new);
pub static AUDIO_EDITIONS: GlobalSignal<Vec<Edition>> = GlobalSignal::new(Vec::new);
pub static GROUPED_EDITIONS: GlobalSignal<BTreeMap<String, Vec<Edition>>> =
    GlobalSignal::new(BTreeMap::new);
pub static CURRENT_TRANSLATION: GlobalSignal<String> =
    GlobalSignal::new(|| DEFAULT_TRANSLATION_EDITION.to_string());
pub static SURAH_CACHE: std::sync::LazyLock<std::sync::Mutex<LruCache<String, CachedSurah>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(LruCache::new(NonZeroUsize::new(SURAH_CACHE_SIZE).unwrap())));
pub static USER_HIGHLIGHTS: GlobalSignal<Vec<QuranHighlight>> = GlobalSignal::new(Vec::new);
pub static CURRENT_SURAH_HIGHLIGHTS: GlobalSignal<Vec<QuranHighlight>> =
    GlobalSignal::new(Vec::new);
pub static LOADING_EDITIONS: GlobalSignal<bool> = GlobalSignal::new(|| false);
pub static LOADING_SURAH: GlobalSignal<bool> = GlobalSignal::new(|| false);
pub static LOADING_HIGHLIGHTS: GlobalSignal<bool> = GlobalSignal::new(|| false);
pub static QURAN_STORE_INITIALIZED: GlobalSignal<bool> = GlobalSignal::new(|| false);
pub static FAVORITE_EDITIONS: GlobalSignal<Vec<String>> = Signal::global(|| {
    crate::platform::storage::get::<Vec<String>>("nostr_blue_quran_favorite_editions")
        .unwrap_or_default()
});
pub static DOWNLOADED_EDITIONS: GlobalSignal<Vec<String>> = GlobalSignal::new(Vec::new);
pub static DOWNLOAD_IN_PROGRESS: GlobalSignal<Option<String>> = GlobalSignal::new(|| None);
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct QuranReadingPosition {
    pub surah: u32,
    pub edition: String,
    #[serde(default)]
    pub updated_at: u64,
}

const MAX_RECENT_POSITIONS: usize = 4;
const LAST_POSITION_STORAGE_KEY: &str = "nostr_blue_quran_last_position";
const RECENT_POSITIONS_STORAGE_KEY: &str = "nostr_blue_quran_recent_positions_v1";

pub static LAST_POSITION: GlobalSignal<Option<(u32, String)>> = GlobalSignal::new(|| None);
pub static RECENT_POSITIONS: GlobalSignal<Vec<QuranReadingPosition>> = GlobalSignal::new(Vec::new);

fn upsert_recent_position(list: &mut Vec<QuranReadingPosition>, entry: QuranReadingPosition) {
    list.retain(|item| item.surah != entry.surah);
    list.insert(0, entry);
    list.truncate(MAX_RECENT_POSITIONS);
}

fn persist_reading_positions(list: &[QuranReadingPosition]) {
    let _ = crate::platform::storage::set(RECENT_POSITIONS_STORAGE_KEY, list);
    let head = list.first().map(|p| (p.surah, p.edition.clone()));
    if let Some(ref pos) = head {
        let _ = crate::platform::storage::set(LAST_POSITION_STORAGE_KEY, pos);
    } else {
        let _ = crate::platform::storage::delete(LAST_POSITION_STORAGE_KEY);
    }
    *LAST_POSITION.write() = head;
}

/// Record that the user actively read a Quran surah (called ONLY by the surah
/// reader route — never by Daily Ayah background previews).
pub fn record_reading_position(surah: u32, edition: &str) {
    let entry = QuranReadingPosition {
        surah,
        edition: edition.to_string(),
        updated_at: crate::platform::timestamp::now_secs(),
    };
    let mut list = RECENT_POSITIONS.peek().clone();
    if list.is_empty()
        && let Ok(saved) =
            crate::platform::storage::get::<Vec<QuranReadingPosition>>(RECENT_POSITIONS_STORAGE_KEY)
    {
        list = saved;
    }
    upsert_recent_position(&mut list, entry);
    persist_reading_positions(&list);
    *RECENT_POSITIONS.write() = list;
}

/// Dismiss a single surah from "Continue Reading".
pub fn remove_reading_position(surah: u32) {
    let mut list = RECENT_POSITIONS.peek().clone();
    list.retain(|item| item.surah != surah);
    persist_reading_positions(&list);
    *RECENT_POSITIONS.write() = list;
}
static LATEST_REQUESTED_SURAH: GlobalSignal<String> = GlobalSignal::new(String::new);
/// Latest surah whose highlights were asked for (race guard: a slow fetch for
/// the previous surah must not land on this one).
static LATEST_REQUESTED_HIGHLIGHT_SURAH: GlobalSignal<u32> = GlobalSignal::new(|| 0);

fn surah_cache_key(surah: u32, translation: &str) -> String {
    format!("{}:{}", surah, translation)
}

pub fn get_cached_surah(surah: u32, translation: &str) -> Option<CachedSurah> {
    let key = surah_cache_key(surah, translation);
    SURAH_CACHE.lock().unwrap_or_else(|e| e.into_inner()).get(&key).cloned()
}

pub fn cache_surah(surah: u32, translation: &str, cached: CachedSurah) {
    let key = surah_cache_key(surah, translation);
    SURAH_CACHE.lock().unwrap_or_else(|e| e.into_inner()).put(key, cached);
}

pub fn get_all_cached_surahs() -> Vec<CachedSurah> {
    SURAH_CACHE
        .lock().unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(|(_, c)| c.clone())
        .collect()
}

pub fn cached_surah_count() -> usize {
    SURAH_CACHE.lock().unwrap_or_else(|e| e.into_inner()).len()
}

pub fn clear_surah_cache() {
    SURAH_CACHE.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

pub async fn initialize() -> StdResult<(), String> {
    if RECENT_POSITIONS.peek().is_empty()
        && let Ok(saved) =
            crate::platform::storage::get::<Vec<QuranReadingPosition>>(RECENT_POSITIONS_STORAGE_KEY)
        && !saved.is_empty()
    {
        if let Some(first) = saved.first() {
            *LAST_POSITION.write() = Some((first.surah, first.edition.clone()));
        }
        *RECENT_POSITIONS.write() = saved;
    }
    if *QURAN_STORE_INITIALIZED.read() {
        return Ok(());
    }
    *LOADING_EDITIONS.write() = true;
    let result = async {
        let (surahs_res, all_res, audio_res) = futures::join!(
            fetch_surah_list(),
            fetch_editions(),
            crate::services::quran_api::fetch_audio_editions(),
        );
        let surahs = surahs_res?;
        let all = all_res?;
        let audio = audio_res?;

        *SURAH_LIST.write() = surahs;
        let translations = filter_translations(&all);
        let favorites = FAVORITE_EDITIONS.read().clone();
        let sorted = sort_editions_by_priority(translations.clone(), &favorites);
        let grouped = group_editions_by_language(&sorted);
        *ALL_EDITIONS.write() = all;
        *TRANSLATION_EDITIONS.write() = sorted;
        *GROUPED_EDITIONS.write() = grouped;
        *AUDIO_EDITIONS.write() = audio;
        // A store that cannot be opened is logged and reads as empty: it
        // must not keep the reader from starting.
        *DOWNLOADED_EDITIONS.write() = match QuranOffline::open().await {
            Ok(store) => store.downloaded().await.unwrap_or_default(),
            Err(e) => {
                log::warn!("The offline Quran is not available: {e}");
                Vec::new()
            }
        };
        Ok(())
    }
    .await;
    *LOADING_EDITIONS.write() = false;
    if result.is_ok() {
        *QURAN_STORE_INITIALIZED.write() = true;
    }
    result
}

pub async fn load_surah(
    surah: u32,
    translation: &str,
) -> StdResult<CachedSurah, String> {
    if let Some(cached) = get_cached_surah(surah, translation) {
        return Ok(cached);
    }
    if is_offline_available(translation) || is_offline_available(DEFAULT_ARABIC_EDITION) {
        let store = match QuranOffline::open().await {
            Ok(store) => Some(store),
            Err(e) => {
                log::warn!("The offline Quran is not available: {e}");
                None
            }
        };
        if let Some(store) = store {
            let arabic_edition = if is_offline_available(DEFAULT_ARABIC_EDITION) {
                DEFAULT_ARABIC_EDITION
            } else {
                translation
            };
            if let Some(arabic) = store.load_surah(arabic_edition, surah).await {
                let translation_data = if translation != DEFAULT_ARABIC_EDITION
                    && is_offline_available(translation)
                {
                    store.load_surah(translation, surah).await
                } else {
                    None
                };
                let cached = CachedSurah {
                    arabic,
                    translation: translation_data,
                    fetched_at: crate::platform::timestamp::now_secs(),
                };
                cache_surah(surah, translation, cached.clone());
                return Ok(cached);
            }
        }
    }
    let surah_key = surah_cache_key(surah, translation);
    *LATEST_REQUESTED_SURAH.write() = surah_key.clone();
    *LOADING_SURAH.write() = true;
    let result = async {
        let editions = vec![DEFAULT_ARABIC_EDITION, translation];
        let multi = fetch_surah_multi(surah, &editions).await?;
        let arabic = multi
            .iter()
            .find(|s| s.edition.identifier == DEFAULT_ARABIC_EDITION)
            .cloned()
            .ok_or("Arabic edition not found in response")?;
        let translation_data = multi
            .iter()
            .find(|s| s.edition.identifier == translation)
            .cloned();
        Ok(CachedSurah {
            arabic,
            translation: translation_data,
            fetched_at: crate::platform::timestamp::now_secs(),
        })
    }
    .await;
    match result {
        Ok(cached) => {
            cache_surah(surah, translation, cached.clone());
            if *LATEST_REQUESTED_SURAH.read() == surah_key {
                *LOADING_SURAH.write() = false;
            }
            Ok(cached)
        }
        Err(e) => {
            if *LATEST_REQUESTED_SURAH.read() == surah_key {
                *LOADING_SURAH.write() = false;
            }
            Err(e)
        }
    }
}

/// Canonical `/faith/quran/{surah}` URL with optional `?ayah=N` deep link.
pub fn get_nostr_blue_quran_faith_url(surah: u32, ayah: Option<u32>) -> String {
    match ayah {
        Some(a) => format!("https://nostr.blue/faith/quran/{surah}?ayah={a}"),
        None => format!("https://nostr.blue/faith/quran/{surah}"),
    }
}

/// Create a rich public NIP-84 Quran highlight event with NIP-73 `i`/`k` tags,
/// NIP-32 ribbon color, mood/topic hashtags, and optional Home feed quote note.
#[allow(clippy::too_many_arguments)]
pub async fn create_rich_highlight(
    ayah_text: &str,
    reference: &str,
    surah: u32,
    ayahs: &[u32],
    comment: Option<&str>,
    color: HighlightColor,
    extra_tags: Vec<String>,
    also_post_note: bool,
) -> StdResult<nostr::event::Event, String> {
    let first_ayah = ayahs.iter().copied().min();
    let source_url = get_nostr_blue_quran_faith_url(surah, first_ayah);
    let i_tags = nip84::build_quran_i_tags(surah, ayahs);
    let mut hashtags = vec!["faith".to_string(), "quran".to_string()];
    for t in extra_tags {
        let norm = t.trim().trim_start_matches('#').to_ascii_lowercase();
        if !norm.is_empty() && !hashtags.contains(&norm) {
            hashtags.push(norm);
        }
    }
    let alt = format!("Quran highlight: {reference}");
    let event = nip84::create_rich_highlight(RichHighlightParams {
        content: ayah_text,
        source: HighlightSource::Url(source_url),
        context: Some(reference),
        comment,
        hashtags: hashtags.clone(),
        external_ids: i_tags,
        external_kind: Some("quran"),
        color: Some(color),
        alt: Some(&alt),
    })
    .await?;
    log::info!("Quran highlight published: {}", event.id.to_hex());
    if also_post_note
        && let Err(e) = nip84::publish_highlight_quote_note(&event, comment, &hashtags).await
    {
        log::warn!("Failed to publish quote note for Quran highlight: {e}");
    }
    if let Some(parsed) = nip84::parse_highlight(&event) {
        USER_HIGHLIGHTS.write().insert(0, parsed.clone());
        CURRENT_SURAH_HIGHLIGHTS.write().insert(0, parsed);
    }
    Ok(event)
}

pub async fn create_highlight(
    ayah_text: &str,
    reference: &str,
    surah: u32,
    ayah: u32,
    comment: Option<&str>,
) -> StdResult<nostr_sdk::prelude::EventId, String> {
    let ev = create_rich_highlight(
        ayah_text,
        reference,
        surah,
        &[ayah],
        comment,
        HighlightColor::Emerald,
        Vec::new(),
        false,
    )
    .await?;
    Ok(ev.id)
}

pub async fn fetch_user_highlights(
    pubkey: &nostr_sdk::prelude::PublicKey,
) -> StdResult<Vec<QuranHighlight>, String> {
    *LOADING_HIGHLIGHTS.write() = true;
    match nip84::fetch_user_highlights(pubkey).await {
        Ok(all_highlights) => {
            let highlights = nip84::filter_quran_highlights(all_highlights);
            *USER_HIGHLIGHTS.write() = highlights.clone();
            *LOADING_HIGHLIGHTS.write() = false;
            Ok(highlights)
        }
        Err(e) => {
            *LOADING_HIGHLIGHTS.write() = false;
            Err(e)
        }
    }
}

pub async fn fetch_surah_highlights(
    surah: u32,
) -> StdResult<Vec<QuranHighlight>, String> {
    let surah_i = nip84::quran_surah_i_tag(surah);
    let faith_url = get_nostr_blue_quran_faith_url(surah, None);
    let legacy_surah_url = format!("https://nostr.blue/quran/{surah}");
    *LATEST_REQUESTED_HIGHLIGHT_SURAH.write() = surah;
    CURRENT_SURAH_HIGHLIGHTS.write().clear();
    match nip84::fetch_highlights_by_external_ids_and_urls(
        &[surah_i],
        &[faith_url, legacy_surah_url],
        150,
    )
    .await
    {
        Ok(highlights) => {
            if *LATEST_REQUESTED_HIGHLIGHT_SURAH.read() == surah {
                *CURRENT_SURAH_HIGHLIGHTS.write() = highlights.clone();
            }
            Ok(highlights)
        }
        Err(e) => Err(format!("Failed to fetch surah highlights: {}", e)),
    }
}

fn extract_ayah_from_reference(reference: &str) -> Option<u32> {
    if let Some((_, after_colon)) = reference.split_once(':') {
        let first = after_colon
            .split(['-', ',', ' ', '('])
            .next()
            .unwrap_or("")
            .trim();
        if let Ok(v) = first.parse() {
            return Some(v);
        }
    }
    let parts: Vec<&str> = reference.split_whitespace().collect();
    if parts.len() >= 2 {
        parts[1].parse().ok()
    } else {
        None
    }
}

fn highlight_covers_ayah(highlight: &QuranHighlight, surah: u32, ayah_in_surah: u32) -> bool {
    if let Some(ScriptureHighlightRef::Quran {
        surah: hs,
        ref ayahs,
        ..
    }) = highlight.scripture_ref
    {
        return hs == surah && ayahs.contains(&ayah_in_surah);
    }
    highlight
        .context
        .as_deref()
        .and_then(extract_ayah_from_reference)
        .map(|a| a == ayah_in_surah)
        .unwrap_or(false)
}

/// Check if an ayah is highlighted by the current user (public NIP-84 or private
/// encrypted highlight) and return its ribbon color + whether it's private.
pub fn get_user_ayah_highlight_style(
    surah: u32,
    ayah_in_surah: u32,
    global_ayah: u32,
) -> Option<(HighlightColor, bool)> {
    let chapter_key = nip84::quran_surah_i_tag(surah);
    if let Some(priv_h) =
        crate::stores::faith_store::private_highlight_for_verse(&chapter_key, ayah_in_surah)
    {
        return Some((priv_h.color, true));
    }
    let legacy_url = get_nostr_blue_quran_url(surah, global_ayah);
    let legacy_in_surah = get_nostr_blue_quran_url(surah, ayah_in_surah);
    let user_highlights = USER_HIGHLIGHTS.read();
    user_highlights
        .iter()
        .find(|h| {
            highlight_covers_ayah(h, surah, ayah_in_surah)
                || h.source
                    .as_url()
                    .map(|u| u == legacy_url || u == legacy_in_surah)
                    .unwrap_or(false)
        })
        .map(|h| (h.color.unwrap_or(HighlightColor::Emerald), false))
}

pub fn is_ayah_highlighted(surah: u32, ayah: u32) -> bool {
    get_user_ayah_highlight_style(surah, ayah, ayah).is_some()
}

pub fn get_ayah_highlight_count(surah: u32, ayah_in_surah: u32) -> usize {
    let highlights = CURRENT_SURAH_HIGHLIGHTS.read();
    highlights
        .iter()
        .filter(|h| highlight_covers_ayah(h, surah, ayah_in_surah))
        .count()
}

pub fn get_user_highlight_for_ayah(surah: u32, ayah: u32) -> Option<QuranHighlight> {
    let quran_url = get_nostr_blue_quran_url(surah, ayah);
    let user_highlights = USER_HIGHLIGHTS.read();
    user_highlights
        .iter()
        .find(|h| {
            highlight_covers_ayah(h, surah, ayah)
                || h.source.as_url().map(|u| u == quran_url).unwrap_or(false)
        })
        .cloned()
}

pub fn get_highlights_for_ayah(surah: u32, ayah_in_surah: u32) -> Vec<QuranHighlight> {
    let highlights = CURRENT_SURAH_HIGHLIGHTS.read();
    highlights
        .iter()
        .filter(|h| highlight_covers_ayah(h, surah, ayah_in_surah))
        .cloned()
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
pub struct QuranSearchResult {
    pub surah: u32,
    pub surah_name: String,
    pub ayah: u32,
    pub ayah_in_surah: u32,
    pub text: String,
    pub edition: String,
}

pub fn search_cached_ayahs(query: &str, limit: usize) -> Vec<QuranSearchResult> {
    let query = query.trim();
    if query.chars().count() < 3 {
        return Vec::new();
    }
    let query_lower = query.to_lowercase();
    let cache = SURAH_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let mut results = Vec::new();
    for (key, cached) in cache.iter() {
        let surah_num = cached.arabic.number;
        let surah_name = cached.arabic.english_name.clone();
        let edition = key.split(':').nth(1).unwrap_or("").to_string();
        let data = cached.translation.as_ref().unwrap_or(&cached.arabic);
        for ayah in &data.ayahs {
            if ayah.text.to_lowercase().contains(&query_lower) {
                results.push(QuranSearchResult {
                    surah: surah_num,
                    surah_name: surah_name.clone(),
                    ayah: ayah.number,
                    ayah_in_surah: ayah.number_in_surah,
                    text: ayah.text.clone(),
                    edition: edition.clone(),
                });
                if results.len() >= limit {
                    return results;
                }
            }
        }
    }
    results
}

/// Search across offline-downloaded Quran editions FIRST, then cached surahs.
pub async fn search_all_ayahs(
    query: &str,
    preferred_edition: Option<&str>,
    limit: usize,
) -> Vec<QuranSearchResult> {
    let mut results = Vec::new();
    let mut seen: HashSet<(u32, u32, String)> = HashSet::new();

    if let Ok(store) = QuranOffline::open().await {
        for hit in store
            .search_downloaded(query, preferred_edition, limit)
            .await
        {
            let key = (hit.surah, hit.ayah_in_surah, hit.edition.clone());
            if seen.insert(key) {
                results.push(QuranSearchResult {
                    surah: hit.surah,
                    surah_name: hit.surah_name,
                    ayah: hit.ayah,
                    ayah_in_surah: hit.ayah_in_surah,
                    text: hit.text,
                    edition: hit.edition,
                });
            }
        }
    }

    if results.len() < limit {
        for hit in search_cached_ayahs(query, limit) {
            let key = (hit.surah, hit.ayah_in_surah, hit.edition.clone());
            if seen.insert(key) {
                results.push(hit);
                if results.len() >= limit {
                    break;
                }
            }
        }
    }

    results
}

pub fn get_surah_ref(number: u32) -> Option<SurahRef> {
    SURAH_LIST
        .read()
        .iter()
        .find(|s| s.number == number)
        .cloned()
}

pub fn toggle_favorite(id: &str) {
    let mut favs = FAVORITE_EDITIONS.write();
    if let Some(pos) = favs.iter().position(|f| f == id) {
        favs.remove(pos);
    } else {
        favs.push(id.to_string());
    }
    let _ = crate::platform::storage::set("nostr_blue_quran_favorite_editions", &*favs);
}

pub fn is_favorite(id: &str) -> bool {
    FAVORITE_EDITIONS.read().contains(&id.to_string())
}

pub fn is_offline_available(id: &str) -> bool {
    DOWNLOADED_EDITIONS.read().contains(&id.to_string())
}

pub async fn download_edition(id: &str) -> StdResult<(), String> {
    *DOWNLOAD_IN_PROGRESS.write() = Some(id.to_string());
    let result = async {
        let complete = crate::services::quran_api::fetch_complete_quran(id).await?;
        QuranOffline::open()
            .await?
            .save_edition(id, &complete)
            .await?;
        Ok(())
    }
    .await;
    if result.is_ok() {
        let mut downloaded = DOWNLOADED_EDITIONS.write();
        if !downloaded.contains(&id.to_string()) {
            downloaded.push(id.to_string());
        }
    }
    *DOWNLOAD_IN_PROGRESS.write() = None;
    result
}

pub async fn remove_offline_edition(id: &str) -> StdResult<(), String> {
    QuranOffline::open()
        .await?
        .remove_edition(id)
        .await?;
    DOWNLOADED_EDITIONS.write().retain(|d| d != id);
    Ok(())
}

pub fn split_surahs_by_revelation(surahs: &[SurahRef]) -> (Vec<SurahRef>, Vec<SurahRef>) {
    let meccan: Vec<SurahRef> = surahs
        .iter()
        .filter(|s| s.revelation_type == "Meccan")
        .cloned()
        .collect();
    let medinan: Vec<SurahRef> = surahs
        .iter()
        .filter(|s| s.revelation_type == "Medinan")
        .cloned()
        .collect();
    (meccan, medinan)
}

pub fn get_juz_surahs(juz: u32) -> Vec<(u32, u32, u32)> {
    let juz_starts: Vec<(u32, u32)> = vec![
        (1, 1), (2, 142), (2, 253), (3, 93), (4, 24), (4, 148),
        (5, 82), (6, 111), (7, 88), (8, 41), (9, 93), (11, 6),
        (12, 53), (15, 1), (17, 1), (18, 75), (21, 1), (23, 1),
        (25, 21), (27, 56), (29, 26), (33, 31), (36, 28), (39, 32),
        (41, 47), (46, 1), (51, 31), (58, 1), (67, 1), (78, 1),
    ];
    let idx = (juz as usize).saturating_sub(1);
    if idx >= juz_starts.len() {
        return Vec::new();
    }
    let (start_surah, _start_ayah) = juz_starts[idx];
    let end_surah = if idx + 1 < juz_starts.len() {
        juz_starts[idx + 1].0
    } else {
        114
    };
    let mut result = Vec::new();
    let surahs = SURAH_LIST.read();
    for s in surahs.iter() {
        if s.number >= start_surah && s.number <= end_surah {
            result.push((s.number, s.number_of_ayahs, s.number_of_ayahs));
        }
    }
    result
}

pub fn clear_store() {
    SURAH_CACHE.lock().unwrap_or_else(|e| e.into_inner()).clear();
    *USER_HIGHLIGHTS.write() = Vec::new();
    *CURRENT_SURAH_HIGHLIGHTS.write() = Vec::new();
    *LAST_POSITION.write() = None;
    *RECENT_POSITIONS.write() = Vec::new();
    *SURAH_LIST.write() = Vec::new();
    *ALL_EDITIONS.write() = Vec::new();
    *TRANSLATION_EDITIONS.write() = Vec::new();
    *AUDIO_EDITIONS.write() = Vec::new();
    *GROUPED_EDITIONS.write() = BTreeMap::new();
    *DOWNLOADED_EDITIONS.write() = Vec::new();
    *DOWNLOAD_IN_PROGRESS.write() = None;
    *CURRENT_TRANSLATION.write() = DEFAULT_TRANSLATION_EDITION.to_string();
    *LOADING_EDITIONS.write() = false;
    *LOADING_SURAH.write() = false;
    *LOADING_HIGHLIGHTS.write() = false;
    *LATEST_REQUESTED_SURAH.write() = String::new();
    *LATEST_REQUESTED_HIGHLIGHT_SURAH.write() = 0;
    *QURAN_STORE_INITIALIZED.write() = false;
}
