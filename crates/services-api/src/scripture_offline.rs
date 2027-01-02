//! What the scripture readers keep for reading offline: whole books, each
//! stored as its API gave it — one JSON document per translation.
//!
//! Both read through [`OfflineBlobs`], on the device's own database: a
//! SQLite file on native, IndexedDB on the web. The names are the ones the
//! two readers always used, so a translation downloaded before is still
//! there.

use crate::bible_api::{self, Book, ChapterResponse, CompleteBook, Translation, TranslationComplete};
use crate::quran_api::{self, CompleteQuranData, Edition, SurahData, SurahRef};
use lru::LruCache;
use std::num::NonZeroUsize;
use std::sync::{Arc, LazyLock, Mutex};

/// Capacity for in-memory parsed scripture bundles (each Bible bundle is ~5–12 MB JSON).
const COMPLETE_BUNDLE_CACHE_CAP: usize = 2;

type CompleteBundleCache<T> = LazyLock<Mutex<LruCache<(String, String), Arc<T>>>>;

static BIBLE_COMPLETE_CACHE: CompleteBundleCache<TranslationComplete> = LazyLock::new(|| {
    Mutex::new(LruCache::new(
        NonZeroUsize::new(COMPLETE_BUNDLE_CACHE_CAP).expect("non-zero cache capacity"),
    ))
});

static QURAN_COMPLETE_CACHE: CompleteBundleCache<CompleteQuranData> = LazyLock::new(|| {
    Mutex::new(LruCache::new(
        NonZeroUsize::new(COMPLETE_BUNDLE_CACHE_CAP).expect("non-zero cache capacity"),
    ))
});

#[cfg(feature = "native")]
type NativeSqlitePool =
    LazyLock<Mutex<std::collections::HashMap<std::path::PathBuf, Arc<Mutex<rusqlite::Connection>>>>>;

#[cfg(feature = "native")]
static NATIVE_SQLITE_POOL: NativeSqlitePool =
    LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

#[cfg(feature = "native")]
static NATIVE_INITIALIZED_TABLES: LazyLock<
    Mutex<std::collections::HashSet<(std::path::PathBuf, &'static str)>>,
> = LazyLock::new(|| Mutex::new(std::collections::HashSet::new()));

#[cfg(feature = "native")]
const SQLITE_BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

#[cfg(feature = "native")]
const BIBLE_CHAPTER_INDEX_TABLE: &str = "chapter_index";

#[cfg(feature = "native")]
fn open_configured_sqlite(path: &std::path::Path) -> Result<rusqlite::Connection, String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            format!("Failed to create the data directory {}: {e}", parent.display())
        })?;
    }
    let conn = rusqlite::Connection::open(path).map_err(|e| {
        format!("Failed to open the offline database {}: {e}", path.display())
    })?;
    conn.busy_timeout(SQLITE_BUSY_TIMEOUT)
        .map_err(|e| format!("Failed to set SQLite busy_timeout: {e}"))?;
    conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")
        .map_err(|e| format!("Failed to set SQLite pragmas: {e}"))?;
    Ok(conn)
}

/// Convert offline `CompleteBook` entries into catalog [`Book`] summaries.
pub fn complete_books_to_books(translation_id: &str, books: &[CompleteBook]) -> Vec<Book> {
    books
        .iter()
        .map(|b| {
            let first_ch = b
                .chapters
                .iter()
                .map(|c| c.chapter.number)
                .min()
                .unwrap_or(1);
            let last_ch = b
                .chapters
                .iter()
                .map(|c| c.chapter.number)
                .max()
                .unwrap_or(b.number_of_chapters.max(first_ch));
            Book {
                id: b.id.clone(),
                name: b.name.clone(),
                common_name: b.common_name.clone(),
                title: b.title.clone(),
                order: b.order,
                number_of_chapters: b.number_of_chapters,
                first_chapter_number: first_ch,
                first_chapter_api_link: format!("/api/{}/{}/{}.json", translation_id, b.id, first_ch),
                last_chapter_number: last_ch,
                last_chapter_api_link: format!("/api/{}/{}/{}.json", translation_id, b.id, last_ch),
                total_number_of_verses: b.total_number_of_verses,
                is_apocryphal: b.is_apocryphal,
            }
        })
        .collect()
}

/// Convert offline [`SurahData`] entries into catalog [`SurahRef`] summaries.
pub fn surahs_to_refs(surahs: &[SurahData]) -> Vec<SurahRef> {
    let mut out: Vec<SurahRef> = surahs
        .iter()
        .map(|s| SurahRef {
            number: s.number,
            name: s.name.clone(),
            english_name: s.english_name.clone(),
            english_name_translation: s.english_name_translation.clone(),
            number_of_ayahs: s.number_of_ayahs,
            revelation_type: s.revelation_type.clone(),
        })
        .collect();
    out.sort_by_key(|s| s.number);
    out
}

