//! Bible Store
//! Handles Bible reading state, chapter caching, and NIP-84 highlights (Kind 9802)
//!
//! Uses HelloAO Bible API for content and Nostr for social highlighting features.
//! Highlight logic is delegated to the centralized nip84 module.
#![allow(dead_code)]
pub use crate::services::bible_api::{
    fetch_books, fetch_chapter, fetch_complete_translation, fetch_translations,
    get_chapter_api_url, group_by_language, sort_translations_by_priority, verse_to_plain_text,
    Book, ChapterContent, ChapterResponse, Translation, VerseContent,
    RECOMMENDED_TRANSLATIONS,
};
use crate::services::scripture_offline::BibleOffline;
pub use crate::utils::nip84::Highlight as BibleHighlight;
use crate::utils::nip84::{
    self, Highlight, HighlightColor, HighlightSource, RichHighlightParams, ScriptureHighlightRef,
};
use dioxus::prelude::*;
use lru::LruCache;
use nostr_sdk::prelude::*;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::num::NonZeroUsize;
type StdResult<T, E> = std::result::Result<T, E>;
/// Re-export KIND_HIGHLIGHT from nip84 for backwards compatibility
pub const KIND_HIGHLIGHT: u16 = nip84::KIND_HIGHLIGHT;
/// Cache sizes
const CHAPTER_CACHE_SIZE: usize = 100;
/// Default translation
pub const DEFAULT_TRANSLATION: &str = "BSB";
/// Cached chapter with highlight data
#[derive(Clone, Debug)]
pub struct CachedChapter {
    pub response: ChapterResponse,
    pub api_url: String,
    pub fetched_at: u64,
}
/// Highlight counts per verse for a chapter
#[derive(Clone, Debug, Default)]
pub struct ChapterHighlightStats {
    /// Map of verse number -> highlight count
    pub verse_counts: HashMap<u32, usize>,
    /// Total highlights for the chapter
    pub total: usize,
}
/// All available translations
pub static TRANSLATIONS: GlobalSignal<Vec<Translation>> = GlobalSignal::new(Vec::new);
/// All translations sorted by priority (favorites, recommended, alphabetical)
pub static ALL_TRANSLATIONS: GlobalSignal<Vec<Translation>> = GlobalSignal::new(Vec::new);
/// Translations grouped by language
pub static GROUPED_TRANSLATIONS: GlobalSignal<BTreeMap<String, Vec<Translation>>> =
    GlobalSignal::new(BTreeMap::new);
/// Currently selected translation
pub static CURRENT_TRANSLATION: GlobalSignal<String> =
    GlobalSignal::new(|| DEFAULT_TRANSLATION.to_string());
/// Books for current translation
pub static CURRENT_BOOKS: GlobalSignal<Vec<Book>> = GlobalSignal::new(Vec::new);
/// Chapter cache (keyed by "translation:book:chapter")
pub static CHAPTER_CACHE: std::sync::LazyLock<std::sync::Mutex<LruCache<String, CachedChapter>>> =
    std::sync::LazyLock::new(|| {
        std::sync::Mutex::new(LruCache::new(NonZeroUsize::new(CHAPTER_CACHE_SIZE).unwrap()))
    });
/// User's own highlights
pub static USER_HIGHLIGHTS: GlobalSignal<Vec<BibleHighlight>> = GlobalSignal::new(Vec::new);
/// Highlights for current chapter (from all users)
pub static CURRENT_CHAPTER_HIGHLIGHTS: GlobalSignal<Vec<BibleHighlight>> =
    GlobalSignal::new(Vec::new);
/// Loading states
pub static LOADING_TRANSLATIONS: GlobalSignal<bool> = GlobalSignal::new(|| false);
pub static LOADING_BOOKS: GlobalSignal<bool> = GlobalSignal::new(|| false);
pub static LOADING_CHAPTER: GlobalSignal<bool> = GlobalSignal::new(|| false);
pub static LOADING_HIGHLIGHTS: GlobalSignal<bool> = GlobalSignal::new(|| false);
/// Store initialization flag
pub static BIBLE_STORE_INITIALIZED: GlobalSignal<bool> = GlobalSignal::new(|| false);
/// Favorite translation IDs (persisted to local storage)
pub static FAVORITE_TRANSLATIONS: GlobalSignal<Vec<String>> = Signal::global(|| {
    crate::platform::storage::get::<Vec<String>>("nostr_blue_bible_favorite_translations")
        .unwrap_or_default()
});
/// Downloaded translation IDs (available offline)
pub static DOWNLOADED_TRANSLATIONS: GlobalSignal<Vec<String>> = GlobalSignal::new(Vec::new);
/// Currently downloading translation ID
pub static DOWNLOAD_IN_PROGRESS: GlobalSignal<Option<String>> = GlobalSignal::new(|| None);
/// A saved reading trail entry for the "Continue Reading" list.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BibleReadingPosition {
    pub translation: String,
    pub book: String,
    pub book_name: String,
    pub chapter: u32,
    #[serde(default)]
    pub updated_at: u64,
}

