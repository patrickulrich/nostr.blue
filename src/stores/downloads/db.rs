//! SQLite persistence for the downloads layer (native only).
//!
//! Uses a single pooled `Mutex<rusqlite::Connection>` in WAL mode with
//! `synchronous=NORMAL` and `busy_timeout=5000` inside `spawn_blocking`,
//! eliminating per-operation file-handle churn while keeping all DB I/O off
//! the Dioxus main thread. The DB lives at `data_dir()/nostr-blue/downloads.db`.

use super::model::{
    DownloadItem, DownloadStatus, MediaKind, OfflineBundle, PlaybackPosition, ShowCacheEntry,
    ShowSettings,
};
use crate::platform::timestamp::now_secs;
use crate::stores::audio::music_player::MusicTrack;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

const SCHEMA_V2: &str = "
CREATE TABLE IF NOT EXISTS download_items (
    id TEXT PRIMARY KEY,
    media_kind TEXT NOT NULL,
    status TEXT NOT NULL,
    remote_url TEXT NOT NULL,
    file_path TEXT,
    artwork_path TEXT,
    bytes_downloaded INTEGER NOT NULL DEFAULT 0,
    bytes_total INTEGER,
    error TEXT,
    auto INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    completed_at INTEGER,
    last_played_at INTEGER,
    play_completed INTEGER NOT NULL DEFAULT 0,
    track_json TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_download_items_status ON download_items(status);
CREATE INDEX IF NOT EXISTS idx_download_items_kind ON download_items(media_kind);

CREATE TABLE IF NOT EXISTS show_cache (
    show_key TEXT PRIMARY KEY,
    title TEXT,
    image TEXT,
    feed_url TEXT,
    auto_download INTEGER NOT NULL DEFAULT 0,
    last_synced_at INTEGER,
    last_episode_date INTEGER,
    sub_json TEXT
);

CREATE TABLE IF NOT EXISTS episode_cache (
    episode_key TEXT PRIMARY KEY,
    show_key TEXT NOT NULL,
    track_json TEXT NOT NULL,
    published_at INTEGER,
    downloaded INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_episode_cache_show ON episode_cache(show_key);

CREATE TABLE IF NOT EXISTS playback_positions (
    track_id TEXT PRIMARY KEY,
    position_secs REAL NOT NULL,
    duration_secs REAL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS show_settings (
    show_key TEXT PRIMARY KEY,
    playback_speed REAL,
    skip_intro_secs INTEGER NOT NULL DEFAULT 0,
    skip_outro_secs INTEGER NOT NULL DEFAULT 0,
    auto_download INTEGER NOT NULL DEFAULT 0,
    auto_queue INTEGER NOT NULL DEFAULT 0,
    keep_episodes INTEGER
);

CREATE TABLE IF NOT EXISTS offline_bundles (
    track_id TEXT PRIMARY KEY,
    chapters_json TEXT,
    transcript_text TEXT,
    show_notes_html TEXT,
    updated_at INTEGER NOT NULL
);
";

static DB_CONN: OnceLock<Mutex<rusqlite::Connection>> = OnceLock::new();

pub fn db_path() -> PathBuf {
    crate::platform::storage::data_dir()
        .join("nostr-blue")
        .join("downloads.db")
}

fn ensure_column(
    conn: &rusqlite::Connection,
    table: &str,
    col: &str,
    col_def: &str,
) -> Result<(), String> {
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({table})"))
        .map_err(|e| e.to_string())?;
    let existing: Vec<String> = stmt
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(|e| e.to_string())?
        .filter_map(|r| r.ok())
        .collect();
    if !existing.iter().any(|c| c == col) {
        conn.execute(
            &format!("ALTER TABLE {table} ADD COLUMN {col} {col_def}"),
            [],
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn open_and_migrate() -> Result<rusqlite::Connection, String> {
    let path = db_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let conn = rusqlite::Connection::open(&path).map_err(|e| e.to_string())?;
    conn.execute_batch(
        "PRAGMA journal_mode=WAL;
         PRAGMA synchronous=NORMAL;
         PRAGMA busy_timeout=5000;",
    )
    .map_err(|e| e.to_string())?;
    conn.execute_batch(SCHEMA_V2).map_err(|e| e.to_string())?;
    // Idempotent v1 -> v2 column upgrades on existing databases.
    ensure_column(&conn, "download_items", "artwork_path", "TEXT")?;
    ensure_column(&conn, "download_items", "last_played_at", "INTEGER")?;
    ensure_column(
        &conn,
        "download_items",
        "play_completed",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    Ok(conn)
}

fn get_pool() -> Result<&'static Mutex<rusqlite::Connection>, String> {
    if let Some(conn) = DB_CONN.get() {
        return Ok(conn);
    }
    let conn = open_and_migrate()?;
    let _ = DB_CONN.set(Mutex::new(conn));
    DB_CONN
        .get()
        .ok_or_else(|| "downloads DB pool initialization failed".to_string())
}

async fn with_db<F, T>(f: F) -> Result<T, String>
where
    F: FnOnce(&mut rusqlite::Connection) -> Result<T, String> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        let mutex = get_pool()?;
        let mut conn = mutex.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut conn)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Open the database and ensure the v2 schema exists. Called once at boot.
pub fn init_db() -> Result<(), String> {
    let _ = get_pool()?;
    Ok(())
}

const ITEM_COLUMNS: &str = "id, media_kind, status, remote_url, file_path, artwork_path, \
    bytes_downloaded, bytes_total, auto, created_at, completed_at, last_played_at, \
    play_completed, error, track_json";

fn row_to_item(row: &rusqlite::Row<'_>) -> rusqlite::Result<DownloadItem> {
    let track_json: String = row.get(14)?;
    let track = serde_json::from_str::<MusicTrack>(&track_json).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(14, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let auto: i64 = row.get(8)?;
    let play_completed: i64 = row.get(12)?;
    Ok(DownloadItem {
        id: row.get(0)?,
        kind: MediaKind::from_str_value(&row.get::<_, String>(1)?),
        status: DownloadStatus::from_str_value(&row.get::<_, String>(2)?),
        remote_url: row.get(3)?,
        file_path: row.get(4)?,
        artwork_path: row.get(5)?,
        bytes_downloaded: row.get::<_, i64>(6)?.max(0) as u64,
        bytes_total: row.get::<_, Option<i64>>(7)?.map(|v| v.max(0) as u64),
        auto: auto != 0,
        created_at: row.get::<_, i64>(9)?.max(0) as u64,
        completed_at: row.get::<_, Option<i64>>(10)?.map(|v| v.max(0) as u64),
        last_played_at: row.get::<_, Option<i64>>(11)?.map(|v| v.max(0) as u64),
        play_completed: play_completed != 0,
        error: row.get(13)?,
        track,
    })
}

fn exec_upsert_item(conn: &rusqlite::Connection, item: &DownloadItem) -> Result<(), String> {
    let track_json = serde_json::to_string(&item.track).map_err(|e| e.to_string())?;
    conn.execute(
        "INSERT OR REPLACE INTO download_items \
         (id, media_kind, status, remote_url, file_path, artwork_path, bytes_downloaded, \
          bytes_total, auto, created_at, completed_at, last_played_at, play_completed, error, track_json) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
        rusqlite::params![
            item.id,
            item.kind.as_str(),
            item.status.as_str(),
            item.remote_url,
            item.file_path,
            item.artwork_path,
            item.bytes_downloaded as i64,
            item.bytes_total.map(|v| v as i64),
            item.auto as i64,
            item.created_at as i64,
            item.completed_at.map(|v| v as i64),
            item.last_played_at.map(|v| v as i64),
            item.play_completed as i64,
            item.error,
            track_json,
        ],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

pub async fn upsert_item(item: &DownloadItem) -> Result<(), String> {
    let item = item.clone();
    with_db(move |conn| exec_upsert_item(conn, &item)).await
}

pub async fn upsert_items_batch(items: Vec<DownloadItem>) -> Result<(), String> {
    if items.is_empty() {
        return Ok(());
    }
    with_db(move |conn| {
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        for item in &items {
            exec_upsert_item(&tx, item)?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    })
    .await
}

pub async fn get_items() -> Result<Vec<DownloadItem>, String> {
    with_db(|conn| {
        let mut stmt = conn
            .prepare(&format!("SELECT {ITEM_COLUMNS} FROM download_items"))
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], row_to_item)
            .map_err(|e| e.to_string())?;
        let mut items = Vec::new();
        for row in rows {
            match row {
                Ok(item) => items.push(item),
                Err(e) => log::error!("downloads.db: skipping malformed row: {}", e),
            }
        }
        Ok(items)
    })
    .await
}

pub async fn delete_item(id: &str) -> Result<(), String> {
    let id = id.to_string();
    with_db(move |conn| {
        conn.execute("DELETE FROM download_items WHERE id = ?1", rusqlite::params![id])
            .map_err(|e| e.to_string())?;
        conn.execute("DELETE FROM offline_bundles WHERE track_id = ?1", rusqlite::params![id])
            .map_err(|e| e.to_string())?;
        Ok(())
    })
    .await
}

pub async fn mark_item_played(id: &str, played_at: u64) -> Result<(), String> {
    let id = id.to_string();
    with_db(move |conn| {
        conn.execute(
            "UPDATE download_items SET play_completed = 1, last_played_at = ?2 WHERE id = ?1",
            rusqlite::params![id, played_at as i64],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    })
    .await
}

pub async fn upsert_show(entry: &ShowCacheEntry, sub_json: Option<&str>) -> Result<(), String> {
    let entry = entry.clone();
    let sub_json = sub_json.map(|s| s.to_string());
    with_db(move |conn| {
        conn.execute(
            "INSERT OR REPLACE INTO show_cache \
             (show_key, title, image, feed_url, auto_download, last_synced_at, last_episode_date, sub_json) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            rusqlite::params![
                entry.show_key,
                entry.title,
                entry.image,
                entry.feed_url,
                entry.auto_download as i64,
                entry.last_synced_at.map(|v| v as i64),
                entry.last_episode_date.map(|v| v as i64),
                sub_json,
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    })
    .await
}

pub async fn get_shows() -> Result<Vec<(ShowCacheEntry, Option<String>)>, String> {
    with_db(|conn| {
        let mut stmt = conn
            .prepare("SELECT show_key, title, image, feed_url, auto_download, last_synced_at, last_episode_date, sub_json FROM show_cache")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    ShowCacheEntry {
                        show_key: row.get(0)?,
                        title: row.get(1)?,
                        image: row.get(2)?,
                        feed_url: row.get(3)?,
                        auto_download: row.get::<_, i64>(4)? != 0,
                        last_synced_at: row.get::<_, Option<i64>>(5)?.map(|v| v.max(0) as u64),
                        last_episode_date: row.get::<_, Option<i64>>(6)?.map(|v| v.max(0) as u64),
                    },
                    row.get::<_, Option<String>>(7)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        Ok(rows.filter_map(|r| r.ok()).collect())
    })
    .await
}

pub async fn upsert_episode(
    show_key: &str,
    track: &MusicTrack,
    published_at: Option<u64>,
) -> Result<(), String> {
    let show_key = show_key.to_string();
    let track_json = serde_json::to_string(track).map_err(|e| e.to_string())?;
    let episode_key = track.id.clone();
    with_db(move |conn| {
        conn.execute(
            "INSERT OR REPLACE INTO episode_cache (episode_key, show_key, track_json, published_at, downloaded) \
             VALUES (?1, ?2, ?3, ?4, \
                COALESCE((SELECT downloaded FROM episode_cache WHERE episode_key = ?1), 0))",
            rusqlite::params![episode_key, show_key, track_json, published_at.map(|v| v as i64)],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    })
    .await
}

pub async fn mark_episode_downloaded(episode_key: &str, downloaded: bool) -> Result<(), String> {
    let episode_key = episode_key.to_string();
    with_db(move |conn| {
        conn.execute(
            "UPDATE episode_cache SET downloaded = ?2 WHERE episode_key = ?1",
            rusqlite::params![episode_key, downloaded as i64],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    })
    .await
}

pub async fn save_position(
    track_id: &str,
    position_secs: f64,
    duration_secs: Option<f64>,
) -> Result<(), String> {
    let track_id = track_id.to_string();
    let now = now_secs();
    with_db(move |conn| {
        conn.execute(
            "INSERT OR REPLACE INTO playback_positions (track_id, position_secs, duration_secs, updated_at) \
             VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![track_id, position_secs, duration_secs, now as i64],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    })
    .await
}

pub async fn get_position(track_id: &str) -> Result<Option<PlaybackPosition>, String> {
    let track_id = track_id.to_string();
    with_db(move |conn| {
        conn.query_row(
            "SELECT position_secs, duration_secs, updated_at FROM playback_positions WHERE track_id = ?1",
            rusqlite::params![track_id],
            |row| {
                Ok(PlaybackPosition {
                    position_secs: row.get(0)?,
                    duration_secs: row.get(1)?,
                    updated_at: row.get::<_, i64>(2)?.max(0) as u64,
                })
            },
        )
        .map(Some)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(other.to_string()),
        })
    })
    .await
}

pub async fn delete_position(track_id: &str) -> Result<(), String> {
    let track_id = track_id.to_string();
    with_db(move |conn| {
        conn.execute(
            "DELETE FROM playback_positions WHERE track_id = ?1",
            rusqlite::params![track_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    })
    .await
}

#[allow(dead_code)]
pub async fn get_show_settings(show_key: &str) -> Result<Option<ShowSettings>, String> {
    let show_key = show_key.to_string();
    with_db(move |conn| {
        conn.query_row(
            "SELECT show_key, playback_speed, skip_intro_secs, skip_outro_secs, \
             auto_download, auto_queue, keep_episodes FROM show_settings WHERE show_key = ?1",
            rusqlite::params![show_key],
            |row| {
                Ok(ShowSettings {
                    show_key: row.get(0)?,
                    playback_speed: row.get(1)?,
                    skip_intro_secs: row.get::<_, i64>(2)?.max(0) as u32,
                    skip_outro_secs: row.get::<_, i64>(3)?.max(0) as u32,
                    auto_download: row.get::<_, i64>(4)? != 0,
                    auto_queue: row.get::<_, i64>(5)? != 0,
                    keep_episodes: row.get::<_, Option<i64>>(6)?.map(|v| v.max(0) as u32),
                })
            },
        )
        .map(Some)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(other.to_string()),
        })
    })
    .await
}

pub async fn get_all_show_settings() -> Result<Vec<ShowSettings>, String> {
    with_db(|conn| {
        let mut stmt = conn
            .prepare(
                "SELECT show_key, playback_speed, skip_intro_secs, skip_outro_secs, \
                 auto_download, auto_queue, keep_episodes FROM show_settings",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                Ok(ShowSettings {
                    show_key: row.get(0)?,
                    playback_speed: row.get(1)?,
                    skip_intro_secs: row.get::<_, i64>(2)?.max(0) as u32,
                    skip_outro_secs: row.get::<_, i64>(3)?.max(0) as u32,
                    auto_download: row.get::<_, i64>(4)? != 0,
                    auto_queue: row.get::<_, i64>(5)? != 0,
                    keep_episodes: row.get::<_, Option<i64>>(6)?.map(|v| v.max(0) as u32),
                })
            })
            .map_err(|e| e.to_string())?;
        Ok(rows.filter_map(|r| r.ok()).collect())
    })
    .await
}

#[allow(dead_code)]
pub async fn upsert_show_settings(settings: &ShowSettings) -> Result<(), String> {
    let settings = settings.clone();
    with_db(move |conn| {
        conn.execute(
            "INSERT OR REPLACE INTO show_settings \
             (show_key, playback_speed, skip_intro_secs, skip_outro_secs, auto_download, auto_queue, keep_episodes) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![
                settings.show_key,
                settings.playback_speed,
                settings.skip_intro_secs as i64,
                settings.skip_outro_secs as i64,
                settings.auto_download as i64,
                settings.auto_queue as i64,
                settings.keep_episodes.map(|v| v as i64),
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    })
    .await
}

pub async fn upsert_offline_bundle(bundle: &OfflineBundle) -> Result<(), String> {
    let bundle = bundle.clone();
    with_db(move |conn| {
        conn.execute(
            "INSERT OR REPLACE INTO offline_bundles \
             (track_id, chapters_json, transcript_text, show_notes_html, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![
                bundle.track_id,
                bundle.chapters_json,
                bundle.transcript_text,
                bundle.show_notes_html,
                bundle.updated_at as i64,
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    })
    .await
}

#[allow(dead_code)]
pub async fn get_offline_bundle(track_id: &str) -> Result<Option<OfflineBundle>, String> {
    let track_id = track_id.to_string();
    with_db(move |conn| {
        conn.query_row(
            "SELECT track_id, chapters_json, transcript_text, show_notes_html, updated_at \
             FROM offline_bundles WHERE track_id = ?1",
            rusqlite::params![track_id],
            |row| {
                Ok(OfflineBundle {
                    track_id: row.get(0)?,
                    chapters_json: row.get(1)?,
                    transcript_text: row.get(2)?,
                    show_notes_html: row.get(3)?,
                    updated_at: row.get::<_, i64>(4)?.max(0) as u64,
                })
            },
        )
        .map(Some)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(other.to_string()),
        })
    })
    .await
}