/// A store of JSON documents, each under its own id.
pub struct OfflineBlobs {
    #[cfg(feature = "web")]
    db: nostrblue_platform::indexeddb::IdbKvDb,
    #[cfg(feature = "web")]
    db_cache_key: String,
    #[cfg(feature = "native")]
    conn: Arc<Mutex<rusqlite::Connection>>,
    #[cfg(feature = "native")]
    path: std::path::PathBuf,
    /// The object store (web) or the table (native) the documents are in.
    store: &'static str,
}

#[cfg(feature = "web")]
impl OfflineBlobs {
    /// The store `store` of the database `nostr_blue_<name>`, at `version`.
    /// A store named in `obsolete` — one an earlier schema kept — is
    /// dropped, with what it held.
    pub async fn open(
        name: &str,
        version: u32,
        store: &'static str,
        obsolete: &[&'static str],
    ) -> Result<Self, String> {
        let db_name = format!("nostr_blue_{name}");
        let db = nostrblue_platform::indexeddb::IdbKvDb::open(
            &db_name,
            version,
            &[store],
            obsolete,
        )
        .await?;
        Ok(Self {
            db,
            db_cache_key: format!("{db_name}:{store}"),
            store,
        })
    }

    fn cache_namespace(&self) -> String {
        self.db_cache_key.clone()
    }

    /// Store `value` under `id`, replacing what was there.
    pub async fn put<T: serde::Serialize + ?Sized>(&self, id: &str, value: &T) -> Result<(), String> {
        self.db.put_json(self.store, id, value).await
    }

    /// The document under `id`.
    pub async fn get<T: serde::de::DeserializeOwned>(&self, id: &str) -> Result<Option<T>, String> {
        self.db.get_json(self.store, id).await
    }

    /// Remove the document under `id`.
    pub async fn remove(&self, id: &str) -> Result<(), String> {
        self.db.delete(self.store, id).await
    }

    /// The ids of the stored documents — read from the keys alone: a
    /// document here is a whole book, too large to read for its id.
    pub async fn ids(&self) -> Result<Vec<String>, String> {
        self.db.get_all_keys(self.store).await
    }
}

#[cfg(feature = "native")]
impl OfflineBlobs {
    /// The store `store` of `<name>.db`, in the app's data directory. The
    /// schema is created on opening, and a table named in `obsolete` — one
    /// an earlier schema kept — is dropped, with what it held. (`version`
    /// is the web's; a file is its own schema.)
    ///
    /// Reuses a process-pooled SQLite connection configured with WAL mode and
    /// a 5-second `busy_timeout` so repeated opens and concurrent readers/writers
    /// never churn file descriptors or fail on transient locks.
    pub async fn open(
        name: &str,
        version: u32,
        store: &'static str,
        obsolete: &[&'static str],
    ) -> Result<Self, String> {
        let dir = nostrblue_platform::storage::data_dir().join("nostr-blue");
        let path = dir.join(format!("{name}.db"));
        if let Some(existing) = {
            let pool = NATIVE_SQLITE_POOL.lock().unwrap_or_else(|e| e.into_inner());
            let tables = NATIVE_INITIALIZED_TABLES
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if tables.contains(&(path.clone(), store)) {
                pool.get(&path).cloned()
            } else {
                None
            }
        } {
            return Ok(Self {
                conn: existing,
                path,
                store,
            });
        }

        let opened = Self::open_in(dir, name, version, store, obsolete).await?;
        let conn = {
            let mut pool = NATIVE_SQLITE_POOL.lock().unwrap_or_else(|e| e.into_inner());
            let entry = pool
                .entry(opened.path.clone())
                .or_insert_with(|| Arc::clone(&opened.conn));
            Arc::clone(entry)
        };
        NATIVE_INITIALIZED_TABLES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert((opened.path.clone(), store));
        Ok(Self {
            conn,
            path: opened.path,
            store,
        })
    }

    /// [`Self::open`], in `dir` (opens a dedicated configured SQLite connection
    /// without mutating the global path pool — ideal for isolated tests).
    ///
    /// `store` and `obsolete` go into the SQL as they are: they are the
    /// names the callers of this module hold as constants.
    pub async fn open_in(
        dir: impl Into<std::path::PathBuf>,
        name: &str,
        _version: u32,
        store: &'static str,
        obsolete: &[&'static str],
    ) -> Result<Self, String> {
        let path = dir.into().join(format!("{name}.db"));
        let table = store;
        let dropped: Vec<&'static str> = obsolete.to_vec();
        let set_up = path.clone();
        let conn = tokio::task::spawn_blocking(move || {
            let conn = open_configured_sqlite(&set_up)?;
            conn.execute_batch(&format!(
                "CREATE TABLE IF NOT EXISTS {table} (id TEXT PRIMARY KEY, data TEXT NOT NULL);"
            ))
            .map_err(|e| format!("Failed to create the `{table}` table: {e}"))?;
            for old in dropped {
                conn.execute_batch(&format!("DROP TABLE IF EXISTS {old};"))
                    .map_err(|e| format!("Failed to drop the `{old}` table: {e}"))?;
            }
            Ok::<rusqlite::Connection, String>(conn)
        })
        .await
        .map_err(|e| format!("Failed to set up the offline database: {e}"))??;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            path,
            store,
        })
    }