const MAX_RECENT_POSITIONS: usize = 4;
const LAST_POSITION_STORAGE_KEY: &str = "nostr_blue_bible_last_position";
const RECENT_POSITIONS_STORAGE_KEY: &str = "nostr_blue_bible_recent_positions_v1";

/// Most recent reading position (kept in sync with the head of `RECENT_POSITIONS`).
/// Tuple: (translation, book_id, book_common_name, chapter)
pub static LAST_POSITION: GlobalSignal<Option<(String, String, String, u32)>> =
    GlobalSignal::new(|| None);
/// Recent distinct reading trails (deduplicated per translation + book, newest first).
pub static RECENT_POSITIONS: GlobalSignal<Vec<BibleReadingPosition>> = GlobalSignal::new(Vec::new);

fn upsert_recent_position(
    list: &mut Vec<BibleReadingPosition>,
    entry: BibleReadingPosition,
) {
    list.retain(|item| {
        !(item.translation.eq_ignore_ascii_case(&entry.translation)
            && item.book.eq_ignore_ascii_case(&entry.book))
    });
    list.insert(0, entry);
    list.truncate(MAX_RECENT_POSITIONS);
}

fn persist_reading_positions(list: &[BibleReadingPosition]) {
    let _ = crate::platform::storage::set(RECENT_POSITIONS_STORAGE_KEY, list);
    let head = list.first().map(|p| {
        (
            p.translation.clone(),
            p.book.clone(),
            p.book_name.clone(),
            p.chapter,
        )
    });
    if let Some(ref pos) = head {
        let _ = crate::platform::storage::set(LAST_POSITION_STORAGE_KEY, pos);
    } else {
        let _ = crate::platform::storage::delete(LAST_POSITION_STORAGE_KEY);
    }
    *LAST_POSITION.write() = head;
}

/// Record that the user actively read a Bible chapter (called ONLY by the
/// chapter reader route — never by Verse of the Day or comparison previews).
pub fn record_reading_position(translation: &str, book: &str, book_name: &str, chapter: u32) {
    let entry = BibleReadingPosition {
        translation: translation.to_string(),
        book: book.to_string(),
        book_name: book_name.to_string(),
        chapter,
        updated_at: crate::platform::timestamp::now_secs(),
    };
    let mut list = RECENT_POSITIONS.peek().clone();
    if list.is_empty()
        && let Ok(saved) =
            crate::platform::storage::get::<Vec<BibleReadingPosition>>(RECENT_POSITIONS_STORAGE_KEY)
    {
        list = saved;
    }
    upsert_recent_position(&mut list, entry);
    persist_reading_positions(&list);
    *RECENT_POSITIONS.write() = list;
}

