//! Pure-Rust PMTiles v3 reader, bounding-box planner, and offline archive builder.
//!
//! Implements the Protomaps PMTiles v3 binary specification (127-byte header,
//! Hilbert-curve tile IDs, delta/varint run-length directories, gzip internal
//! compression, and content-deduplicated clustered tile data) so nostr.blue can:
//! - Inspect any local or remote `.pmtiles` archive (bounds, zoom range, metadata)
//! - Plan an exact bounding-box extraction from a remote `.pmtiles` archive using
//!   only HTTP Range requests over the header and overlapping leaf directories
//! - Extract and assemble a standalone, clustered `.pmtiles` v3 file for offline use.

use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use nostrblue_protocol::places::Bounds;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};

pub const PMTILES_HEADER_SIZE: usize = 127;
const MAX_ROOT_DIR_BYTES: usize = 16_384 - PMTILES_HEADER_SIZE;
pub const MAX_EXTRACT_TILES: usize = 25_000;
const COALESCE_GAP_BYTES: u64 = 64 * 1024;
const MAX_COALESCE_CHUNK_BYTES: u64 = 2 * 1024 * 1024;
/// Hard ceiling for decompressed internal PMTiles directories / JSON metadata (16 MiB).
const MAX_INTERNAL_DECOMPRESSED_BYTES: usize = 16 * 1024 * 1024;
/// Hard ceiling for a single HTTP Range response (16 MiB).
const MAX_RANGE_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
/// Hard ceiling for directory entries in a single PMTiles directory.
const MAX_DIRECTORY_ENTRIES: usize = 500_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum PmtilesCompression {
    Unknown = 0,
    None = 1,
    Gzip = 2,
    Brotli = 3,
    Zstd = 4,
}