    fn cache_namespace(&self) -> String {
        format!("{}:{}", self.path.display(), self.store)
    }

    /// Run `work` on the pooled database connection, off the async runtime.
    async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&rusqlite::Connection, &'static str) -> Result<T, String> + Send + 'static,
    ) -> Result<T, String> {
        let conn = Arc::clone(&self.conn);
        let table = self.store;
        tokio::task::spawn_blocking(move || {
            let guard = conn.lock().unwrap_or_else(|e| e.into_inner());
            work(&guard, table)
        })
        .await
        .map_err(|e| format!("Failed to reach the offline database: {e}"))?
    }

    pub async fn put<T: serde::Serialize + ?Sized>(&self, id: &str, value: &T) -> Result<(), String> {
        let json = serde_json::to_string(value).map_err(|e| format!("Failed to serialize `{id}`: {e}"))?;
        let id = id.to_string();
        self.run(move |conn, table| {
            conn.execute(
                &format!("INSERT OR REPLACE INTO {table} (id, data) VALUES (?1, ?2)"),
                rusqlite::params![id, json],
            )
            .map(|_| ())
            .map_err(|e| format!("Failed to save `{id}`: {e}"))
        })
        .await
    }

    pub async fn get<T: serde::de::DeserializeOwned + Send + 'static>(&self, id: &str) -> Result<Option<T>, String> {
        use rusqlite::OptionalExtension;
        let id = id.to_string();
        self.run(move |conn, table| {
            let json: Option<String> = conn
                .query_row(
                    &format!("SELECT data FROM {table} WHERE id = ?1"),
                    rusqlite::params![id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| format!("Failed to read `{id}`: {e}"))?;
            json.map(|json| {
                serde_json::from_str(&json).map_err(|e| format!("`{id}` is not the JSON it should be: {e}"))
            })
            .transpose()
        })
        .await
    }

    pub async fn remove(&self, id: &str) -> Result<(), String> {
        let id = id.to_string();
        self.run(move |conn, table| {
            conn.execute(
                &format!("DELETE FROM {table} WHERE id = ?1"),
                rusqlite::params![id],
            )
            .map(|_| ())
            .map_err(|e| format!("Failed to delete `{id}`: {e}"))
        })
        .await
    }

    pub async fn ids(&self) -> Result<Vec<String>, String> {
        self.run(|conn, table| {
            let mut statement = conn
                .prepare(&format!("SELECT id FROM {table}"))
                .map_err(|e| format!("Failed to list the ids in `{table}`: {e}"))?;
            let ids = statement
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|e| format!("Failed to list the ids in `{table}`: {e}"))?
                .filter_map(|row| row.ok())
                .collect();
            Ok(ids)
        })
        .await
    }
}

/// Dedicated offline cache for the ~1–1.5 MB Bible translation catalog,
/// stored in IndexedDB (Web) or a dedicated SQLite file (Native) so it never
/// consumes Web's 5 MiB `localStorage` quota or bloats Native `settings.json`.
pub struct BibleCatalogCache(OfflineBlobs);

impl BibleCatalogCache {
    const KEY: &'static str = "available_translations_v1";

    pub async fn open() -> Result<Self, String> {
        OfflineBlobs::open("bible_catalog", 1, "catalog", &[])
            .await
            .map(Self)
    }

    #[cfg(all(test, feature = "native"))]
    pub(crate) async fn open_in(dir: impl Into<std::path::PathBuf>) -> Result<Self, String> {
        OfflineBlobs::open_in(dir, "bible_catalog", 1, "catalog", &[])
            .await
            .map(Self)
    }

    pub async fn load_translations(&self) -> Option<Vec<Translation>> {
        self.0.get(Self::KEY).await.ok().flatten()
    }

    pub async fn save_translations(&self, translations: &[Translation]) -> Result<(), String> {
        self.0.put(Self::KEY, translations).await
    }
}

/// The Bible's translations that are stored for offline reading.
pub struct BibleOffline(OfflineBlobs);

impl BibleOffline {
    /// The store, under the names the Bible reader always used.
    pub async fn open() -> Result<Self, String> {
        let blobs = OfflineBlobs::open(
            "bible_offline",
            2,
            "complete_translations",
            // The per-chapter cache of an earlier schema.
            &["translations", "chapters"],
        )
        .await?;
        let store = Self(blobs);
        #[cfg(feature = "native")]
        store.ensure_chapter_index_table().await?;
        Ok(store)
    }

    #[cfg(all(test, feature = "native"))]
    pub(crate) async fn open_in(dir: impl Into<std::path::PathBuf>) -> Result<Self, String> {
        let blobs = OfflineBlobs::open_in(
            dir,
            "bible_offline",
            2,
            "complete_translations",
            &["translations", "chapters"],
        )
        .await?;
        let store = Self(blobs);
        store.ensure_chapter_index_table().await?;
        Ok(store)
    }