/// Dismiss a single reading trail from "Continue Reading".
pub fn remove_reading_position(translation: &str, book: &str) {
    let mut list = RECENT_POSITIONS.peek().clone();
    list.retain(|item| {
        !(item.translation.eq_ignore_ascii_case(translation)
            && item.book.eq_ignore_ascii_case(book))
    });
    persist_reading_positions(&list);
    *RECENT_POSITIONS.write() = list;
}
/// Latest requested translation for race guard (prevents stale data on fast navigation)
static LATEST_REQUESTED_TRANSLATION: GlobalSignal<String> = GlobalSignal::new(String::new);
/// Latest requested chapter key for race guard (prevents stale data on fast navigation)
static LATEST_REQUESTED_CHAPTER: GlobalSignal<String> = GlobalSignal::new(String::new);
/// Latest requested highlight URL for race guard (prevents stale data on fast navigation)
static LATEST_REQUESTED_HIGHLIGHT_URL: GlobalSignal<String> = GlobalSignal::new(String::new);
/// Generate cache key for a chapter
fn chapter_cache_key(translation: &str, book: &str, chapter: u32) -> String {
    format!("{}:{}:{}", translation, book, chapter)
}
/// Get a chapter from cache.
pub fn get_cached_chapter(translation: &str, book: &str, chapter: u32) -> Option<CachedChapter> {
    let key = chapter_cache_key(translation, book, chapter);
    CHAPTER_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .cloned()
}
/// Cache a chapter
pub fn cache_chapter(translation: &str, book: &str, chapter: u32, response: ChapterResponse) {
    let key = chapter_cache_key(translation, book, chapter);
    let api_url = get_chapter_api_url(translation, book, chapter);
    let cached = CachedChapter {
        response,
        api_url,
        fetched_at: crate::platform::timestamp::now_secs(),
    };
    CHAPTER_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(key, cached);
}
/// Get all cached chapters (for search)
pub fn get_all_cached_chapters() -> Vec<CachedChapter> {
    CHAPTER_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(|(_, c)| c.clone())
        .collect()
}
/// Get count of cached chapters without cloning
pub fn cached_chapter_count() -> usize {
    CHAPTER_CACHE.lock().unwrap_or_else(|e| e.into_inner()).len()
}
/// Clear chapter cache
pub fn clear_chapter_cache() {
    CHAPTER_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}
