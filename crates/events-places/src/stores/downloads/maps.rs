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
use std::sync::atomic::{AtomicBool, Ordering};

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

static MAP_PACKS_INITIALIZED: AtomicBool = AtomicBool::new(false);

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
    let changed = *MAP_PACKS.peek() != packs;
    if changed {
        *MAP_PACKS.write() = packs;
    }
    MAP_PACKS_INITIALIZED.store(true, Ordering::Release);
}

/// Idempotently hydrate `MAP_PACKS` from device-local storage once per session
/// before reading or mutating the catalog (for example when `/settings/downloads`
/// mounts before `/maps`, `/places`, or `/events`).
pub fn ensure_map_packs_initialized() {
    if MAP_PACKS_INITIALIZED.load(Ordering::Acquire) {
        return;
    }
    init_map_packs();
}

/// Total storage consumed by offline map packs on this device.
pub fn total_map_pack_bytes() -> u64 {
    ensure_map_packs_initialized();
    MAP_PACKS.read().iter().map(|p| p.bytes).sum()
}

#[cfg(feature = "native")]
fn resolve_pack_url_with_port(
    pack_id: &str,
    maps_root: &std::path::Path,
    port: Option<&dyn crate::lifecycle::DownloadsRuntimePort>,
) -> Result<String, String> {
    if !is_safe_pack_id(pack_id) {
        return Err("Invalid offline map pack ID.".into());
    }
    let file = maps_root.join(format!("{pack_id}.pmtiles"));
    if !file.is_file() {
        return Err("Offline map pack file is missing on this device.".into());
    }
    let rel = format!("maps/{pack_id}.pmtiles");
    port.and_then(|p| p.local_url_for_rel(&rel))
        .ok_or_else(|| "Local offline tile server could not be started.".to_string())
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
        let port = crate::lifecycle::downloads_runtime_port();
        resolve_pack_url_with_port(pack_id, &maps_dir(), port.as_deref())
    }
    #[cfg(not(feature = "native"))]
    {
        Ok(format!("nb-opfs://{pack_id}"))
    }
}

#[cfg(feature = "native")]
pub fn maps_dir() -> std::path::PathBuf {
    crate::lifecycle::downloads_runtime_port()
        .map(|p| p.media_dir())
        .unwrap_or_else(|| crate::platform::storage::data_dir().join("nostr-blue").join("media"))
        .join("maps")
}

/// Evaluate whether an offline map download is permitted on the current network.
///
/// Fails closed (`require_wifi = true`) whenever the downloads runtime port has
/// not been registered yet so a metered download can never bypass the user's
/// Wi-Fi-only policy on cold boot.
#[cfg_attr(not(any(feature = "mobile_platform", test)), allow(dead_code))]
fn evaluate_network_policy(wifi_only: Option<bool>, is_metered: bool) -> Result<(), String> {
    let require_wifi = wifi_only.unwrap_or(true);
    if require_wifi && is_metered {
        return Err(
            "Wi-Fi only downloads enabled. Connect to Wi-Fi or turn off Wi-Fi only in Settings → Downloads."
                .into(),
        );
    }
    Ok(())
}

fn check_network_policy() -> Result<(), String> {
    #[cfg(feature = "mobile_platform")]
    {
        let wifi_only = crate::lifecycle::downloads_runtime_port().map(|p| p.is_wifi_only());
        evaluate_network_policy(wifi_only, crate::platform::mobile::is_network_metered())
    }
    #[cfg(not(feature = "mobile_platform"))]
    Ok(())
}

struct MapProgressGuard;

impl Drop for MapProgressGuard {
    fn drop(&mut self) {
        *MAP_DOWNLOAD_PROGRESS.write() = None;
    }
}