    #[cfg(feature = "native")]
    async fn ensure_chapter_index_table(&self) -> Result<(), String> {
        self.0
            .run(|conn, _| {
                conn.execute_batch(&format!(
                    "CREATE TABLE IF NOT EXISTS {BIBLE_CHAPTER_INDEX_TABLE} (\
                        translation_id TEXT NOT NULL,\
                        book_id TEXT NOT NULL,\
                        chapter_num INTEGER NOT NULL,\
                        data TEXT NOT NULL,\
                        PRIMARY KEY (translation_id, book_id, chapter_num)\
                    );"
                ))
                .map_err(|e| format!("Failed to create `{BIBLE_CHAPTER_INDEX_TABLE}` table: {e}"))
            })
            .await
    }

    fn cache_key(&self, translation_id: &str) -> (String, String) {
        (self.0.cache_namespace(), translation_id.to_string())
    }

    async fn get_cached_translation(&self, id: &str) -> Option<Arc<TranslationComplete>> {
        let key = self.cache_key(id);
        if let Some(hit) = BIBLE_COMPLETE_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned()
        {
            return Some(hit);
        }
        let complete: TranslationComplete = self.0.get(id).await.ok()??;
        let arc = Arc::new(complete);
        BIBLE_COMPLETE_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .put(key, Arc::clone(&arc));
        Some(arc)
    }

    #[cfg(feature = "native")]
    async fn index_chapters_native(
        &self,
        translation_id: &str,
        translation: &TranslationComplete,
    ) -> Result<(), String> {
        let mut rows: Vec<(String, u32, String)> = Vec::new();
        for book in &translation.books {
            for ch in &book.chapters {
                if let Some(resp) = bible_api::build_chapter_response_from_offline(
                    translation,
                    &book.id,
                    ch.chapter.number,
                ) && let Ok(json) = serde_json::to_string(&resp)
                {
                    rows.push((book.id.clone(), ch.chapter.number, json));
                }
            }
        }
        let tid = translation_id.to_string();
        self.0
            .run(move |conn, _| {
                conn.execute("BEGIN IMMEDIATE", [])
                    .map_err(|e| format!("Failed to begin chapter index transaction: {e}"))?;
                let res = (|| -> Result<(), String> {
                    conn.execute(
                        &format!(
                            "DELETE FROM {BIBLE_CHAPTER_INDEX_TABLE} WHERE translation_id = ?1"
                        ),
                        rusqlite::params![&tid],
                    )
                    .map_err(|e| format!("Failed to clear old chapter index rows for `{tid}`: {e}"))?;
                    let mut stmt = conn
                        .prepare(&format!(
                            "INSERT OR REPLACE INTO {BIBLE_CHAPTER_INDEX_TABLE} \
                             (translation_id, book_id, chapter_num, data) VALUES (?1, ?2, ?3, ?4)"
                        ))
                        .map_err(|e| format!("Failed to prepare chapter index insert: {e}"))?;
                    for (book_id, chapter_num, data) in &rows {
                        stmt.execute(rusqlite::params![&tid, book_id, *chapter_num, data])
                            .map_err(|e| {
                                format!(
                                    "Failed to index chapter {tid}/{book_id}/{chapter_num}: {e}"
                                )
                            })?;
                    }
                    Ok(())
                })();
                match res {
                    Ok(()) => conn
                        .execute("COMMIT", [])
                        .map(|_| ())
                        .map_err(|e| format!("Failed to commit chapter index transaction: {e}")),
                    Err(e) => {
                        let _ = conn.execute("ROLLBACK", []);
                        Err(e)
                    }
                }
            })
            .await
    }