/// Initialize the Bible store - fetch translations and default books
/// Only marks as initialized after ALL setup completes successfully
pub async fn initialize() -> StdResult<(), String> {
    if RECENT_POSITIONS.peek().is_empty()
        && let Ok(saved) =
            crate::platform::storage::get::<Vec<BibleReadingPosition>>(RECENT_POSITIONS_STORAGE_KEY)
        && !saved.is_empty()
    {
        if let Some(first) = saved.first() {
            *LAST_POSITION.write() = Some((
                first.translation.clone(),
                first.book.clone(),
                first.book_name.clone(),
                first.chapter,
            ));
        }
        *RECENT_POSITIONS.write() = saved;
    }
    if *BIBLE_STORE_INITIALIZED.read() {
        return Ok(());
    }
    *LOADING_TRANSLATIONS.write() = true;
    let result = async {
        let translations = fetch_translations().await?;
        let favorites = FAVORITE_TRANSLATIONS.read().clone();
        let sorted = sort_translations_by_priority(translations.clone(), &favorites);
        let grouped = group_by_language(&sorted);
        *ALL_TRANSLATIONS.write() = sorted;
        *GROUPED_TRANSLATIONS.write() = grouped;
        *TRANSLATIONS.write() = translations;
        // A store that cannot be opened is logged and reads as empty: it
        // must not keep the reader from starting.
        *DOWNLOADED_TRANSLATIONS.write() = match BibleOffline::open().await {
            Ok(store) => store.downloaded().await.unwrap_or_default(),
            Err(e) => {
                log::warn!("The offline Bible is not available: {e}");
                Vec::new()
            }
        };
        load_books(DEFAULT_TRANSLATION).await?;
        Ok(())
    }
    .await;
    *LOADING_TRANSLATIONS.write() = false;
    if result.is_ok() {
        *BIBLE_STORE_INITIALIZED.write() = true;
    }
    result
}
/// Load books for a translation
pub async fn load_books(translation: &str) -> StdResult<Vec<Book>, String> {
    *LATEST_REQUESTED_TRANSLATION.write() = translation.to_string();
    *LOADING_BOOKS.write() = true;
    match fetch_books(translation).await {
        Ok(books) => {
            if *LATEST_REQUESTED_TRANSLATION.read() == translation {
                *CURRENT_BOOKS.write() = books.clone();
                *CURRENT_TRANSLATION.write() = translation.to_string();
                *LOADING_BOOKS.write() = false;
            }
            Ok(books)
        }
        Err(e) => {
            if *LATEST_REQUESTED_TRANSLATION.read() == translation {
                *LOADING_BOOKS.write() = false;
            }
            Err(e)
        }
    }
}
/// Load a chapter (with caching and offline support).
/// Does NOT mutate reading history — callers displaying a chapter to the user
/// explicitly invoke [`record_reading_position`].
pub async fn load_chapter(
    translation: &str,
    book: &str,
    chapter: u32,
) -> StdResult<ChapterResponse, String> {
    if let Some(cached) = get_cached_chapter(translation, book, chapter) {
        return Ok(cached.response);
    }
    if is_offline_available(translation) {
        let offline = match BibleOffline::open().await {
            Ok(store) => store.load_chapter(translation, book, chapter).await,
            Err(e) => {
                log::warn!("The offline Bible is not available: {e}");
                None
            }
        };
        if let Some(data) = offline {
            cache_chapter(translation, book, chapter, data.clone());
            return Ok(data);
        }
    }
    let chapter_key = chapter_cache_key(translation, book, chapter);
    *LATEST_REQUESTED_CHAPTER.write() = chapter_key.clone();
    *LOADING_CHAPTER.write() = true;
    match fetch_chapter(translation, book, chapter).await {
        Ok(response) => {
            cache_chapter(translation, book, chapter, response.clone());
            if *LATEST_REQUESTED_CHAPTER.read() == chapter_key {
                *LOADING_CHAPTER.write() = false;
            }
            Ok(response)
        }
        Err(e) => {
            if *LATEST_REQUESTED_CHAPTER.read() == chapter_key {
                *LOADING_CHAPTER.write() = false;
            }
            Err(e)
        }
    }
}
/// Create a rich public NIP-84 Bible highlight event with NIP-73 `i`/`k` tags,
/// NIP-32 ribbon color, mood/topic hashtags, and optional Home feed quote note.
#[allow(clippy::too_many_arguments)]
pub async fn create_rich_highlight(
    verse_text: &str,
    reference: &str,
    translation: &str,
    book: &str,
    chapter: u32,
    verses: &[u32],
    comment: Option<&str>,
    color: HighlightColor,
    extra_tags: Vec<String>,
    also_post_note: bool,
) -> StdResult<nostr::event::Event, String> {
    let first_verse = verses.iter().copied().min();
    let source_url = get_nostr_blue_bible_verse_url(translation, book, chapter, first_verse);
    let i_tags = nip84::build_bible_i_tags(book, chapter, verses);
    let mut hashtags = vec!["faith".to_string(), "bible".to_string()];
    for t in extra_tags {
        let norm = t.trim().trim_start_matches('#').to_ascii_lowercase();
        if !norm.is_empty() && !hashtags.contains(&norm) {
            hashtags.push(norm);
        }
    }
    let alt = format!("Bible highlight: {reference}");
    let event = nip84::create_rich_highlight(RichHighlightParams {
        content: verse_text,
        source: HighlightSource::Url(source_url),
        context: Some(reference),
        comment,
        hashtags: hashtags.clone(),
        external_ids: i_tags,
        external_kind: Some("bible"),
        color: Some(color),
        alt: Some(&alt),
    })
    .await?;
    log::info!("Bible highlight published: {}", event.id.to_hex());
    if also_post_note
        && let Err(e) = nip84::publish_highlight_quote_note(&event, comment, &hashtags).await
    {
        log::warn!("Failed to publish quote note for Bible highlight: {e}");
    }
    if let Some(parsed) = nip84::parse_highlight(&event) {
        USER_HIGHLIGHTS.write().insert(0, parsed.clone());
        CURRENT_CHAPTER_HIGHLIGHTS.write().insert(0, parsed);
    }
    Ok(event)
}

