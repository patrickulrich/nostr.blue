//! Unified Faith Store
//!
//! Coordinates:
//! 1. **Private Encrypted Study Highlights & Notes**: stored locally per-account
//!    for instant access (and guest support) and backed up encrypted via NIP-44
//!    in a dedicated NIP-78 replaceable event (`kind: 30078`,
//!    `d = "nostr.blue/faith/private-highlights"`).
//! 2. **Extended Bible API datasets & LRU caches**: Verse of the Day & topical
//!    categories (cached 24h), dynamic 26 commentaries catalog, Berean Interlinear,
//!    STEPBible Strong's Lexicon, Theographic People/Places/Events, History Globe
//!    geo-places, and verse-level Audio Timings.
//! 3. **1-click promotion** of a private note to a public NIP-84 (`kind: 9802`)
//!    highlight (with optional Home feed quote note).

use nostrblue_protocol::CompactSortExt;
use crate::platform::{storage, timestamp};
use crate::services::bible_api::{
    self, AudioTimingsResponse, ChapterEntitiesResponse, Commentary, EntityDetail,
    InterlinearChapterResponse, LexiconEntry, VerseCategoryDetail, VerseCategorySummary,
    VerseOfTheDayDataset, VerseOfTheDayPick,
};
use crate::stores::{auth_store, nostr_client, relay};
use crate::utils::nip84::{self, HighlightColor, HighlightSource, RichHighlightParams};
use dioxus::prelude::*;
use lru::LruCache;
use nostr_sdk::prelude::{Filter, Kind};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

const PRIVATE_HIGHLIGHTS_SCHEMA_VERSION: u32 = 1;

const PRIVATE_HIGHLIGHTS_D_TAG: &str = "nostr.blue/faith/private-highlights";
const PRIVATE_HIGHLIGHTS_STORAGE_PREFIX: &str = "nostr_blue_faith_private_highlights";
const VOTD_CACHE_KEY: &str = "nostr_blue_faith_votd_dataset_v1";
const VOTD_CATEGORIES_CACHE_KEY: &str = "nostr_blue_faith_votd_categories_v1";
const VOTD_CACHE_TTL_SECS: u64 = 24 * 60 * 60;

/// A personal scripture highlight & study note stored privately (encrypted NIP-78).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrivateHighlight {
    pub id: String,
    /// `"bible"` or `"quran"`.
    pub tradition: String,
    /// Canonical NIP-73 chapter key, e.g. `"bible:JHN:3"` or `"quran:2"`.
    pub chapter_key: String,
    /// Selected 1-based verse or ayah numbers in ascending order.
    pub verses: Vec<u32>,
    /// Translation or edition identifier (e.g. `"BSB"`, `"en.asad"`).
    pub translation: String,
    /// USFM book ID for Bible (e.g. `"JHN"`) or surah number string for Quran.
    pub book_or_surah: String,
    /// Chapter number (Bible) or surah number (Quran).
    pub chapter_num: u32,
    /// Human-readable display reference (e.g. `"John 3:16 (BSB)"`).
    pub reference: String,
    /// Highlighted scripture passage text.
    pub content: String,
    /// Personal study note / reflection / prayer.
    #[serde(default)]
    pub note: Option<String>,
    /// Highlight ribbon color.
    #[serde(default)]
    pub color: HighlightColor,
    /// Optional personal tags (`hope`, `prayer`, `study`, etc.).
    #[serde(default)]
    pub tags: Vec<String>,
    pub created_at: u64,
    pub updated_at: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct PrivateHighlightsEnvelope {
    #[serde(default = "default_envelope_version")]
    version: u32,
    #[serde(default)]
    items: Vec<PrivateHighlight>,
    /// Tombstones (`id -> deleted_at_secs`) so deletions sync cleanly across devices.
    #[serde(default)]
    deleted: HashMap<String, u64>,
}

fn default_envelope_version() -> u32 {
    PRIVATE_HIGHLIGHTS_SCHEMA_VERSION
}

impl PrivateHighlightsEnvelope {
    fn is_read_only_future_schema(&self) -> bool {
        self.version > PRIVATE_HIGHLIGHTS_SCHEMA_VERSION
    }
}

static PRIVATE_HIGHLIGHTS_LOCK: LazyLock<tokio::sync::Mutex<()>> =
    LazyLock::new(|| tokio::sync::Mutex::new(()));