    #[cfg(feature = "native")]
    async fn load_chapter_from_index(
        &self,
        translation: &str,
        book: &str,
        chapter: u32,
    ) -> Option<ChapterResponse> {
        use rusqlite::OptionalExtension;
        let tid = translation.to_string();
        let bid = book.to_string();
        let json = self
            .0
            .run(move |conn, _| {
                conn.query_row(
                    &format!(
                        "SELECT data FROM {BIBLE_CHAPTER_INDEX_TABLE} \
                         WHERE translation_id = ?1 AND book_id = ?2 AND chapter_num = ?3"
                    ),
                    rusqlite::params![tid, bid, chapter],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .map_err(|e| format!("Failed to query chapter index: {e}"))
            })
            .await
            .ok()??;
        serde_json::from_str(&json).ok()
    }

    /// Store a whole translation, replacing the copy that was there.
    pub async fn save_translation(&self, id: &str, translation: &TranslationComplete) -> Result<(), String> {
        self.0.put(id, translation).await?;
        #[cfg(feature = "native")]
        if let Err(e) = self.index_chapters_native(id, translation).await {
            log::warn!("Failed to populate offline Bible chapter index for {id}: {e}");
        }
        BIBLE_COMPLETE_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .put(self.cache_key(id), Arc::new(translation.clone()));
        Ok(())
    }

    /// A chapter of a stored translation: `None` when the translation is
    /// not stored, or cannot be read.
    ///
    /// Serves directly from the bounded in-memory LRU cache or (on native) the
    /// per-chapter SQLite index so opening chapters never re-deserializes a
    /// 5–12 MB complete-translation JSON blob from disk on every navigation.
    pub async fn load_chapter(&self, translation: &str, book: &str, chapter: u32) -> Option<ChapterResponse> {
        let key = self.cache_key(translation);
        if let Some(complete) = BIBLE_COMPLETE_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned()
        {
            return bible_api::build_chapter_response_from_offline(&complete, book, chapter);
        }
        #[cfg(feature = "native")]
        if let Some(indexed) = self.load_chapter_from_index(translation, book, chapter).await {
            return Some(indexed);
        }
        let complete = self.get_cached_translation(translation).await?;
        bible_api::build_chapter_response_from_offline(&complete, book, chapter)
    }

    /// Remove a stored translation.
    pub async fn remove_translation(&self, id: &str) -> Result<(), String> {
        self.0.remove(id).await?;
        #[cfg(feature = "native")]
        {
            let tid = id.to_string();
            let _ = self
                .0
                .run(move |conn, _| {
                    conn.execute(
                        &format!(
                            "DELETE FROM {BIBLE_CHAPTER_INDEX_TABLE} WHERE translation_id = ?1"
                        ),
                        rusqlite::params![tid],
                    )
                    .map(|_| ())
                    .map_err(|e| format!("Failed to remove chapter index rows: {e}"))
                })
                .await;
        }
        BIBLE_COMPLETE_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop(&self.cache_key(id));
        Ok(())
    }

    /// The ids of the stored translations.
    pub async fn downloaded(&self) -> Result<Vec<String>, String> {
        self.0.ids().await
    }

    /// Extract [`Translation`] catalog entries from every downloaded offline bundle.
    pub async fn load_offline_translations(&self) -> Vec<Translation> {
        let Ok(ids) = self.downloaded().await else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for id in ids {
            if let Some(complete) = self.get_cached_translation(&id).await {
                out.push(complete.translation.clone());
            }
        }
        out
    }

    /// Extract catalog [`Book`] entries from a downloaded offline translation bundle.
    pub async fn load_books_offline(&self, translation_id: &str) -> Option<Vec<Book>> {
        let complete = self.get_cached_translation(translation_id).await?;
        let mut books = complete_books_to_books(&complete.translation.id, &complete.books);
        books.sort_by_key(|b| b.order);
        Some(books)
    }

    /// Full-text search across every offline-downloaded Bible translation.
    pub async fn search_downloaded(
        &self,
        query: &str,
        preferred_translation: Option<&str>,
        limit: usize,
    ) -> Vec<OfflineBibleSearchHit> {
        let trimmed = query.trim();
        if trimmed.chars().count() < 2 || limit == 0 {
            return Vec::new();
        }
        let query_lower = trimmed.to_lowercase();
        let mut ids = match self.downloaded().await {
            Ok(ids) => ids,
            Err(_) => return Vec::new(),
        };
        // Prioritize the reader's active translation first.
        if let Some(pref) = preferred_translation
            && let Some(pos) = ids.iter().position(|id| id == pref)
        {
            let first = ids.remove(pos);
            ids.insert(0, first);
        }
        let mut hits = Vec::new();
        for id in ids {
            let Some(complete) = self.get_cached_translation(&id).await else {
                continue;
            };
            for book in &complete.books {
                for ch in &book.chapters {
                    for item in &ch.chapter.content {
                        if let bible_api::ChapterContent::Verse { number, content } = item {
                            let text = bible_api::verse_to_plain_text(content);
                            if text.to_lowercase().contains(&query_lower) {
                                hits.push(OfflineBibleSearchHit {
                                    translation: complete.translation.id.clone(),
                                    book: book.id.clone(),
                                    book_name: book.common_name.clone(),
                                    chapter: ch.chapter.number,
                                    verse: *number,
                                    text,
                                });
                                if hits.len() >= limit {
                                    return hits;
                                }
                            }
                        }
                    }
                }
            }
        }
        hits
    }
}

/// A full-text search hit from an offline-downloaded Bible translation.
#[derive(Clone, Debug, PartialEq)]
pub struct OfflineBibleSearchHit {
    pub translation: String,
    pub book: String,
    pub book_name: String,
    pub chapter: u32,
    pub verse: u32,
    pub text: String,
}

/// The Quran's editions that are stored for offline reading.
pub struct QuranOffline(OfflineBlobs);

impl QuranOffline {
    /// The store, under the names the Quran reader always used.
    pub async fn open() -> Result<Self, String> {
        OfflineBlobs::open("quran_offline", 1, "complete_qurans", &[])
            .await
            .map(Self)
    }

    fn cache_key(&self, edition_id: &str) -> (String, String) {
        (self.0.cache_namespace(), edition_id.to_string())
    }