/// Create a highlight event for verse(s) (backwards-compatible wrapper).
pub async fn create_highlight(
    verse_text: &str,
    reference: &str,
    translation: &str,
    book: &str,
    chapter: u32,
    comment: Option<&str>,
) -> StdResult<EventId, String> {
    let verses = nip84::parse_verses_from_context(reference);
    let ev = create_rich_highlight(
        verse_text,
        reference,
        translation,
        book,
        chapter,
        &verses,
        comment,
        HighlightColor::Gold,
        Vec::new(),
        false,
    )
    .await?;
    Ok(ev.id)
}
/// Fetch user's Bible highlights
/// Uses centralized nip84 module and filters for Bible-specific highlights.
pub async fn fetch_user_highlights(pubkey: &PublicKey) -> StdResult<Vec<BibleHighlight>, String> {
    *LOADING_HIGHLIGHTS.write() = true;
    match nip84::fetch_user_highlights(pubkey).await {
        Ok(all_highlights) => {
            let highlights = nip84::filter_bible_highlights(all_highlights);
            *USER_HIGHLIGHTS.write() = highlights.clone();
            *LOADING_HIGHLIGHTS.write() = false;
            log::info!("Fetched {} user Bible highlights", highlights.len());
            Ok(highlights)
        }
        Err(e) => {
            *LOADING_HIGHLIGHTS.write() = false;
            Err(e)
        }
    }
}
/// Fetch all highlights for a specific chapter (from all users, across ALL
/// translations via NIP-73 `i` tag plus legacy `r` URL compatibility).
pub async fn fetch_chapter_highlights(
    translation: &str,
    book: &str,
    chapter: u32,
) -> StdResult<Vec<BibleHighlight>, String> {
    let chapter_i = nip84::bible_chapter_i_tag(book, chapter);
    let legacy_url = get_nostr_blue_bible_url(translation, book, chapter);
    let faith_url = get_nostr_blue_bible_verse_url(translation, book, chapter, None);
    let req_key = format!("{chapter_i}:{translation}");
    *LATEST_REQUESTED_HIGHLIGHT_URL.write() = req_key.clone();
    CURRENT_CHAPTER_HIGHLIGHTS.write().clear();
    match nip84::fetch_highlights_by_external_ids_and_urls(
        std::slice::from_ref(&chapter_i),
        &[legacy_url, faith_url],
        150,
    )
    .await
    {
        Ok(highlights) => {
            if *LATEST_REQUESTED_HIGHLIGHT_URL.read() == req_key {
                *CURRENT_CHAPTER_HIGHLIGHTS.write() = highlights.clone();
            }
            log::info!(
                "Fetched {} chapter highlights for {}",
                highlights.len(),
                chapter_i
            );
            Ok(highlights)
        }
        Err(e) => Err(format!("Failed to fetch chapter highlights: {}", e)),
    }
}
/// Extract verse number(s) from a reference string like "John 3:16 (BSB)" or "John 3:16-18 (BSB)".
/// Returns (start_verse, end_verse) where start == end for single verses.
fn extract_verses_from_reference(reference: &str) -> Option<(u32, u32)> {
    let after_colon = reference.split(':').nth(1)?;
    let verse_part = after_colon.split([' ', '(']).next()?.trim();
    if let Some((start, end)) = verse_part.split_once('-') {
        Some((start.trim().parse().ok()?, end.trim().parse().ok()?))
    } else {
        let v = verse_part.parse().ok()?;
        Some((v, v))
    }
}
/// Check if a reference matches a specific verse number.
/// Handles both single verses ("John 3:16") and ranges ("John 3:16-18").
fn verse_matches_reference(reference: &str, target_verse: u32) -> bool {
    if let Some((start, end)) = extract_verses_from_reference(reference) {
        target_verse >= start && target_verse <= end
    } else {
        false
    }
}
/// Helper to check if a highlight matches a Bible URL
fn highlight_matches_url(highlight: &Highlight, url: &str) -> bool {
    highlight.source.as_url().map(|u| u == url).unwrap_or(false)
}
/// Helper to get the reference string from a highlight (stored in context field)
fn get_highlight_reference(highlight: &Highlight) -> Option<&str> {
    highlight.context.as_deref()
}
fn highlight_matches_chapter(
    highlight: &Highlight,
    book: &str,
    chapter: u32,
    legacy_url: &str,
) -> bool {
    if let Some(ScriptureHighlightRef::Bible {
        book: ref hb,
        chapter: hc,
        ..
    }) = highlight.scripture_ref
    {
        return hb.eq_ignore_ascii_case(book) && hc == chapter;
    }
    highlight_matches_url(highlight, legacy_url)
}

fn highlight_covers_verse(highlight: &Highlight, verse: u32) -> bool {
    if let Some(ref sref) = highlight.scripture_ref
        && sref.contains_verse(verse)
    {
        return true;
    }
    get_highlight_reference(highlight)
        .map(|r| verse_matches_reference(r, verse))
        .unwrap_or(false)
}

/// Check if a verse is highlighted by the current user (either public NIP-84 or
/// private encrypted highlight) and return its ribbon color + whether it's private.
pub fn get_user_verse_highlight_style(
    translation: &str,
    book: &str,
    chapter: u32,
    verse: u32,
) -> Option<(HighlightColor, bool)> {
    let chapter_key = nip84::bible_chapter_i_tag(book, chapter);
    if let Some(priv_h) = crate::stores::faith_store::private_highlight_for_verse(&chapter_key, verse)
    {
        return Some((priv_h.color, true));
    }
    let bible_url = get_nostr_blue_bible_url(translation, book, chapter);
    let user_highlights = USER_HIGHLIGHTS.read();
    user_highlights
        .iter()
        .find(|h| {
            highlight_matches_chapter(h, book, chapter, &bible_url)
                && highlight_covers_verse(h, verse)
        })
        .map(|h| (h.color.unwrap_or(HighlightColor::Gold), false))
}

