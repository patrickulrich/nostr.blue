//! DeFlock ALPR Camera Cache Database
//!
//! The ALPR cameras fetched and the bounding boxes they were fetched for,
//! kept across sessions in IndexedDB.
//!
//! ## Storage Model
//!
//! - `cameras` store: key = `osm_id` (as string), value = serialized `AlprCamera` JSON
//! - `fetched_bboxes` store: key = `"{south},{west},{north},{east}"`, value = `CachedBbox`

#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code, unused_imports, unused_variables))]

use crate::platform::indexeddb::IdbKvDb;
use crate::services::deflock::AlprCamera;
use serde::{Deserialize, Serialize};

const DB_NAME: &str = "nostr_blue_deflock";
const DB_VERSION: u32 = 1;
const STORE_CAMERAS: &str = "cameras";
const STORE_BBOXES: &str = "fetched_bboxes";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CachedBbox {
    pub south: f64,
    pub west: f64,
    pub north: f64,
    pub east: f64,
}

/// The camera cache.
#[derive(Debug)]
pub struct DeflockCacheDb {
    db: IdbKvDb,
}

// The handle is kept in a process-wide `OnceLock` below. IndexedDB's
// connection is neither `Send` nor `Sync`, and the wasm executor is
// single-threaded, so a shared handle is equivalent to the per-task moves
// it replaced.
#[cfg(feature = "web")]
unsafe impl Send for DeflockCacheDb {}
#[cfg(feature = "web")]
unsafe impl Sync for DeflockCacheDb {}

impl DeflockCacheDb {
    pub async fn new() -> Result<Self, String> {
        let db = IdbKvDb::open(DB_NAME, DB_VERSION, &[STORE_CAMERAS, STORE_BBOXES], &[])
            .await
            .map_err(|e| format!("Failed to open deflock database: {e}"))?;
        log::info!("Deflock cache database initialized successfully");
        Ok(Self { db })
    }

    pub async fn bulk_insert_cameras(&self, cameras: &[AlprCamera]) -> Result<(), String> {
        let entries: Vec<(String, &AlprCamera)> =
            cameras.iter().map(|camera| (camera.osm_id.to_string(), camera)).collect();
        let entries: Vec<(&str, &AlprCamera)> =
            entries.iter().map(|(key, camera)| (key.as_str(), *camera)).collect();
        self.db.put_many_json(STORE_CAMERAS, &entries).await
    }

    pub async fn get_all_cameras(&self) -> Result<Vec<AlprCamera>, String> {
        self.db.get_all_json(STORE_CAMERAS).await
    }

    pub async fn insert_bbox(&self, bbox: &CachedBbox) -> Result<(), String> {
        let key = format!(
            "{},{},{},{}",
            bbox.south, bbox.west, bbox.north, bbox.east
        );
        self.db.put_json(STORE_BBOXES, &key, bbox).await
    }

    pub async fn get_all_bboxes(&self) -> Result<Vec<CachedBbox>, String> {
        self.db.get_all_json(STORE_BBOXES).await
    }

    /// Clear only the bbox coverage store (leaves cameras intact).
    /// Used by cache compaction after the in-memory containment-merge
    /// absorbs stored rows — keeps IndexedDB matching `FETCHED_BBOXES`.
    pub async fn clear_bboxes(&self) -> Result<(), String> {
        self.db.delete_all(&[STORE_BBOXES]).await
    }
}

/// Process-wide DB handle so callers don't re-open IndexedDB per operation
/// (the fire-and-forget persist task previously opened the database on
/// every Overpass response).
static DB_HANDLE: std::sync::OnceLock<DeflockCacheDb> = std::sync::OnceLock::new();

/// Get the shared DB handle, opening the database on first use.
pub async fn get_or_open() -> Result<&'static DeflockCacheDb, String> {
    if let Some(db) = DB_HANDLE.get() {
        return Ok(db);
    }
    let db = DeflockCacheDb::new().await?;
    // A concurrent opener may have won the race; OnceLock keeps the first.
    let _ = DB_HANDLE.set(db);
    Ok(DB_HANDLE.get().expect("DB handle was just set"))
}