    async fn get_cached_edition(&self, id: &str) -> Option<Arc<CompleteQuranData>> {
        let key = self.cache_key(id);
        if let Some(hit) = QURAN_COMPLETE_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned()
        {
            return Some(hit);
        }
        let complete: CompleteQuranData = self.0.get(id).await.ok()??;
        let arc = Arc::new(complete);
        QURAN_COMPLETE_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .put(key, Arc::clone(&arc));
        Some(arc)
    }

    /// Store a whole edition, replacing the copy that was there.
    pub async fn save_edition(&self, id: &str, edition: &CompleteQuranData) -> Result<(), String> {
        self.0.put(id, edition).await?;
        QURAN_COMPLETE_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .put(self.cache_key(id), Arc::new(edition.clone()));
        Ok(())
    }

    /// A surah of a stored edition: `None` when the edition is not stored,
    /// or cannot be read.
    pub async fn load_surah(&self, edition: &str, surah: u32) -> Option<SurahData> {
        let complete = self.get_cached_edition(edition).await?;
        quran_api::build_surah_from_offline(&complete, surah)
    }

    /// Remove a stored edition.
    pub async fn remove_edition(&self, id: &str) -> Result<(), String> {
        self.0.remove(id).await?;
        QURAN_COMPLETE_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop(&self.cache_key(id));
        Ok(())
    }

    /// The ids of the stored editions.
    pub async fn downloaded(&self) -> Result<Vec<String>, String> {
        self.0.ids().await
    }

    /// Extract `(Vec<SurahRef>, Vec<Edition>)` from all downloaded offline Quran editions.
    pub async fn load_offline_catalog(&self) -> (Vec<SurahRef>, Vec<Edition>) {
        let Ok(ids) = self.downloaded().await else {
            return (Vec::new(), Vec::new());
        };
        let mut surahs: Vec<SurahRef> = Vec::new();
        let mut editions: Vec<Edition> = Vec::new();
        for id in ids {
            let Some(complete) = self.get_cached_edition(&id).await else {
                continue;
            };
            if surahs.is_empty() && !complete.surahs.is_empty() {
                surahs = surahs_to_refs(&complete.surahs);
            }
            if !editions
                .iter()
                .any(|e| e.identifier == complete.edition.identifier)
            {
                editions.push(complete.edition.clone());
            }
        }
        (surahs, editions)
    }

    /// Full-text search across every offline-downloaded Quran edition.
    pub async fn search_downloaded(
        &self,
        query: &str,
        preferred_edition: Option<&str>,
        limit: usize,
    ) -> Vec<OfflineQuranSearchHit> {
        let trimmed = query.trim();
        if trimmed.chars().count() < 2 || limit == 0 {
            return Vec::new();
        }
        let query_lower = trimmed.to_lowercase();
        let mut ids = match self.downloaded().await {
            Ok(ids) => ids,
            Err(_) => return Vec::new(),
        };
        if let Some(pref) = preferred_edition
            && let Some(pos) = ids.iter().position(|id| id == pref)
        {
            let first = ids.remove(pos);
            ids.insert(0, first);
        }
        let mut hits = Vec::new();
        for id in ids {
            let Some(complete) = self.get_cached_edition(&id).await else {
                continue;
            };
            for surah in &complete.surahs {
                for ayah in &surah.ayahs {
                    if ayah.text.to_lowercase().contains(&query_lower) {
                        hits.push(OfflineQuranSearchHit {
                            surah: surah.number,
                            surah_name: surah.english_name.clone(),
                            ayah: ayah.number,
                            ayah_in_surah: ayah.number_in_surah,
                            text: ayah.text.clone(),
                            edition: complete.edition.identifier.clone(),
                        });
                        if hits.len() >= limit {
                            return hits;
                        }
                    }
                }
            }
        }
        hits
    }
}

/// A full-text search hit from an offline-downloaded Quran edition.
#[derive(Clone, Debug, PartialEq)]
pub struct OfflineQuranSearchHit {
    pub surah: u32,
    pub surah_name: String,
    pub ayah: u32,
    pub ayah_in_surah: u32,
    pub text: String,
    pub edition: String,
}

#[cfg(all(test, feature = "native"))]
mod tests {
    use super::*;

    #[derive(serde::Serialize, serde::Deserialize, PartialEq, Debug)]
    struct Document {
        text: String,
    }

