//! Cross-platform on-device offline map tile pack management (`.pmtiles`).
//!
//! - **Native (Linux Desktop & Android)**: stores `.pmtiles` archives under
//!   `data_dir()/nostr-blue/media/maps/<id>.pmtiles` and serves them to the
//!   WebView via the session-tokened HTTP 206 loopback server (`downloads::server`).
//! - **Web (WASM)**: stores `.pmtiles` archives in browser OPFS (with IndexedDB
//!   fallback) via `window.nbMapStorage` and reads byte ranges directly through
//!   the custom `OpfsSource` (`nb-opfs://<id>`) in `public/vendor/map/engine.js`.

use crate::platform::map::BasemapStyle;
use crate::platform::storage;
use crate::stores::settings_store::{self, AppSettingsStoreExt};
use dioxus::prelude::*;
use nostrblue_protocol::places::Bounds;
use nostrblue_services_api::pmtiles_extract::{
    self, ExtractPlan, PmtilesHeader, PmtilesTileType,
};
use serde::{Deserialize, Serialize};

const STORAGE_KEY: &str = "nostr_blue_map_packs_v1";

#[cfg(feature = "native")]
pub const MAX_MAP_PACK_BYTES: u64 = 512 * 1024 * 1024;
#[cfg(not(feature = "native"))]
pub const MAX_MAP_PACK_BYTES: u64 = 200 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MapPack {
    pub id: String,
    pub name: String,
    pub bounds: Option<Bounds>,
    pub min_zoom: u8,
    pub max_zoom: u8,
    pub bytes: u64,
    pub created_at: u64,
    #[serde(default)]
    pub source_url: Option<String>,
    #[serde(default)]
    pub tile_type: u8,
}

impl MapPack {
    pub fn is_raster(&self) -> bool {
        PmtilesTileType::from_u8(self.tile_type).is_raster()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MapDownloadProgress {
    pub label: String,
    pub fetched_bytes: u64,
    pub total_bytes: Option<u64>,
}

/// Device-local catalog of downloaded offline `.pmtiles` map packs.
pub static MAP_PACKS: GlobalSignal<Vec<MapPack>> = Signal::global(Vec::new);

/// Live progress indicator for an active map pack download/extraction.
pub static MAP_DOWNLOAD_PROGRESS: GlobalSignal<Option<MapDownloadProgress>> =
    Signal::global(|| None);

pub fn is_safe_pack_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn new_pack_id() -> String {
    let ts = crate::platform::timestamp::now_secs();
    let mut rnd = [0u8; 4];
    let _ = getrandom::getrandom(&mut rnd);
    format!("pack-{ts}-{}", hex::encode(rnd))
}

fn persist_packs(packs: &[MapPack]) {
    let _ = storage::set(STORAGE_KEY, packs);
}

/// Hydrate the offline map packs catalog from device-local storage.
pub fn init_map_packs() {
    let mut packs: Vec<MapPack> = storage::get(STORAGE_KEY).unwrap_or_default();
    packs.retain(|p| is_safe_pack_id(&p.id));
    #[cfg(feature = "native")]
    {
        let dir = maps_dir();
        packs.retain(|p| dir.join(format!("{}.pmtiles", p.id)).is_file());
    }
    *MAP_PACKS.write() = packs;
}

/// Total storage consumed by offline map packs on this device.
pub fn total_map_pack_bytes() -> u64 {
    MAP_PACKS.read().iter().map(|p| p.bytes).sum()
}

/// Resolve an offline pack ID into a MapLibre-loadable URL:
/// - Native: `http://127.0.0.1:{port}/{token}/maps/{id}.pmtiles`
/// - Web: `nb-opfs://{id}`
pub fn resolve_pack_url(pack_id: &str) -> Result<String, String> {
    if !is_safe_pack_id(pack_id) {
        return Err("Invalid offline map pack ID.".into());
    }
    #[cfg(feature = "native")]
    {
        let file = maps_dir().join(format!("{pack_id}.pmtiles"));
        if !file.is_file() {
            return Err("Offline map pack file is missing on this device.".into());
        }
        let rel = format!("maps/{pack_id}.pmtiles");
        super::server::local_url_for_rel(&rel)
            .ok_or_else(|| "Local offline tile server could not be started.".to_string())
    }
    #[cfg(not(feature = "native"))]
    {
        Ok(format!("nb-opfs://{pack_id}"))
    }
}

#[cfg(feature = "native")]
pub fn maps_dir() -> std::path::PathBuf {
    super::resolver::media_dir().join("maps")
}

fn check_network_policy() -> Result<(), String> {
    #[cfg(feature = "mobile_platform")]
    {
        if super::store::DOWNLOADS.read().settings.wifi_only
            && crate::platform::mobile::is_network_metered()
        {
            return Err(
                "Wi-Fi only downloads enabled. Connect to Wi-Fi or turn off Wi-Fi only in Settings → Downloads."
                    .into(),
            );
        }
    }
    Ok(())
}

#[cfg(feature = "native")]
async fn write_pack_bytes(id: &str, bytes: &[u8]) -> Result<(), String> {
    if !is_safe_pack_id(id) {
        return Err("Invalid pack ID".into());
    }
    let dir = maps_dir();
    let target = dir.join(format!("{id}.pmtiles"));
    let tmp = dir.join(format!("{id}.pmtiles.part"));
    let data = bytes.to_vec();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("Failed to create maps directory: {e}"))?;
        std::fs::write(&tmp, &data).map_err(|e| format!("Failed to write map pack: {e}"))?;
        std::fs::rename(&tmp, &target).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("Failed to finalize map pack: {e}")
        })?;
        Ok(())
    })
    .await
    .map_err(|e| format!("Map save task failed: {e}"))?
}