#[cfg(feature = "native")]
async fn write_pack_bytes(id: &str, data: Vec<u8>) -> Result<(), String> {
    if !is_safe_pack_id(id) {
        return Err("Invalid pack ID".into());
    }
    let dir = maps_dir();
    let target = dir.join(format!("{id}.pmtiles"));
    let tmp = dir.join(format!("{id}.pmtiles.part"));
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

/// Stream a direct `.pmtiles` URL straight to `{id}.pmtiles.part` on native
/// targets so large map packs never buffer hundreds of megabytes in RAM.
#[cfg(feature = "native")]
async fn stream_direct_pmtiles_to_disk<F>(
    id: &str,
    url: &str,
    max_bytes: u64,
    mut on_progress: F,
) -> Result<(PmtilesHeader, u64), String>
where
    F: FnMut(u64, Option<u64>),
{
    use futures::StreamExt;
    use tokio::io::AsyncWriteExt;

    if !is_safe_pack_id(id) {
        return Err("Invalid pack ID".into());
    }
    crate::platform::http::validate_outbound_url(url, false)?;
    let client = crate::platform::http::download_http_client()?;
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("Download failed: {}", e.without_url()))?;
    if !resp.status().is_success() {
        return Err(format!("Server returned HTTP {}", resp.status()));
    }
    let total = resp.content_length();
    if let Some(len) = total
        && len > max_bytes
    {
        return Err(format!(
            "Archive ({:.1} MB) exceeds the {:.0} MB download limit",
            len as f64 / (1024.0 * 1024.0),
            max_bytes as f64 / (1024.0 * 1024.0),
        ));
    }

    let dir = maps_dir();
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| format!("Failed to create maps directory: {e}"))?;
    let target = dir.join(format!("{id}.pmtiles"));
    let tmp = dir.join(format!("{id}.pmtiles.part"));
    let mut file = tokio::fs::File::create(&tmp)
        .await
        .map_err(|e| format!("Failed to create map pack file: {e}"))?;

    let mut header_buf = Vec::with_capacity(pmtiles_extract::PMTILES_HEADER_SIZE);
    let mut header: Option<PmtilesHeader> = None;
    let mut written: u64 = 0;
    let mut stream = resp.bytes_stream();

    let res: Result<PmtilesHeader, String> = async {
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| format!("Download interrupted: {}", e.without_url()))?;
            let next_written = written
                .checked_add(chunk.len() as u64)
                .ok_or_else(|| "Archive size overflow".to_string())?;
            if next_written > max_bytes {
                return Err(format!(
                    "Archive exceeded {:.0} MB download limit",
                    max_bytes as f64 / (1024.0 * 1024.0)
                ));
            }
            if header_buf.len() < pmtiles_extract::PMTILES_HEADER_SIZE {
                let need = pmtiles_extract::PMTILES_HEADER_SIZE - header_buf.len();
                header_buf.extend_from_slice(&chunk[..chunk.len().min(need)]);
                if header_buf.len() >= pmtiles_extract::PMTILES_HEADER_SIZE && header.is_none() {
                    header = Some(pmtiles_extract::parse_header(&header_buf)?);
                }
            }
            file.write_all(&chunk)
                .await
                .map_err(|e| format!("Failed writing map pack: {e}"))?;
            written = next_written;
            on_progress(written, total);
        }
        file.flush()
            .await
            .map_err(|e| format!("Failed flushing map pack: {e}"))?;
        let parsed = match header {
            Some(h) => h,
            None => pmtiles_extract::parse_header(&header_buf)?,
        };
        Ok(parsed)
    }
    .await;

    drop(file);
    match res {
        Ok(parsed) => {
            tokio::fs::rename(&tmp, &target).await.map_err(|e| {
                let _ = std::fs::remove_file(&tmp);
                format!("Failed to finalize map pack: {e}")
            })?;
            Ok((parsed, written))
        }
        Err(e) => {
            let _ = tokio::fs::remove_file(&tmp).await;
            Err(e)
        }
    }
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
async fn write_pack_bytes(id: &str, bytes: Vec<u8>) -> Result<(), String> {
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
            abort_web_write(id).await;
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
        abort_web_write(id).await;
        return Err(err);
    }
    Ok(())
}