    /// Fresh, unique directory per test; removed on drop.
    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("nostrblue-offline-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A document comes back by its id, is replaced under the same id, and
    /// leaves when removed; the ids are the keys; an earlier schema's table
    /// goes on opening; what is stored before is there after.
    #[tokio::test]
    async fn a_document_comes_back_by_id_and_leaves_when_removed() {
        let dir = TempDir::new();
        let name = "scripture_test";
        // What an earlier build left: its own table, in the same file.
        let file = dir.0.join(format!("{name}.db"));
        let earlier = rusqlite::Connection::open(&file).expect("open the file");
        earlier
            .execute_batch("CREATE TABLE IF NOT EXISTS old_schema (id TEXT PRIMARY KEY);")
            .expect("the earlier schema");

        let blobs = OfflineBlobs::open_in(dir.0.clone(), name, 1, "documents", &["old_schema"])
            .await
            .expect("open the store");
        assert!(blobs.get::<Document>("missing").await.expect("a read").is_none());
        assert!(blobs.ids().await.expect("the ids").is_empty());

        blobs
            .put("one", &Document { text: "first".to_string() })
            .await
            .expect("put");
        blobs
            .put("two", &Document { text: "second".to_string() })
            .await
            .expect("put");
        assert_eq!(blobs.ids().await.expect("the ids"), ["one", "two"]);
        assert_eq!(
            blobs.get::<Document>("one").await.expect("a read"),
            Some(Document { text: "first".to_string() })
        );

        // Same id, new content: replaced, not doubled.
        blobs
            .put("one", &Document { text: "replaced".to_string() })
            .await
            .expect("put again");
        assert_eq!(blobs.ids().await.expect("the ids"), ["one", "two"]);
        assert_eq!(
            blobs.get::<Document>("one").await.expect("a read"),
            Some(Document { text: "replaced".to_string() })
        );

        blobs.remove("one").await.expect("remove");
        assert_eq!(blobs.ids().await.expect("the ids"), ["two"]);
        assert!(blobs.get::<Document>("one").await.expect("a read").is_none());

        // Opened again: what was stored is still there, and the old table is gone.
        let again = OfflineBlobs::open_in(dir.0.clone(), name, 1, "documents", &["old_schema"])
            .await
            .expect("open again");
        assert_eq!(again.ids().await.expect("the ids"), ["two"]);
        let tables: Vec<String> = {
            let conn = rusqlite::Connection::open(&file).expect("open the file");
            let mut statement = conn
                .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'")
                .expect("list tables");
            statement
                .query_map([], |row| row.get::<_, String>(0))
                .expect("list tables")
                .filter_map(|row| row.ok())
                .collect()
        };
        assert_eq!(tables, ["documents"], "the earlier schema's table was dropped");
    }

    fn sample_translation_complete() -> TranslationComplete {
        use crate::bible_api::{ChapterContent, ChapterData, CompleteChapterData, VerseContent};
        TranslationComplete {
            translation: Translation {
                id: "BSB".to_string(),
                name: "Berean Standard Bible".to_string(),
                english_name: "Berean Standard Bible".to_string(),
                website: None,
                license_url: None,
                short_name: "BSB".to_string(),
                language: "eng".to_string(),
                language_name: None,
                language_english_name: Some("English".to_string()),
                text_direction: "ltr".to_string(),
                available_formats: vec!["json".to_string()],
                list_of_books_api_link: "/api/BSB/books.json".to_string(),
                number_of_books: 1,
                total_number_of_chapters: 2,
                total_number_of_verses: 2,
                number_of_apocryphal_books: None,
                complete_translation_api_link: None,
                sha256: None,
                license: None,
            },
            books: vec![CompleteBook {
                id: "JHN".to_string(),
                name: "John".to_string(),
                common_name: "John".to_string(),
                title: None,
                order: 43,
                number_of_chapters: 2,
                total_number_of_verses: 2,
                is_apocryphal: Some(false),
                chapters: vec![
                    CompleteChapterData {
                        number_of_verses: 1,
                        this_chapter_audio_links: None,
                        this_chapter_audio_timings: None,
                        chapter: ChapterData {
                            number: 1,
                            content: vec![ChapterContent::Verse {
                                number: 1,
                                content: vec![VerseContent::Plain("In the beginning".to_string())],
                            }],
                            footnotes: vec![],
                        },
                    },
                    CompleteChapterData {
                        number_of_verses: 1,
                        this_chapter_audio_links: None,
                        this_chapter_audio_timings: None,
                        chapter: ChapterData {
                            number: 2,
                            content: vec![ChapterContent::Verse {
                                number: 1,
                                content: vec![VerseContent::Plain("On the third day".to_string())],
                            }],
                            footnotes: vec![],
                        },
                    },
                ],
            }],
        }
    }

    #[tokio::test]
    async fn bible_offline_indexes_chapters_and_avoids_re_deserializing_blob() {
        let dir = TempDir::new();
        let store = BibleOffline::open_in(dir.0.clone())
            .await
            .expect("open bible offline");
        let complete = sample_translation_complete();
        store
            .save_translation("BSB", &complete)
            .await
            .expect("save translation");

        // Evict in-memory LRU cache and overwrite the giant complete_translations
        // row with invalid JSON: `load_chapter` must still succeed directly from
        // the per-chapter SQLite index without re-deserializing the whole blob.
        BIBLE_COMPLETE_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop(&store.cache_key("BSB"));
        store
            .0
            .run(|conn, table| {
                conn.execute(
                    &format!("UPDATE {table} SET data = 'not-json' WHERE id = 'BSB'"),
                    [],
                )
                .map(|_| ())
                .map_err(|e| e.to_string())
            })
            .await
            .expect("corrupt full blob for test");

        let ch2 = store
            .load_chapter("BSB", "JHN", 2)
            .await
            .expect("chapter served from per-chapter SQLite index");
        assert_eq!(ch2.chapter.number, 2);
        assert_eq!(
            ch2.previous_chapter_api_link.as_deref(),
            Some("/api/BSB/JHN/1.json")
        );

        // Removing the translation clears both the main table and the chapter index.
        store
            .remove_translation("BSB")
            .await
            .expect("remove translation");
        assert!(store.load_chapter("BSB", "JHN", 2).await.is_none());
    }

    #[tokio::test]
    async fn bible_catalog_cache_persists_in_dedicated_db() {
        let dir = TempDir::new();
        let cache = BibleCatalogCache::open_in(dir.0.clone())
            .await
            .expect("open catalog cache");
        assert!(cache.load_translations().await.is_none());

        let sample = vec![sample_translation_complete().translation];
        cache
            .save_translations(&sample)
            .await
            .expect("save catalog");
        let loaded = cache
            .load_translations()
            .await
            .expect("load saved catalog");
        assert_eq!(loaded, sample);
    }

    #[tokio::test]
    async fn sqlite_busy_timeout_and_wal_are_configured() {
        let dir = TempDir::new();
        let blobs = OfflineBlobs::open_in(dir.0.clone(), "busy_test", 1, "docs", &[])
            .await
            .expect("open");
        let (journal_mode, busy_ms): (String, i64) = blobs
            .run(|conn, _| {
                let mode: String = conn
                    .query_row("PRAGMA journal_mode;", [], |r| r.get(0))
                    .map_err(|e| e.to_string())?;
                let timeout: i64 = conn
                    .query_row("PRAGMA busy_timeout;", [], |r| r.get(0))
                    .map_err(|e| e.to_string())?;
                Ok((mode, timeout))
            })
            .await
            .expect("query pragmas");
        assert_eq!(journal_mode.to_ascii_lowercase(), "wal");
        assert!(busy_ms >= 5000, "expected >= 5000ms busy_timeout, got {busy_ms}");
    }
}

#[cfg(test)]
mod catalog_extraction_tests {
    use super::*;
    use crate::bible_api::{ChapterData, CompleteChapterData};