#[cfg(not(feature = "native"))]
async fn ensure_map_storage_js() -> Result<(), String> {
    let eval = dioxus::document::eval(
        r#"
if (!window.nbMapStorage) {
  window.nbMapLoader ??= new Promise((resolve, reject) => {
    const script = document.createElement("script");
    script.src = "/vendor/map/engine.js";
    script.onload = resolve;
    script.onerror = () => { window.nbMapLoader = null; reject(Error("Map storage assets unavailable")); };
    document.head.append(script);
  });
  await window.nbMapLoader;
}
return Boolean(window.nbMapStorage);
"#,
    );
    let ok = eval
        .await
        .map_err(|e| format!("Offline storage bridge unavailable: {e}"))?
        .as_bool()
        .unwrap_or(false);
    if !ok {
        return Err("Offline map storage is unavailable in this browser.".into());
    }
    Ok(())
}

#[cfg(not(feature = "native"))]
async fn write_pack_bytes(id: &str, bytes: &[u8]) -> Result<(), String> {
    use base64::Engine as _;
    if !is_safe_pack_id(id) {
        return Err("Invalid pack ID".into());
    }
    ensure_map_storage_js().await?;
    let mut begin = dioxus::document::eval(
        r#"
const [id] = await dioxus.recv();
try {
  await window.nbMapStorage.beginWrite(id);
  dioxus.send("");
} catch (e) {
  dioxus.send(String(e));
}
"#,
    );
    begin.send((id.to_string(),)).map_err(|e| e.to_string())?;
    let err: String = begin.recv().await.map_err(|e| e.to_string())?;
    if !err.is_empty() {
        return Err(err);
    }

    // Write in 512 KiB chunks to keep JS bridge messages responsive and bounded.
    const CHUNK_SIZE: usize = 512 * 1024;
    for chunk in bytes.chunks(CHUNK_SIZE) {
        let b64 = base64::engine::general_purpose::STANDARD.encode(chunk);
        let mut append = dioxus::document::eval(
            r#"
const [id, b64] = await dioxus.recv();
try {
  await window.nbMapStorage.appendChunk(id, b64);
  dioxus.send("");
} catch (e) {
  dioxus.send(String(e));
}
"#,
        );
        append
            .send((id.to_string(), b64))
            .map_err(|e| e.to_string())?;
        let err: String = append.recv().await.map_err(|e| e.to_string())?;
        if !err.is_empty() {
            let abort = dioxus::document::eval(
                r#"const [id] = await dioxus.recv(); await window.nbMapStorage?.abortWrite(id);"#,
            );
            let _ = abort.send((id.to_string(),));
            return Err(err);
        }
    }

    let mut finish = dioxus::document::eval(
        r#"
const [id] = await dioxus.recv();
try {
  await window.nbMapStorage.finishWrite(id);
  dioxus.send("");
} catch (e) {
  dioxus.send(String(e));
}
"#,
    );
    finish.send((id.to_string(),)).map_err(|e| e.to_string())?;
    let err: String = finish.recv().await.map_err(|e| e.to_string())?;
    if !err.is_empty() {
        return Err(err);
    }
    Ok(())
}