#[cfg(not(feature = "native"))]
async fn abort_web_write(id: &str) {
    let mut abort = dioxus::document::eval(
        r#"
const [id] = await dioxus.recv();
try {
  await window.nbMapStorage?.abortWrite(id);
} catch (_) {}
dioxus.send(true);
"#,
    );
    if abort.send((id.to_string(),)).is_ok() {
        let _ = abort.recv::<bool>().await;
    }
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
    ensure_map_packs_initialized();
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
    let bytes_len = bytes.len() as u64;
    let _progress_guard = MapProgressGuard;
    *MAP_DOWNLOAD_PROGRESS.write() = Some(MapDownloadProgress {
        label: format!("Saving {name}…"),
        fetched_bytes: bytes_len,
        total_bytes: Some(bytes_len),
    });
    write_pack_bytes(&id, bytes).await?;
    Ok(register_saved_pack(id, name, &header, bytes_len, None))
}

/// Download a direct regional `.pmtiles` URL and save it to on-device storage.
pub async fn download_direct_url(name: String, url: String) -> Result<MapPack, String> {
    check_network_policy()?;
    let url = url.trim().to_string();
    crate::platform::http::validate_outbound_url(&url, false)?;
    let id = new_pack_id();
    let _progress_guard = MapProgressGuard;
    *MAP_DOWNLOAD_PROGRESS.write() = Some(MapDownloadProgress {
        label: format!("Downloading {name}…"),
        fetched_bytes: 0,
        total_bytes: None,
    });
    let label_copy = format!("Downloading {name}…");
    #[cfg(feature = "native")]
    let (header, bytes_len) = stream_direct_pmtiles_to_disk(&id, &url, MAX_MAP_PACK_BYTES, |got, total| {
        *MAP_DOWNLOAD_PROGRESS.write() = Some(MapDownloadProgress {
            label: label_copy.clone(),
            fetched_bytes: got,
            total_bytes: total,
        });
    })
    .await?;
    #[cfg(not(feature = "native"))]
    let (header, bytes_len) = {
        let (header, bytes) = pmtiles_extract::download_direct_pmtiles(
            &url,
            MAX_MAP_PACK_BYTES,
            |got, total| {
                *MAP_DOWNLOAD_PROGRESS.write() = Some(MapDownloadProgress {
                    label: label_copy.clone(),
                    fetched_bytes: got,
                    total_bytes: total,
                });
            },
        )
        .await?;
        let len = bytes.len() as u64;
        *MAP_DOWNLOAD_PROGRESS.write() = Some(MapDownloadProgress {
            label: format!("Saving {name}…"),
            fetched_bytes: len,
            total_bytes: Some(len),
        });
        write_pack_bytes(&id, bytes).await?;
        (header, len)
    };
    Ok(register_saved_pack(id, name, &header, bytes_len, Some(url)))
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
    let _progress_guard = MapProgressGuard;
    let label_copy = format!("Extracting {name}…");
    *MAP_DOWNLOAD_PROGRESS.write() = Some(MapDownloadProgress {
        label: label_copy.clone(),
        fetched_bytes: 0,
        total_bytes: Some(plan.estimated_bytes),
    });
    let bytes = pmtiles_extract::execute_extract(&plan, MAX_MAP_PACK_BYTES, |prog| {
        *MAP_DOWNLOAD_PROGRESS.write() = Some(MapDownloadProgress {
            label: format!(
                "{label_copy} ({}/{})",
                prog.completed_batches, prog.total_batches
            ),
            fetched_bytes: prog.bytes_fetched,
            total_bytes: Some(prog.total_bytes.max(1)),
        });
    })
    .await?;
    let header = pmtiles_extract::parse_header(&bytes)?;
    let id = new_pack_id();
    let bytes_len = bytes.len() as u64;
    *MAP_DOWNLOAD_PROGRESS.write() = Some(MapDownloadProgress {
        label: format!("Saving {name}…"),
        fetched_bytes: bytes_len,
        total_bytes: Some(bytes_len),
    });
    write_pack_bytes(&id, bytes).await?;
    Ok(register_saved_pack(
        id,
        name,
        &header,
        bytes_len,
        Some(plan.source_url),
    ))
}