/// Session generation at which remote private highlights were verified-hydrated (0 = unhydrated).
static PRIVATE_HIGHLIGHTS_REMOTE_GEN: AtomicU64 = AtomicU64::new(0);
static PRIVATE_HIGHLIGHTS_VERSION: AtomicU32 = AtomicU32::new(PRIVATE_HIGHLIGHTS_SCHEMA_VERSION);
/// Storage key (`private_storage_key()`) currently hydrated into `PRIVATE_HIGHLIGHTS`.
/// Tracks the owning scope so Guest → Account or Account A → Account B transitions
/// always reload from the active owner's storage key instead of merging stale state.
static PRIVATE_HIGHLIGHTS_OWNER: LazyLock<Mutex<Option<String>>> =
    LazyLock::new(|| Mutex::new(None));

struct SyncingGuard;

impl SyncingGuard {
    fn acquire() -> Self {
        if dioxus::core::Runtime::try_current().is_some() {
            *PRIVATE_HIGHLIGHTS_SYNCING.write() = true;
        }
        Self
    }
}

impl Drop for SyncingGuard {
    fn drop(&mut self) {
        if dioxus::core::Runtime::try_current().is_some() {
            *PRIVATE_HIGHLIGHTS_SYNCING.write() = false;
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CachedVotd {
    fetched_at: u64,
    dataset: VerseOfTheDayDataset,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CachedVotdCategories {
    fetched_at: u64,
    categories: Vec<VerseCategorySummary>,
}

// ── Global reactive signals (all registered in `stores/account_reset.rs`) ──

/// Active user's private scripture highlights (decrypted in memory).
pub static PRIVATE_HIGHLIGHTS: GlobalSignal<Vec<PrivateHighlight>> = GlobalSignal::new(Vec::new);
/// Tombstone map for deleted private highlights (non-reactive sync metadata).
static PRIVATE_HIGHLIGHTS_DELETED: LazyLock<Mutex<HashMap<String, u64>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
/// Whether private highlights have been hydrated for the active session.
pub static PRIVATE_HIGHLIGHTS_LOADED: GlobalSignal<bool> = GlobalSignal::new(|| false);
/// Whether a private highlights sync is in flight.
pub static PRIVATE_HIGHLIGHTS_SYNCING: GlobalSignal<bool> = GlobalSignal::new(|| false);
/// Cached Verse of the Day dataset (750 passages + 14 holidays).
pub static VOTD_DATASET: GlobalSignal<Option<VerseOfTheDayDataset>> = GlobalSignal::new(|| None);
/// Cached Verse of the Day topical categories.
pub static VOTD_CATEGORIES: GlobalSignal<Vec<VerseCategorySummary>> = GlobalSignal::new(Vec::new);
/// Cached catalog of all 26 Bible commentaries.
pub static AVAILABLE_COMMENTARIES: GlobalSignal<Vec<Commentary>> = GlobalSignal::new(Vec::new);

// ── Non-reactive LRU study caches (zero unnecessary re-renders) ────────────

static INTERLINEAR_CACHE: LazyLock<Mutex<LruCache<String, InterlinearChapterResponse>>> =
    LazyLock::new(|| Mutex::new(LruCache::new(NonZeroUsize::new(40).unwrap())));
static LEXICON_CACHE: LazyLock<Mutex<LruCache<String, LexiconEntry>>> =
    LazyLock::new(|| Mutex::new(LruCache::new(NonZeroUsize::new(200).unwrap())));
static THEOGRAPHIC_CACHE: LazyLock<Mutex<LruCache<String, ChapterEntitiesResponse>>> =
    LazyLock::new(|| Mutex::new(LruCache::new(NonZeroUsize::new(40).unwrap())));
static HISTORY_GLOBE_CACHE: LazyLock<Mutex<LruCache<String, ChapterEntitiesResponse>>> =
    LazyLock::new(|| Mutex::new(LruCache::new(NonZeroUsize::new(40).unwrap())));
static ENTITY_DETAIL_CACHE: LazyLock<Mutex<LruCache<String, EntityDetail>>> =
    LazyLock::new(|| Mutex::new(LruCache::new(NonZeroUsize::new(100).unwrap())));
static AUDIO_TIMINGS_CACHE: LazyLock<Mutex<LruCache<String, AudioTimingsResponse>>> =
    LazyLock::new(|| Mutex::new(LruCache::new(NonZeroUsize::new(60).unwrap())));
static CATEGORY_DETAIL_CACHE: LazyLock<Mutex<LruCache<String, VerseCategoryDetail>>> =
    LazyLock::new(|| Mutex::new(LruCache::new(NonZeroUsize::new(40).unwrap())));

fn private_storage_key() -> String {
    let pk_opt = if dioxus::core::Runtime::try_current().is_some() {
        auth_store::AUTH_STATE.peek().pubkey.clone()
    } else {
        auth_store::mirrored_pubkey()
    };
    match pk_opt
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
    {
        Some(pk) => format!("{PRIVATE_HIGHLIGHTS_STORAGE_PREFIX}_{pk}"),
        None => format!("{PRIVATE_HIGHLIGHTS_STORAGE_PREFIX}_guest"),
    }
}

fn load_local_envelope_for_key(storage_key: &str) -> PrivateHighlightsEnvelope {
    storage::get::<PrivateHighlightsEnvelope>(storage_key).unwrap_or_default()
}

fn save_local_envelope_for_key(storage_key: &str, env: &PrivateHighlightsEnvelope) {
    let _ = storage::set(storage_key, env);
}

fn current_envelope() -> PrivateHighlightsEnvelope {
    PrivateHighlightsEnvelope {
        version: default_envelope_version(),
        items: PRIVATE_HIGHLIGHTS.peek().clone(),
        deleted: PRIVATE_HIGHLIGHTS_DELETED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone(),
    }
}

fn merge_envelopes(
    local: &PrivateHighlightsEnvelope,
    remote: &PrivateHighlightsEnvelope,
) -> PrivateHighlightsEnvelope {
    let mut deleted = local.deleted.clone();
    for (id, ts) in &remote.deleted {
        deleted
            .entry(id.clone())
            .and_modify(|cur| *cur = (*cur).max(*ts))
            .or_insert(*ts);
    }

    let mut by_id: HashMap<String, PrivateHighlight> = HashMap::new();
    for item in local.items.iter().chain(remote.items.iter()) {
        if deleted.get(&item.id).is_some_and(|&del_ts| del_ts >= item.updated_at) {
            continue;
        }
        match by_id.get(&item.id) {
            Some(existing) if existing.updated_at >= item.updated_at => {}
            _ => {
                by_id.insert(item.id.clone(), item.clone());
            }
        }
    }

    let mut items: Vec<PrivateHighlight> = by_id.into_values().collect();
    items.sort_compact_by_key(|h| std::cmp::Reverse(h.created_at));
    PrivateHighlightsEnvelope {
        version: default_envelope_version(),
        items,
        deleted,
    }
}

fn apply_envelope_for_key(
    storage_key: &str,
    env: PrivateHighlightsEnvelope,
    persist_local: bool,
) {
    PRIVATE_HIGHLIGHTS_VERSION.store(env.version, Ordering::Release);
    if persist_local {
        save_local_envelope_for_key(storage_key, &env);
    }
    if dioxus::core::Runtime::try_current().is_some() {
        *PRIVATE_HIGHLIGHTS.write() = env.items;
        *PRIVATE_HIGHLIGHTS_LOADED.write() = true;
    }
    *PRIVATE_HIGHLIGHTS_DELETED
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = env.deleted;
    *PRIVATE_HIGHLIGHTS_OWNER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(storage_key.to_string());
}

async fn ensure_private_highlights_hydrated_locked(generation: u64) -> Result<String, String> {
    if !auth_store::session_current(generation) {
        return Err("Account session changed before hydrating private highlights.".to_string());
    }
    let owner_key = private_storage_key();
    let owner_matches = PRIVATE_HIGHLIGHTS_OWNER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_deref()
        == Some(owner_key.as_str());
    let is_loaded = dioxus::core::Runtime::try_current().is_some()
        && *PRIVATE_HIGHLIGHTS_LOADED.peek();
    if !is_loaded || !owner_matches {
        PRIVATE_HIGHLIGHTS_REMOTE_GEN.store(0, Ordering::Release);
        PRIVATE_HIGHLIGHTS_VERSION.store(PRIVATE_HIGHLIGHTS_SCHEMA_VERSION, Ordering::Release);
        let local = load_local_envelope_for_key(&owner_key);
        apply_envelope_for_key(&owner_key, local, false);
    }

    if dioxus::core::Runtime::try_current().is_none()
        || !auth_store::AUTH_STATE.peek().is_authenticated
        || !nostr_client::has_signer()
    {
        return Ok(owner_key);
    }
    if PRIVATE_HIGHLIGHTS_REMOTE_GEN.load(Ordering::Acquire) == generation {
        return Ok(owner_key);
    }
    let pubkey = nostr_client::get_cached_pubkey()?;

    let _syncing = SyncingGuard::acquire();
    let filter = Filter::new()
        .author(pubkey)
        .kind(Kind::from(30078))
        .identifier(PRIVATE_HIGHLIGHTS_D_TAG)
        .limit(3);

    let events = nostr_client::fetch_private_outbox_events_verified(
        filter,
        "faith_store::load_private_highlights",
    )
    .await?;
    if !auth_store::session_current(generation) {
        return Err("Account session changed during private highlights sync.".to_string());
    }

    if let Some(newest) = events
        .iter()
        .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
    {
        let remote = crate::stores::user_prefs::encrypt::decrypt_from_self_signer::<
            PrivateHighlightsEnvelope,
        >(&newest.content)
        .await
        .map_err(|e| {
            log::warn!("Failed to decrypt private scripture highlights: {e}");
            e
        })?;
        if !auth_store::session_current(generation) {
            return Err("Account session changed during private highlights sync.".to_string());
        }
        let max_version = remote.version.max(PRIVATE_HIGHLIGHTS_VERSION.load(Ordering::Acquire));
        let mut merged = merge_envelopes(&current_envelope(), &remote);
        merged.version = max_version;
        apply_envelope_for_key(&owner_key, merged, true);
    }

    PRIVATE_HIGHLIGHTS_REMOTE_GEN.store(generation, Ordering::Release);
    Ok(owner_key)
}

/// Hydrate private highlights from local storage immediately, then merge any
/// encrypted NIP-78 backup from relays when authenticated.
pub async fn load_private_highlights() -> Result<(), String> {
    let generation = auth_store::session_generation();
    let _guard = PRIVATE_HIGHLIGHTS_LOCK.lock().await;
    let _ = ensure_private_highlights_hydrated_locked(generation).await?;
    Ok(())
}

async fn sync_private_highlights_to_nostr(
    env: &PrivateHighlightsEnvelope,
    generation: u64,
) -> Result<(), String> {
    if dioxus::core::Runtime::try_current().is_none()
        || !auth_store::AUTH_STATE.peek().is_authenticated
        || !nostr_client::has_signer()
    {
        return Ok(());
    }
    if !auth_store::session_current(generation) {
        return Err("Account session changed before publishing private highlights.".to_string());
    }
    let expected_pk = nostr_client::get_cached_pubkey()?;
    let builder = crate::stores::user_prefs::encrypt::build_encrypted_signer_event_builder(
        PRIVATE_HIGHLIGHTS_D_TAG,
        env,
    )
    .await?;
    if !auth_store::session_current(generation) {
        return Err("Account session changed while encrypting private highlights.".to_string());
    }
    let outbox = relay::nip65::OUTBOX_RELAYS.peek().clone();
    let target_relays = (!outbox.is_empty()).then_some(outbox);
    crate::stores::publish_queue::enqueue_builder_for_session(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other(
            "faith_private_highlights".to_string(),
        ),
        Some(expected_pk),
        generation,
        target_relays,
    )
    .await
    .map_err(|e| format!("Failed to publish encrypted private highlights: {e}"))?;
    Ok(())
}

/// Save a new private scripture highlight locally and sync encrypted to Nostr
/// (when signed in).
#[allow(clippy::too_many_arguments)]
pub async fn save_private_highlight(
    tradition: &str,
    chapter_key: &str,
    verses: Vec<u32>,
    translation: &str,
    book_or_surah: &str,
    chapter_num: u32,
    reference: &str,
    content: &str,
    note: Option<String>,
    color: HighlightColor,
    tags: Vec<String>,
) -> Result<PrivateHighlight, String> {
    let generation = auth_store::session_generation();
    let _guard = PRIVATE_HIGHLIGHTS_LOCK.lock().await;
    let owner_key = ensure_private_highlights_hydrated_locked(generation).await?;

    let mut env = current_envelope();
    env.version = PRIVATE_HIGHLIGHTS_VERSION.load(Ordering::Acquire);
    if env.is_read_only_future_schema() {
        return Err(
            "Private scripture highlights use a newer schema version (read-only).".to_string(),
        );
    }

    let now = timestamp::now_secs();
    let mut sorted_verses = verses;
    sorted_verses.sort_unstable();
    sorted_verses.dedup();
    let id = format!(
        "priv-{}-{}-{}",
        chapter_key.replace(':', "-"),
        sorted_verses
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join("_"),
        timestamp::now_millis()
    );
    let clean_note = note
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let clean_tags: Vec<String> = tags
        .into_iter()
        .map(|t| t.trim().trim_start_matches('#').to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect();

    let entry = PrivateHighlight {
        id,
        tradition: tradition.to_string(),
        chapter_key: chapter_key.to_string(),
        verses: sorted_verses,
        translation: translation.to_string(),
        book_or_surah: book_or_surah.to_string(),
        chapter_num,
        reference: reference.to_string(),
        content: content.to_string(),
        note: clean_note,
        color,
        tags: clean_tags,
        created_at: now,
        updated_at: now,
    };

    if !auth_store::session_current(generation) {
        return Err("Account session changed before saving highlight.".to_string());
    }
    env.items.insert(0, entry.clone());
    apply_envelope_for_key(&owner_key, env.clone(), true);
    sync_private_highlights_to_nostr(&env, generation).await?;
    Ok(entry)
}

/// Update an existing private highlight's note, color, or tags.
pub async fn update_private_highlight(
    id: &str,
    note: Option<String>,
    color: HighlightColor,
    tags: Vec<String>,
) -> Result<(), String> {
    let generation = auth_store::session_generation();
    let _guard = PRIVATE_HIGHLIGHTS_LOCK.lock().await;
    let owner_key = ensure_private_highlights_hydrated_locked(generation).await?;

    let mut env = current_envelope();
    env.version = PRIVATE_HIGHLIGHTS_VERSION.load(Ordering::Acquire);
    if env.is_read_only_future_schema() {
        return Err(
            "Private scripture highlights use a newer schema version (read-only).".to_string(),
        );
    }

    let now = timestamp::now_secs();
    let Some(item) = env.items.iter_mut().find(|h| h.id == id) else {
        return Err("Private highlight not found".to_string());
    };
    item.note = note.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    item.color = color;
    item.tags = tags
        .into_iter()
        .map(|t| t.trim().trim_start_matches('#').to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    item.updated_at = now;
    if !auth_store::session_current(generation) {
        return Err("Account session changed before updating highlight.".to_string());
    }
    apply_envelope_for_key(&owner_key, env.clone(), true);
    sync_private_highlights_to_nostr(&env, generation).await
}

/// Delete a private highlight (recording a tombstone so deletions propagate across devices).
pub async fn delete_private_highlight(id: &str) -> Result<(), String> {
    let generation = auth_store::session_generation();
    let _guard = PRIVATE_HIGHLIGHTS_LOCK.lock().await;
    let owner_key = ensure_private_highlights_hydrated_locked(generation).await?;

    let mut env = current_envelope();
    env.version = PRIVATE_HIGHLIGHTS_VERSION.load(Ordering::Acquire);
    if env.is_read_only_future_schema() {
        return Err(
            "Private scripture highlights use a newer schema version (read-only).".to_string(),
        );
    }

    let now = timestamp::now_secs();
    env.items.retain(|h| h.id != id);
    env.deleted.insert(id.to_string(), now);
    if !auth_store::session_current(generation) {
        return Err("Account session changed before deleting highlight.".to_string());
    }
    apply_envelope_for_key(&owner_key, env.clone(), true);
    sync_private_highlights_to_nostr(&env, generation).await
}

/// Promote a private highlight to a public NIP-84 (`kind: 9802`) highlight on Nostr,
/// optionally quoting it in a Home feed Kind 1 note.
pub async fn promote_private_to_public(
    item: &PrivateHighlight,
    also_post_note: bool,
) -> Result<nostr::event::Event, String> {
    let mut hashtags = vec!["faith".to_string(), item.tradition.clone()];
    for t in &item.tags {
        if !hashtags.contains(t) {
            hashtags.push(t.clone());
        }
    }
    let (source_url, i_tags, k_tag, alt) = if item.tradition == "bible" {
        let first_v = item.verses.first().copied();
        let url = crate::stores::bible_store::get_nostr_blue_bible_verse_url(
            &item.translation,
            &item.book_or_surah,
            item.chapter_num,
            first_v,
        );
        let ids = nip84::build_bible_i_tags(&item.book_or_surah, item.chapter_num, &item.verses);
        (
            url,
            ids,
            "bible",
            format!("Bible highlight: {}", item.reference),
        )
    } else {
        let first_a = item.verses.first().copied();
        let url = crate::stores::quran_store::get_nostr_blue_quran_faith_url(
            item.chapter_num,
            first_a,
        );
        let ids = nip84::build_quran_i_tags(item.chapter_num, &item.verses);
        (
            url,
            ids,
            "quran",
            format!("Quran highlight: {}", item.reference),
        )
    };

    let event = nip84::create_rich_highlight(RichHighlightParams {
        content: &item.content,
        source: HighlightSource::Url(source_url),
        context: Some(&item.reference),
        comment: item.note.as_deref(),
        hashtags: hashtags.clone(),
        external_ids: i_tags,
        external_kind: Some(k_tag),
        color: Some(item.color),
        alt: Some(&alt),
    })
    .await?;

    if also_post_note {
        let _ = nip84::publish_highlight_quote_note(&event, item.note.as_deref(), &hashtags).await;
    }

    if let Ok(pubkey) = nostr_client::get_cached_pubkey() {
        if item.tradition == "bible" {
            let _ = crate::stores::bible_store::fetch_user_highlights(&pubkey).await;
        } else {
            let _ = crate::stores::quran_store::fetch_user_highlights(&pubkey).await;
        }
    }

    Ok(event)
}

/// Get all private highlights belonging to a chapter (`"bible:JHN:3"` or `"quran:2"`).
pub fn private_highlights_for_chapter(chapter_key: &str) -> Vec<PrivateHighlight> {
    PRIVATE_HIGHLIGHTS
        .read()
        .iter()
        .filter(|h| h.chapter_key.eq_ignore_ascii_case(chapter_key))
        .cloned()
        .collect()
}

/// Find the user's private highlight covering a specific verse in a chapter.
pub fn private_highlight_for_verse(chapter_key: &str, verse: u32) -> Option<PrivateHighlight> {
    PRIVATE_HIGHLIGHTS
        .read()
        .iter()
        .find(|h| h.chapter_key.eq_ignore_ascii_case(chapter_key) && h.verses.contains(&verse))
        .cloned()
}

// ── Extended Bible API Dataset Loaders (with 24h & LRU caching) ────────────

/// Ensure the Verse of the Day dataset is loaded (localStorage 24h cache → API).
pub async fn ensure_votd_dataset() -> Result<VerseOfTheDayDataset, String> {
    if let Some(existing) = VOTD_DATASET.peek().clone() {
        return Ok(existing);
    }
    let now = timestamp::now_secs();
    if let Ok(cached) = storage::get::<CachedVotd>(VOTD_CACHE_KEY)
        && now.saturating_sub(cached.fetched_at) < VOTD_CACHE_TTL_SECS
        && !cached.dataset.verses.is_empty()
    {
        *VOTD_DATASET.write() = Some(cached.dataset.clone());
        return Ok(cached.dataset);
    }
    let dataset = bible_api::fetch_verse_of_the_day_dataset().await?;
    let _ = storage::set(
        VOTD_CACHE_KEY,
        &CachedVotd {
            fetched_at: now,
            dataset: dataset.clone(),
        },
    );
    *VOTD_DATASET.write() = Some(dataset.clone());
    Ok(dataset)
}

/// Pick today's deterministic Bible Verse of the Day (using the sanctioned clock).
pub fn pick_today_votd(dataset: &VerseOfTheDayDataset) -> Option<VerseOfTheDayPick> {
    let (y, m, d) = bible_api::date_parts_from_unix_secs(timestamp::now_secs());
    bible_api::pick_verse_of_the_day(&dataset.verses, &dataset.holidays, y, m, d, "", None)
}

/// Ensure Verse of the Day topical categories are loaded.
pub async fn ensure_votd_categories() -> Result<Vec<VerseCategorySummary>, String> {
    let existing = VOTD_CATEGORIES.peek().clone();
    if !existing.is_empty() {
        return Ok(existing);
    }
    let now = timestamp::now_secs();
    if let Ok(cached) = storage::get::<CachedVotdCategories>(VOTD_CATEGORIES_CACHE_KEY)
        && now.saturating_sub(cached.fetched_at) < VOTD_CACHE_TTL_SECS
        && !cached.categories.is_empty()
    {
        *VOTD_CATEGORIES.write() = cached.categories.clone();
        return Ok(cached.categories);
    }
    let cats = bible_api::fetch_verse_categories().await?;
    let _ = storage::set(
        VOTD_CATEGORIES_CACHE_KEY,
        &CachedVotdCategories {
            fetched_at: now,
            categories: cats.clone(),
        },
    );
    *VOTD_CATEGORIES.write() = cats.clone();
    Ok(cats)
}

pub async fn load_votd_category_detail(category_id: &str) -> Result<VerseCategoryDetail, String> {
    if let Some(hit) = CATEGORY_DETAIL_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(category_id)
        .cloned()
    {
        return Ok(hit);
    }
    let detail = bible_api::fetch_verse_category(category_id).await?;
    CATEGORY_DETAIL_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(category_id.to_string(), detail.clone());
    Ok(detail)
}

/// Load and cache the full catalog of 26 Bible commentaries.
pub async fn ensure_commentaries_catalog() -> Result<Vec<Commentary>, String> {
    let existing = AVAILABLE_COMMENTARIES.peek().clone();
    if !existing.is_empty() {
        return Ok(existing);
    }
    let mut list = bible_api::fetch_commentaries().await?;
    // Prioritize flagship English study commentaries first.
    const FEATURED: &[&str] = &[
        "tyndale",
        "matthew-henry",
        "adam-clarke",
        "jamieson-fausset-brown",
        "john-gill",
        "keil-delitzsch",
    ];
    list.sort_compact_by(|a, b| {
        let ar = FEATURED.iter().position(|&id| id == a.id);
        let br = FEATURED.iter().position(|&id| id == b.id);
        match (ar, br) {
            (Some(x), Some(y)) => x.cmp(&y),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => a.english_name.cmp(&b.english_name),
        }
    });
    *AVAILABLE_COMMENTARIES.write() = list.clone();
    Ok(list)
}

/// Load cached Berean Interlinear data for a chapter.
pub async fn load_interlinear_chapter(
    book: &str,
    chapter: u32,
) -> Result<InterlinearChapterResponse, String> {
    let key = format!("{}:{chapter}", book.to_ascii_uppercase());
    if let Some(hit) = INTERLINEAR_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .cloned()
    {
        return Ok(hit);
    }
    let data = bible_api::fetch_interlinear_chapter(book, chapter).await?;
    INTERLINEAR_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(key, data.clone());
    Ok(data)
}

/// Load cached STEPBible Lexicon entry for a Strong's number (e.g. `G3056`, `H0430`).
pub async fn load_lexicon_entry(strongs: &str) -> Result<LexiconEntry, String> {
    let key = bible_api::normalize_strongs_id(strongs)
        .ok_or_else(|| format!("Invalid Strong's identifier: {strongs}"))?;
    if let Some(hit) = LEXICON_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .cloned()
    {
        return Ok(hit);
    }
    let entry = bible_api::fetch_lexicon_entry(&key).await?;
    LEXICON_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(key, entry.clone());
    Ok(entry)
}

/// Combined chapter context from Theographic (people, places, events) enriched
/// with coordinates from History Globe when available.
pub async fn load_chapter_context(
    book: &str,
    chapter: u32,
) -> Result<ChapterEntitiesResponse, String> {
    let key = format!("{}:{chapter}", book.to_ascii_uppercase());
    if let Some(hit) = THEOGRAPHIC_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .cloned()
    {
        return Ok(hit);
    }
    let (theo_res, hg_res) = futures::join!(
        bible_api::fetch_theographic_chapter(book, chapter),
        bible_api::fetch_history_globe_chapter(book, chapter),
    );
    let mut merged = match theo_res {
        Ok(data) => data,
        Err(theo_err) => match hg_res {
            Ok(hg) => {
                HISTORY_GLOBE_CACHE
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .put(key.clone(), hg.clone());
                THEOGRAPHIC_CACHE
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .put(key, hg.clone());
                return Ok(hg);
            }
            Err(_) => return Err(theo_err),
        },
    };
    if let Ok(hg) = hg_res {
        HISTORY_GLOBE_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .put(key.clone(), hg.clone());
        // Merge any History Globe geocoded places not already present in Theographic
        // (and fill missing lat/lon on matching names).
        let mut seen_names: HashSet<String> = merged
            .chapter
            .places
            .iter()
            .map(|p| p.name.to_ascii_lowercase())
            .collect();
        for hg_place in hg.chapter.places {
            let lower = hg_place.name.to_ascii_lowercase();
            if let Some(existing) = merged
                .chapter
                .places
                .iter_mut()
                .find(|p| p.name.eq_ignore_ascii_case(&hg_place.name))
            {
                if existing.latitude.is_none() {
                    existing.latitude = hg_place.latitude;
                    existing.longitude = hg_place.longitude;
                }
            } else if seen_names.insert(lower) {
                merged.chapter.places.push(hg_place);
            }
        }
        merged.number_of_places = merged.chapter.places.len() as u32;
    }
    THEOGRAPHIC_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(key, merged.clone());
    Ok(merged)
}

/// Load cached detail for a biblical person, place, or event.
pub async fn load_entity_detail(entity_type: &str, api_link: &str) -> Result<EntityDetail, String> {
    let key = format!("{entity_type}:{api_link}");
    if let Some(hit) = ENTITY_DETAIL_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .cloned()
    {
        return Ok(hit);
    }
    let detail = bible_api::fetch_entity_detail(entity_type, api_link).await?;
    ENTITY_DETAIL_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(key, detail.clone());
    Ok(detail)
}

/// Load cached verse-level audio timings for a Bible chapter reader.
pub async fn load_audio_timings(
    translation: &str,
    book: &str,
    chapter: u32,
    reader: &str,
    api_link: Option<&str>,
) -> Result<AudioTimingsResponse, String> {
    let key = format!("{translation}:{book}:{chapter}:{reader}");
    if let Some(hit) = AUDIO_TIMINGS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .cloned()
    {
        return Ok(hit);
    }
    let data = match api_link {
        Some(link) => bible_api::fetch_audio_timings_by_link(link).await?,
        None => bible_api::fetch_chapter_audio_timings(translation, book, chapter, reader).await?,
    };
    AUDIO_TIMINGS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(key, data.clone());
    Ok(data)
}

/// Clear all account-scoped faith store signals on logout.
pub fn clear_store() {
    PRIVATE_HIGHLIGHTS_REMOTE_GEN.store(0, Ordering::Release);
    PRIVATE_HIGHLIGHTS_VERSION.store(PRIVATE_HIGHLIGHTS_SCHEMA_VERSION, Ordering::Release);
    *PRIVATE_HIGHLIGHTS_OWNER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
    if dioxus::core::Runtime::try_current().is_some() {
        *PRIVATE_HIGHLIGHTS.write() = Vec::new();
        *PRIVATE_HIGHLIGHTS_LOADED.write() = false;
        *PRIVATE_HIGHLIGHTS_SYNCING.write() = false;
    }
    PRIVATE_HIGHLIGHTS_DELETED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_private(id: &str, updated_at: u64, note: &str) -> PrivateHighlight {
        PrivateHighlight {
            id: id.to_string(),
            tradition: "bible".to_string(),
            chapter_key: "bible:JHN:3".to_string(),
            verses: vec![16],
            translation: "BSB".to_string(),
            book_or_surah: "JHN".to_string(),
            chapter_num: 3,
            reference: "John 3:16 (BSB)".to_string(),
            content: "For God so loved the world...".to_string(),
            note: Some(note.to_string()),
            color: HighlightColor::Gold,
            tags: vec!["hope".to_string()],
            created_at: 100,
            updated_at,
        }
    }

    #[test]
    fn merge_envelopes_keeps_newest_and_respects_tombstones() {
        let local = PrivateHighlightsEnvelope {
            version: 1,
            items: vec![
                sample_private("a", 200, "local newer"),
                sample_private("b", 100, "deleted remotely"),
            ],
            deleted: HashMap::new(),
        };
        let mut remote_deleted = HashMap::new();
        remote_deleted.insert("b".to_string(), 150);
        let remote = PrivateHighlightsEnvelope {
            version: 1,
            items: vec![
                sample_private("a", 150, "remote older"),
                sample_private("c", 300, "remote only"),
            ],
            deleted: remote_deleted,
        };
        let merged = merge_envelopes(&local, &remote);
        assert_eq!(merged.items.len(), 2);
        let a = merged.items.iter().find(|i| i.id == "a").unwrap();
        assert_eq!(a.note.as_deref(), Some("local newer"));
        assert!(merged.items.iter().any(|i| i.id == "c"));
        assert!(!merged.items.iter().any(|i| i.id == "b"));
    }
}
