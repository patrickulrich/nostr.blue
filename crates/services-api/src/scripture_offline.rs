//! What the scripture readers keep for reading offline: whole books, each
//! stored as its API gave it — one JSON document per translation.
//!
//! Both read through [`OfflineBlobs`], on the device's own database: a
//! SQLite file on native, IndexedDB on the web. The names are the ones the
//! two readers always used, so a translation downloaded before is still
//! there.

use crate::bible_api::{self, Book, ChapterResponse, CompleteBook, Translation, TranslationComplete};
use crate::quran_api::{self, CompleteQuranData, Edition, SurahData, SurahRef};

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
        let db = nostrblue_platform::indexeddb::IdbKvDb::open(
            &format!("nostr_blue_{name}"),
            version,
            &[store],
            obsolete,
        )
        .await?;
        Ok(Self { db, store })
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
    pub async fn open(
        name: &str,
        version: u32,
        store: &'static str,
        obsolete: &[&'static str],
    ) -> Result<Self, String> {
        Self::open_in(
            nostrblue_platform::storage::data_dir().join("nostr-blue"),
            name,
            version,
            store,
            obsolete,
        )
        .await
    }

    /// [`Self::open`], in `dir`.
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
        tokio::task::spawn_blocking(move || {
            if let Some(parent) = set_up.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("Failed to create the data directory {}: {e}", parent.display()))?;
            }
            let conn = rusqlite::Connection::open(&set_up).map_err(|e| {
                format!("Failed to open the offline database {}: {e}", set_up.display())
            })?;
            conn.execute_batch("PRAGMA journal_mode=WAL;")
                .map_err(|e| format!("Failed to set SQLite pragmas: {e}"))?;
            conn.execute_batch(&format!(
                "CREATE TABLE IF NOT EXISTS {table} (id TEXT PRIMARY KEY, data TEXT NOT NULL);"
            ))
            .map_err(|e| format!("Failed to create the `{table}` table: {e}"))?;
            for old in dropped {
                conn.execute_batch(&format!("DROP TABLE IF EXISTS {old};"))
                    .map_err(|e| format!("Failed to drop the `{old}` table: {e}"))?;
            }
            Ok::<(), String>(())
        })
        .await
        .map_err(|e| format!("Failed to set up the offline database: {e}"))??;
        Ok(Self { path, store })
    }

    /// Run `work` on the database, off the async runtime.
    async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&rusqlite::Connection, &'static str) -> Result<T, String> + Send + 'static,
    ) -> Result<T, String> {
        let path = self.path.clone();
        let table = self.store;
        tokio::task::spawn_blocking(move || {
            let conn = rusqlite::Connection::open(&path).map_err(|e| {
                format!("Failed to open the offline database {}: {e}", path.display())
            })?;
            work(&conn, table)
        })
        .await
        .map_err(|e| format!("Failed to reach the offline database: {e}"))?
    }

    pub async fn put<T: serde::Serialize + Send + 'static>(&self, id: &str, value: &T) -> Result<(), String> {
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

/// The Bible's translations that are stored for offline reading.
pub struct BibleOffline(OfflineBlobs);

impl BibleOffline {
    /// The store, under the names the Bible reader always used.
    pub async fn open() -> Result<Self, String> {
        OfflineBlobs::open(
            "bible_offline",
            2,
            "complete_translations",
            // The per-chapter cache of an earlier schema.
            &["translations", "chapters"],
        )
        .await
        .map(Self)
    }

    /// Store a whole translation, replacing the copy that was there.
    pub async fn save_translation(&self, id: &str, translation: &TranslationComplete) -> Result<(), String> {
        self.0.put(id, translation).await
    }

    /// A chapter of a stored translation: `None` when the translation is
    /// not stored, or cannot be read.
    pub async fn load_chapter(&self, translation: &str, book: &str, chapter: u32) -> Option<ChapterResponse> {
        let complete: TranslationComplete = self.0.get(translation).await.ok()??;
        bible_api::build_chapter_response_from_offline(&complete, book, chapter)
    }

    /// Remove a stored translation.
    pub async fn remove_translation(&self, id: &str) -> Result<(), String> {
        self.0.remove(id).await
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
            if let Ok(Some(complete)) = self.0.get::<TranslationComplete>(&id).await {
                out.push(complete.translation);
            }
        }
        out
    }

    /// Extract catalog [`Book`] entries from a downloaded offline translation bundle.
    pub async fn load_books_offline(&self, translation_id: &str) -> Option<Vec<Book>> {
        let complete: TranslationComplete = self.0.get(translation_id).await.ok()??;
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
            let Ok(Some(complete)) = self.0.get::<TranslationComplete>(&id).await else {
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

    /// Store a whole edition, replacing the copy that was there.
    pub async fn save_edition(&self, id: &str, edition: &CompleteQuranData) -> Result<(), String> {
        self.0.put(id, edition).await
    }

    /// A surah of a stored edition: `None` when the edition is not stored,
    /// or cannot be read.
    pub async fn load_surah(&self, edition: &str, surah: u32) -> Option<SurahData> {
        let complete: CompleteQuranData = self.0.get(edition).await.ok()??;
        quran_api::build_surah_from_offline(&complete, surah)
    }

    /// Remove a stored edition.
    pub async fn remove_edition(&self, id: &str) -> Result<(), String> {
        self.0.remove(id).await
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
            let Ok(Some(complete)) = self.0.get::<CompleteQuranData>(&id).await else {
                continue;
            };
            if surahs.is_empty() && !complete.surahs.is_empty() {
                surahs = surahs_to_refs(&complete.surahs);
            }
            if !editions
                .iter()
                .any(|e| e.identifier == complete.edition.identifier)
            {
                editions.push(complete.edition);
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
            let Ok(Some(complete)) = self.0.get::<CompleteQuranData>(&id).await else {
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