#[cfg(feature = "native")]
async fn remove_pack_bytes(id: &str) -> Result<(), String> {
    if !is_safe_pack_id(id) {
        return Err("Invalid pack ID".into());
    }
    let path = maps_dir().join(format!("{id}.pmtiles"));
    tokio::task::spawn_blocking(move || {
        if path.exists() {
            std::fs::remove_file(&path).map_err(|e| format!("Failed to delete map pack: {e}"))?;
        }
        Ok(())
    })
    .await
    .map_err(|e| format!("Delete task failed: {e}"))?
}

#[cfg(not(feature = "native"))]
async fn remove_pack_bytes(id: &str) -> Result<(), String> {
    if !is_safe_pack_id(id) {
        return Err("Invalid pack ID".into());
    }
    if ensure_map_storage_js().await.is_ok() {
        let mut eval = dioxus::document::eval(
            r#"
const [id] = await dioxus.recv();
await window.nbMapStorage?.deletePack(id);
dioxus.send(true);
"#,
        );
        let _ = eval.send((id.to_string(),));
        let _ = eval.recv::<bool>().await;
    }
    Ok(())
}

fn register_saved_pack(
    id: String,
    name: String,
    header: &PmtilesHeader,
    bytes_len: u64,
    source_url: Option<String>,
) -> MapPack {
    let trimmed = name.trim();
    let display_name = if trimmed.is_empty() {
        "Offline map pack".to_string()
    } else {
        trimmed.chars().take(80).collect()
    };
    let pack = MapPack {
        id,
        name: display_name,
        bounds: header.bounds(),
        min_zoom: header.min_zoom,
        max_zoom: header.max_zoom,
        bytes: bytes_len,
        created_at: crate::platform::timestamp::now_secs(),
        source_url,
        tile_type: header.tile_type as u8,
    };
    let mut packs = MAP_PACKS.write();
    packs.retain(|p| p.id != pack.id);
    packs.insert(0, pack.clone());
    persist_packs(&packs);
    pack
}

/// Import a user-selected local `.pmtiles` file into on-device offline storage.
pub async fn import_local_bytes(name: String, bytes: Vec<u8>) -> Result<MapPack, String> {
    if bytes.len() as u64 > MAX_MAP_PACK_BYTES {
        return Err(format!(
            "File exceeds the {:.0} MB offline pack limit.",
            MAX_MAP_PACK_BYTES as f64 / (1024.0 * 1024.0)
        ));
    }
    let header = pmtiles_extract::parse_header(&bytes)?;
    let id = new_pack_id();
    *MAP_DOWNLOAD_PROGRESS.write() = Some(MapDownloadProgress {
        label: format!("Saving {name}…"),
        fetched_bytes: bytes.len() as u64,
        total_bytes: Some(bytes.len() as u64),
    });
    let res = write_pack_bytes(&id, &bytes).await;
    *MAP_DOWNLOAD_PROGRESS.write() = None;
    res?;
    Ok(register_saved_pack(
        id,
        name,
        &header,
        bytes.len() as u64,
        None,
    ))
}

/// Download a direct regional `.pmtiles` URL and save it to on-device storage.
pub async fn download_direct_url(name: String, url: String) -> Result<MapPack, String> {
    check_network_policy()?;
    let url = url.trim().to_string();
    crate::platform::http::validate_outbound_url(&url, false)?;
    *MAP_DOWNLOAD_PROGRESS.write() = Some(MapDownloadProgress {
        label: format!("Downloading {name}…"),
        fetched_bytes: 0,
        total_bytes: None,
    });
    let label_copy = format!("Downloading {name}…");
    let dl = pmtiles_extract::download_direct_pmtiles(&url, MAX_MAP_PACK_BYTES, |got, total| {
        *MAP_DOWNLOAD_PROGRESS.write() = Some(MapDownloadProgress {
            label: label_copy.clone(),
            fetched_bytes: got,
            total_bytes: total,
        });
    })
    .await;
    let (header, bytes) = match dl {
        Ok(v) => v,
        Err(e) => {
            *MAP_DOWNLOAD_PROGRESS.write() = None;
            return Err(e);
        }
    };
    let id = new_pack_id();
    *MAP_DOWNLOAD_PROGRESS.write() = Some(MapDownloadProgress {
        label: format!("Saving {name}…"),
        fetched_bytes: bytes.len() as u64,
        total_bytes: Some(bytes.len() as u64),
    });
    let save = write_pack_bytes(&id, &bytes).await;
    *MAP_DOWNLOAD_PROGRESS.write() = None;
    save?;
    Ok(register_saved_pack(
        id,
        name,
        &header,
        bytes.len() as u64,
        Some(url),
    ))
}