/// Check if a verse is highlighted by the current user (public or private)
pub fn is_verse_highlighted(translation: &str, book: &str, chapter: u32, verse: u32) -> bool {
    get_user_verse_highlight_style(translation, book, chapter, verse).is_some()
}
/// Get highlight count for a verse from all users
pub fn get_verse_highlight_count(verse: u32) -> usize {
    let highlights = CURRENT_CHAPTER_HIGHLIGHTS.read();
    highlights
        .iter()
        .filter(|h| highlight_covers_verse(h, verse))
        .count()
}
/// Get highlight stats for the current chapter
pub fn get_chapter_highlight_stats() -> ChapterHighlightStats {
    let highlights = CURRENT_CHAPTER_HIGHLIGHTS.read();
    let mut stats = ChapterHighlightStats::default();
    for h in highlights.iter() {
        stats.total += 1;
        if let Some(ScriptureHighlightRef::Bible { ref verses, .. }) = h.scripture_ref
            && !verses.is_empty()
        {
            for &verse in verses {
                *stats.verse_counts.entry(verse).or_insert(0) += 1;
            }
        } else if let Some(reference) = get_highlight_reference(h)
            && let Some((start, end)) = extract_verses_from_reference(reference)
        {
            for verse in start..=end {
                *stats.verse_counts.entry(verse).or_insert(0) += 1;
            }
        }
    }
    stats
}
/// Get user's highlight for a specific verse (if any)
pub fn get_user_highlight_for_verse(
    translation: &str,
    book: &str,
    chapter: u32,
    verse: u32,
) -> Option<BibleHighlight> {
    let bible_url = get_nostr_blue_bible_url(translation, book, chapter);
    let user_highlights = USER_HIGHLIGHTS.read();
    user_highlights
        .iter()
        .find(|h| {
            highlight_matches_chapter(h, book, chapter, &bible_url)
                && highlight_covers_verse(h, verse)
        })
        .cloned()
}
/// Get all public highlights for a specific verse (from all users)
pub fn get_highlights_for_verse(verse: u32) -> Vec<BibleHighlight> {
    let highlights = CURRENT_CHAPTER_HIGHLIGHTS.read();
    highlights
        .iter()
        .filter(|h| highlight_covers_verse(h, verse))
        .cloned()
        .collect()
}
/// Search result for Bible search
#[derive(Clone, Debug, PartialEq)]
pub struct BibleSearchResult {
    pub translation: String,
    pub book: String,
    pub book_name: String,
    pub chapter: u32,
    pub verse: u32,
    pub text: String,
    pub api_url: String,
}
/// Search cached chapters for verses containing query
pub fn search_cached_verses(query: &str, limit: usize) -> Vec<BibleSearchResult> {
    let query = query.trim();
    if query.chars().count() < 3 {
        return Vec::new();
    }
    let query_lower = query.to_lowercase();
    let cache = CHAPTER_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let mut results = Vec::new();
    for (key, cached) in cache.iter() {
        let parts: Vec<&str> = key.rsplitn(3, ':').collect();
        if parts.len() != 3 {
            continue;
        }
        let translation = parts[2];
        let book = parts[1];
        let chapter: u32 = match parts[0].parse() {
            Ok(c) => c,
            Err(_) => continue,
        };
        let book_name = &cached.response.book.common_name;
        for content in &cached.response.chapter.content {
            if let ChapterContent::Verse {
                number,
                content: verse_content,
            } = content
            {
                let text = verse_to_plain_text(verse_content);
                if text.to_lowercase().contains(&query_lower) {
                    results.push(BibleSearchResult {
                        translation: translation.to_string(),
                        book: book.to_string(),
                        book_name: book_name.clone(),
                        chapter,
                        verse: *number,
                        text,
                        api_url: cached.api_url.clone(),
                    });
                    if results.len() >= limit {
                        return results;
                    }
                }
            }
        }
    }
    results
}

