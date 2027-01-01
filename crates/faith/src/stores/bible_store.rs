//! Bible Store
//! Handles Bible reading state, chapter caching, and NIP-84 highlights (Kind 9802)
//!
//! Uses HelloAO Bible API for content and Nostr for social highlighting features.
//! Highlight logic is delegated to the centralized nip84 module.
pub use crate::services::bible_api::{
    fetch_books, fetch_chapter, fetch_chapter_plain_text_preferred, fetch_complete_translation,
    fetch_complete_translation_for_search_or_low_ram, fetch_translations,
    get_chapter_api_url, group_by_language, sort_translations_by_priority, verse_to_plain_text,
    Book, ChapterContent, ChapterResponse, Translation, VerseContent,
    RECOMMENDED_TRANSLATIONS,
};
use crate::services::scripture_offline::{BibleCatalogCache, BibleOffline};
pub use crate::utils::nip84::Highlight as BibleHighlight;
use crate::utils::nip84::{
    self, Highlight, HighlightColor, HighlightSource, RichHighlightParams, ScriptureHighlightRef,
};
use dioxus::prelude::*;
use lru::LruCache;
use nostr_sdk::prelude::*;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
type StdResult<T, E> = std::result::Result<T, E>;
/// Cache sizes
const CHAPTER_CACHE_SIZE: usize = 100;
/// Default translation
pub const DEFAULT_TRANSLATION: &str = "BSB";
/// Cached chapter with highlight data
#[derive(Clone, Debug)]
pub struct CachedChapter {
    pub response: ChapterResponse,
    pub api_url: String,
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
pub type GroupedTranslations = std::sync::Arc<Vec<(String, Vec<Translation>)>>;
/// Translations grouped by language (sorted `(language, translations)` slice behind `Arc`)
pub static GROUPED_TRANSLATIONS: GlobalSignal<GroupedTranslations> =
    GlobalSignal::new(|| std::sync::Arc::new(Vec::new()));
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
/// Store initialization flag
pub static BIBLE_STORE_INITIALIZED: GlobalSignal<bool> = GlobalSignal::new(|| false);
/// Favorite translation IDs (loaded per-account on `initialize()`, cleared on logout — `D9`).
pub static FAVORITE_TRANSLATIONS: GlobalSignal<Vec<String>> = Signal::global(Vec::new);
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
const FAVORITES_STORAGE_KEY_PREFIX: &str = "nostr_blue_bible_favorite_translations";
const LAST_POSITION_STORAGE_KEY_PREFIX: &str = "nostr_blue_bible_last_position";
const RECENT_POSITIONS_STORAGE_KEY_PREFIX: &str = "nostr_blue_bible_recent_positions_v1";
/// Legacy `platform::storage` key from earlier builds that wrote the 1–1.5 MB
/// translation catalog into `localStorage` / `settings.json`. Deleted on init so
/// existing users reclaim quota; the catalog now lives in [`BibleCatalogCache`]
/// (IndexedDB on Web, dedicated `bible_catalog.db` SQLite on Native).
const LEGACY_BIBLE_CATALOG_CACHE_KEY: &str = "nostr_blue_bible_catalog_v1";

static BIBLE_CATALOG_REFRESH_IN_FLIGHT: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

fn apply_translations_catalog(translations: Vec<Translation>) {
    let favorites = FAVORITE_TRANSLATIONS.peek().clone();
    let sorted = sort_translations_by_priority(translations.clone(), &favorites);
    let grouped: Vec<(String, Vec<Translation>)> =
        group_by_language(&sorted).into_iter().collect();
    *ALL_TRANSLATIONS.write() = sorted;
    *GROUPED_TRANSLATIONS.write() = std::sync::Arc::new(grouped);
    *TRANSLATIONS.write() = translations;
}

fn merge_translations_dedup(
    primary: Vec<Translation>,
    secondary: Vec<Translation>,
) -> Vec<Translation> {
    let mut out = Vec::with_capacity(primary.len() + secondary.len());
    let mut seen: HashSet<String> = HashSet::new();
    for tr in primary.into_iter().chain(secondary) {
        if seen.insert(tr.id.clone()) {
            out.push(tr);
        }
    }
    out
}

fn refresh_catalog_in_background() {
    if BIBLE_CATALOG_REFRESH_IN_FLIGHT.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return;
    }
    crate::platform::spawn::spawn_forever_catch_unwind("bible_catalog_refresh", async move {
        if let Ok(remote) = fetch_translations().await
            && !remote.is_empty()
        {
            if let Ok(cache) = BibleCatalogCache::open().await {
                let _ = cache.save_translations(&remote).await;
            }
            if dioxus::core::Runtime::try_current().is_some() {
                let offline_tr = match BibleOffline::open().await {
                    Ok(store) => store.load_offline_translations().await,
                    Err(_) => Vec::new(),
                };
                let merged = merge_translations_dedup(remote, offline_tr);
                apply_translations_catalog(merged);
            }
        }
        BIBLE_CATALOG_REFRESH_IN_FLIGHT.store(false, std::sync::atomic::Ordering::Release);
    });
}