/// Delete a downloaded offline map pack and fall back to Auto basemap if active.
pub async fn delete_pack(id: &str) -> Result<(), String> {
    ensure_map_packs_initialized();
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
    ensure_map_packs_initialized();
    if !MAP_PACKS.read().iter().any(|p| p.id == id) {
        return Err("Offline map pack not found".into());
    }
    settings_store::update_maps(move |m| m.basemap = BasemapStyle::OfflinePack(id)).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_MAP_PACKS_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn pack_id_validation_rejects_traversal() {
        assert!(is_safe_pack_id("pack-1700000000-ab12cd34"));
        assert!(is_safe_pack_id("my_region_01"));
        assert!(!is_safe_pack_id(""));
        assert!(!is_safe_pack_id("../etc/passwd"));
        assert!(!is_safe_pack_id("a/b"));
        assert!(!is_safe_pack_id("pack.pmtiles"));
    }

    #[test]
    fn evaluate_network_policy_fails_closed_when_port_missing_on_metered_network() {
        // Missing runtime port must fail closed on metered connections.
        assert!(evaluate_network_policy(None, true).is_err());
        // Explicit wifi-only policy blocks metered downloads.
        assert!(evaluate_network_policy(Some(true), true).is_err());
        // Explicit opt-out allows metered downloads.
        assert!(evaluate_network_policy(Some(false), true).is_ok());
        // Unmetered (Wi-Fi) downloads are always allowed.
        assert!(evaluate_network_policy(None, false).is_ok());
        assert!(evaluate_network_policy(Some(true), false).is_ok());
        assert!(evaluate_network_policy(Some(false), false).is_ok());
    }

    #[test]
    fn ensure_map_packs_initialized_marks_catalog_hydrated_once() {
        let _lock = TEST_MAP_PACKS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());
        MAP_PACKS_INITIALIZED.store(false, Ordering::SeqCst);
        ensure_map_packs_initialized();
        assert!(MAP_PACKS_INITIALIZED.load(Ordering::Acquire));
        // Subsequent calls are idempotent no-ops and preserve in-memory entries.
        let seeded = MapPack {
            id: "pack-test-idempotent".to_string(),
            name: "Idempotent".to_string(),
            bounds: None,
            min_zoom: 0,
            max_zoom: 8,
            bytes: 1234,
            created_at: 1,
            source_url: None,
            tile_type: PmtilesTileType::Mvt as u8,
        };
        *MAP_PACKS.write() = vec![seeded.clone()];
        ensure_map_packs_initialized();
        assert_eq!(*MAP_PACKS.peek(), vec![seeded]);
    }

    #[cfg(feature = "native")]
    #[test]
    fn register_saved_pack_hydrates_existing_packs_before_persisting() {
        use nostrblue_services_api::pmtiles_extract::PmtilesCompression;

        let _lock = TEST_MAP_PACKS_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());

        let prev_storage = storage::get::<Vec<MapPack>>(STORAGE_KEY).ok();
        let pid = std::process::id();
        let existing_id = format!("pack-test-existing-{pid}");
        let new_id = format!("pack-test-new-{pid}");
        let dir = maps_dir();
        std::fs::create_dir_all(&dir).expect("create maps dir");
        let existing_file = dir.join(format!("{existing_id}.pmtiles"));
        let new_file = dir.join(format!("{new_id}.pmtiles"));
        std::fs::write(&existing_file, b"pmtiles-existing").expect("write existing pack");
        std::fs::write(&new_file, b"pmtiles-new").expect("write new pack");

        struct Cleanup {
            prev: Option<Vec<MapPack>>,
            files: Vec<std::path::PathBuf>,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                for f in &self.files {
                    let _ = std::fs::remove_file(f);
                }
                match &self.prev {
                    Some(prev) => {
                        let _ = storage::set(STORAGE_KEY, prev);
                    }
                    None => {
                        let _ = storage::delete(STORAGE_KEY);
                    }
                }
                MAP_PACKS_INITIALIZED.store(false, Ordering::SeqCst);
            }
        }
        let _cleanup = Cleanup {
            prev: prev_storage,
            files: vec![existing_file, new_file],
        };

        let existing_pack = MapPack {
            id: existing_id.clone(),
            name: "Existing Region".to_string(),
            bounds: None,
            min_zoom: 0,
            max_zoom: 10,
            bytes: 4096,
            created_at: 100,
            source_url: None,
            tile_type: PmtilesTileType::Mvt as u8,
        };
        storage::set(STORAGE_KEY, std::slice::from_ref(&existing_pack))
            .expect("seed persisted packs");

        // Simulate cold boot directly to /settings/downloads: MAP_PACKS is empty
        // and MAP_PACKS_INITIALIZED is false.
        *MAP_PACKS.write() = Vec::new();
        MAP_PACKS_INITIALIZED.store(false, Ordering::SeqCst);

        let header = PmtilesHeader {
            spec_version: 3,
            root_dir_offset: 127,
            root_dir_length: 0,
            json_metadata_offset: 127,
            json_metadata_length: 0,
            leaf_dirs_offset: 127,
            leaf_dirs_length: 0,
            tile_data_offset: 127,
            tile_data_length: 0,
            addressed_tiles_count: 1,
            tile_entries_count: 1,
            tile_contents_count: 1,
            clustered: true,
            internal_compression: PmtilesCompression::Gzip,
            tile_compression: PmtilesCompression::Gzip,
            tile_type: PmtilesTileType::Mvt,
            min_zoom: 0,
            max_zoom: 12,
            min_lon: -10.0,
            min_lat: 40.0,
            max_lon: 10.0,
            max_lat: 55.0,
            center_zoom: 5,
            center_lon: 0.0,
            center_lat: 47.5,
        };
        let saved = register_saved_pack(new_id.clone(), "New Region".to_string(), &header, 8192, None);
        assert_eq!(saved.id, new_id);

        let in_mem = MAP_PACKS.peek().clone();
        assert!(
            in_mem.iter().any(|p| p.id == existing_id),
            "pre-existing pack must survive register_saved_pack after cold boot"
        );
        assert!(in_mem.iter().any(|p| p.id == new_id));

        let persisted: Vec<MapPack> = storage::get(STORAGE_KEY).expect("read persisted packs");
        assert!(persisted.iter().any(|p| p.id == existing_id));
        assert!(persisted.iter().any(|p| p.id == new_id));
    }

    #[cfg(feature = "native")]
    #[test]
    fn resolve_pack_url_with_port_succeeds_when_port_registered_and_fails_when_absent() {
        struct StubPort {
            dir: std::path::PathBuf,
        }
        impl crate::lifecycle::DownloadsRuntimePort for StubPort {
            fn local_url_for_rel(&self, rel: &str) -> Option<String> {
                Some(format!("http://127.0.0.1:43210/tok/{rel}"))
            }
            fn media_dir(&self) -> std::path::PathBuf {
                self.dir.clone()
            }
            fn is_wifi_only(&self) -> bool {
                true
            }
        }

        let tmp = std::env::temp_dir().join(format!(
            "nostrblue-maps-port-test-{}",
            std::process::id()
        ));
        let maps_root = tmp.join("maps");
        std::fs::create_dir_all(&maps_root).expect("create temp maps dir");
        let pack_file = maps_root.join("pack-stub.pmtiles");
        std::fs::write(&pack_file, b"pmtiles").expect("write temp pack");

        let stub = StubPort { dir: tmp.clone() };
        let url = resolve_pack_url_with_port("pack-stub", &maps_root, Some(&stub))
            .expect("registered port resolves local pack URL");
        assert_eq!(url, "http://127.0.0.1:43210/tok/maps/pack-stub.pmtiles");

        let missing = resolve_pack_url_with_port("pack-stub", &maps_root, None);
        assert!(missing.is_err());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