/// Search across all offline-downloaded Bible translations FIRST, then merge
/// with in-memory cached chapters (deduped by translation/book/chapter/verse).
pub async fn search_all_verses(
    query: &str,
    preferred_translation: Option<&str>,
    limit: usize,
) -> Vec<BibleSearchResult> {
    let mut results = Vec::new();
    let mut seen: HashSet<(String, String, u32, u32)> = HashSet::new();

    if let Ok(store) = BibleOffline::open().await {
        for hit in store
            .search_downloaded(query, preferred_translation, limit)
            .await
        {
            let key = (
                hit.translation.clone(),
                hit.book.clone(),
                hit.chapter,
                hit.verse,
            );
            if seen.insert(key) {
                let api_url = get_chapter_api_url(&hit.translation, &hit.book, hit.chapter);
                results.push(BibleSearchResult {
                    translation: hit.translation,
                    book: hit.book,
                    book_name: hit.book_name,
                    chapter: hit.chapter,
                    verse: hit.verse,
                    text: hit.text,
                    api_url,
                });
            }
        }
    }

    if results.len() < limit {
        for hit in search_cached_verses(query, limit) {
            let key = (
                hit.translation.clone(),
                hit.book.clone(),
                hit.chapter,
                hit.verse,
            );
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
/// Get translation by ID
pub fn get_translation(id: &str) -> Option<Translation> {
    TRANSLATIONS.read().iter().find(|t| t.id == id).cloned()
}
/// Toggle a translation as favorite (persisted to local storage)
pub fn toggle_favorite(id: &str) {
    let mut favs = FAVORITE_TRANSLATIONS.write();
    if let Some(pos) = favs.iter().position(|f| f == id) {
        favs.remove(pos);
    } else {
        favs.push(id.to_string());
    }
    let _ = crate::platform::storage::set(
        "nostr_blue_bible_favorite_translations",
        &*favs,
    );
}
/// Check if a translation is favorited
pub fn is_favorite(id: &str) -> bool {
    FAVORITE_TRANSLATIONS.read().contains(&id.to_string())
}
/// Check if a translation is available offline
pub fn is_offline_available(id: &str) -> bool {
    DOWNLOADED_TRANSLATIONS.read().contains(&id.to_string())
}
/// Download a translation for offline use
pub async fn download_translation(id: &str) -> StdResult<(), String> {
    *DOWNLOAD_IN_PROGRESS.write() = Some(id.to_string());
    let result = download_translation_inner(id).await;
    if result.is_ok() {
        let mut downloaded = DOWNLOADED_TRANSLATIONS.write();
        if !downloaded.contains(&id.to_string()) {
            downloaded.push(id.to_string());
        }
    }
    *DOWNLOAD_IN_PROGRESS.write() = None;
    result
}
async fn download_translation_inner(id: &str) -> StdResult<(), String> {
    let complete = fetch_complete_translation(id).await?;
    BibleOffline::open()
        .await?
        .save_translation(id, &complete)
        .await?;
    Ok(())
}
/// Remove an offline translation
pub async fn remove_offline_translation(id: &str) -> StdResult<(), String> {
    BibleOffline::open()
        .await?
        .remove_translation(id)
        .await?;
    DOWNLOADED_TRANSLATIONS.write().retain(|d| d != id);
    Ok(())
}
/// Get book by ID for current translation
pub fn get_book(book_id: &str) -> Option<Book> {
    CURRENT_BOOKS
        .read()
        .iter()
        .find(|b| b.id == book_id)
        .cloned()
}
/// Split books into Old Testament, New Testament, and Apocrypha
pub struct TestamentBooks {
    pub old_testament: Vec<Book>,
    pub new_testament: Vec<Book>,
    pub apocrypha: Vec<Book>,
}

pub fn split_books_by_testament(books: &[Book]) -> TestamentBooks {
    let ot_books: Vec<&str> = vec![
        "GEN", "EXO", "LEV", "NUM", "DEU", "JOS", "JDG", "RUT", "1SA", "2SA", "1KI", "2KI", "1CH",
        "2CH", "EZR", "NEH", "EST", "JOB", "PSA", "PRO", "ECC", "SNG", "ISA", "JER", "LAM", "EZK",
        "DAN", "HOS", "JOL", "AMO", "OBA", "JON", "MIC", "NAM", "HAB", "ZEP", "HAG", "ZEC", "MAL",
    ];
    let old_testament: Vec<Book> = books
        .iter()
        .filter(|b| ot_books.contains(&b.id.as_str()))
        .cloned()
        .collect();
    let new_testament: Vec<Book> = books
        .iter()
        .filter(|b| !ot_books.contains(&b.id.as_str()) && b.is_apocryphal != Some(true))
        .cloned()
        .collect();
    let apocrypha: Vec<Book> = books
        .iter()
        .filter(|b| b.is_apocryphal == Some(true))
        .cloned()
        .collect();
    TestamentBooks {
        old_testament,
        new_testament,
        apocrypha,
    }
}
/// Format chapter navigation URL (relative path for internal routing)
pub fn format_bible_url(translation: &str, book: &str, chapter: u32) -> String {
    format!("/faith/bible/{}/{}/{}", translation, book, chapter)
}
/// Legacy canonical nostr.blue Bible URL (still queried alongside NIP-73 `i` tags
/// for backwards compatibility with previously published highlights).
pub fn get_nostr_blue_bible_url(translation: &str, book: &str, chapter: u32) -> String {
    format!(
        "https://nostr.blue/bible/{}/{}/{}",
        urlencoding::encode(translation),
        urlencoding::encode(book),
        chapter,
    )
}
/// Canonical `/faith/bible/...` URL with optional `?verse=N` deep link.
pub fn get_nostr_blue_bible_verse_url(
    translation: &str,
    book: &str,
    chapter: u32,
    verse: Option<u32>,
) -> String {
    let base = format!(
        "https://nostr.blue/faith/bible/{}/{}/{}",
        urlencoding::encode(translation),
        urlencoding::encode(book),
        chapter,
    );
    match verse {
        Some(v) => format!("{base}?verse={v}"),
        None => base,
    }
}
/// Clear all store state
pub fn clear_store() {
    CHAPTER_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    *USER_HIGHLIGHTS.write() = Vec::new();
    *CURRENT_CHAPTER_HIGHLIGHTS.write() = Vec::new();
    *CURRENT_BOOKS.write() = Vec::new();
    *LAST_POSITION.write() = None;
    *RECENT_POSITIONS.write() = Vec::new();
    *TRANSLATIONS.write() = Vec::new();
    *ALL_TRANSLATIONS.write() = Vec::new();
    *GROUPED_TRANSLATIONS.write() = BTreeMap::new();
    *DOWNLOADED_TRANSLATIONS.write() = Vec::new();
    *DOWNLOAD_IN_PROGRESS.write() = None;
    *CURRENT_TRANSLATION.write() = DEFAULT_TRANSLATION.to_string();
    *LOADING_TRANSLATIONS.write() = false;
    *LOADING_BOOKS.write() = false;
    *LOADING_CHAPTER.write() = false;
    *LOADING_HIGHLIGHTS.write() = false;
    *LATEST_REQUESTED_TRANSLATION.write() = String::new();
    *LATEST_REQUESTED_CHAPTER.write() = String::new();
    *LATEST_REQUESTED_HIGHLIGHT_URL.write() = String::new();
    *BIBLE_STORE_INITIALIZED.write() = false;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_positions_dedups_by_book_and_caps_at_four() {
        let mut list = Vec::new();
        for (idx, (book, name, ch)) in [
            ("JDG", "Judges", 3),
            ("ROM", "Romans", 8),
            ("JHN", "John", 1),
            ("GEN", "Genesis", 1),
            ("PSA", "Psalms", 23),
        ]
        .into_iter()
        .enumerate()
        {
            upsert_recent_position(
                &mut list,
                BibleReadingPosition {
                    translation: "BSB".to_string(),
                    book: book.to_string(),
                    book_name: name.to_string(),
                    chapter: ch,
                    updated_at: idx as u64 + 1,
                },
            );
        }
        assert_eq!(list.len(), 4);
        assert_eq!(list[0].book, "PSA");
        assert!(!list.iter().any(|p| p.book == "JDG"));

        // Advancing Romans from chapter 8 to chapter 9 moves it to top without duplicating.
        upsert_recent_position(
            &mut list,
            BibleReadingPosition {
                translation: "BSB".to_string(),
                book: "ROM".to_string(),
                book_name: "Romans".to_string(),
                chapter: 9,
                updated_at: 100,
            },
        );
        assert_eq!(list.len(), 4);
        assert_eq!(list[0].book, "ROM");
        assert_eq!(list[0].chapter, 9);
    }
}