impl PmtilesCompression {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::None,
            2 => Self::Gzip,
            3 => Self::Brotli,
            4 => Self::Zstd,
            _ => Self::Unknown,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum PmtilesTileType {
    Unknown = 0,
    Mvt = 1,
    Png = 2,
    Jpeg = 3,
    Webp = 4,
    Avif = 5,
    Mlt = 6,
}

impl PmtilesTileType {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Mvt,
            2 => Self::Png,
            3 => Self::Jpeg,
            4 => Self::Webp,
            5 => Self::Avif,
            6 => Self::Mlt,
            _ => Self::Unknown,
        }
    }

    pub fn is_raster(self) -> bool {
        matches!(self, Self::Png | Self::Jpeg | Self::Webp | Self::Avif)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PmtilesHeader {
    pub spec_version: u8,
    pub root_dir_offset: u64,
    pub root_dir_length: u64,
    pub json_metadata_offset: u64,
    pub json_metadata_length: u64,
    pub leaf_dirs_offset: u64,
    pub leaf_dirs_length: u64,
    pub tile_data_offset: u64,
    pub tile_data_length: u64,
    pub addressed_tiles_count: u64,
    pub tile_entries_count: u64,
    pub tile_contents_count: u64,
    pub clustered: bool,
    pub internal_compression: PmtilesCompression,
    pub tile_compression: PmtilesCompression,
    pub tile_type: PmtilesTileType,
    pub min_zoom: u8,
    pub max_zoom: u8,
    pub min_lon: f64,
    pub min_lat: f64,
    pub max_lon: f64,
    pub max_lat: f64,
    pub center_zoom: u8,
    pub center_lon: f64,
    pub center_lat: f64,
}

impl PmtilesHeader {
    pub fn bounds(&self) -> Option<Bounds> {
        if self.min_lat < self.max_lat && self.min_lon < self.max_lon {
            Some(Bounds {
                south: self.min_lat.clamp(-85.05112878, 85.05112878),
                west: self.min_lon.clamp(-180.0, 180.0),
                north: self.max_lat.clamp(-85.05112878, 85.05112878),
                east: self.max_lon.clamp(-180.0, 180.0),
            })
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DirEntry {
    pub tile_id: u64,
    pub offset: u64,
    pub length: u32,
    pub run_length: u32,
}

#[derive(Clone, Debug)]
pub struct PlannedTile {
    pub tile_id: u64,
    pub remote_offset: u64,
    pub length: u32,
}

#[derive(Clone, Debug)]
pub struct ExtractPlan {
    pub source_url: String,
    pub header: PmtilesHeader,
    pub metadata_json: Vec<u8>,
    pub bounds: Bounds,
    pub min_zoom: u8,
    pub max_zoom: u8,
    pub tiles: Vec<PlannedTile>,
    pub unique_blob_count: usize,
    pub estimated_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtractProgress {
    pub completed_batches: usize,
    pub total_batches: usize,
    pub bytes_fetched: u64,
    pub total_bytes: u64,
}

/// Parse a 127-byte PMTiles v3 header.
pub fn parse_header(bytes: &[u8]) -> Result<PmtilesHeader, String> {
    if bytes.len() < PMTILES_HEADER_SIZE {
        return Err("File is too small to be a PMTiles archive".into());
    }
    if &bytes[0..7] != b"PMTiles" {
        return Err("Invalid PMTiles magic header".into());
    }
    let spec_version = bytes[7];
    if spec_version != 3 {
        return Err(format!(
            "Unsupported PMTiles version {spec_version} (only v3 is supported)"
        ));
    }
    let u64_at = |off: usize| -> u64 {
        u64::from_le_bytes(bytes[off..off + 8].try_into().expect("8 bytes"))
    };
    let i32_at = |off: usize| -> i32 {
        i32::from_le_bytes(bytes[off..off + 4].try_into().expect("4 bytes"))
    };
    Ok(PmtilesHeader {
        spec_version,
        root_dir_offset: u64_at(8),
        root_dir_length: u64_at(16),
        json_metadata_offset: u64_at(24),
        json_metadata_length: u64_at(32),
        leaf_dirs_offset: u64_at(40),
        leaf_dirs_length: u64_at(48),
        tile_data_offset: u64_at(56),
        tile_data_length: u64_at(64),
        addressed_tiles_count: u64_at(72),
        tile_entries_count: u64_at(80),
        tile_contents_count: u64_at(88),
        clustered: bytes[96] == 1,
        internal_compression: PmtilesCompression::from_u8(bytes[97]),
        tile_compression: PmtilesCompression::from_u8(bytes[98]),
        tile_type: PmtilesTileType::from_u8(bytes[99]),
        min_zoom: bytes[100],
        max_zoom: bytes[101],
        min_lon: i32_at(102) as f64 / 1e7,
        min_lat: i32_at(106) as f64 / 1e7,
        max_lon: i32_at(110) as f64 / 1e7,
        max_lat: i32_at(114) as f64 / 1e7,
        center_zoom: bytes[118],
        center_lon: i32_at(119) as f64 / 1e7,
        center_lat: i32_at(123) as f64 / 1e7,
    })
}

/// Encode a PMTiles v3 header into exactly 127 bytes.
pub fn encode_header(h: &PmtilesHeader) -> [u8; PMTILES_HEADER_SIZE] {
    let mut out = [0u8; PMTILES_HEADER_SIZE];
    out[0..7].copy_from_slice(b"PMTiles");
    out[7] = 3;
    out[8..16].copy_from_slice(&h.root_dir_offset.to_le_bytes());
    out[16..24].copy_from_slice(&h.root_dir_length.to_le_bytes());
    out[24..32].copy_from_slice(&h.json_metadata_offset.to_le_bytes());
    out[32..40].copy_from_slice(&h.json_metadata_length.to_le_bytes());
    out[40..48].copy_from_slice(&h.leaf_dirs_offset.to_le_bytes());
    out[48..56].copy_from_slice(&h.leaf_dirs_length.to_le_bytes());
    out[56..64].copy_from_slice(&h.tile_data_offset.to_le_bytes());
    out[64..72].copy_from_slice(&h.tile_data_length.to_le_bytes());
    out[72..80].copy_from_slice(&h.addressed_tiles_count.to_le_bytes());
    out[80..88].copy_from_slice(&h.tile_entries_count.to_le_bytes());
    out[88..96].copy_from_slice(&h.tile_contents_count.to_le_bytes());
    out[96] = u8::from(h.clustered);
    out[97] = h.internal_compression as u8;
    out[98] = h.tile_compression as u8;
    out[99] = h.tile_type as u8;
    out[100] = h.min_zoom;
    out[101] = h.max_zoom;
    let e7 = |v: f64| (v * 1e7).round().clamp(i32::MIN as f64, i32::MAX as f64) as i32;
    out[102..106].copy_from_slice(&e7(h.min_lon).to_le_bytes());
    out[106..110].copy_from_slice(&e7(h.min_lat).to_le_bytes());
    out[110..114].copy_from_slice(&e7(h.max_lon).to_le_bytes());
    out[114..118].copy_from_slice(&e7(h.max_lat).to_le_bytes());
    out[118] = h.center_zoom;
    out[119..123].copy_from_slice(&e7(h.center_lon).to_le_bytes());
    out[123..127].copy_from_slice(&e7(h.center_lat).to_le_bytes());
    out
}

fn write_varint(mut v: u64, out: &mut Vec<u8>) {
    while v >= 0x80 {
        out.push(((v as u8) & 0x7f) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn read_varint(buf: &[u8], pos: &mut usize) -> Result<u64, String> {
    let mut result = 0u64;
    let mut shift = 0u32;
    for _ in 0..10 {
        let byte = *buf
            .get(*pos)
            .ok_or_else(|| "Unexpected EOF reading PMTiles varint".to_string())?;
        *pos += 1;
        result |= u64::from(byte & 0x7f) << shift;
        if (byte & 0x80) == 0 {
            return Ok(result);
        }
        shift += 7;
    }
    Err("PMTiles varint exceeded 10 bytes".into())
}

pub fn decompress_internal(bytes: &[u8], comp: PmtilesCompression) -> Result<Vec<u8>, String> {
    match comp {
        PmtilesCompression::None | PmtilesCompression::Unknown => {
            if bytes.len() > MAX_INTERNAL_DECOMPRESSED_BYTES {
                return Err("PMTiles internal section exceeds maximum allowed size".into());
            }
            Ok(bytes.to_vec())
        }
        PmtilesCompression::Gzip => {
            let dec = GzDecoder::new(bytes);
            let mut limited = dec.take((MAX_INTERNAL_DECOMPRESSED_BYTES as u64) + 1);
            let mut out = Vec::new();
            limited
                .read_to_end(&mut out)
                .map_err(|e| format!("Failed to gunzip PMTiles section: {e}"))?;
            if out.len() > MAX_INTERNAL_DECOMPRESSED_BYTES {
                return Err("PMTiles internal gzip section exceeded maximum decompressed size".into());
            }
            Ok(out)
        }
        other => Err(format!(
            "Unsupported PMTiles internal compression ({other:?}); gzip or uncompressed required"
        )),
    }
}

pub fn compress_gzip(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(bytes)
        .map_err(|e| format!("Failed to gzip PMTiles section: {e}"))?;
    enc.finish()
        .map_err(|e| format!("Failed to finalize gzip stream: {e}"))
}

/// Deserialize an uncompressed PMTiles v3 directory buffer.
pub fn deserialize_directory(bytes: &[u8]) -> Result<Vec<DirEntry>, String> {
    let mut pos = 0usize;
    let count_u64 = read_varint(bytes, &mut pos)?;
    let count = usize::try_from(count_u64)
        .map_err(|_| "PMTiles directory entry count overflow".to_string())?;
    if count > MAX_DIRECTORY_ENTRIES {
        return Err("PMTiles directory entry count is unexpectedly large".into());
    }
    // Each entry requires at least 4 single-byte varints (tile_id delta, run_length, length, offset).
    if count.saturating_mul(4) > bytes.len().saturating_sub(pos) {
        return Err("Truncated PMTiles directory buffer".into());
    }
    let mut entries = Vec::with_capacity(count.min(4096));
    let mut last_id = 0u64;
    for _ in 0..count {
        let delta = read_varint(bytes, &mut pos)?;
        last_id = last_id
            .checked_add(delta)
            .ok_or_else(|| "PMTiles tile_id overflow".to_string())?;
        entries.push(DirEntry {
            tile_id: last_id,
            offset: 0,
            length: 0,
            run_length: 1,
        });
    }
    for entry in &mut entries {
        entry.run_length = u32::try_from(read_varint(bytes, &mut pos)?)
            .map_err(|_| "PMTiles run_length overflow".to_string())?;
    }
    for entry in &mut entries {
        entry.length = u32::try_from(read_varint(bytes, &mut pos)?)
            .map_err(|_| "PMTiles length overflow".to_string())?;
    }
    for i in 0..count {
        let raw = read_varint(bytes, &mut pos)?;
        if raw == 0 && i > 0 {
            entries[i].offset = entries[i - 1]
                .offset
                .checked_add(u64::from(entries[i - 1].length))
                .ok_or_else(|| "PMTiles contiguous offset overflow".to_string())?;
        } else if raw == 0 {
            return Err("Invalid zero offset for first PMTiles directory entry".into());
        } else {
            entries[i].offset = raw - 1;
        }
    }
    Ok(entries)
}

/// Serialize a sorted slice of PMTiles v3 directory entries (uncompressed).
pub fn serialize_directory(entries: &[DirEntry]) -> Vec<u8> {
    let mut out = Vec::with_capacity(entries.len() * 6 + 4);
    write_varint(entries.len() as u64, &mut out);
    let mut last_id = 0u64;
    for e in entries {
        write_varint(e.tile_id.saturating_sub(last_id), &mut out);
        last_id = e.tile_id;
    }
    for e in entries {
        write_varint(u64::from(e.run_length), &mut out);
    }
    for e in entries {
        write_varint(u64::from(e.length), &mut out);
    }
    for (i, e) in entries.iter().enumerate() {
        if i > 0 && e.offset == entries[i - 1].offset + u64::from(entries[i - 1].length) {
            write_varint(0, &mut out);
        } else {
            write_varint(e.offset + 1, &mut out);
        }
    }
    out
}

/// Convert `(z, x, y)` to a PMTiles v3 Hilbert-curve tile ID.
pub fn zxy_to_tileid(z: u8, x: u32, y: u32) -> Result<u64, String> {
    if z > 26 {
        return Err("Zoom level exceeds PMTiles maximum (26)".into());
    }
    let dim = 1u64 << z;
    if u64::from(x) >= dim || u64::from(y) >= dim {
        return Err(format!("Tile ({z}/{x}/{y}) outside zoom bounds"));
    }
    let mut acc = ((1u64 << (2 * u32::from(z))) - 1) / 3;
    let mut tx = u64::from(x);
    let mut ty = u64::from(y);
    for s in (1..=z).rev() {
        let a = 1u64 << (s - 1);
        let rx = u64::from((tx & a) != 0);
        let ry = u64::from((ty & a) != 0);
        acc += ((3 * rx) ^ ry) * (a * a);
        tx &= a - 1;
        ty &= a - 1;
        if ry == 0 {
            if rx == 1 {
                let next_x = (a - 1) - ty;
                let next_y = (a - 1) - tx;
                tx = next_x;
                ty = next_y;
            } else {
                std::mem::swap(&mut tx, &mut ty);
            }
        }
    }
    Ok(acc)
}

/// Convert Web Mercator lon/lat to tile `(x, y)` at zoom `z`.
pub fn lon_lat_to_tile(lon: f64, lat: f64, z: u8) -> (u32, u32) {
    let n = (1u64 << z) as f64;
    let x = (((lon.clamp(-180.0, 180.0) + 180.0) / 360.0) * n)
        .floor()
        .clamp(0.0, n - 1.0) as u32;
    let clamped_lat = lat.clamp(-85.05112878, 85.05112878);
    let lat_rad = clamped_lat.to_radians();
    let y = ((1.0 - (lat_rad.tan() + 1.0 / lat_rad.cos()).ln() / std::f64::consts::PI) / 2.0 * n)
        .floor()
        .clamp(0.0, n - 1.0) as u32;
    (x, y)
}

/// Collect all sorted unique Hilbert tile IDs covering `bounds` across `min_zoom..=max_zoom`.
/// Always includes zoom 0..min_zoom overview tiles covering the area up to `MAX_EXTRACT_TILES`.
pub fn bounds_to_tile_ids(bounds: Bounds, min_zoom: u8, max_zoom: u8) -> Result<Vec<u64>, String> {
    let min_z = min_zoom.min(max_zoom);
    let max_z = max_zoom.min(18);
    let mut ids = Vec::new();
    for z in min_z..=max_z {
        let (_, y_min) = lon_lat_to_tile(bounds.west, bounds.north, z);
        let (_, y_max) = lon_lat_to_tile(bounds.west, bounds.south, z);
        let x_spans: Vec<(u32, u32)> = if bounds.west <= bounds.east {
            let (x0, _) = lon_lat_to_tile(bounds.west, bounds.north, z);
            let (x1, _) = lon_lat_to_tile(bounds.east, bounds.south, z);
            vec![(x0.min(x1), x0.max(x1))]
        } else {
            let max_idx = (1u32 << z).saturating_sub(1);
            let (x_w, _) = lon_lat_to_tile(bounds.west, bounds.north, z);
            let (x_e, _) = lon_lat_to_tile(bounds.east, bounds.south, z);
            vec![(x_w, max_idx), (0, x_e)]
        };
        for (x0, x1) in x_spans {
            for x in x0..=x1 {
                for y in y_min..=y_max {
                    if ids.len() >= MAX_EXTRACT_TILES {
                        return Err(format!(
                            "Selected area exceeds {MAX_EXTRACT_TILES} tiles. Zoom in or choose a lower max zoom."
                        ));
                    }
                    ids.push(zxy_to_tileid(z, x, y)?);
                }
            }
        }
    }
    ids.sort_unstable();
    ids.dedup();
    Ok(ids)
}

/// Binary-search a PMTiles directory for `tile_id`.
pub fn find_entry(entries: &[DirEntry], tile_id: u64) -> Option<DirEntry> {
    if entries.is_empty() {
        return None;
    }
    let idx = entries.partition_point(|e| e.tile_id <= tile_id);
    if idx == 0 {
        return None;
    }
    let candidate = entries[idx - 1];
    if candidate.run_length == 0
        || tile_id.saturating_sub(candidate.tile_id) < u64::from(candidate.run_length)
    {
        Some(candidate)
    } else {
        None
    }
}

/// Assemble a complete, standalone, clustered PMTiles v3 binary archive from
/// a list of `(tile_id, raw_tile_bytes)` pairs (already compressed according to
/// `tile_compression`). Automatically splits leaf directories if the gzipped
/// root directory would exceed the 16 KB PMTiles v3 initial read window.
pub fn build_archive(
    tile_type: PmtilesTileType,
    tile_compression: PmtilesCompression,
    bounds: Bounds,
    min_zoom: u8,
    max_zoom: u8,
    metadata_json: &[u8],
    tiles: &[(u64, Vec<u8>)],
) -> Result<Vec<u8>, String> {
    // Deduplicate identical tile payloads while keeping deterministic tile_id ordering.
    let mut sorted: Vec<(u64, &[u8])> = tiles.iter().map(|(id, b)| (*id, b.as_slice())).collect();
    sorted.sort_by_key(|(id, _)| *id);
    sorted.dedup_by_key(|(id, _)| *id);

    let mut tile_data = Vec::new();
    let mut content_offsets: HashMap<&[u8], (u64, u32)> = HashMap::new();
    let mut raw_entries: Vec<DirEntry> = Vec::with_capacity(sorted.len());

    for (tile_id, payload) in sorted {
        let (offset, length) = if let Some(&existing) = content_offsets.get(payload) {
            existing
        } else {
            let off = tile_data.len() as u64;
            let len = u32::try_from(payload.len())
                .map_err(|_| "Single tile exceeds 4 GiB".to_string())?;
            tile_data.extend_from_slice(payload);
            content_offsets.insert(payload, (off, len));
            (off, len)
        };
        if let Some(last) = raw_entries.last_mut()
            && last.run_length > 0
            && last.offset == offset
            && last.length == length
            && last.tile_id + u64::from(last.run_length) == tile_id
        {
            last.run_length += 1;
            continue;
        }
        raw_entries.push(DirEntry {
            tile_id,
            offset,
            length,
            run_length: 1,
        });
    }

    let addressed_tiles_count: u64 = raw_entries.iter().map(|e| u64::from(e.run_length)).sum();
    let tile_entries_count = raw_entries.len() as u64;
    let tile_contents_count = content_offsets.len() as u64;

    let (root_dir_bytes, leaf_dirs_bytes) = encode_directories(&raw_entries)?;
    let meta_source = if metadata_json.is_empty() {
        b"{}".as_slice()
    } else {
        metadata_json
    };
    let compressed_meta = compress_gzip(meta_source)?;

    let root_dir_offset = PMTILES_HEADER_SIZE as u64;
    let json_metadata_offset = root_dir_offset + root_dir_bytes.len() as u64;
    let leaf_dirs_offset = json_metadata_offset + compressed_meta.len() as u64;
    let tile_data_offset = leaf_dirs_offset + leaf_dirs_bytes.len() as u64;

    let center = bounds.center();
    let center_zoom = ((u16::from(min_zoom) + u16::from(max_zoom)) / 2) as u8;
    let header = PmtilesHeader {
        spec_version: 3,
        root_dir_offset,
        root_dir_length: root_dir_bytes.len() as u64,
        json_metadata_offset,
        json_metadata_length: compressed_meta.len() as u64,
        leaf_dirs_offset,
        leaf_dirs_length: leaf_dirs_bytes.len() as u64,
        tile_data_offset,
        tile_data_length: tile_data.len() as u64,
        addressed_tiles_count,
        tile_entries_count,
        tile_contents_count,
        clustered: true,
        internal_compression: PmtilesCompression::Gzip,
        tile_compression,
        tile_type,
        min_zoom,
        max_zoom,
        min_lon: bounds.west,
        min_lat: bounds.south,
        max_lon: bounds.east,
        max_lat: bounds.north,
        center_zoom,
        center_lon: center.lon,
        center_lat: center.lat,
    };

    let total_len = tile_data_offset as usize + tile_data.len();
    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(&encode_header(&header));
    out.extend_from_slice(&root_dir_bytes);
    out.extend_from_slice(&compressed_meta);
    out.extend_from_slice(&leaf_dirs_bytes);
    out.extend_from_slice(&tile_data);
    Ok(out)
}

fn encode_directories(entries: &[DirEntry]) -> Result<(Vec<u8>, Vec<u8>), String> {
    let single = compress_gzip(&serialize_directory(entries))?;
    if single.len() <= MAX_ROOT_DIR_BYTES {
        return Ok((single, Vec::new()));
    }
    let mut leaf_size = 4096usize;
    loop {
        let mut leaf_blob = Vec::new();
        let mut root_entries = Vec::new();
        for chunk in entries.chunks(leaf_size) {
            let compressed = compress_gzip(&serialize_directory(chunk))?;
            let off = leaf_blob.len() as u64;
            let len = u32::try_from(compressed.len())
                .map_err(|_| "Leaf directory exceeded 4 GiB".to_string())?;
            leaf_blob.extend_from_slice(&compressed);
            root_entries.push(DirEntry {
                tile_id: chunk[0].tile_id,
                offset: off,
                length: len,
                run_length: 0,
            });
        }
        let root_compressed = compress_gzip(&serialize_directory(&root_entries))?;
        if root_compressed.len() <= MAX_ROOT_DIR_BYTES {
            return Ok((root_compressed, leaf_blob));
        }
        leaf_size = leaf_size
            .checked_mul(2)
            .ok_or_else(|| "PMTiles root directory too large to encode".to_string())?;
    }
}

async fn fetch_range(url: &str, start: u64, len: u64) -> Result<Vec<u8>, String> {
    if len == 0 {
        return Ok(Vec::new());
    }
    let max_expected = usize::try_from(len)
        .ok()
        .filter(|&n| n <= MAX_RANGE_RESPONSE_BYTES)
        .ok_or_else(|| format!("PMTiles range length ({len} bytes) exceeds safety limit"))?;
    nostrblue_platform::http::validate_outbound_url(url, false)?;
    let end = start
        .checked_add(len - 1)
        .ok_or_else(|| "PMTiles range offset overflow".to_string())?;
    let client = nostrblue_platform::http::http_client()?;
    let req = client
        .get(url)
        .header(reqwest::header::RANGE, format!("bytes={start}-{end}"));
    let resp = nostrblue_platform::http::send_with_timeout(req, "PMTiles range request").await?;
    let status = resp.status();
    // Strictly require HTTP 206 Partial Content so servers that ignore Range
    // headers cannot stream an entire multi-gigabyte archive on a 200 OK.
    if status != reqwest::StatusCode::PARTIAL_CONTENT {
        return Err(format!(
            "Remote PMTiles server returned HTTP {status} (expected 206 Partial Content)"
        ));
    }
    nostrblue_platform::http::read_response_bytes_bounded(resp, max_expected).await
}

fn checked_slice_range(base_len: usize, start: u64, len: u64) -> Result<Option<(usize, usize)>, String> {
    let s = usize::try_from(start).map_err(|_| "PMTiles offset overflow".to_string())?;
    let l = usize::try_from(len).map_err(|_| "PMTiles length overflow".to_string())?;
    let e = s
        .checked_add(l)
        .ok_or_else(|| "PMTiles range end overflow".to_string())?;
    if e <= base_len {
        Ok(Some((s, e)))
    } else {
        Ok(None)
    }
}

/// Inspect a remote `.pmtiles` archive (fetches only the initial 16 KB + metadata)
/// and compute an exact bounding-box extraction plan with tile count and byte size.
pub async fn plan_bbox_extract(
    url: &str,
    bounds: Bounds,
    min_zoom: u8,
    max_zoom: u8,
) -> Result<ExtractPlan, String> {
    nostrblue_platform::http::validate_outbound_url(url, false)?;
    let head_buf = fetch_range(url, 0, 16_384).await?;
    let header = parse_header(&head_buf)?;
    let eff_min = min_zoom.max(header.min_zoom);
    let eff_max = max_zoom.min(header.max_zoom);
    if eff_min > eff_max {
        return Err(format!(
            "Archive zoom range ({}–{}) does not overlap requested zoom ({}–{})",
            header.min_zoom, header.max_zoom, min_zoom, max_zoom
        ));
    }
    let root_compressed =
        if let Some((rs, re)) = checked_slice_range(head_buf.len(), header.root_dir_offset, header.root_dir_length)? {
            head_buf[rs..re].to_vec()
        } else {
            fetch_range(url, header.root_dir_offset, header.root_dir_length).await?
        };
    let root_entries = deserialize_directory(&decompress_internal(
        &root_compressed,
        header.internal_compression,
    )?)?;

    let metadata_json = if header.json_metadata_length == 0 {
        b"{}".to_vec()
    } else {
        let raw_meta = if let Some((ms, me)) =
            checked_slice_range(head_buf.len(), header.json_metadata_offset, header.json_metadata_length)?
        {
            head_buf[ms..me].to_vec()
        } else {
            fetch_range(
                url,
                header.json_metadata_offset,
                header.json_metadata_length,
            )
            .await?
        };
        decompress_internal(&raw_meta, header.internal_compression)?
    };

    let wanted = bounds_to_tile_ids(bounds, eff_min, eff_max)?;
    let mut planned = Vec::new();
    // Group wanted tile IDs by leaf directory pointer `(offset, length)`.
    let mut pending_leaves: BTreeMap<(u64, u32), Vec<u64>> = BTreeMap::new();
    for tile_id in wanted {
        if let Some(entry) = find_entry(&root_entries, tile_id) {
            if entry.run_length == 0 {
                pending_leaves
                    .entry((entry.offset, entry.length))
                    .or_default()
                    .push(tile_id);
            } else {
                planned.push(PlannedTile {
                    tile_id,
                    remote_offset: entry.offset,
                    length: entry.length,
                });
            }
        }
    }

    // Resolve up to 3 levels of leaf directories (matches PMTiles v3 max depth).
    let mut depth = 0u8;
    while !pending_leaves.is_empty() && depth < 3 {
        depth += 1;
        let current = std::mem::take(&mut pending_leaves);
        let spans: Vec<(u64, u32)> = current.keys().copied().collect();
        let batches = coalesce_ranges(&spans)?;
        for batch in batches {
            let remote_start = header
                .leaf_dirs_offset
                .checked_add(batch.start)
                .ok_or_else(|| "PMTiles leaf directory offset overflow".to_string())?;
            let buf = fetch_range(url, remote_start, batch.len).await?;
            for &(leaf_off, leaf_len) in &batch.items {
                let rel_u64 = leaf_off
                    .checked_sub(batch.start)
                    .ok_or_else(|| "Invalid PMTiles leaf directory slice offset".to_string())?;
                let (rel, end) = checked_slice_range(buf.len(), rel_u64, u64::from(leaf_len))?
                    .ok_or_else(|| "Truncated PMTiles leaf directory range response".to_string())?;
                let leaf_entries = deserialize_directory(&decompress_internal(
                    &buf[rel..end],
                    header.internal_compression,
                )?)?;
                if let Some(tile_ids) = current.get(&(leaf_off, leaf_len)) {
                    for &tile_id in tile_ids {
                        if let Some(entry) = find_entry(&leaf_entries, tile_id) {
                            if entry.run_length == 0 {
                                pending_leaves
                                    .entry((entry.offset, entry.length))
                                    .or_default()
                                    .push(tile_id);
                            } else {
                                planned.push(PlannedTile {
                                    tile_id,
                                    remote_offset: entry.offset,
                                    length: entry.length,
                                });
                            }
                        }
                    }
                }
            }
        }
    }

    planned.sort_by_key(|t| t.tile_id);
    let mut unique_blobs: BTreeMap<(u64, u32), ()> = BTreeMap::new();
    let mut tile_bytes = 0u64;
    for t in &planned {
        if unique_blobs.insert((t.remote_offset, t.length), ()).is_none() {
            tile_bytes += u64::from(t.length);
        }
    }
    let dir_overhead = (planned.len() as u64) * 6 + metadata_json.len() as u64 + 512;
    Ok(ExtractPlan {
        source_url: url.to_string(),
        header,
        metadata_json,
        bounds,
        min_zoom: eff_min,
        max_zoom: eff_max,
        tiles: planned,
        unique_blob_count: unique_blobs.len(),
        estimated_bytes: tile_bytes + dir_overhead,
    })
}

struct CoalescedBatch {
    start: u64,
    len: u64,
    items: Vec<(u64, u32)>,
}

fn coalesce_ranges(sorted_unique: &[(u64, u32)]) -> Result<Vec<CoalescedBatch>, String> {
    let mut batches: Vec<CoalescedBatch> = Vec::new();
    for &(off, len) in sorted_unique {
        if len == 0 {
            continue;
        }
        let item_end = off
            .checked_add(u64::from(len))
            .ok_or_else(|| "PMTiles range end overflow".to_string())?;
        if let Some(last) = batches.last_mut() {
            let last_end = last
                .start
                .checked_add(last.len)
                .ok_or_else(|| "PMTiles coalesced range overflow".to_string())?;
            let new_len = item_end
                .max(last_end)
                .checked_sub(last.start)
                .ok_or_else(|| "PMTiles coalesced range underflow".to_string())?;
            if off <= last_end.saturating_add(COALESCE_GAP_BYTES)
                && new_len <= MAX_COALESCE_CHUNK_BYTES
            {
                last.len = new_len;
                last.items.push((off, len));
                continue;
            }
        }
        batches.push(CoalescedBatch {
            start: off,
            len: u64::from(len),
            items: vec![(off, len)],
        });
    }
    Ok(batches)
}

/// Execute an `ExtractPlan`, fetching coalesced tile byte ranges and assembling
/// a valid standalone PMTiles v3 binary archive.
pub async fn execute_extract<F>(
    plan: &ExtractPlan,
    max_bytes: u64,
    mut on_progress: F,
) -> Result<Vec<u8>, String>
where
    F: FnMut(ExtractProgress),
{
    if plan.tiles.is_empty() {
        return Err("No map tiles exist in this archive for the selected area".into());
    }
    if plan.estimated_bytes > max_bytes {
        return Err(format!(
            "Estimated area size ({:.1} MB) exceeds the {:.0} MB safety limit. Zoom in or pick a lower max zoom.",
            plan.estimated_bytes as f64 / (1024.0 * 1024.0),
            max_bytes as f64 / (1024.0 * 1024.0),
        ));
    }

    let mut unique: Vec<(u64, u32)> = plan
        .tiles
        .iter()
        .map(|t| (t.remote_offset, t.length))
        .collect();
    unique.sort_unstable();
    unique.dedup();

    let batches = coalesce_ranges(&unique)?;
    let total_batches = batches.len();
    let total_bytes: u64 = batches.iter().map(|b| b.len).sum();
    let mut bytes_fetched = 0u64;
    let mut blob_cache: HashMap<(u64, u32), Vec<u8>> = HashMap::with_capacity(unique.len());

    for (idx, batch) in batches.iter().enumerate() {
        let remote_start = plan
            .header
            .tile_data_offset
            .checked_add(batch.start)
            .ok_or_else(|| "PMTiles tile range offset overflow".to_string())?;
        let buf = fetch_range(&plan.source_url, remote_start, batch.len).await?;
        bytes_fetched = bytes_fetched.saturating_add(buf.len() as u64);
        if bytes_fetched > max_bytes {
            return Err("Fetched PMTiles bytes exceeded safety limit".into());
        }
        for &(off, len) in &batch.items {
            let rel_u64 = off
                .checked_sub(batch.start)
                .ok_or_else(|| "Invalid PMTiles tile slice offset".to_string())?;
            let (rel, end) = checked_slice_range(buf.len(), rel_u64, u64::from(len))?
                .ok_or_else(|| "Truncated PMTiles tile range response".to_string())?;
            blob_cache.insert((off, len), buf[rel..end].to_vec());
        }
        on_progress(ExtractProgress {
            completed_batches: idx + 1,
            total_batches,
            bytes_fetched,
            total_bytes,
        });
    }

    let mut tiles = Vec::with_capacity(plan.tiles.len());
    for t in &plan.tiles {
        if let Some(blob) = blob_cache.get(&(t.remote_offset, t.length)) {
            tiles.push((t.tile_id, blob.clone()));
        }
    }

    build_archive(
        plan.header.tile_type,
        plan.header.tile_compression,
        plan.bounds,
        plan.min_zoom,
        plan.max_zoom,
        &plan.metadata_json,
        &tiles,
    )
}

/// Download a direct regional `.pmtiles` URL into memory with size cap and
/// progress updates, validating its PMTiles v3 header on arrival.
pub async fn download_direct_pmtiles<F>(
    url: &str,
    max_bytes: u64,
    mut on_progress: F,
) -> Result<(PmtilesHeader, Vec<u8>), String>
where
    F: FnMut(u64, Option<u64>),
{
    use futures::StreamExt;
    nostrblue_platform::http::validate_outbound_url(url, false)?;
    let client = nostrblue_platform::http::http_client()?;
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("Download failed: {e}"))?;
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
    let mut out = Vec::with_capacity(total.unwrap_or(0).min(8 * 1024 * 1024) as usize);
    let mut stream = resp.bytes_stream();
    let mut header_checked = false;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("Download interrupted: {e}"))?;
        if (out.len() as u64) + (chunk.len() as u64) > max_bytes {
            return Err(format!(
                "Archive exceeded {:.0} MB download limit",
                max_bytes as f64 / (1024.0 * 1024.0)
            ));
        }
        out.extend_from_slice(&chunk);
        if !header_checked && out.len() >= PMTILES_HEADER_SIZE {
            parse_header(&out)?;
            header_checked = true;
        }
        on_progress(out.len() as u64, total);
    }
    let header = parse_header(&out)?;
    Ok((header, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hilbert_zxy_matches_pmtiles_spec() {
        assert_eq!(zxy_to_tileid(0, 0, 0).unwrap(), 0);
        assert_eq!(zxy_to_tileid(1, 0, 0).unwrap(), 1);
        assert_eq!(zxy_to_tileid(1, 0, 1).unwrap(), 2);
        assert_eq!(zxy_to_tileid(1, 1, 1).unwrap(), 3);
        assert_eq!(zxy_to_tileid(1, 1, 0).unwrap(), 4);
        assert_eq!(zxy_to_tileid(2, 0, 0).unwrap(), 5);
        assert_eq!(zxy_to_tileid(2, 2, 1).unwrap(), 18);
        assert_eq!(zxy_to_tileid(3, 5, 6).unwrap(), 60);
        assert_eq!(zxy_to_tileid(8, 123, 89).unwrap(), 31_713);
        assert_eq!(zxy_to_tileid(12, 654, 1582).unwrap(), 8_921_943);
        assert!(zxy_to_tileid(1, 2, 0).is_err());
    }

    #[test]
    fn header_and_directory_round_trip() {
        let bounds = Bounds {
            south: 37.7,
            west: -122.5,
            north: 37.85,
            east: -122.35,
        };
        let t0 = zxy_to_tileid(0, 0, 0).unwrap();
        let t1 = zxy_to_tileid(1, 0, 0).unwrap();
        let t2 = zxy_to_tileid(1, 0, 1).unwrap();
        let tiles = vec![
            (t0, b"tile-zero".to_vec()),
            (t1, b"same-water".to_vec()),
            (t2, b"same-water".to_vec()),
        ];
        let meta = br#"{"name":"Test Pack","vector_layers":[{"id":"water"}]}"#;
        let archive = build_archive(
            PmtilesTileType::Mvt,
            PmtilesCompression::None,
            bounds,
            0,
            1,
            meta,
            &tiles,
        )
        .unwrap();

        let header = parse_header(&archive).unwrap();
        assert_eq!(header.spec_version, 3);
        assert!(header.clustered);
        assert_eq!(header.addressed_tiles_count, 3);
        // t1 and t2 share identical bytes AND adjacent tile IDs -> collapsed into 1 run_length=2 entry!
        assert_eq!(header.tile_entries_count, 2);
        assert_eq!(header.tile_contents_count, 2);
        assert_eq!(header.min_zoom, 0);
        assert_eq!(header.max_zoom, 1);

        let root_slice = &archive[header.root_dir_offset as usize
            ..(header.root_dir_offset + header.root_dir_length) as usize];
        let dir =
            deserialize_directory(&decompress_internal(root_slice, header.internal_compression).unwrap())
                .unwrap();
        assert_eq!(dir.len(), 2);
        let e0 = find_entry(&dir, t0).unwrap();
        assert_eq!(
            &archive[(header.tile_data_offset + e0.offset) as usize
                ..(header.tile_data_offset + e0.offset + u64::from(e0.length)) as usize],
            b"tile-zero"
        );
        let e2 = find_entry(&dir, t2).unwrap();
        assert_eq!(
            &archive[(header.tile_data_offset + e2.offset) as usize
                ..(header.tile_data_offset + e2.offset + u64::from(e2.length)) as usize],
            b"same-water"
        );
    }

    #[test]
    fn bounds_to_tiles_handles_antimeridian() {
        let b = Bounds {
            south: -18.0,
            west: 178.0,
            north: -16.0,
            east: -178.0,
        };
        let ids = bounds_to_tile_ids(b, 0, 2).unwrap();
        assert!(ids.contains(&0));
        assert!(ids.len() > 2);
    }

    #[test]
    fn decompress_and_directory_reject_bombs_and_oversized_counts() {
        // Gzip bomb exceeding MAX_INTERNAL_DECOMPRESSED_BYTES must fail cleanly.
        let zeros = vec![0u8; MAX_INTERNAL_DECOMPRESSED_BYTES + 4096];
        let bomb = compress_gzip(&zeros).unwrap();
        let err = decompress_internal(&bomb, PmtilesCompression::Gzip).unwrap_err();
        assert!(err.contains("maximum decompressed size"), "unexpected err: {err}");

        // 4-byte varint claiming 4_000_000 entries must be rejected without allocating.
        let mut fake = Vec::new();
        write_varint(4_000_000, &mut fake);
        assert!(deserialize_directory(&fake).is_err());

        // Truncated small-count buffer must also fail upfront before allocation.
        let mut trunc = Vec::new();
        write_varint(1000, &mut trunc);
        assert!(deserialize_directory(&trunc).is_err());

        // Overflowing slice range must return Err, never panic.
        assert!(checked_slice_range(100, u64::MAX, 10).is_err());
    }

    #[test]
    fn build_archive_splits_leaf_directories_when_root_exceeds_16kb() {
        let bounds = Bounds {
            south: 37.0,
            west: -123.0,
            north: 38.0,
            east: -122.0,
        };
        // Varied tile IDs and lengths produce high-entropy varints (>16 KB even after gzip).
        let mut tid = 1u64;
        let tiles: Vec<(u64, Vec<u8>)> = (0..20_000u64)
            .map(|i| {
                tid += 1 + (i.wrapping_mul(2_654_435_761) % 100_003);
                let pad = (i.wrapping_mul(7_919) % 251) as usize;
                let mut payload = format!("t{i:06x}").into_bytes();
                payload.resize(8 + pad, (i & 0xff) as u8);
                (tid, payload)
            })
            .collect();
        let archive = build_archive(
            PmtilesTileType::Mvt,
            PmtilesCompression::None,
            bounds,
            0,
            10,
            br#"{"name":"Large"}"#,
            &tiles,
        )
        .unwrap();
        let header = parse_header(&archive).unwrap();
        assert!(
            header.root_dir_offset + header.root_dir_length <= 16_384,
            "root dir must stay inside the first 16 KB PMTiles v3 read window"
        );
        assert!(header.leaf_dirs_length > 0, "expected leaf directories");
        let root_slice = &archive[header.root_dir_offset as usize
            ..(header.root_dir_offset + header.root_dir_length) as usize];
        let root = deserialize_directory(
            &decompress_internal(root_slice, header.internal_compression).unwrap(),
        )
        .unwrap();
        // Verify lookup across first, middle, and last tiles via root -> leaf -> tile data.
        for &(tid, ref expected) in [&tiles[0], &tiles[9_432], &tiles[19_999]] {
            let root_entry = find_entry(&root, tid).expect("root leaf pointer");
            assert_eq!(root_entry.run_length, 0);
            let leaf_start = (header.leaf_dirs_offset + root_entry.offset) as usize;
            let leaf_end = leaf_start + root_entry.length as usize;
            let leaf = deserialize_directory(
                &decompress_internal(&archive[leaf_start..leaf_end], header.internal_compression)
                    .unwrap(),
            )
            .unwrap();
            let tile_entry = find_entry(&leaf, tid).expect("leaf tile entry");
            let data_start = (header.tile_data_offset + tile_entry.offset) as usize;
            let data_end = data_start + tile_entry.length as usize;
            assert_eq!(&archive[data_start..data_end], expected.as_slice());
        }
    }
}