/// Plan a bounding-box extraction from a remote `.pmtiles` archive (fetches only
/// header and overlapping directories to report exact tile count and byte size).
pub async fn plan_area_extract(
    source_url: String,
    bounds: Bounds,
    min_zoom: u8,
    max_zoom: u8,
) -> Result<ExtractPlan, String> {
    check_network_policy()?;
    let url = source_url.trim();
    crate::platform::http::validate_outbound_url(url, false)?;
    pmtiles_extract::plan_bbox_extract(url, bounds, min_zoom, max_zoom).await
}

/// Execute a planned bounding-box extraction and save the assembled `.pmtiles` pack.
pub async fn download_area_extract(name: String, plan: ExtractPlan) -> Result<MapPack, String> {
    check_network_policy()?;
    let label_copy = format!("Extracting {name}…");
    *MAP_DOWNLOAD_PROGRESS.write() = Some(MapDownloadProgress {
        label: label_copy.clone(),
        fetched_bytes: 0,
        total_bytes: Some(plan.estimated_bytes),
    });
    let extracted = pmtiles_extract::execute_extract(&plan, MAX_MAP_PACK_BYTES, |prog| {
        *MAP_DOWNLOAD_PROGRESS.write() = Some(MapDownloadProgress {
            label: format!(
                "{label_copy} ({}/{})",
                prog.completed_batches, prog.total_batches
            ),
            fetched_bytes: prog.bytes_fetched,
            total_bytes: Some(prog.total_bytes.max(1)),
        });
    })
    .await;
    let bytes = match extracted {
        Ok(b) => b,
        Err(e) => {
            *MAP_DOWNLOAD_PROGRESS.write() = None;
            return Err(e);
        }
    };
    let header = pmtiles_extract::parse_header(&bytes)?;
    let id = new_pack_id();
    *MAP_DOWNLOAD_PROGRESS.write() = Some(MapDownloadProgress {
        label: format!("Saving {name}…"),
        fetched_bytes: bytes.len() as u64,
        total_bytes: Some(bytes.len() as u64),
    });
    let save = write_pack_bytes(&id, &bytes).await;
    *MAP_DOWNLOAD_PROGRESS.write() = None;
    save?;
    Ok(register_saved_pack(
        id,
        name,
        &header,
        bytes.len() as u64,
        Some(plan.source_url),
    ))
}

/// Delete a downloaded offline map pack and fall back to Auto basemap if active.
pub async fn delete_pack(id: &str) -> Result<(), String> {
    remove_pack_bytes(id).await?;
    {
        let mut packs = MAP_PACKS.write();
        packs.retain(|p| p.id != id);
        persist_packs(&packs);
    }
    let active_deleted = matches!(
        &settings_store::SETTINGS.resolve().maps().read().basemap,
        BasemapStyle::OfflinePack(active) if active == id
    );
    if active_deleted {
        settings_store::update_maps(|m| m.basemap = BasemapStyle::Auto).await;
    }
    Ok(())
}

/// Switch the active map basemap to a downloaded offline pack.
pub async fn use_pack_as_basemap(id: String) -> Result<(), String> {
    if !is_safe_pack_id(&id) {
        return Err("Invalid offline map pack ID".into());
    }
    if !MAP_PACKS.read().iter().any(|p| p.id == id) {
        return Err("Offline map pack not found".into());
    }
    settings_store::update_maps(move |m| m.basemap = BasemapStyle::OfflinePack(id)).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_id_validation_rejects_traversal() {
        assert!(is_safe_pack_id("pack-1700000000-ab12cd34"));
        assert!(is_safe_pack_id("my_region_01"));
        assert!(!is_safe_pack_id(""));
        assert!(!is_safe_pack_id("../etc/passwd"));
        assert!(!is_safe_pack_id("a/b"));
        assert!(!is_safe_pack_id("pack.pmtiles"));
    }
}