    #[test]
    fn complete_books_to_books_derives_chapter_bounds_and_links() {
        let books = vec![CompleteBook {
            id: "JHN".to_string(),
            name: "John".to_string(),
            common_name: "John".to_string(),
            title: Some("Gospel of John".to_string()),
            order: 43,
            number_of_chapters: 21,
            total_number_of_verses: 879,
            is_apocryphal: Some(false),
            chapters: vec![
                CompleteChapterData {
                    number_of_verses: 51,
                    this_chapter_audio_links: None,
                    this_chapter_audio_timings: None,
                    chapter: ChapterData {
                        number: 1,
                        content: vec![],
                        footnotes: vec![],
                    },
                },
                CompleteChapterData {
                    number_of_verses: 25,
                    this_chapter_audio_links: None,
                    this_chapter_audio_timings: None,
                    chapter: ChapterData {
                        number: 21,
                        content: vec![],
                        footnotes: vec![],
                    },
                },
            ],
        }];
        let converted = complete_books_to_books("BSB", &books);
        assert_eq!(converted.len(), 1);
        assert_eq!(converted[0].first_chapter_number, 1);
        assert_eq!(converted[0].last_chapter_number, 21);
        assert_eq!(converted[0].first_chapter_api_link, "/api/BSB/JHN/1.json");
        assert_eq!(converted[0].last_chapter_api_link, "/api/BSB/JHN/21.json");
    }

    #[test]
    fn surahs_to_refs_sorts_by_surah_number() {
        let ed = Edition {
            identifier: "en.sahih".to_string(),
            language: "en".to_string(),
            name: "Saheeh International".to_string(),
            english_name: "Saheeh International".to_string(),
            format: "text".to_string(),
            edition_type: "translation".to_string(),
            direction: Some("ltr".to_string()),
        };
        let surahs = vec![
            SurahData {
                number: 114,
                name: "An-Naas".to_string(),
                english_name: "An-Naas".to_string(),
                english_name_translation: "Mankind".to_string(),
                revelation_type: "Meccan".to_string(),
                number_of_ayahs: 6,
                ayahs: vec![],
                edition: ed.clone(),
            },
            SurahData {
                number: 1,
                name: "Al-Faatiha".to_string(),
                english_name: "Al-Faatiha".to_string(),
                english_name_translation: "The Opening".to_string(),
                revelation_type: "Meccan".to_string(),
                number_of_ayahs: 7,
                ayahs: vec![],
                edition: ed,
            },
        ];
        let refs = surahs_to_refs(&surahs);
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].number, 1);
        assert_eq!(refs[1].number, 114);
    }
}