fn scoped_bible_key(prefix: &str) -> String {
    let scope = crate::stores::auth_store::get_pubkey()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "guest".to_string());
    format!("{prefix}/{scope}")
}

/// Delete persisted per-account Bible favorites & reading positions on logout (`D9`).
pub fn delete_per_pubkey_storage(pubkey: &str) {
    let pk = pubkey.trim().to_ascii_lowercase();
    if pk.is_empty() {
        return;
    }
    for prefix in [
        FAVORITES_STORAGE_KEY_PREFIX,
        LAST_POSITION_STORAGE_KEY_PREFIX,
        RECENT_POSITIONS_STORAGE_KEY_PREFIX,
    ] {
        let _ = crate::platform::storage::delete(&format!("{prefix}/{pk}"));
    }
}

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
    let recent_key = scoped_bible_key(RECENT_POSITIONS_STORAGE_KEY_PREFIX);
    let last_key = scoped_bible_key(LAST_POSITION_STORAGE_KEY_PREFIX);
    let _ = crate::platform::storage::set(&recent_key, list);
    let head = list.first().map(|p| {
        (
            p.translation.clone(),
            p.book.clone(),
            p.book_name.clone(),
            p.chapter,
        )
    });
    if let Some(ref pos) = head {
        let _ = crate::platform::storage::set(&last_key, pos);
    } else {
        let _ = crate::platform::storage::delete(&last_key);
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
        && let Ok(saved) = crate::platform::storage::get::<Vec<BibleReadingPosition>>(
            &scoped_bible_key(RECENT_POSITIONS_STORAGE_KEY_PREFIX),
        )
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
    };
    CHAPTER_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(key, cached);
}
/// Get count of cached chapters without cloning
pub fn cached_chapter_count() -> usize {
    CHAPTER_CACHE.lock().unwrap_or_else(|e| e.into_inner()).len()
}
/// Initialize the Bible store offline-first:
/// 1. Hydrate downloaded offline translations/books + cached catalog immediately.
/// 2. Refresh the full online catalog non-blockingly in the background.
/// 3. Only block on the network during a cold first run with zero offline/cached data.
pub async fn initialize() -> StdResult<(), String> {
    if FAVORITE_TRANSLATIONS.peek().is_empty()
        && let Ok(favs) = crate::platform::storage::get::<Vec<String>>(
            &scoped_bible_key(FAVORITES_STORAGE_KEY_PREFIX),
        )
        && !favs.is_empty()
    {
        *FAVORITE_TRANSLATIONS.write() = favs;
    }
    if RECENT_POSITIONS.peek().is_empty()
        && let Ok(saved) = crate::platform::storage::get::<Vec<BibleReadingPosition>>(
            &scoped_bible_key(RECENT_POSITIONS_STORAGE_KEY_PREFIX),
        )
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
    if *BIBLE_STORE_INITIALIZED.peek() {
        return Ok(());
    }
    *LOADING_TRANSLATIONS.write() = true;

    // Step 1: Hydrate offline downloaded translations + cached catalog first.
    let offline_store = match BibleOffline::open().await {
        Ok(store) => Some(store),
        Err(e) => {
            log::warn!("The offline Bible is not available: {e}");
            None
        }
    };
    let downloaded_ids = match offline_store.as_ref() {
        Some(store) => store.downloaded().await.unwrap_or_default(),
        None => Vec::new(),
    };
    *DOWNLOADED_TRANSLATIONS.write() = downloaded_ids.clone();

    // Clean up legacy megabyte-sized catalog key from localStorage / settings.json.
    let _ = crate::platform::storage::delete(LEGACY_BIBLE_CATALOG_CACHE_KEY);

    let offline_translations = match offline_store.as_ref() {
        Some(store) if !downloaded_ids.is_empty() => store.load_offline_translations().await,
        _ => Vec::new(),
    };
    let cached_catalog = match BibleCatalogCache::open().await {
        Ok(cache) => cache.load_translations().await.unwrap_or_default(),
        Err(_) => Vec::new(),
    };
    let local_translations = merge_translations_dedup(offline_translations, cached_catalog);

    if !local_translations.is_empty() {
        apply_translations_catalog(local_translations);
        let desired = CURRENT_TRANSLATION.peek().clone();
        let target_translation = if downloaded_ids.iter().any(|id| id == &desired) {
            desired
        } else if let Some(first_offline) = downloaded_ids.first() {
            first_offline.clone()
        } else {
            desired
        };

        if let Some(store) = offline_store.as_ref()
            && let Some(offline_books) = store.load_books_offline(&target_translation).await
            && !offline_books.is_empty()
        {
            *CURRENT_BOOKS.write() = offline_books;
            *CURRENT_TRANSLATION.write() = target_translation;
            *LOADING_TRANSLATIONS.write() = false;
            *BIBLE_STORE_INITIALIZED.write() = true;
            refresh_catalog_in_background();
            return Ok(());
        }

        // Cached catalog exists, but the selected translation isn't downloaded offline yet:
        // try fetching its book list while still keeping catalog refresh non-blocking.
        let books_res = load_books(&target_translation).await;
        *LOADING_TRANSLATIONS.write() = false;
        if books_res.is_ok() {
            *BIBLE_STORE_INITIALIZED.write() = true;
            refresh_catalog_in_background();
            return Ok(());
        }
        return books_res.map(|_| ());
    }

    // Step 2: Cold first run with zero offline/cached data — fetch online inline.
    let result = async {
        let translations = fetch_translations().await?;
        if let Ok(cache) = BibleCatalogCache::open().await {
            let _ = cache.save_translations(&translations).await;
        }
        apply_translations_catalog(translations);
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
/// Load books for a translation (offline-first when downloaded).
pub async fn load_books(translation: &str) -> StdResult<Vec<Book>, String> {
    *LATEST_REQUESTED_TRANSLATION.write() = translation.to_string();
    *LOADING_BOOKS.write() = true;
    let is_downloaded = DOWNLOADED_TRANSLATIONS
        .peek()
        .iter()
        .any(|id| id == translation);
    if is_downloaded
        && let Ok(store) = BibleOffline::open().await
        && let Some(books) = store.load_books_offline(translation).await
        && !books.is_empty()
    {
        if *LATEST_REQUESTED_TRANSLATION.peek() == translation {
            *CURRENT_BOOKS.write() = books.clone();
            *CURRENT_TRANSLATION.write() = translation.to_string();
            *LOADING_BOOKS.write() = false;
        }
        return Ok(books);
    }
    match fetch_books(translation).await {
        Ok(books) => {
            if *LATEST_REQUESTED_TRANSLATION.peek() == translation {
                *CURRENT_BOOKS.write() = books.clone();
                *CURRENT_TRANSLATION.write() = translation.to_string();
                *LOADING_BOOKS.write() = false;
            }
            Ok(books)
        }
        Err(e) => {
            if *LATEST_REQUESTED_TRANSLATION.peek() == translation {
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
    match fetch_chapter(translation, book, chapter).await {
        Ok(response) => {
            cache_chapter(translation, book, chapter, response.clone());
            Ok(response)
        }
        Err(e) => Err(e),
    }
}

/// Load a chapter preferring the lighter `{chapter}.simple.json` endpoint for
/// plain-text consumers (Verse of the Day, parallel comparison, AI/search),
/// falling back gracefully to `{chapter}.json`. Reads from `CHAPTER_CACHE` or
/// offline storage when already available without overwriting rich cached chapters.
pub async fn load_chapter_plain_text(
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
            return Ok(data);
        }
    }
    fetch_chapter_plain_text_preferred(translation, book, chapter).await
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

/// Whether an async `fetch_user_highlights` result should still be written into
/// `USER_HIGHLIGHTS` after awaiting relay I/O.
pub(crate) fn should_apply_user_highlights(
    captured_gen: u64,
    current_gen: u64,
    active_pubkey: Option<&str>,
    target_pubkey_hex: &str,
) -> bool {
    captured_gen == current_gen
        && active_pubkey.is_some_and(|pk| pk.eq_ignore_ascii_case(target_pubkey_hex))
}

/// Fetch user's Bible highlights
/// Uses centralized nip84 module and filters for Bible-specific highlights.
pub async fn fetch_user_highlights(pubkey: &PublicKey) -> StdResult<Vec<BibleHighlight>, String> {
    let session_gen = crate::stores::auth_store::session_generation();
    let target_hex = pubkey.to_hex();
    let all_highlights = nip84::fetch_user_highlights(pubkey).await?;
    let highlights = nip84::filter_bible_highlights(all_highlights);
    let current_gen = crate::stores::auth_store::session_generation();
    let active_pk = crate::stores::auth_store::get_pubkey();
    if should_apply_user_highlights(session_gen, current_gen, active_pk.as_deref(), &target_hex) {
        *USER_HIGHLIGHTS.write() = highlights.clone();
    }
    log::info!("Fetched {} user Bible highlights", highlights.len());
    Ok(highlights)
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
            if *LATEST_REQUESTED_HIGHLIGHT_URL.peek() == req_key {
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
/// Upper bound on Bible verse numbers / range spans (Psalm 119 has 176 verses)
/// to prevent remote UI-thread freeze or OOM from crafted highlight ranges like `John 3:1-4294967295`.
const MAX_BIBLE_VERSE_NUMBER: u32 = 200;

/// Extract verse number(s) from a reference string like "John 3:16 (BSB)" or "John 3:16-18 (BSB)".
/// Returns (start_verse, end_verse) where start == end for single verses.
fn extract_verses_from_reference(reference: &str) -> Option<(u32, u32)> {
    let after_colon = reference.split(':').nth(1)?;
    let verse_part = after_colon.split([' ', '(']).next()?.trim();
    if let Some((start_str, end_str)) = verse_part.split_once('-') {
        let start: u32 = start_str.trim().parse().ok()?;
        let end: u32 = end_str.trim().parse().ok()?;
        if start >= 1
            && end >= start
            && end <= MAX_BIBLE_VERSE_NUMBER
            && end - start < MAX_BIBLE_VERSE_NUMBER
        {
            Some((start, end))
        } else {
            None
        }
    } else {
        let v: u32 = verse_part.parse().ok()?;
        if (1..=MAX_BIBLE_VERSE_NUMBER).contains(&v) {
            Some((v, v))
        } else {
            None
        }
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

/// Get highlight stats for the current chapter
pub fn get_chapter_highlight_stats() -> ChapterHighlightStats {
    let highlights = CURRENT_CHAPTER_HIGHLIGHTS.read();
    let mut stats = ChapterHighlightStats::default();
    for h in highlights.iter() {
        stats.total += 1;
        if let Some(ScriptureHighlightRef::Bible { ref verses, .. }) = h.scripture_ref
            && !verses.is_empty()
        {
            let mut seen_verses = std::collections::HashSet::new();
            for &verse in verses
                .iter()
                .filter(|&&v| (1..=MAX_BIBLE_VERSE_NUMBER).contains(&v))
                .take(MAX_BIBLE_VERSE_NUMBER as usize)
            {
                if seen_verses.insert(verse) {
                    *stats.verse_counts.entry(verse).or_insert(0) += 1;
                }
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
/// Toggle a translation as favorite (persisted per-account to local storage).
pub fn toggle_favorite(id: &str) {
    let mut favs = FAVORITE_TRANSLATIONS.write();
    if let Some(pos) = favs.iter().position(|f| f == id) {
        favs.remove(pos);
    } else {
        favs.push(id.to_string());
    }
    let _ = crate::platform::storage::set(
        &scoped_bible_key(FAVORITES_STORAGE_KEY_PREFIX),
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
/// Download a translation for offline use (prefers `complete.simple.json` on
/// WASM & mobile low-RAM targets with automatic fallback to `complete.json`).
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
    #[cfg(any(target_arch = "wasm32", feature = "mobile_platform"))]
    let complete = fetch_complete_translation_for_search_or_low_ram(id).await?;
    #[cfg(not(any(target_arch = "wasm32", feature = "mobile_platform")))]
    let complete = fetch_complete_translation(id).await?;
    BibleOffline::open()
        .await?
        .save_translation(id, &complete)
        .await?;
    Ok(())
}

/// Download a translation explicitly preferring `complete.simple.json` (with
/// automatic fallback to `complete.json`) for fast, low-RAM full-Bible search.
pub async fn download_translation_for_search(id: &str) -> StdResult<(), String> {
    *DOWNLOAD_IN_PROGRESS.write() = Some(id.to_string());
    let result = async {
        let complete = fetch_complete_translation_for_search_or_low_ram(id).await?;
        BibleOffline::open()
            .await?
            .save_translation(id, &complete)
            .await?;
        Ok(())
    }
    .await;
    if result.is_ok() {
        let mut downloaded = DOWNLOADED_TRANSLATIONS.write();
        if !downloaded.contains(&id.to_string()) {
            downloaded.push(id.to_string());
        }
    }
    *DOWNLOAD_IN_PROGRESS.write() = None;
    result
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
    *GROUPED_TRANSLATIONS.write() = std::sync::Arc::new(Vec::new());
    *FAVORITE_TRANSLATIONS.write() = Vec::new();
    *DOWNLOADED_TRANSLATIONS.write() = Vec::new();
    *DOWNLOAD_IN_PROGRESS.write() = None;
    *CURRENT_TRANSLATION.write() = DEFAULT_TRANSLATION.to_string();
    *LOADING_TRANSLATIONS.write() = false;
    *LOADING_BOOKS.write() = false;
    *LATEST_REQUESTED_TRANSLATION.write() = String::new();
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

    #[test]
    fn extract_verses_from_reference_bounds_malicious_ranges() {
        assert_eq!(extract_verses_from_reference("John 3:16 (BSB)"), Some((16, 16)));
        assert_eq!(extract_verses_from_reference("John 3:16-18 (BSB)"), Some((16, 18)));
        assert_eq!(extract_verses_from_reference("Psalm 119:1-176"), Some((1, 176)));
        assert_eq!(extract_verses_from_reference("Psalm 119:1-200"), Some((1, 200)));
        // Reject zero, inverted, and DoS ranges
        assert_eq!(extract_verses_from_reference("John 3:0"), None);
        assert_eq!(extract_verses_from_reference("John 3:0-10"), None);
        assert_eq!(extract_verses_from_reference("John 3:18-16"), None);
        assert_eq!(extract_verses_from_reference("John 3:1-201"), None);
        assert_eq!(extract_verses_from_reference("John 3:1-4294967295"), None);
        assert_eq!(extract_verses_from_reference("John 3:999999"), None);
    }

    #[test]
    fn user_highlights_guard_rejects_stale_session_and_account_mismatch() {
        let alice = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let bob = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        assert!(should_apply_user_highlights(5, 5, Some(alice), alice));
        assert!(should_apply_user_highlights(
            5,
            5,
            Some(&alice.to_ascii_uppercase()),
            alice
        ));
        assert!(!should_apply_user_highlights(5, 6, Some(alice), alice));
        assert!(!should_apply_user_highlights(5, 5, None, alice));
        assert!(!should_apply_user_highlights(5, 5, Some(bob), alice));
    }
}
