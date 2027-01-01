//! Pure-Rust lossless metadata stripping for media uploads:
//! - JPEG (strict marker allowlist: SOF*/DHT/DAC/DQT/DNL/DRI/DHP/EXP/SOS/RST/clean JFIF,
//!   12-byte Adobe APP14 color transform, and validated complete multi-chunk APP2 `ICC_PROFILE\0`
//!   only; stripping APP0 thumbnails, APP1 EXIF/XMP, unvalidated APP2..=APP15, COM, unknown
//!   markers, and post-EOI trailers)
//! - PNG (strict chunk allowlist: IHDR(13B)/PLTE/IDAT/IEND(0B)/tRNS/gAMA/cHRM/sRGB/validated iCCP/
//!   pHYs/sBIT/bKGD/acTL/fcTL/fdAT, stripping eXIf/tEXt/zTXt/iTXt/tIME and all unknown ancillary
//!   chunks; rejecting unknown critical chunks)
//! - WebP (strict RIFF allowlist: VP8/VP8L/VP8X(10B, syncing EXIF+XMP+ICCP flags)/ALPH/ANIM(6B)/
//!   ANMF(recursively allowlisting ALPH/VP8/VP8L only)/validated ICCP; zeroing odd RIFF pad bytes)
//! - GIF (keeps validated 4-byte graphic control & single 3-byte NETSCAPE2.0/ANIMEXTS1.0 loop
//!   extensions; strips comments, XMP, trailing extension sub-blocks, and unknown extensions)
//! - ISO-BMFF MP4/MOV/M4A (in-place offset-preserving scrub of `udta`/`meta`/`uuid`/`prft`/3GPP
//!   metadata boxes while preserving structural `tref` references, zeroing `mvhd`/`tkhd`/`mdhd`
//!   timestamps, `hdlr` handler names, and `stsd` visual `compressorname`)
//! - ISO/IEC 23008-12 AVIF/HEIF/HEIC (in-place `meta`-preserving scrub that keeps `hdlr`/`pitm`/`iinf`/
//!   `iloc`/`iprp` intact while zeroing `Exif`/`mime` item extents, rejecting `extent_length == 0`,
//!   duplicate `item_id`/`iloc`/`idat` boxes, and excessive extent counts)
//! - Matroska / WebM EBML (in-place `Void` 0xEC replacement of `Info` identifying fields, `Tags`,
//!   `Attachments`, `TrackEntry.Name`, and stale sibling `CRC-32` elements across all clusters
//!   including unknown-size `Cluster` elements without shifting `SeekHead`/`Cues` byte offsets)
//! - PDF (stream-aware, bounded-memory O(N), in-place offset-preserving scrub scoped strictly to
//!   trailer/xref `/Info` dictionaries across all incremental revisions — preserving `/Outlines`
//!   bookmarks — plus trailer `/ID`, indirect string refs, and `/Metadata` XML streams; fails
//!   closed on `/Encrypt`, nested/typeless digital signatures, `/ObjStm`, and unknown `/Filter`s)
//! - MP3 / ID3 audio (audio-MIME-scoped stacked ID3v2 and trailing ID3v1 stripping with polyglot
//!   container-magic rejection)
//!
//! Use [`strip_media_metadata_strict`] on privacy-critical encrypted upload paths (such as Marmot MLS
//! media & group avatars) so malformed containers or signed/encrypted PDFs fail closed instead of
//! leaking raw unstripped metadata.

/// Normalize a MIME type by stripping `;...` parameters, trimming whitespace,
/// and lowercasing ASCII characters (e.g., `"image/jpeg; charset=binary"` -> `"image/jpeg"`).
fn normalize_mime(mime_type: &str) -> String {
    mime_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

/// Returns `true` when `lower` (already normalized without `;` parameters) is
/// a declared audio MIME type eligible for ID3 tag stripping.
fn is_id3_audio_mime(lower: &str) -> bool {
    matches!(
        lower,
        "audio/mpeg"
            | "audio/mp3"
            | "audio/x-mpeg"
            | "audio/x-mp3"
            | "audio/mpeg3"
            | "audio/x-mpeg-3"
            | "audio/aac"
            | "audio/aacp"
            | "audio/x-aac"
            | "audio/flac"
            | "audio/x-flac"
            | "audio/wav"
            | "audio/x-wav"
            | "audio/aiff"
            | "audio/x-aiff"
    )
}

/// Returns `true` if `data` begins with any non-audio container magic signature
/// (JPEG, PNG, WebP, GIF, ISOBMFF `ftyp`, Matroska/WebM EBML, or PDF).
fn has_non_audio_container_magic(data: &[u8]) -> bool {
    data.starts_with(&[0xFF, 0xD8])
        || data.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10])
        || (data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP")
        || (data.len() >= 6 && (data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a")))
        || (data.len() >= 8 && &data[4..8] == b"ftyp")
        || data.starts_with(&[0x1A, 0x45, 0xDF, 0xA3])
        || data.starts_with(b"%PDF-")
}

/// Fail-closed lossless metadata scrubber for privacy-critical encrypted media uploads.
///
/// Dispatches on container magic bytes first and falls back to `mime_type` only when no
/// known signature matches. Returns `Err(...)` whenever a recognized metadata-bearing
/// container is malformed/truncated, when an ID3 prefix wraps a non-audio polyglot
/// container, or when a PDF is encrypted/digitally signed and
/// `allow_unstripped_signed_pdf` is `false`.
pub fn strip_media_metadata_strict(
    data: &[u8],
    mime_type: &str,
    allow_unstripped_signed_pdf: bool,
) -> Result<Vec<u8>, String> {
    if data.starts_with(&[0xFF, 0xD8]) {
        return strip_jpeg_metadata(data)
            .ok_or_else(|| "Malformed or truncated JPEG could not be safely metadata-scrubbed".to_string());
    }
    if data.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]) {
        return strip_png_metadata(data)
            .ok_or_else(|| "Malformed or truncated PNG could not be safely metadata-scrubbed".to_string());
    }
    if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        return strip_webp_metadata(data)
            .ok_or_else(|| "Malformed or truncated WebP could not be safely metadata-scrubbed".to_string());
    }
    if data.len() >= 6 && (data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a")) {
        return strip_gif_metadata(data)
            .ok_or_else(|| "Malformed or truncated GIF could not be safely metadata-scrubbed".to_string());
    }
    let lower = normalize_mime(mime_type);
    if data.len() >= 8 && &data[4..8] == b"ftyp" {
        if is_heif_or_avif_container(data) || is_heif_or_avif_mime(&lower) {
            return strip_heif_avif_metadata_strict(data);
        }
        return strip_mp4_metadata_strict(data);
    }
    if data.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return strip_ebml_metadata_strict(data);
    }
    if data.starts_with(b"%PDF-") {
        return strip_pdf_metadata_strict(data, allow_unstripped_signed_pdf);
    }
    // P0-28: Only enter ID3 stripping for declared audio MIME types, validate ID3
    // framing strictly, and reject any inner non-audio container polyglot.
    if data.starts_with(b"ID3") {
        if !is_id3_audio_mime(&lower) {
            return Err(
                "Unexpected ID3 prefix on non-audio media rejected as potential polyglot"
                    .to_string(),
            );
        }
        let stripped = strip_id3_metadata_strict(data)?;
        if has_non_audio_container_magic(&stripped) {
            return Err(
                "ID3-prefixed payload contains an embedded non-audio container (polyglot rejected)"
                    .to_string(),
            );
        }
        return Ok(stripped);
    }

    if lower == "image/jpeg" || lower == "image/jpg" {
        return strip_jpeg_metadata(data)
            .ok_or_else(|| "Declared JPEG bytes are malformed and cannot be metadata-scrubbed".to_string());
    }
    if lower == "image/png" {
        return strip_png_metadata(data)
            .ok_or_else(|| "Declared PNG bytes are malformed and cannot be metadata-scrubbed".to_string());
    }
    if lower == "image/webp" {
        return strip_webp_metadata(data)
            .ok_or_else(|| "Declared WebP bytes are malformed and cannot be metadata-scrubbed".to_string());
    }
    if lower == "image/gif" {
        return strip_gif_metadata(data)
            .ok_or_else(|| "Declared GIF bytes are malformed and cannot be metadata-scrubbed".to_string());
    }
    if is_heif_or_avif_mime(&lower) {
        return strip_heif_avif_metadata_strict(data);
    }
    if lower.contains("mp4")
        || lower.contains("quicktime")
        || lower.contains("m4a")
        || lower.contains("m4v")
    {
        return strip_mp4_metadata_strict(data);
    }
    if lower.contains("webm") || lower.contains("matroska") || lower.contains("mkv") {
        return strip_ebml_metadata_strict(data);
    }
    if lower == "application/pdf" || lower.ends_with("/pdf") {
        return strip_pdf_metadata_strict(data, allow_unstripped_signed_pdf);
    }
    if is_id3_audio_mime(&lower) {
        let stripped = strip_id3_metadata_strict(data)?;
        if has_non_audio_container_magic(&stripped) {
            return Err(
                "Declared audio payload contains an embedded non-audio container (polyglot rejected)"
                    .to_string(),
            );
        }
        return Ok(stripped);
    }
    Ok(data.to_vec())
}

/// Losslessly scrub identifying metadata, dispatching on container magic bytes
/// first and falling back to MIME type only when no known signature matches.
///
/// Best-effort variant for general public media uploads: returns the input
/// unchanged if a container cannot be parsed cleanly. Privacy-critical
/// encrypted messaging paths should use [`strip_media_metadata_strict`].
pub fn strip_media_metadata(data: &[u8], mime_type: &str) -> Vec<u8> {
    strip_media_metadata_inner(data, mime_type, 0)
}

fn strip_media_metadata_inner(data: &[u8], mime_type: &str, depth: usize) -> Vec<u8> {
    if data.starts_with(&[0xFF, 0xD8]) {
        return strip_jpeg_metadata(data).unwrap_or_else(|| data.to_vec());
    }
    if data.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]) {
        return strip_png_metadata(data).unwrap_or_else(|| data.to_vec());
    }
    if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        return strip_webp_metadata(data).unwrap_or_else(|| data.to_vec());
    }
    if data.len() >= 6 && (data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a")) {
        return strip_gif_metadata(data).unwrap_or_else(|| data.to_vec());
    }
    let lower = normalize_mime(mime_type);
    if data.len() >= 8 && &data[4..8] == b"ftyp" {
        if is_heif_or_avif_container(data) || is_heif_or_avif_mime(&lower) {
            // Never dispatch AVIF/HEIF/HEIC to `strip_mp4_metadata`, which destroys top-level `meta`.
            return strip_heif_avif_metadata_strict(data).unwrap_or_else(|_| data.to_vec());
        }
        return strip_mp4_metadata(data);
    }
    if data.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return strip_ebml_metadata_strict(data).unwrap_or_else(|_| data.to_vec());
    }
    if data.starts_with(b"%PDF-") {
        return strip_pdf_metadata_strict(data, true).unwrap_or_else(|_| data.to_vec());
    }
    // P0-28: Strip ID3 only for declared audio MIME types; if stripped bytes contain
    // a non-audio container magic header, re-dispatch through the container scrubber.
    if data.starts_with(b"ID3") && is_id3_audio_mime(&lower) {
        let stripped = strip_id3_metadata(data);
        if depth == 0 && has_non_audio_container_magic(&stripped) {
            return strip_media_metadata_inner(&stripped, "", depth + 1);
        }
        return stripped;
    }

    if is_heif_or_avif_mime(&lower) {
        return strip_heif_avif_metadata_strict(data).unwrap_or_else(|_| data.to_vec());
    }
    if lower.contains("mp4")
        || lower.contains("quicktime")
        || lower.contains("m4a")
        || lower.contains("m4v")
    {
        return strip_mp4_metadata(data);
    }
    if lower.contains("webm") || lower.contains("matroska") || lower.contains("mkv") {
        return strip_ebml_metadata_strict(data).unwrap_or_else(|_| data.to_vec());
    }
    if lower == "application/pdf" || lower.ends_with("/pdf") {
        return strip_pdf_metadata_strict(data, true).unwrap_or_else(|_| data.to_vec());
    }
    if is_id3_audio_mime(&lower) {
        let stripped = strip_id3_metadata(data);
        if depth == 0 && has_non_audio_container_magic(&stripped) {
            return strip_media_metadata_inner(&stripped, "", depth + 1);
        }
        return stripped;
    }
    data.to_vec()
}

/// Upper bound on an ICC color profile payload allowed through JPEG/WebP scrubbing.
const MAX_ICC_PROFILE_BYTES: usize = 256 * 1024;

/// Validates the ICC.1 binary header and tag table bounds so forged metadata
/// payloads disguised as `ICCP`/`APP2 ICC_PROFILE` are stripped while genuine
/// color profiles (sRGB, Display P3, AdobeRGB) are preserved.
fn is_valid_icc_profile(icc: &[u8]) -> bool {
    if icc.len() < 132 || icc.len() > MAX_ICC_PROFILE_BYTES {
        return false;
    }
    let declared_size = u32::from_be_bytes([icc[0], icc[1], icc[2], icc[3]]) as usize;
    if declared_size != icc.len() {
        return false;
    }
    if &icc[36..40] != b"acsp" {
        return false;
    }
    let valid_cs = matches!(
        &icc[16..20],
        b"RGB " | b"GRAY" | b"CMYK" | b"Lab " | b"XYZ "
    );
    let valid_pcs = matches!(&icc[20..24], b"XYZ " | b"Lab ");
    if !valid_cs || !valid_pcs {
        return false;
    }
    let tag_count = u32::from_be_bytes([icc[128], icc[129], icc[130], icc[131]]) as usize;
    if tag_count == 0 || tag_count > 64 {
        return false;
    }
    let Some(table_end) = tag_count.checked_mul(12).and_then(|n| n.checked_add(132)) else {
        return false;
    };
    if table_end > icc.len() {
        return false;
    }
    for i in 0..tag_count {
        let off = 132 + i * 12;
        let tag_offset =
            u32::from_be_bytes([icc[off + 4], icc[off + 5], icc[off + 6], icc[off + 7]]) as usize;
        let tag_size =
            u32::from_be_bytes([icc[off + 8], icc[off + 9], icc[off + 10], icc[off + 11]]) as usize;
        let Some(tag_end) = tag_offset.checked_add(tag_size) else {
            return false;
        };
        if tag_offset < table_end || tag_size == 0 || tag_end > icc.len() {
            return false;
        }
    }
    true
}

/// Pre-scans pre-SOS JPEG segments to check whether all `APP2` (`0xE2`)
/// `ICC_PROFILE\0` chunks form a complete, duplicate-free, structurally valid
/// ICC color profile.
fn has_valid_complete_jpeg_icc_profile(data: &[u8]) -> bool {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return false;
    }
    let mut pos = 2usize;
    let mut expected_total: Option<u8> = None;
    let mut chunks: Vec<(u8, &[u8])> = Vec::new();
    let mut seen_seqs = [false; 256];
    let mut total_bytes = 0usize;

    while pos < data.len() {
        if data[pos] != 0xFF {
            return false;
        }
        while pos < data.len() && data[pos] == 0xFF {
            pos += 1;
        }
        if pos >= data.len() {
            return false;
        }
        let marker = data[pos];
        pos += 1;
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        if (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            continue;
        }
        if pos + 2 > data.len() {
            return false;
        }
        let seg_len = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
        if seg_len < 2 || pos + seg_len > data.len() {
            return false;
        }
        if marker == 0xE2 {
            let payload = &data[pos + 2..pos + seg_len];
            if payload.len() >= 12 && &payload[0..12] == b"ICC_PROFILE\0" {
                if payload.len() <= 14 {
                    return false;
                }
                let seq = payload[12];
                let total = payload[13];
                if seq == 0 || total == 0 || seq > total {
                    return false;
                }
                if let Some(prev) = expected_total {
                    if prev != total {
                        return false;
                    }
                } else {
                    expected_total = Some(total);
                }
                if seen_seqs[usize::from(seq)] {
                    return false;
                }
                seen_seqs[usize::from(seq)] = true;
                let icc_part = &payload[14..];
                total_bytes = total_bytes.saturating_add(icc_part.len());
                if total_bytes > MAX_ICC_PROFILE_BYTES {
                    return false;
                }
                chunks.push((seq, icc_part));
            }
        }
        pos += seg_len;
    }

    let Some(total) = expected_total else {
        return false;
    };
    if chunks.len() != usize::from(total) {
        return false;
    }
    chunks.sort_unstable_by_key(|(seq, _)| *seq);
    let mut assembled = Vec::with_capacity(total_bytes);
    for (_, part) in chunks {
        assembled.extend_from_slice(part);
    }
    is_valid_icc_profile(&assembled)
}

/// Fail-closed allowlist JPEG metadata stripper.
///
/// Preserves ONLY SOI (`0xD8`), clean JFIF `APP0` (`0xE0`, stripping embedded
/// thumbnails & `JFXX` extensions), coding/structural markers (`SOF*`, `DHT`,
/// `DAC`, `DQT`, `DNL`, `DRI`, `DHP`, `EXP`), `SOS` (`0xDA`) + entropy-coded
/// scan bytes, `RST0..=RST7` / `TEM`, and `EOI` (`0xD9`).
///
/// Strips `APP1..=APP15` (EXIF, XMP, ICC/MPF/FlashPix, IPTC, Adobe, etc.),
/// `COM`, any unknown markers, and all post-EOI trailers. Returns `None` if
/// truncated, malformed, or missing `EOI`.
pub fn strip_jpeg_metadata(data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return None;
    }
    let keep_valid_icc = has_valid_complete_jpeg_icc_profile(data);
    let mut out = Vec::with_capacity(data.len());
    out.extend_from_slice(&[0xFF, 0xD8]);
    let mut pos = 2usize;
    let mut seen_sos = false;

    while pos < data.len() {
        // Every JPEG segment must begin with 0xFF marker prefix.
        if data[pos] != 0xFF {
            return None;
        }
        while pos < data.len() && data[pos] == 0xFF {
            pos += 1;
        }
        if pos >= data.len() {
            return None;
        }
        let marker = data[pos];
        pos += 1;

        // EOI (0xD9) terminates the image; drop any trailing post-EOI payload.
        if marker == 0xD9 {
            out.extend_from_slice(&[0xFF, 0xD9]);
            return Some(out);
        }
        // Standalone restart/TEM markers carry no length field.
        if (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            out.extend_from_slice(&[0xFF, marker]);
            continue;
        }

        // SOS (0xDA): copy SOS header and entropy-coded scan bytes up to the
        // next real marker (supporting multi-scan progressive JPEGs, stripping
        // any inter-scan APPn/COM, and requiring EOI termination).
        if marker == 0xDA {
            seen_sos = true;
            if pos + 2 > data.len() {
                return None;
            }
            let seg_len = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
            if seg_len < 2 || pos + seg_len > data.len() {
                return None;
            }
            out.extend_from_slice(&[0xFF, marker]);
            out.extend_from_slice(&data[pos..pos + seg_len]);
            pos += seg_len;

            let scan_start = pos;
            let mut found_next_marker = false;
            while pos < data.len() {
                if data[pos] != 0xFF {
                    pos += 1;
                    continue;
                }
                let ff_pos = pos;
                while pos < data.len() && data[pos] == 0xFF {
                    pos += 1;
                }
                if pos >= data.len() {
                    return None;
                }
                let next = data[pos];
                // 0x00 is byte-stuffed literal 0xFF; 0xD0..=0xD7 are restart markers.
                if next == 0x00 || (0xD0..=0xD7).contains(&next) {
                    pos += 1;
                    continue;
                }
                out.extend_from_slice(&data[scan_start..ff_pos]);
                pos = ff_pos;
                found_next_marker = true;
                break;
            }
            if !found_next_marker {
                return None;
            }
            continue;
        }

        if pos + 2 > data.len() {
            return None;
        }
        let seg_len = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
        if seg_len < 2 || pos + seg_len > data.len() {
            return None;
        }

        if marker == 0xE0 {
            // Allowlist ONLY clean JFIF APP0, stripping embedded thumbnails & JFXX.
            let payload = &data[pos + 2..pos + seg_len];
            if payload.len() >= 14 && &payload[0..5] == b"JFIF\0" {
                let mut clean_jfif = [0u8; 14];
                clean_jfif[0..12].copy_from_slice(&payload[0..12]);
                // Zero Xthumbnail / Ythumbnail and omit any thumbnail bytes.
                clean_jfif[12] = 0;
                clean_jfif[13] = 0;
                out.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x10]);
                out.extend_from_slice(&clean_jfif);
            } else if payload == b"JFIF" {
                out.extend_from_slice(&[0xFF, marker]);
                out.extend_from_slice(&data[pos..pos + seg_len]);
            }
        } else if marker == 0xE2 && !seen_sos && keep_valid_icc {
            // W2-P1-17: Retain strictly validated complete multi-chunk APP2 ICC_PROFILE\0.
            let payload = &data[pos + 2..pos + seg_len];
            if payload.len() > 14 && &payload[0..12] == b"ICC_PROFILE\0" {
                out.extend_from_slice(&[0xFF, marker]);
                out.extend_from_slice(&data[pos..pos + seg_len]);
            }
        } else if marker == 0xEE {
            // W2-P1-17: Preserve clean 12-byte Adobe APP14 color transform marker (CMYK/YCCK/RGB).
            let payload = &data[pos + 2..pos + seg_len];
            if payload.len() == 12 && &payload[0..5] == b"Adobe" {
                out.extend_from_slice(&[0xFF, marker]);
                out.extend_from_slice(&data[pos..pos + seg_len]);
            }
        } else {
            let is_allowlisted = matches!(
                marker,
                0xC0..=0xC3 // Baseline / Extended / Progressive / Lossless SOF
                    | 0xC4 // DHT
                    | 0xC5..=0xC7 // Differential SOF
                    | 0xC9..=0xCB // Arithmetic SOF
                    | 0xCC // DAC
                    | 0xCD..=0xCF // Differential arithmetic SOF
                    | 0xDB // DQT
                    | 0xDC // DNL
                    | 0xDD // DRI
                    | 0xDE // DHP
                    | 0xDF // EXP
            );
            if is_allowlisted {
                out.extend_from_slice(&[0xFF, marker]);
                out.extend_from_slice(&data[pos..pos + seg_len]);
            }
        }
        pos += seg_len;
    }

    // Fail closed if EOI (0xFF 0xD9) was never reached.
    None
}

/// Fail-closed allowlist PNG metadata stripper.
///
/// Preserves ONLY `IHDR`, `PLTE`, `IDAT`, `IEND`, `tRNS`, `gAMA`, `cHRM`,
/// `sRGB`, `iCCP`, `pHYs`, `sBIT`, `bKGD`, and APNG chunks (`acTL`, `fcTL`,
/// `fdAT`). Strips `eXIf`, `tEXt`, `zTXt`, `iTXt`, `tIME`, and all unknown
/// ancillary chunks; fails closed (`None`) on unknown critical chunks, missing
/// `IHDR`, truncated chunks, or missing `IEND`.
pub fn strip_png_metadata(data: &[u8]) -> Option<Vec<u8>> {
    const PNG_SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
    if data.len() < 12 || !data.starts_with(&PNG_SIG) {
        return None;
    }
    let mut out = Vec::with_capacity(data.len());
    out.extend_from_slice(&PNG_SIG);
    let mut pos = 8usize;
    let mut saw_ihdr = false;

    while let Some(header_end) = pos.checked_add(12)
        && header_end <= data.len()
    {
        let len = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        let chunk_type = &data[pos + 4..pos + 8];
        let chunk_end = header_end.checked_add(len)?;
        if chunk_end > data.len() {
            return None;
        }
        if !saw_ihdr {
            if chunk_type != b"IHDR" || len != 13 {
                return None;
            }
            saw_ihdr = true;
        } else if chunk_type == b"IHDR" {
            // Duplicate IHDR is malformed.
            return None;
        }
        if chunk_type == b"IEND" && len != 0 {
            // W2-P1-17 / P2-14: Reject non-zero IEND payloads that smuggle metadata.
            return None;
        }
        let is_allowlisted = match chunk_type {
            b"IHDR"
            | b"PLTE"
            | b"IDAT"
            | b"IEND"
            | b"tRNS"
            | b"gAMA"
            | b"cHRM"
            | b"sRGB"
            | b"pHYs"
            | b"sBIT"
            | b"bKGD"
            | b"acTL"
            | b"fcTL"
            | b"fdAT" => true,
            b"iCCP" => {
                // Validate iCCP framing: 1..=79-byte profile name + NUL + compression method 0 + zlib bytes.
                let payload = &data[pos + 8..pos + 8 + len];
                payload
                    .iter()
                    .position(|&b| b == 0)
                    .is_some_and(|nul| (1..=79).contains(&nul) && payload.get(nul + 1) == Some(&0) && payload.len() > nul + 2)
            }
            _ => false,
        };
        if is_allowlisted {
            out.extend_from_slice(&data[pos..chunk_end]);
        } else {
            // Unknown critical chunk (bit 5 of byte 0 is 0): fail closed rather
            // than silently corrupting the image or passing unknown metadata.
            let is_ancillary = (chunk_type[0] & 0x20) != 0;
            if !is_ancillary {
                return None;
            }
        }
        pos = chunk_end;
        if chunk_type == b"IEND" {
            return Some(out);
        }
    }

    None
}

/// Recursively scrubs a WebP `ANMF` chunk payload (16-byte frame header +
/// nested RIFF subchunks), allowlisting ONLY `ALPH`, `VP8 `, and `VP8L`,
/// requiring at least one bitstream subchunk, and zeroing odd RIFF pad bytes.
fn strip_webp_anmf_payload(payload: &[u8]) -> Option<Vec<u8>> {
    if payload.len() < 16 {
        return None;
    }
    let mut out = Vec::with_capacity(payload.len());
    out.extend_from_slice(&payload[..16]);
    let mut pos = 16usize;
    let mut saw_bitstream = false;

    while pos < payload.len() {
        if payload.len() - pos < 8 {
            return None;
        }
        let fourcc = &payload[pos..pos + 4];
        let sub_len = u32::from_le_bytes([
            payload[pos + 4],
            payload[pos + 5],
            payload[pos + 6],
            payload[pos + 7],
        ]) as usize;
        let data_end = pos.checked_add(8)?.checked_add(sub_len)?;
        let padded_end = data_end.checked_add(sub_len & 1)?;
        if padded_end > payload.len() {
            return None;
        }
        if matches!(fourcc, b"ALPH" | b"VP8 " | b"VP8L") {
            if matches!(fourcc, b"VP8 " | b"VP8L") {
                saw_bitstream = true;
            }
            out.extend_from_slice(&payload[pos..data_end]);
            if (sub_len & 1) == 1 {
                // Explicitly zero odd-length RIFF pad byte.
                out.push(0);
            }
        }
        pos = padded_end;
    }

    if !saw_bitstream {
        return None;
    }
    Some(out)
}

/// Fail-closed allowlist WebP metadata stripper.
///
/// Preserves ONLY `VP8 `, `VP8L`, `VP8X` (exact 10 bytes; clearing EXIF bit 3 =
/// `0x08`, XMP bit 2 = `0x04`, and syncing ICCP bit 5 = `0x20`), `ALPH`,
/// `ANIM` (exact 6 bytes), `ANMF` (recursively allowlisting `ALPH`/`VP8 `/`VP8L`
/// subchunks only), and validated `ICCP`. Explicitly zeroes odd RIFF pad bytes,
/// drops `EXIF`, `XMP `, invalid `ICCP`, and any unknown chunks; fails closed
/// (`None`) on truncated/malformed RIFF sizes or missing image payload chunks.
pub fn strip_webp_metadata(data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 12 || &data[0..4] != b"RIFF" || &data[8..12] != b"WEBP" {
        return None;
    }
    let riff_size = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
    let riff_end = 8usize.checked_add(riff_size)?;
    if riff_end < 12 || riff_end > data.len() {
        return None;
    }

    let mut body = Vec::with_capacity(riff_end - 12);
    let mut pos = 12usize;
    let mut saw_image_chunk = false;
    let mut vp8x_flags_pos: Option<usize> = None;
    let mut kept_iccp = false;

    while pos < riff_end {
        if riff_end - pos < 8 {
            return None;
        }
        let fourcc = &data[pos..pos + 4];
        let chunk_len = u32::from_le_bytes([
            data[pos + 4],
            data[pos + 5],
            data[pos + 6],
            data[pos + 7],
        ]) as usize;
        let payload_start = pos.checked_add(8)?;
        let payload_end = payload_start.checked_add(chunk_len)?;
        let padded_len = chunk_len.checked_add(chunk_len & 1)?;
        let chunk_end = payload_start.checked_add(padded_len)?;
        if chunk_end > riff_end {
            return None;
        }

        match fourcc {
            b"VP8X" => {
                if chunk_len != 10 {
                    return None;
                }
                let start_in_body = body.len();
                body.extend_from_slice(&data[pos..payload_end]);
                // Clear EXIF (0x08) and XMP (0x04); ICCP (0x20) synced after loop.
                body[start_in_body + 8] &= !(0x08 | 0x04);
                vp8x_flags_pos = Some(start_in_body + 8);
            }
            b"ANIM" => {
                if chunk_len != 6 {
                    return None;
                }
                body.extend_from_slice(&data[pos..payload_end]);
            }
            b"ICCP" => {
                let payload = &data[payload_start..payload_end];
                if is_valid_icc_profile(payload) {
                    kept_iccp = true;
                    body.extend_from_slice(&data[pos..payload_end]);
                    if (chunk_len & 1) == 1 {
                        body.push(0);
                    }
                }
            }
            b"ANMF" => {
                let clean_anmf = strip_webp_anmf_payload(&data[payload_start..payload_end])?;
                let new_len = u32::try_from(clean_anmf.len()).ok()?;
                body.extend_from_slice(b"ANMF");
                body.extend_from_slice(&new_len.to_le_bytes());
                body.extend_from_slice(&clean_anmf);
                if (clean_anmf.len() & 1) == 1 {
                    body.push(0);
                }
                saw_image_chunk = true;
            }
            b"VP8 " | b"VP8L" | b"ALPH" => {
                if matches!(fourcc, b"VP8 " | b"VP8L") {
                    saw_image_chunk = true;
                }
                body.extend_from_slice(&data[pos..payload_end]);
                if (chunk_len & 1) == 1 {
                    // Explicitly zero odd RIFF pad byte instead of copying input byte.
                    body.push(0);
                }
            }
            _ => {}
        }
        pos = chunk_end;
    }

    if let Some(flags_idx) = vp8x_flags_pos
        && !kept_iccp
    {
        // Clear VP8X ICCP flag (bit 5 = 0x20) if no valid ICCP chunk was retained.
        body[flags_idx] &= !0x20;
    }

    if !saw_image_chunk {
        return None;
    }
    let new_riff_size = u32::try_from(4usize.checked_add(body.len())?).ok()?;
    let mut out = Vec::with_capacity(12 + body.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&new_riff_size.to_le_bytes());
    out.extend_from_slice(b"WEBP");
    out.extend_from_slice(&body);
    Some(out)
}

/// Fail-closed allowlist GIF metadata stripper.
///
/// Preserves the GIF87a/GIF89a header, Logical Screen Descriptor, Global &
/// Local Color Tables, Image Descriptors + LZW data, Graphic Control
/// Extensions (`0xF9`), and loop-count Application Extensions (`NETSCAPE2.0` /
/// `ANIMEXTS1.0`). Strips Comment Extensions (`0xFE`), XMP / unknown
/// Application Extensions, Plain Text Extensions, and post-trailer data.
pub fn strip_gif_metadata(data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 14 || !(data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a")) {
        return None;
    }
    let mut out = Vec::with_capacity(data.len());
    let lsd_packed = data[10];
    let gct_size = if (lsd_packed & 0x80) != 0 {
        3usize.checked_mul(1usize << ((lsd_packed & 0x07) + 1))?
    } else {
        0
    };
    let header_end = 13usize.checked_add(gct_size)?;
    if header_end > data.len() {
        return None;
    }
    out.extend_from_slice(&data[..header_end]);
    let mut pos = header_end;

    let skip_sub_blocks = |buf: &[u8], start: usize| -> Option<usize> {
        let mut cur = start;
        loop {
            let block_len = *buf.get(cur)? as usize;
            cur = cur.checked_add(1)?;
            if block_len == 0 {
                return Some(cur);
            }
            cur = cur.checked_add(block_len)?;
            if cur > buf.len() {
                return None;
            }
        }
    };

    while pos < data.len() {
        let introducer = data[pos];
        match introducer {
            0x3B => {
                // Trailer: stop and discard any trailing bytes.
                out.push(0x3B);
                return Some(out);
            }
            0x2C => {
                // Image Descriptor (10 bytes) + optional LCT + LZW min code size (1 byte) + sub-blocks.
                let desc_end = pos.checked_add(10)?;
                if desc_end > data.len() {
                    return None;
                }
                let img_packed = data[pos + 9];
                let lct_size = if (img_packed & 0x80) != 0 {
                    3usize.checked_mul(1usize << ((img_packed & 0x07) + 1))?
                } else {
                    0
                };
                let lzw_start = desc_end.checked_add(lct_size)?.checked_add(1)?;
                if lzw_start > data.len() {
                    return None;
                }
                let block_end = skip_sub_blocks(data, lzw_start)?;
                out.extend_from_slice(&data[pos..block_end]);
                pos = block_end;
            }
            0x21 => {
                // Extension block: 0x21 <label> <sub-blocks...>
                let label = *data.get(pos + 1)?;
                let sub_start = pos.checked_add(2)?;
                let block_end = skip_sub_blocks(data, sub_start)?;
                match label {
                    0xF9 => {
                        // P2-14: Graphic Control Extension must be a single 4-byte sub-block;
                        // discard any trailing sub-blocks that could smuggle metadata.
                        if data.get(sub_start).copied() != Some(4)
                            || sub_start.checked_add(5).is_none_or(|e| e > block_end)
                        {
                            return None;
                        }
                        out.extend_from_slice(&[0x21, 0xF9, 0x04]);
                        out.extend_from_slice(&data[sub_start + 1..sub_start + 5]);
                        out.push(0x00);
                    }
                    0xFF => {
                        // P2-14: Application Extension — allowlist ONLY NETSCAPE2.0 / ANIMEXTS1.0
                        // with exact single 3-byte loop-count sub-block `[0x03, 0x01, lo, hi]`,
                        // stripping any extra appended metadata sub-blocks.
                        if data.get(sub_start).copied() == Some(11)
                            && let Some(app_id) = data.get(sub_start + 1..sub_start + 12)
                            && (app_id == b"NETSCAPE2.0" || app_id == b"ANIMEXTS1.0")
                            && let Some(loop_sb) = data.get(sub_start + 12..sub_start + 16)
                            && loop_sb[0] == 0x03
                            && loop_sb[1] == 0x01
                        {
                            out.extend_from_slice(&[0x21, 0xFF, 11]);
                            out.extend_from_slice(app_id);
                            out.extend_from_slice(loop_sb);
                            out.push(0x00);
                        }
                    }
                    _ => {} // Strip Comment (0xFE), Plain Text (0x01), XMP, unknown extensions.
                }
                pos = block_end;
            }
            _ => return None,
        }
    }

    // Fail closed if Trailer (0x3B) was never reached.
    None
}

/// Fail-closed ISO-BMFF (MP4/MOV/M4A) metadata scrubber.
///
/// Scrubs in-place (preserving exact byte offsets so `stco`/`co64` tables stay valid):
/// - Converts `udta`, `meta`, `uuid`, `prft`, and 3GPP metadata boxes
///   (`cprt`, `auth`, `titl`, `dscp`, `gnre`, `perf`, `yrrc`, `loci`, `kywd`,
///   `albm`, `rtng`, `clsf`) to `free` with zeroed payloads while preserving
///   structural track reference (`tref`) boxes.
/// - Zeroes `creation_time` and `modification_time` in `mvhd`, `tkhd`, `mdhd`.
/// - Zeroes the human-readable handler name in `hdlr` (keeping `handler_type`).
/// - Zeroes the 32-byte `compressorname` inside `stsd` visual sample entries.
///
/// Returns `Err(...)` if the top-level ISO-BMFF box framing is malformed or truncated.
pub fn strip_mp4_metadata_strict(data: &[u8]) -> Result<Vec<u8>, String> {
    if data.len() < 8 {
        return Err("MP4/MOV container is too short to be valid ISO-BMFF".to_string());
    }
    if is_heif_or_avif_container(data) {
        return strip_heif_avif_metadata_strict(data);
    }
    let mut out = data.to_vec();
    if !scrub_mp4_range(&mut out, 0, data.len(), 0) {
        return Err("Malformed or truncated ISO-BMFF container could not be safely metadata-scrubbed".to_string());
    }
    Ok(out)
}

/// Best-effort ISO-BMFF (MP4/MOV/M4A) metadata scrubber.
pub fn strip_mp4_metadata(data: &[u8]) -> Vec<u8> {
    if is_heif_or_avif_container(data) {
        return strip_heif_avif_metadata_strict(data).unwrap_or_else(|_| data.to_vec());
    }
    let mut out = data.to_vec();
    let _ = scrub_mp4_range(&mut out, 0, data.len(), 0);
    out
}

fn is_heif_or_avif_mime(lower: &str) -> bool {
    matches!(
        lower,
        "image/avif"
            | "image/avif-sequence"
            | "image/heic"
            | "image/heic-sequence"
            | "image/heif"
            | "image/heif-sequence"
    )
}

fn parse_isobmff_box_header(buf: &[u8], pos: usize, end: usize) -> Option<([u8; 4], usize, usize)> {
    if end.saturating_sub(pos) < 8 {
        return None;
    }
    let size32 = u32::from_be_bytes([buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]]) as u64;
    let box_type = [buf[pos + 4], buf[pos + 5], buf[pos + 6], buf[pos + 7]];
    let (box_size, header_len) = if size32 == 0 {
        ((end - pos) as u64, 8usize)
    } else if size32 == 1 {
        if end.saturating_sub(pos) < 16 {
            return None;
        }
        let size64 = u64::from_be_bytes([
            buf[pos + 8],
            buf[pos + 9],
            buf[pos + 10],
            buf[pos + 11],
            buf[pos + 12],
            buf[pos + 13],
            buf[pos + 14],
            buf[pos + 15],
        ]);
        (size64, 16usize)
    } else {
        (size32, 8usize)
    };
    let box_size_usize = usize::try_from(box_size).ok()?;
    if box_size_usize < header_len {
        return None;
    }
    let payload_start = pos.checked_add(header_len)?;
    let box_end = pos.checked_add(box_size_usize)?;
    if box_end > end || box_end <= pos || payload_start > box_end {
        return None;
    }
    Some((box_type, payload_start, box_end))
}

fn is_heif_avif_brand(brand: &[u8]) -> bool {
    matches!(
        brand,
        b"avif"
            | b"avis"
            | b"heic"
            | b"heix"
            | b"hevc"
            | b"hevx"
            | b"heim"
            | b"heis"
            | b"mif1"
            | b"msf1"
            | b"miaf"
    )
}

/// Detect AVIF / HEIC / HEIF (ISO/IEC 23008-12) containers via `ftyp` major/compatible
/// brands OR a top-level `meta` FullBox whose `hdlr` child declares `pict`.
pub fn is_heif_or_avif_container(data: &[u8]) -> bool {
    if data.len() < 12 {
        return false;
    }
    let mut pos = 0usize;
    let end = data.len();
    let mut box_count = 0usize;
    while pos < end && box_count < 64 {
        let Some((box_type, payload_start, box_end)) = parse_isobmff_box_header(data, pos, end)
        else {
            break;
        };
        box_count += 1;
        if &box_type == b"ftyp" {
            let payload = &data[payload_start..box_end];
            if payload.len() >= 4 && is_heif_avif_brand(&payload[0..4]) {
                return true;
            }
            if payload.len() >= 12 {
                for chunk in payload[8..].as_chunks::<4>().0 {
                    if is_heif_avif_brand(chunk) {
                        return true;
                    }
                }
            }
        } else if &box_type == b"meta" && box_end.saturating_sub(payload_start) >= 12 {
            // ISO/IEC 14496-12 `meta` is a FullBox (4-byte version/flags followed by child boxes).
            let mut mpos = payload_start + 4;
            while mpos < box_end {
                let Some((ctype, cpay, cend)) = parse_isobmff_box_header(data, mpos, box_end)
                else {
                    break;
                };
                if &ctype == b"hdlr" && cend.saturating_sub(cpay) >= 12 {
                    if &data[cpay + 8..cpay + 12] == b"pict" {
                        return true;
                    }
                    break;
                }
                mpos = cend;
            }
        }
        pos = box_end;
    }
    false
}

fn read_be_uint(buf: &[u8], pos: usize, size: u8) -> Option<(u64, usize)> {
    match size {
        0 => Some((0, pos)),
        4 => {
            let end = pos.checked_add(4)?;
            let slice = buf.get(pos..end)?;
            Some((
                u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]) as u64,
                end,
            ))
        }
        8 => {
            let end = pos.checked_add(8)?;
            let slice = buf.get(pos..end)?;
            Some((
                u64::from_be_bytes([
                    slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
                ]),
                end,
            ))
        }
        _ => None,
    }
}

fn parse_iinf_metadata_item_ids(payload: &[u8]) -> Result<Vec<u32>, String> {
    if payload.len() < 6 {
        return Err("Truncated ISO/IEC 23008-12 iinf box".to_string());
    }
    let version = payload[0];
    let (entry_count, mut pos) = if version == 0 {
        (u16::from_be_bytes([payload[4], payload[5]]) as usize, 6usize)
    } else if payload.len() >= 8 {
        (
            u32::from_be_bytes([payload[4], payload[5], payload[6], payload[7]]) as usize,
            8usize,
        )
    } else {
        return Err("Truncated ISO/IEC 23008-12 iinf v1 box".to_string());
    };

    if entry_count > 16_384 {
        return Err("Excessive ISO/IEC 23008-12 iinf entry count".to_string());
    }

    let mut metadata_ids = Vec::new();
    for _ in 0..entry_count {
        let Some((box_type, pstart, bend)) = parse_isobmff_box_header(payload, pos, payload.len())
        else {
            return Err("Malformed infe entry inside ISO/IEC 23008-12 iinf box".to_string());
        };
        if &box_type == b"infe" {
            let infe = &payload[pstart..bend];
            if infe.len() < 8 {
                return Err("Truncated infe FullBox".to_string());
            }
            let infe_ver = infe[0];
            match infe_ver {
                0 | 1 => {
                    let item_id = u32::from(u16::from_be_bytes([infe[4], infe[5]]));
                    let tail = String::from_utf8_lossy(&infe[8..]).to_ascii_lowercase();
                    if tail.contains("exif")
                        || tail.contains("xmp")
                        || tail.contains("rdf")
                        || tail.contains("iptc")
                        || tail.contains("metadata")
                    {
                        metadata_ids.push(item_id);
                    }
                }
                2 => {
                    if infe.len() < 12 {
                        return Err("Truncated infe v2 box".to_string());
                    }
                    let item_id = u32::from(u16::from_be_bytes([infe[4], infe[5]]));
                    let item_type = &infe[8..12];
                    if item_type == b"Exif" || item_type == b"mime" {
                        metadata_ids.push(item_id);
                    }
                }
                3 => {
                    if infe.len() < 14 {
                        return Err("Truncated infe v3 box".to_string());
                    }
                    let item_id = u32::from_be_bytes([infe[4], infe[5], infe[6], infe[7]]);
                    let item_type = &infe[10..14];
                    if item_type == b"Exif" || item_type == b"mime" {
                        metadata_ids.push(item_id);
                    }
                }
                _ => {
                    return Err(format!("Unsupported infe version {infe_ver} in AVIF/HEIF"));
                }
            }
        }
        pos = bend;
    }
    Ok(metadata_ids)
}

/// Maximum total extents processed across a single AVIF/HEIF `iloc` box (`P0-30`).
const MAX_TOTAL_ILOC_EXTENTS: usize = 4_096;

fn collect_iloc_zero_ranges(
    iloc: &[u8],
    metadata_ids: &[u32],
    file_len: usize,
    protected_ranges: &[(usize, usize)],
    idat_range: Option<(usize, usize)>,
) -> Result<Vec<(usize, usize)>, String> {
    if iloc.len() < 8 {
        return Err("Truncated ISO/IEC 23008-12 iloc box".to_string());
    }
    let version = iloc[0];
    if version > 2 {
        return Err(format!("Unsupported iloc version {version} in AVIF/HEIF"));
    }
    let offset_size = (iloc[4] >> 4) & 0x0F;
    let length_size = iloc[4] & 0x0F;
    let base_offset_size = (iloc[5] >> 4) & 0x0F;
    let index_size = if version >= 1 { iloc[5] & 0x0F } else { 0 };
    if ![offset_size, length_size, base_offset_size, index_size]
        .into_iter()
        .all(|s| matches!(s, 0 | 4 | 8))
    {
        return Err("Invalid field width in ISO/IEC 23008-12 iloc box".to_string());
    }

    let (item_count, mut pos) = if version < 2 {
        (u16::from_be_bytes([iloc[6], iloc[7]]) as usize, 8usize)
    } else if iloc.len() >= 10 {
        (
            u32::from_be_bytes([iloc[6], iloc[7], iloc[8], iloc[9]]) as usize,
            10usize,
        )
    } else {
        return Err("Truncated ISO/IEC 23008-12 iloc v2 box".to_string());
    };
    if item_count > 16_384 {
        return Err("Excessive ISO/IEC 23008-12 iloc item count".to_string());
    }

    let meta_item_ids: std::collections::HashSet<u32> = metadata_ids.iter().copied().collect();
    let mut remaining = meta_item_ids.clone();
    let mut seen_item_ids: std::collections::HashSet<u32> = std::collections::HashSet::new();
    let mut total_extents = 0usize;
    let mut zero_ranges = Vec::new();

    for _ in 0..item_count {
        let item_id = if version < 2 {
            let slice = iloc
                .get(pos..pos.checked_add(2).ok_or("iloc overflow")?)
                .ok_or("Truncated iloc item_id")?;
            pos += 2;
            u32::from(u16::from_be_bytes([slice[0], slice[1]]))
        } else {
            let slice = iloc
                .get(pos..pos.checked_add(4).ok_or("iloc overflow")?)
                .ok_or("Truncated iloc v2 item_id")?;
            pos += 4;
            u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]])
        };

        // P0-30: Reject duplicate item_id entries in iloc so a dummy first entry
        // cannot shadow real metadata extents in a second entry.
        if !seen_item_ids.insert(item_id) {
            return Err(format!(
                "Duplicate item_id {item_id} in ISO/IEC 23008-12 iloc box"
            ));
        }

        let construction_method = if version >= 1 {
            let slice = iloc
                .get(pos..pos.checked_add(2).ok_or("iloc overflow")?)
                .ok_or("Truncated iloc construction_method")?;
            pos += 2;
            u16::from_be_bytes([slice[0], slice[1]]) & 0x000F
        } else {
            0
        };

        let dri_slice = iloc
            .get(pos..pos.checked_add(2).ok_or("iloc overflow")?)
            .ok_or("Truncated iloc data_reference_index")?;
        let data_reference_index = u16::from_be_bytes([dri_slice[0], dri_slice[1]]);
        pos += 2;

        let (base_offset, next_pos) =
            read_be_uint(iloc, pos, base_offset_size).ok_or("Truncated iloc base_offset")?;
        pos = next_pos;

        let ext_slice = iloc
            .get(pos..pos.checked_add(2).ok_or("iloc overflow")?)
            .ok_or("Truncated iloc extent_count")?;
        let extent_count = u16::from_be_bytes([ext_slice[0], ext_slice[1]]) as usize;
        pos += 2;

        // P0-30: Enforce strict global extent budget and reject zero-byte repeated
        // extent records that would otherwise create a 1B+ iteration CPU bomb.
        total_extents = total_extents
            .checked_add(extent_count)
            .ok_or("AVIF/HEIF iloc total extent count overflow")?;
        if total_extents > MAX_TOTAL_ILOC_EXTENTS {
            return Err(format!(
                "Excessive total extent count in ISO/IEC 23008-12 iloc box (max {MAX_TOTAL_ILOC_EXTENTS})"
            ));
        }
        if extent_count > 1 && offset_size == 0 && length_size == 0 && index_size == 0 {
            return Err(
                "Invalid zero-width repeated extents in ISO/IEC 23008-12 iloc box".to_string(),
            );
        }

        let is_meta_item = meta_item_ids.contains(&item_id);
        remaining.remove(&item_id);
        if is_meta_item {
            if data_reference_index != 0 {
                return Err("AVIF/HEIF metadata item uses external data reference".to_string());
            }
            if construction_method > 1 {
                return Err(format!(
                    "Unsupported iloc construction_method {construction_method} on AVIF/HEIF metadata item"
                ));
            }
        }

        for _ in 0..extent_count {
            let (_ext_idx, np) =
                read_be_uint(iloc, pos, index_size).ok_or("Truncated iloc extent_index")?;
            pos = np;
            let (ext_off, np) =
                read_be_uint(iloc, pos, offset_size).ok_or("Truncated iloc extent_offset")?;
            pos = np;
            let (ext_len, np) =
                read_be_uint(iloc, pos, length_size).ok_or("Truncated iloc extent_length")?;
            pos = np;

            if is_meta_item {
                // P0-30: Per ISO/IEC 14496-12 §8.11.3.2, extent_length == 0 means
                // "to end of resource/file" regardless of length_size (0, 4, or 8).
                if ext_len == 0 {
                    return Err("AVIF/HEIF metadata item uses unbounded extent_length=0".to_string());
                }
                let ext_len_usize =
                    usize::try_from(ext_len).map_err(|_| "AVIF/HEIF extent length overflow")?;
                let rel = base_offset
                    .checked_add(ext_off)
                    .and_then(|v| usize::try_from(v).ok())
                    .ok_or("AVIF/HEIF extent offset overflow")?;

                let (abs_start, abs_end) = if construction_method == 0 {
                    let abs_end = rel
                        .checked_add(ext_len_usize)
                        .ok_or("AVIF/HEIF extent end overflow")?;
                    if abs_end > file_len {
                        return Err("AVIF/HEIF metadata extent extends past EOF".to_string());
                    }
                    for &(ps, pe) in protected_ranges {
                        if rel < pe && abs_end > ps {
                            return Err(
                                "AVIF/HEIF metadata extent overlaps structural container header"
                                    .to_string(),
                            );
                        }
                    }
                    (rel, abs_end)
                } else {
                    let (idat_start, idat_end) = idat_range.ok_or(
                        "AVIF/HEIF metadata item references idat but no idat box exists",
                    )?;
                    let abs_start = idat_start
                        .checked_add(rel)
                        .ok_or("AVIF/HEIF idat extent start overflow")?;
                    let abs_end = abs_start
                        .checked_add(ext_len_usize)
                        .ok_or("AVIF/HEIF idat extent end overflow")?;
                    if abs_end > idat_end {
                        return Err("AVIF/HEIF idat metadata extent extends past idat".to_string());
                    }
                    (abs_start, abs_end)
                };
                if abs_start < abs_end {
                    zero_ranges.push((abs_start, abs_end));
                }
            }
        }
    }

    if !remaining.is_empty() {
        return Err(
            "AVIF/HEIF iinf declared metadata items missing from iloc box".to_string(),
        );
    }
    Ok(zero_ranges)
}

/// Fail-closed ISO/IEC 23008-12 (AVIF / HEIC / HEIF) metadata scrubber.
///
/// Preserves the mandatory top-level `meta` box (`hdlr`/`pitm`/`iinf`/`iloc`/`iprp`)
/// and exact byte offsets while zeroing `Exif` and `mime` (XMP/RDF) item extents in
/// place, zeroing `hdlr` handler names, turning `uuid`/`udta`/3GPP metadata boxes
/// into `free`, and scrubbing any `moov` sequence timestamps.
pub fn strip_heif_avif_metadata_strict(data: &[u8]) -> Result<Vec<u8>, String> {
    if data.len() < 12 || &data[4..8] != b"ftyp" {
        return Err("Invalid or truncated AVIF/HEIF container".to_string());
    }
    let mut out = data.to_vec();
    let total_len = out.len();
    let mut pos = 0usize;
    let mut saw_meta = false;
    let mut protected_ranges: Vec<(usize, usize)> = Vec::new();
    let mut zero_ranges: Vec<(usize, usize)> = Vec::new();

    // First pass: validate top-level framing and collect protected structural box headers.
    while pos < total_len {
        let Some((box_type, payload_start, box_end)) =
            parse_isobmff_box_header(&out, pos, total_len)
        else {
            return Err("Malformed or truncated AVIF/HEIF top-level box framing".to_string());
        };
        if &box_type == b"ftyp" {
            protected_ranges.push((pos, box_end));
        } else if &box_type == b"meta" {
            if box_end.saturating_sub(payload_start) < 4 {
                return Err("Truncated AVIF/HEIF meta FullBox".to_string());
            }
            // Protect `meta` header + 4-byte FullBox version/flags (note `idat` inside `meta`
            // is validated separately against `idat_range`).
            protected_ranges.push((pos, payload_start + 4));
        }
        pos = box_end;
    }

    // Second pass: scrub top-level metadata boxes and inspect `meta` (`iinf`/`iloc`/`idat`).
    pos = 0;
    while pos < total_len {
        let Some((box_type, payload_start, box_end)) =
            parse_isobmff_box_header(&out, pos, total_len)
        else {
            return Err("Malformed AVIF/HEIF container".to_string());
        };
        if matches!(
            &box_type,
            b"udta"
                | b"uuid"
                | b"prft"
                | b"cprt"
                | b"auth"
                | b"titl"
                | b"dscp"
                | b"gnre"
                | b"perf"
                | b"yrrc"
                | b"loci"
                | b"kywd"
                | b"albm"
                | b"rtng"
                | b"clsf"
        ) {
            out[pos + 4..pos + 8].copy_from_slice(b"free");
            out[payload_start..box_end].fill(0);
        } else if &box_type == b"moov" {
            if !scrub_mp4_range(&mut out, payload_start, box_end, 1) {
                return Err("Malformed moov box in AVIF/HEIF sequence".to_string());
            }
        } else if &box_type == b"meta" {
            saw_meta = true;
            let mut mpos = payload_start + 4;
            let mut metadata_item_ids: Vec<u32> = Vec::new();
            let mut iloc_range: Option<(usize, usize)> = None;
            let mut idat_range: Option<(usize, usize)> = None;

            while mpos < box_end {
                let Some((ctype, cpay, cend)) = parse_isobmff_box_header(&out, mpos, box_end)
                else {
                    return Err("Malformed child box inside AVIF/HEIF meta box".to_string());
                };
                match &ctype {
                    b"hdlr" => {
                        zero_mp4_hdlr_name(&mut out[cpay..cend]);
                    }
                    b"udta"
                    | b"uuid"
                    | b"prft"
                    | b"cprt"
                    | b"auth"
                    | b"titl"
                    | b"dscp"
                    | b"gnre"
                    | b"perf"
                    | b"yrrc"
                    | b"loci"
                    | b"kywd"
                    | b"albm"
                    | b"rtng"
                    | b"clsf" => {
                        out[mpos + 4..mpos + 8].copy_from_slice(b"free");
                        out[cpay..cend].fill(0);
                    }
                    b"iinf" => {
                        protected_ranges.push((mpos, cend));
                        metadata_item_ids.extend(parse_iinf_metadata_item_ids(&out[cpay..cend])?);
                    }
                    b"iloc" => {
                        // P0-30: Reject duplicate iloc boxes inside meta.
                        if iloc_range.is_some() {
                            return Err(
                                "Duplicate iloc box inside AVIF/HEIF meta box".to_string(),
                            );
                        }
                        protected_ranges.push((mpos, cend));
                        iloc_range = Some((cpay, cend));
                    }
                    b"idat" => {
                        // P0-30: Reject duplicate idat boxes inside meta.
                        if idat_range.is_some() {
                            return Err(
                                "Duplicate idat box inside AVIF/HEIF meta box".to_string(),
                            );
                        }
                        idat_range = Some((cpay, cend));
                    }
                    _ => {}
                }
                mpos = cend;
            }

            if !metadata_item_ids.is_empty() {
                let Some((iloc_start, iloc_end)) = iloc_range else {
                    return Err(
                        "AVIF/HEIF has EXIF/XMP items in iinf without an iloc box".to_string(),
                    );
                };
                let ranges = collect_iloc_zero_ranges(
                    &out[iloc_start..iloc_end],
                    &metadata_item_ids,
                    total_len,
                    &protected_ranges,
                    idat_range,
                )?;
                zero_ranges.extend(ranges);
            }
        }
        pos = box_end;
    }

    if !saw_meta {
        return Err("AVIF/HEIF container is missing mandatory meta box".to_string());
    }

    for (start, end) in zero_ranges {
        out[start..end].fill(0);
    }

    Ok(out)
}

/// Zero `creation_time` and `modification_time` in an ISO-BMFF FullBox payload
/// (`mvhd`, `tkhd`, `mdhd`): version 0 stores two u32 timestamps at payload
/// offsets `4..12`; version 1 stores two u64 timestamps at offsets `4..20`.
fn zero_mp4_fullbox_timestamps(payload: &mut [u8]) {
    if payload.len() < 12 {
        return;
    }
    let version = payload[0];
    if version == 0 {
        payload[4..12].fill(0);
    } else if version == 1 && payload.len() >= 20 {
        payload[4..20].fill(0);
    }
}

/// Zero the human-readable `name` string inside an ISO-BMFF `hdlr` box
/// (payload layout: 4 bytes ver/flags + 4 bytes pre_defined + 4 bytes handler_type
/// + 12 bytes reserved = 24 bytes header, followed by `name`).
fn zero_mp4_hdlr_name(payload: &mut [u8]) {
    if payload.len() > 24 {
        payload[24..].fill(0);
    }
}

/// Zero the 32-byte `compressorname` inside `stsd` visual sample entries
/// (ISO/IEC 14496-12 VisualSampleEntry: 8-byte box hdr + 6 reserved + 2 data_ref_idx
/// + 16 pre_defined/reserved + 4 width/height + 8 horiz/vert res + 4 reserved
/// + 2 frame_count = 50 bytes before 32-byte `compressorname` at `50..82`).
fn scrub_mp4_stsd_compressor_names(payload: &mut [u8]) {
    if payload.len() < 8 {
        return;
    }
    let entry_count = u32::from_be_bytes([payload[4], payload[5], payload[6], payload[7]]) as usize;
    let mut pos = 8usize;
    for _ in 0..entry_count.min(64) {
        if payload.len().saturating_sub(pos) < 8 {
            break;
        }
        let size = u32::from_be_bytes([
            payload[pos],
            payload[pos + 1],
            payload[pos + 2],
            payload[pos + 3],
        ]) as usize;
        if size < 8 || pos.checked_add(size).is_none_or(|end| end > payload.len()) {
            break;
        }
        let fourcc = &payload[pos + 4..pos + 8];
        let is_visual = matches!(
            fourcc,
            b"avc1" | b"avc3" | b"hev1" | b"hvc1" | b"mp4v" | b"vp09" | b"av01" | b"encv"
        );
        if is_visual && size >= 82 {
            payload[pos + 50..pos + 82].fill(0);
        }
        pos += size;
    }
}

/// Returns `true` if the byte range parsed cleanly through `end`, or `false` if
/// truncated/malformed box framing was encountered.
fn scrub_mp4_range(buf: &mut [u8], start: usize, end: usize, depth: usize) -> bool {
    let end = end.min(buf.len());
    if depth > 8 {
        return false;
    }
    let mut pos = start;
    while pos < end {
        if end - pos < 8 {
            return false;
        }
        let size32 = u32::from_be_bytes([buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]]) as u64;
        let box_type = [buf[pos + 4], buf[pos + 5], buf[pos + 6], buf[pos + 7]];
        let (box_size, header_len) = if size32 == 0 {
            ((end - pos) as u64, 8usize)
        } else if size32 == 1 {
            if end.saturating_sub(pos) < 16 {
                return false;
            }
            let size64 = u64::from_be_bytes([
                buf[pos + 8],
                buf[pos + 9],
                buf[pos + 10],
                buf[pos + 11],
                buf[pos + 12],
                buf[pos + 13],
                buf[pos + 14],
                buf[pos + 15],
            ]);
            (size64, 16usize)
        } else {
            (size32, 8usize)
        };

        let Ok(box_size_usize) = usize::try_from(box_size) else {
            return false;
        };
        if box_size_usize < header_len {
            return false;
        }
        let Some(payload_start) = pos.checked_add(header_len) else {
            return false;
        };
        let Some(box_end) = pos.checked_add(box_size_usize) else {
            return false;
        };
        if box_end > end || box_end <= pos || payload_start > box_end {
            return false;
        }

        if matches!(
            &box_type,
            b"udta"
                | b"meta"
                | b"uuid"
                | b"prft"
                | b"cprt"
                | b"auth"
                | b"titl"
                | b"dscp"
                | b"gnre"
                | b"perf"
                | b"yrrc"
                | b"loci"
                | b"kywd"
                | b"albm"
                | b"rtng"
                | b"clsf"
        ) {
            buf[pos + 4..pos + 8].copy_from_slice(b"free");
            buf[payload_start..box_end].fill(0);
        } else if matches!(&box_type, b"mvhd" | b"tkhd" | b"mdhd") {
            zero_mp4_fullbox_timestamps(&mut buf[payload_start..box_end]);
        } else if &box_type == b"hdlr" {
            zero_mp4_hdlr_name(&mut buf[payload_start..box_end]);
        } else if &box_type == b"stsd" {
            scrub_mp4_stsd_compressor_names(&mut buf[payload_start..box_end]);
        } else if matches!(
            &box_type,
            b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" | b"edts" | b"moof" | b"traf"
        ) && !scrub_mp4_range(buf, payload_start, box_end, depth + 1)
        {
            return false;
        }

        pos = box_end;
    }
    true
}

// ─── Matroska / WebM EBML in-place scrubber ─────────────────────────────

fn read_ebml_id(buf: &[u8], pos: usize) -> Option<(u32, usize)> {
    let first = *buf.get(pos)?;
    if first == 0 {
        return None;
    }
    let width = first.leading_zeros() as usize + 1;
    if width > 4 || pos + width > buf.len() {
        return None;
    }
    let mut id = 0u32;
    for b in &buf[pos..pos + width] {
        id = (id << 8) | u32::from(*b);
    }
    Some((id, width))
}

fn read_ebml_size(buf: &[u8], pos: usize) -> Option<(Option<u64>, usize)> {
    let first = *buf.get(pos)?;
    if first == 0 {
        return None;
    }
    let width = first.leading_zeros() as usize + 1;
    if width > 8 || pos + width > buf.len() {
        return None;
    }
    let mask = if width == 8 {
        0u8
    } else {
        (1u8 << (8 - width)) - 1
    };
    let mut val = u64::from(first & mask);
    let mut all_ones = (first & mask) == mask;
    for &b in &buf[pos + 1..pos + width] {
        val = (val << 8) | u64::from(b);
        if b != 0xFF {
            all_ones = false;
        }
    }
    Some((if all_ones { None } else { Some(val) }, width))
}

/// Overwrite `slice` (length >= 2) in-place with a valid EBML `Void` (`0xEC`)
/// element of the exact same total byte length so `SeekHead`/`Cues` offsets stay intact.
fn overwrite_with_ebml_void(slice: &mut [u8]) -> bool {
    let total = slice.len();
    if total < 2 {
        return false;
    }
    for width in 1usize..=8 {
        if total < 1 + width {
            return false;
        }
        let payload_len = (total - 1 - width) as u64;
        let max_known = (1u64 << (7 * width)) - 2; // reserve all-ones for unknown size
        if payload_len <= max_known {
            slice[0] = 0xEC; // EBML Void ID
            for i in 0..width {
                let shift = 8 * (width - 1 - i);
                slice[1 + i] = ((payload_len >> shift) & 0xFF) as u8;
            }
            if width < 8 {
                slice[1] |= 1u8 << (8 - width);
            } else {
                slice[1] = 0x01;
            }
            slice[1 + width..].fill(0);
            return true;
        }
    }
    false
}

/// Fail-closed in-place Matroska / WebM EBML metadata scrubber.
///
/// Replaces `Info` identifying elements (`MuxingApp`, `WritingApp`, `Title`,
/// `DateUTC`, `SegmentFilename`, `PrevFilename`, `NextFilename`, `SegmentUID`,
/// `PrevUID`, `NextUID`, `SegmentFamily`), top-level `Tags` / `Attachments`,
/// `TrackEntry.Name`, and any invalidated sibling `CRC-32` (`0xBF`) elements
/// with exact-length EBML `Void` (`0xEC`) elements so `SeekHead` and `Cues`
/// offsets never shift. Continues scanning past unknown-size `Cluster` elements
/// so trailing `Tags`/`Attachments`/`Info` elements are never bypassed.
pub fn strip_ebml_metadata_strict(data: &[u8]) -> Result<Vec<u8>, String> {
    if data.len() < 4 || !data.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return Err("Invalid WebM/Matroska EBML header".to_string());
    }
    let mut out = data.to_vec();
    if scrub_ebml_range(&mut out, 0, data.len(), 0).is_none() {
        return Err("Malformed or truncated WebM/Matroska EBML container could not be safely scrubbed".to_string());
    }
    Ok(out)
}

fn is_ebml_segment_level1_id(id: u32) -> bool {
    matches!(
        id,
        0x114D_9B74 // SeekHead
            | 0x1549_A966 // Info
            | 0x1654_AE6B // Tracks
            | 0x1043_A770 // Chapters
            | 0x1F43_B675 // Cluster
            | 0x1C53_BB6B // Cues
            | 0x1941_A469 // Attachments
            | 0x1254_C367 // Tags
    )
}

/// Walks child elements inside an unknown-size `Cluster` until the next
/// Level-1 `Segment` element ID or `end`. Returns `None` if malformed.
fn skip_unknown_size_ebml_cluster(buf: &[u8], start: usize, end: usize) -> Option<usize> {
    let mut cpos = start;
    while cpos < end {
        let (cid, cid_len) = read_ebml_id(buf, cpos)?;
        if is_ebml_segment_level1_id(cid) {
            return Some(cpos);
        }
        let (csize_opt, csize_len) = read_ebml_size(buf, cpos.checked_add(cid_len)?)?;
        let cpay = cpos.checked_add(cid_len)?.checked_add(csize_len)?;
        let csize = usize::try_from(csize_opt?).ok()?;
        let cend = cpay.checked_add(csize)?;
        if cend > end {
            return None;
        }
        cpos = cend;
    }
    Some(end)
}

/// Returns `Some(modified)` on valid EBML framing (`modified == true` if any
/// byte in `start..end` was voided), or `None` on malformed/truncated framing.
/// Whenever a master element is modified, any sibling `CRC-32` (`0xBF`) child
/// elements inside that master are also voided in-place so demuxers do not
/// reject stale CRC-32 checksums (`W2-P1-17`).
fn scrub_ebml_range(buf: &mut [u8], start: usize, end: usize, depth: usize) -> Option<bool> {
    const EBML_SEGMENT: u32 = 0x1853_8067;
    const EBML_INFO: u32 = 0x1549_A966;
    const EBML_TRACKS: u32 = 0x1654_AE6B;
    const EBML_TRACK_ENTRY: u32 = 0xAE;
    const EBML_TAGS: u32 = 0x1254_C367;
    const EBML_ATTACHMENTS: u32 = 0x1941_A469;
    const EBML_CLUSTER: u32 = 0x1F43_B675;
    const EBML_CRC32: u32 = 0xBF;

    if depth > 6 {
        return None;
    }
    let mut pos = start;
    let mut modified = false;
    let mut crc_ranges: Vec<(usize, usize)> = Vec::new();

    while pos < end {
        let (id, id_len) = read_ebml_id(buf, pos)?;
        let (size_opt, size_len) = read_ebml_size(buf, pos.checked_add(id_len)?)?;
        let payload_start = pos.checked_add(id_len)?.checked_add(size_len)?;
        if payload_start > end {
            return None;
        }
        let elem_end = match size_opt {
            Some(sz) => {
                let sz_usize = usize::try_from(sz).ok()?;
                let next = payload_start.checked_add(sz_usize)?;
                if next > end {
                    return None;
                }
                next
            }
            None => {
                // Unknown-size master element (common for streamed Segment / Cluster).
                if id == EBML_SEGMENT {
                    let child_mod = scrub_ebml_range(buf, payload_start, end, depth + 1)?;
                    modified |= child_mod;
                    break;
                }
                if id == EBML_CLUSTER {
                    // W2-P1-17: Continue past unknown-size Cluster so trailing
                    // Tags / Attachments / Info elements are still scrubbed!
                    pos = skip_unknown_size_ebml_cluster(buf, payload_start, end)?;
                    continue;
                }
                return None;
            }
        };

        if id == EBML_CRC32 {
            crc_ranges.push((pos, elem_end));
            pos = elem_end;
            continue;
        }

        let should_void = matches!(
            id,
            EBML_TAGS
                | EBML_ATTACHMENTS
                | 0x4D80 // MuxingApp
                | 0x5741 // WritingApp
                | 0x7BA9 // Title
                | 0x4461 // DateUTC
                | 0x7384 // SegmentFilename
                | 0x3C_83AB // PrevFilename
                | 0x3E_83BB // NextFilename
                | 0x73A4 // SegmentUID
                | 0x3C_B923 // PrevUID
                | 0x3E_B923 // NextUID
                | 0x4444 // SegmentFamily
                | 0x536E // TrackEntry.Name
        );
        if should_void {
            if !overwrite_with_ebml_void(&mut buf[pos..elem_end]) {
                return None;
            }
            modified = true;
        } else if matches!(id, EBML_SEGMENT | EBML_INFO | EBML_TRACKS | EBML_TRACK_ENTRY) {
            let child_mod = scrub_ebml_range(buf, payload_start, elem_end, depth + 1)?;
            modified |= child_mod;
        }
        pos = elem_end;
    }

    if modified {
        for (cs, ce) in crc_ranges {
            if !overwrite_with_ebml_void(&mut buf[cs..ce]) {
                return None;
            }
        }
    }
    Some(modified)
}

// ─── PDF in-place metadata scrubber ─────────────────────────────────────

fn find_bytes(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from >= haystack.len() || needle.len() > haystack.len() - from {
        return None;
    }
    haystack[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|off| from + off)
}

fn is_pdf_whitespace(b: u8) -> bool {
    matches!(b, 0x00 | b'\t' | b'\n' | 0x0C | b'\r' | b' ')
}

fn is_pdf_delimiter(b: u8) -> bool {
    matches!(
        b,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

fn skip_pdf_ws_and_comments(data: &[u8], mut pos: usize, limit: usize) -> usize {
    while pos < limit {
        let b = data[pos];
        if is_pdf_whitespace(b) {
            pos += 1;
        } else if b == b'%' {
            while pos < limit && !matches!(data[pos], b'\r' | b'\n') {
                pos += 1;
            }
        } else {
            break;
        }
    }
    pos
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Maximum bytes decoded into the reusable PDF name scratch buffer.
/// Longer names still have their `#XX` escapes validated without allocating.
const MAX_PDF_NAME_COMPARE_LEN: usize = 128;
const MAX_PDF_SCAN_DEPTH: usize = 32;
const MAX_PDF_BALANCED_DEPTH: usize = 128;
const MAX_PDF_TOKENS: usize = 500_000;
const MAX_PDF_OBJECTS: usize = 200_000;
const MAX_PDF_SMALL_DICT_FIELDS: usize = 4_096;

/// Read a PDF Name token starting with `/` at `pos`, decoding `#XX` hex escapes
/// into the reusable `decoded` scratch buffer (eliminating per-name heap
/// allocation). Returns `(end_pos, truncated)`.
fn read_pdf_name_into(
    data: &[u8],
    pos: usize,
    limit: usize,
    decoded: &mut Vec<u8>,
) -> Result<(usize, bool), String> {
    if pos >= limit || data[pos] != b'/' {
        return Err("Expected PDF name starting with '/'".to_string());
    }
    decoded.clear();
    decoded.push(b'/');
    let mut truncated = false;
    let mut i = pos + 1;
    while i < limit {
        let b = data[i];
        if is_pdf_whitespace(b) || is_pdf_delimiter(b) {
            break;
        }
        let ch = if b == b'#' {
            if i + 2 >= limit {
                return Err("Truncated #XX hex escape in PDF name".to_string());
            }
            let hi = hex_nibble(data[i + 1])
                .ok_or_else(|| "Invalid #XX hex escape in PDF name".to_string())?;
            let lo = hex_nibble(data[i + 2])
                .ok_or_else(|| "Invalid #XX hex escape in PDF name".to_string())?;
            i += 3;
            (hi << 4) | lo
        } else {
            i += 1;
            b
        };
        if decoded.len() < MAX_PDF_NAME_COMPARE_LEN {
            decoded.push(ch);
        } else {
            truncated = true;
        }
    }
    Ok((i, truncated))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PdfKnownName {
    Info,
    Id,
    Metadata,
    Type,
    Subtype,
    Length,
    Filter,
    DecodeParms,
    Trapped,
    Encrypt,
    ObjStm,
    ByteRange,
    Sig,
    DocMdp,
    Cert,
    DocTimeStamp,
    Contents,
    SubFilter,
    SigFlags,
    XRef,
    Xml,
    Other,
}

fn classify_pdf_name(decoded: &[u8], truncated: bool) -> PdfKnownName {
    if truncated {
        return PdfKnownName::Other;
    }
    match decoded {
        b"/Info" => PdfKnownName::Info,
        b"/ID" => PdfKnownName::Id,
        b"/Metadata" => PdfKnownName::Metadata,
        b"/Type" => PdfKnownName::Type,
        b"/Subtype" => PdfKnownName::Subtype,
        b"/Length" => PdfKnownName::Length,
        b"/Filter" => PdfKnownName::Filter,
        b"/DecodeParms" | b"/DP" => PdfKnownName::DecodeParms,
        b"/Trapped" => PdfKnownName::Trapped,
        b"/Encrypt" => PdfKnownName::Encrypt,
        b"/ObjStm" => PdfKnownName::ObjStm,
        b"/ByteRange" => PdfKnownName::ByteRange,
        b"/Sig" => PdfKnownName::Sig,
        b"/DocMDP" => PdfKnownName::DocMdp,
        b"/Cert" => PdfKnownName::Cert,
        b"/DocTimeStamp" => PdfKnownName::DocTimeStamp,
        b"/Contents" => PdfKnownName::Contents,
        b"/SubFilter" => PdfKnownName::SubFilter,
        b"/SigFlags" => PdfKnownName::SigFlags,
        b"/XRef" => PdfKnownName::XRef,
        b"/XML" => PdfKnownName::Xml,
        _ => PdfKnownName::Other,
    }
}

/// Advance past a PDF literal string `(...)` starting at `pos` (`data[pos] == b'('`).
/// Returns the index immediately AFTER the closing `)`.
fn scan_pdf_literal_string(data: &[u8], pos: usize, limit: usize) -> Option<usize> {
    if pos >= limit || data[pos] != b'(' {
        return None;
    }
    let mut depth = 1usize;
    let mut i = pos + 1;
    let mut escaped = false;
    while i < limit && depth > 0 {
        let b = data[i];
        if escaped {
            escaped = false;
        } else if b == b'\\' {
            escaped = true;
        } else if b == b'(' {
            depth += 1;
        } else if b == b')' {
            depth -= 1;
            if depth == 0 {
                return Some(i + 1);
            }
        }
        i += 1;
    }
    None
}

/// Advance past a PDF hex string `<...>` starting at `pos` (`data[pos] == b'<'` and not `<<`).
/// Returns the index immediately AFTER the closing `>`.
fn scan_pdf_hex_string(data: &[u8], pos: usize, limit: usize) -> Option<usize> {
    if pos >= limit || data[pos] != b'<' || data.get(pos + 1) == Some(&b'<') {
        return None;
    }
    let mut i = pos + 1;
    while i < limit {
        if data[i] == b'>' {
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

/// Scan a balanced PDF dictionary `<< ... >>` starting at `pos` (`&data[pos..pos+2] == b"<<"`).
/// Returns the index immediately AFTER the matching closing `>>`.
fn scan_balanced_pdf_dict(data: &[u8], pos: usize, limit: usize) -> Option<usize> {
    if pos + 2 > limit || &data[pos..pos + 2] != b"<<" {
        return None;
    }
    let mut depth = 1usize;
    let mut i = pos + 2;
    while i < limit {
        match data[i] {
            b'%' => {
                while i < limit && !matches!(data[i], b'\r' | b'\n') {
                    i += 1;
                }
            }
            b'(' => {
                i = scan_pdf_literal_string(data, i, limit)?;
            }
            b'<' if i + 1 < limit && data[i + 1] == b'<' => {
                depth += 1;
                if depth > MAX_PDF_BALANCED_DEPTH {
                    return None;
                }
                i += 2;
            }
            b'<' => {
                i = scan_pdf_hex_string(data, i, limit)?;
            }
            b'>' if i + 1 < limit && data[i + 1] == b'>' => {
                depth -= 1;
                i += 2;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => i += 1,
        }
    }
    None
}

/// Scan a balanced PDF array `[ ... ]` starting at `pos` (`data[pos] == b'['`).
fn scan_balanced_pdf_array(data: &[u8], pos: usize, limit: usize) -> Option<usize> {
    if pos >= limit || data[pos] != b'[' {
        return None;
    }
    let mut depth = 1usize;
    let mut i = pos + 1;
    while i < limit {
        match data[i] {
            b'%' => {
                while i < limit && !matches!(data[i], b'\r' | b'\n') {
                    i += 1;
                }
            }
            b'(' => {
                i = scan_pdf_literal_string(data, i, limit)?;
            }
            b'<' if i + 1 < limit && data[i + 1] == b'<' => {
                i = scan_balanced_pdf_dict(data, i, limit)?;
            }
            b'<' => {
                i = scan_pdf_hex_string(data, i, limit)?;
            }
            b'[' => {
                depth += 1;
                if depth > MAX_PDF_BALANCED_DEPTH {
                    return None;
                }
                i += 1;
            }
            b']' => {
                depth -= 1;
                i += 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => i += 1,
        }
    }
    None
}

fn read_pdf_word(data: &[u8], pos: usize, limit: usize) -> (&[u8], usize) {
    let mut i = pos;
    while i < limit && !is_pdf_whitespace(data[i]) && !is_pdf_delimiter(data[i]) {
        i += 1;
    }
    (&data[pos..i], i)
}

#[derive(Debug, Clone, Copy)]
enum PdfValueKind {
    LiteralString,
    HexString,
    Name,
    IndirectRef(u32, u16),
    Array,
    Dict,
    Null,
    Other,
}

/// Compact, zero-allocation span representation of a single dictionary field
/// used strictly when scrubbing targeted `/Info` and `/Metadata` dictionaries.
#[derive(Debug, Clone, Copy)]
struct PdfDictFieldSpan {
    key_known: PdfKnownName,
    key_start: usize,
    val_start: usize,
    val_end: usize,
    kind: PdfValueKind,
}

/// Parse top-level key/value spans inside a balanced PDF dictionary `<< ... >>`
/// without allocating per-name `Vec<u8>`s (using a single scratch buffer and a
/// strict entry cap).
fn parse_pdf_dict_field_spans(
    data: &[u8],
    dict_start: usize,
    dict_end: usize,
    name_buf: &mut Vec<u8>,
) -> Result<Vec<PdfDictFieldSpan>, String> {
    if dict_end < dict_start + 4 || &data[dict_start..dict_start + 2] != b"<<" {
        return Err("Malformed PDF dictionary bounds".to_string());
    }
    let inner_end = dict_end - 2;
    let mut pos = skip_pdf_ws_and_comments(data, dict_start + 2, inner_end);
    let mut fields = Vec::new();

    while pos < inner_end {
        if fields.len() >= MAX_PDF_SMALL_DICT_FIELDS {
            return Err("PDF metadata dictionary exceeds maximum field count".to_string());
        }
        if data[pos] != b'/' {
            return Err("Expected PDF dictionary key name".to_string());
        }
        let key_start = pos;
        let (after_key, key_trunc) = read_pdf_name_into(data, pos, inner_end, name_buf)?;
        let key_known = classify_pdf_name(name_buf, key_trunc);
        let val_start = skip_pdf_ws_and_comments(data, after_key, inner_end);
        if val_start >= inner_end {
            return Err("PDF dictionary key missing value".to_string());
        }

        let (val_end, kind) = match data[val_start] {
            b'(' => {
                let end = scan_pdf_literal_string(data, val_start, inner_end)
                    .ok_or_else(|| "Unclosed PDF literal string in dictionary".to_string())?;
                (end, PdfValueKind::LiteralString)
            }
            b'<' if val_start + 1 < inner_end && data[val_start + 1] == b'<' => {
                let end = scan_balanced_pdf_dict(data, val_start, inner_end)
                    .ok_or_else(|| "Unclosed nested PDF dictionary".to_string())?;
                (end, PdfValueKind::Dict)
            }
            b'<' => {
                let end = scan_pdf_hex_string(data, val_start, inner_end)
                    .ok_or_else(|| "Unclosed PDF hex string in dictionary".to_string())?;
                (end, PdfValueKind::HexString)
            }
            b'[' => {
                let end = scan_balanced_pdf_array(data, val_start, inner_end)
                    .ok_or_else(|| "Unclosed PDF array in dictionary".to_string())?;
                (end, PdfValueKind::Array)
            }
            b'/' => {
                let (end, _) = read_pdf_name_into(data, val_start, inner_end, name_buf)?;
                (end, PdfValueKind::Name)
            }
            _ => {
                let (tok1, after1) = read_pdf_word(data, val_start, inner_end);
                if tok1.is_empty() {
                    return Err("Unexpected delimiter while parsing PDF dictionary value".to_string());
                }
                if tok1 == b"null" {
                    (after1, PdfValueKind::Null)
                } else if let Ok(n1) = std::str::from_utf8(tok1)
                    .ok()
                    .and_then(|s| s.parse::<i64>().ok())
                    .ok_or(())
                {
                    let p2 = skip_pdf_ws_and_comments(data, after1, inner_end);
                    let (tok2, after2) = read_pdf_word(data, p2, inner_end);
                    let p3 = skip_pdf_ws_and_comments(data, after2, inner_end);
                    let (tok3, after3) = read_pdf_word(data, p3, inner_end);
                    if n1 >= 0
                        && tok3 == b"R"
                        && let Ok(obj_num) = u32::try_from(n1)
                        && let Some(gen_num) =
                            std::str::from_utf8(tok2).ok().and_then(|s| s.parse::<u16>().ok())
                    {
                        (after3, PdfValueKind::IndirectRef(obj_num, gen_num))
                    } else {
                        (after1, PdfValueKind::Other)
                    }
                } else {
                    (after1, PdfValueKind::Other)
                }
            }
        };

        fields.push(PdfDictFieldSpan {
            key_known,
            key_start,
            val_start,
            val_end,
            kind,
        });
        pos = skip_pdf_ws_and_comments(data, val_end, inner_end);
    }

    Ok(fields)
}

#[derive(Debug, Clone, Copy)]
struct PdfIndirectObject {
    body_start: usize,
    body_end: usize,
}

#[derive(Debug, Clone, Copy)]
struct PdfStreamRecord {
    dict_start: usize,
    dict_end: usize,
    body_start: usize,
    body_end: usize,
    enclosing_obj: Option<(u32, u16)>,
    explicit_metadata: bool,
}

fn is_allowed_removable_pdf_filter(name: &[u8]) -> bool {
    matches!(
        name,
        b"/FlateDecode"
            | b"/Fl"
            | b"/ASCIIHexDecode"
            | b"/AHx"
            | b"/ASCII85Decode"
            | b"/A85"
            | b"/LZWDecode"
            | b"/LZW"
            | b"/RunLengthDecode"
            | b"/RL"
    )
}

fn validate_metadata_filter_array(
    data: &[u8],
    start: usize,
    end: usize,
    name_buf: &mut Vec<u8>,
) -> Result<(), String> {
    if end < start + 2 || data[start] != b'[' || data[end - 1] != b']' {
        return Err("Malformed /Filter array on PDF metadata stream".to_string());
    }
    let mut pos = skip_pdf_ws_and_comments(data, start + 1, end - 1);
    while pos < end - 1 {
        if data[pos] != b'/' {
            return Err("Unsupported non-name entry in PDF metadata /Filter array".to_string());
        }
        let (next, truncated) = read_pdf_name_into(data, pos, end - 1, name_buf)?;
        if truncated || !is_allowed_removable_pdf_filter(name_buf) {
            return Err(format!(
                "Unsupported PDF metadata stream filter {}",
                String::from_utf8_lossy(name_buf)
            ));
        }
        pos = skip_pdf_ws_and_comments(data, next, end - 1);
    }
    Ok(())
}

struct PdfScanResult {
    is_encrypted: bool,
    is_signed: bool,
    has_obj_stm: bool,
    /// Maps `(obj_num, gen_num)` to ALL incremental revisions defined in the file.
    objects: std::collections::HashMap<(u32, u16), Vec<PdfIndirectObject>>,
    info_obj_ids: std::collections::HashSet<(u32, u16)>,
    inline_info_dicts: Vec<(usize, usize)>,
    metadata_obj_ids: std::collections::HashSet<(u32, u16)>,
    id_arrays: Vec<(usize, usize)>,
    id_obj_ids: std::collections::HashSet<(u32, u16)>,
    streams: Vec<PdfStreamRecord>,
}

struct PdfScanWork {
    remaining_tokens: usize,
    total_objects: usize,
    is_encrypted: bool,
    has_obj_stm: bool,
    has_doc_mdp: bool,
    has_sig_flags_nonzero: bool,
    has_local_sig: bool,
    saw_byte_range: bool,
    saw_sig_keyword: bool,
    info_obj_ids: std::collections::HashSet<(u32, u16)>,
    inline_info_dicts: Vec<(usize, usize)>,
    metadata_obj_ids: std::collections::HashSet<(u32, u16)>,
    id_arrays: Vec<(usize, usize)>,
    id_obj_ids: std::collections::HashSet<(u32, u16)>,
}

impl PdfScanWork {
    fn consume_token(&mut self) -> Result<(), String> {
        if self.remaining_tokens == 0 {
            return Err("PDF structure exceeds maximum token scan budget".to_string());
        }
        self.remaining_tokens -= 1;
        Ok(())
    }

    fn note_global_name(&mut self, known: PdfKnownName) {
        match known {
            PdfKnownName::Encrypt => self.is_encrypted = true,
            PdfKnownName::ObjStm => self.has_obj_stm = true,
            PdfKnownName::DocMdp => self.has_doc_mdp = true,
            PdfKnownName::ByteRange => self.saw_byte_range = true,
            PdfKnownName::Sig | PdfKnownName::Cert | PdfKnownName::DocTimeStamp => {
                self.saw_sig_keyword = true;
            }
            _ => {}
        }
    }
}

/// Depth- and token-bounded streaming PDF dictionary scanner (`P0-29`).
///
/// Recurses into nested `<< ... >>` dictionaries and `[ ... ]` arrays to detect
/// nested `/DocMDP`, `/Sig`, `/Type`-less `/ByteRange`+`/Contents`, `/Encrypt`,
/// `/ObjStm`, `/Info`, `/ID`, and `/Metadata` targets in O(1) extra memory per token.
fn scan_pdf_dict_streaming(
    data: &[u8],
    dict_start: usize,
    dict_end: usize,
    in_trailer: bool,
    depth: usize,
    work: &mut PdfScanWork,
    name_buf: &mut Vec<u8>,
) -> Result<(Option<usize>, bool), String> {
    if depth > MAX_PDF_SCAN_DEPTH {
        return Err("PDF dictionary nesting depth exceeds limit".to_string());
    }
    if dict_end < dict_start + 4 || &data[dict_start..dict_start + 2] != b"<<" {
        return Err("Malformed PDF dictionary bounds".to_string());
    }
    let inner_end = dict_end - 2;
    let mut pos = skip_pdf_ws_and_comments(data, dict_start + 2, inner_end);

    let mut local_byte_range = false;
    let mut local_sig_companion = false;
    let mut is_xref = false;
    let mut is_explicit_metadata = false;
    let mut direct_length: Option<usize> = None;
    let mut local_info_ref: Option<(u32, u16)> = None;
    let mut local_inline_info: Option<(usize, usize)> = None;
    let mut local_invalid_info = false;
    let mut local_id_array: Option<(usize, usize)> = None;
    let mut local_id_ref: Option<(u32, u16)> = None;

    while pos < inner_end {
        work.consume_token()?;
        if data[pos] != b'/' {
            return Err("Expected PDF dictionary key name".to_string());
        }
        let (after_key, key_trunc) = read_pdf_name_into(data, pos, inner_end, name_buf)?;
        let key = classify_pdf_name(name_buf, key_trunc);
        work.note_global_name(key);
        match key {
            PdfKnownName::ByteRange => local_byte_range = true,
            PdfKnownName::Sig
            | PdfKnownName::DocMdp
            | PdfKnownName::Cert
            | PdfKnownName::DocTimeStamp
            | PdfKnownName::Contents
            | PdfKnownName::SubFilter => local_sig_companion = true,
            _ => {}
        }

        let val_start = skip_pdf_ws_and_comments(data, after_key, inner_end);
        if val_start >= inner_end {
            return Err("PDF dictionary key missing value".to_string());
        }

        let val_end = match data[val_start] {
            b'(' => {
                if key == PdfKnownName::Info {
                    local_invalid_info = true;
                }
                scan_pdf_literal_string(data, val_start, inner_end)
                    .ok_or_else(|| "Unclosed PDF literal string in dictionary".to_string())?
            }
            b'<' if val_start + 1 < inner_end && data[val_start + 1] == b'<' => {
                let end = scan_balanced_pdf_dict(data, val_start, inner_end)
                    .ok_or_else(|| "Unclosed nested PDF dictionary".to_string())?;
                scan_pdf_dict_streaming(data, val_start, end, false, depth + 1, work, name_buf)?;
                if key == PdfKnownName::Info {
                    local_inline_info = Some((val_start, end));
                }
                end
            }
            b'<' => {
                if key == PdfKnownName::Info {
                    local_invalid_info = true;
                }
                scan_pdf_hex_string(data, val_start, inner_end)
                    .ok_or_else(|| "Unclosed PDF hex string in dictionary".to_string())?
            }
            b'[' => {
                if key == PdfKnownName::Info {
                    local_invalid_info = true;
                }
                let end = scan_balanced_pdf_array(data, val_start, inner_end)
                    .ok_or_else(|| "Unclosed PDF array in dictionary".to_string())?;
                scan_pdf_array_streaming(data, val_start, end, depth + 1, work, name_buf)?;
                if key == PdfKnownName::Id {
                    local_id_array = Some((val_start, end));
                }
                end
            }
            b'/' => {
                if key == PdfKnownName::Info {
                    local_invalid_info = true;
                }
                let (end, val_trunc) = read_pdf_name_into(data, val_start, inner_end, name_buf)?;
                let val_known = classify_pdf_name(name_buf, val_trunc);
                work.note_global_name(val_known);
                if matches!(
                    val_known,
                    PdfKnownName::Sig
                        | PdfKnownName::DocMdp
                        | PdfKnownName::Cert
                        | PdfKnownName::DocTimeStamp
                ) {
                    local_sig_companion = true;
                }
                if key == PdfKnownName::Type && val_known == PdfKnownName::XRef {
                    is_xref = true;
                }
                if (key == PdfKnownName::Type && val_known == PdfKnownName::Metadata)
                    || (key == PdfKnownName::Subtype && val_known == PdfKnownName::Xml)
                {
                    is_explicit_metadata = true;
                }
                end
            }
            _ => {
                let (tok1, after1) = read_pdf_word(data, val_start, inner_end);
                if tok1.is_empty() {
                    return Err("Unexpected delimiter while parsing PDF dictionary value".to_string());
                }
                if tok1 == b"null" {
                    after1
                } else if let Some(n1) = std::str::from_utf8(tok1)
                    .ok()
                    .and_then(|s| s.parse::<i64>().ok())
                {
                    let p2 = skip_pdf_ws_and_comments(data, after1, inner_end);
                    let (tok2, after2) = read_pdf_word(data, p2, inner_end);
                    let p3 = skip_pdf_ws_and_comments(data, after2, inner_end);
                    let (tok3, after3) = read_pdf_word(data, p3, inner_end);
                    if n1 >= 0
                        && tok3 == b"R"
                        && let Ok(obj_num) = u32::try_from(n1)
                        && let Some(gen_num) =
                            std::str::from_utf8(tok2).ok().and_then(|s| s.parse::<u16>().ok())
                    {
                        if key == PdfKnownName::Info {
                            local_info_ref = Some((obj_num, gen_num));
                        } else if key == PdfKnownName::Metadata {
                            work.metadata_obj_ids.insert((obj_num, gen_num));
                        } else if key == PdfKnownName::Id {
                            local_id_ref = Some((obj_num, gen_num));
                        }
                        after3
                    } else {
                        if key == PdfKnownName::Info {
                            local_invalid_info = true;
                        }
                        if key == PdfKnownName::Length && n1 >= 0 {
                            direct_length = usize::try_from(n1).ok();
                        } else if key == PdfKnownName::SigFlags && n1 != 0 {
                            work.has_sig_flags_nonzero = true;
                        }
                        after1
                    }
                } else {
                    if key == PdfKnownName::Info {
                        local_invalid_info = true;
                    }
                    after1
                }
            }
        };

        pos = skip_pdf_ws_and_comments(data, val_end, inner_end);
    }

    if local_byte_range && local_sig_companion {
        work.has_local_sig = true;
    }
    if in_trailer || is_xref {
        if local_invalid_info {
            return Err("Invalid value for PDF trailer/xref /Info entry".to_string());
        }
        if let Some(id) = local_info_ref {
            work.info_obj_ids.insert(id);
        }
        if let Some(span) = local_inline_info {
            work.inline_info_dicts.push(span);
        }
        if let Some(span) = local_id_array {
            work.id_arrays.push(span);
        }
        if let Some(id) = local_id_ref {
            work.id_obj_ids.insert(id);
        }
    }

    Ok((direct_length, is_explicit_metadata))
}

fn scan_pdf_array_streaming(
    data: &[u8],
    arr_start: usize,
    arr_end: usize,
    depth: usize,
    work: &mut PdfScanWork,
    name_buf: &mut Vec<u8>,
) -> Result<(), String> {
    if depth > MAX_PDF_SCAN_DEPTH {
        return Err("PDF array nesting depth exceeds limit".to_string());
    }
    if arr_end < arr_start + 2 || data[arr_start] != b'[' || data[arr_end - 1] != b']' {
        return Err("Malformed PDF array bounds".to_string());
    }
    let inner_end = arr_end - 1;
    let mut pos = skip_pdf_ws_and_comments(data, arr_start + 1, inner_end);
    while pos < inner_end {
        work.consume_token()?;
        match data[pos] {
            b'(' => {
                pos = scan_pdf_literal_string(data, pos, inner_end)
                    .ok_or_else(|| "Unclosed PDF literal string in array".to_string())?;
            }
            b'<' if pos + 1 < inner_end && data[pos + 1] == b'<' => {
                let end = scan_balanced_pdf_dict(data, pos, inner_end)
                    .ok_or_else(|| "Unclosed PDF dictionary in array".to_string())?;
                scan_pdf_dict_streaming(data, pos, end, false, depth + 1, work, name_buf)?;
                pos = end;
            }
            b'<' => {
                pos = scan_pdf_hex_string(data, pos, inner_end)
                    .ok_or_else(|| "Unclosed PDF hex string in array".to_string())?;
            }
            b'[' => {
                let end = scan_balanced_pdf_array(data, pos, inner_end)
                    .ok_or_else(|| "Unclosed nested PDF array".to_string())?;
                scan_pdf_array_streaming(data, pos, end, depth + 1, work, name_buf)?;
                pos = end;
            }
            b'/' => {
                let (next, trunc) = read_pdf_name_into(data, pos, inner_end, name_buf)?;
                work.note_global_name(classify_pdf_name(name_buf, trunc));
                pos = next;
            }
            _ => {
                let (tok, next) = read_pdf_word(data, pos, inner_end);
                if tok.is_empty() {
                    pos += 1;
                } else {
                    pos = next;
                }
            }
        }
        pos = skip_pdf_ws_and_comments(data, pos, inner_end);
    }
    Ok(())
}

/// Parse indirect objects (preserving ALL incremental revisions), balanced
/// dictionaries (recursing into nested dicts/arrays), and stream boundaries
/// across a PDF with O(N) bounded memory and a strict token/depth budget.
fn scan_pdf_structure(data: &[u8]) -> Result<PdfScanResult, String> {
    let len = data.len();
    let mut objects: std::collections::HashMap<(u32, u16), Vec<PdfIndirectObject>> =
        std::collections::HashMap::new();
    let mut streams: Vec<PdfStreamRecord> = Vec::new();
    let mut name_buf = Vec::with_capacity(64);
    let mut work = PdfScanWork {
        remaining_tokens: MAX_PDF_TOKENS,
        total_objects: 0,
        is_encrypted: false,
        has_obj_stm: false,
        has_doc_mdp: false,
        has_sig_flags_nonzero: false,
        has_local_sig: false,
        saw_byte_range: false,
        saw_sig_keyword: false,
        info_obj_ids: std::collections::HashSet::new(),
        inline_info_dicts: Vec::new(),
        metadata_obj_ids: std::collections::HashSet::new(),
        id_arrays: Vec::new(),
        id_obj_ids: std::collections::HashSet::new(),
    };

    let mut current_obj: Option<((u32, u16), usize)> = None;
    let mut expect_trailer_dict = false;
    let mut pos = 0usize;

    while pos < len {
        pos = skip_pdf_ws_and_comments(data, pos, len);
        if pos >= len {
            break;
        }
        work.consume_token()?;
        match data[pos] {
            b'(' => {
                expect_trailer_dict = false;
                pos = scan_pdf_literal_string(data, pos, len)
                    .ok_or_else(|| "Unclosed PDF literal string".to_string())?;
            }
            b'<' if pos + 1 < len && data[pos + 1] == b'<' => {
                let in_trailer = expect_trailer_dict;
                expect_trailer_dict = false;
                let dict_start = pos;
                let dict_end = scan_balanced_pdf_dict(data, dict_start, len)
                    .ok_or_else(|| "Unclosed PDF dictionary".to_string())?;
                let (direct_len, explicit_metadata) = scan_pdf_dict_streaming(
                    data,
                    dict_start,
                    dict_end,
                    in_trailer,
                    0,
                    &mut work,
                    &mut name_buf,
                )?;

                // Check if `stream` immediately follows this dictionary.
                let after_dict = skip_pdf_ws_and_comments(data, dict_end, len);
                let (word, after_word) = read_pdf_word(data, after_dict, len);
                if word == b"stream" {
                    let mut body_start = after_word;
                    if data.get(body_start) == Some(&b'\r') {
                        body_start += 1;
                    }
                    if data.get(body_start) == Some(&b'\n') {
                        body_start += 1;
                    }
                    let (body_end, next_pos) = if let Some(dlen) = direct_len
                        && let Some(cand_end) = body_start.checked_add(dlen)
                        && cand_end <= len
                    {
                        let check_pos = skip_pdf_ws_and_comments(data, cand_end, len);
                        let (ew, after_ew) = read_pdf_word(data, check_pos, len);
                        if ew == b"endstream" {
                            (cand_end, after_ew)
                        } else {
                            let found = find_bytes(data, b"endstream", body_start)
                                .ok_or_else(|| "PDF stream missing endstream marker".to_string())?;
                            (found, found + b"endstream".len())
                        }
                    } else {
                        let found = find_bytes(data, b"endstream", body_start)
                            .ok_or_else(|| "PDF stream missing endstream marker".to_string())?;
                        (found, found + b"endstream".len())
                    };
                    streams.push(PdfStreamRecord {
                        dict_start,
                        dict_end,
                        body_start,
                        body_end,
                        enclosing_obj: current_obj.map(|(id, _)| id),
                        explicit_metadata,
                    });
                    pos = next_pos;
                } else {
                    pos = dict_end;
                }
            }
            b'<' => {
                expect_trailer_dict = false;
                pos = scan_pdf_hex_string(data, pos, len)
                    .ok_or_else(|| "Unclosed PDF hex string".to_string())?;
            }
            b'[' => {
                expect_trailer_dict = false;
                let end = scan_balanced_pdf_array(data, pos, len)
                    .ok_or_else(|| "Unclosed PDF array".to_string())?;
                scan_pdf_array_streaming(data, pos, end, 0, &mut work, &mut name_buf)?;
                pos = end;
            }
            b'/' => {
                expect_trailer_dict = false;
                let (next, trunc) = read_pdf_name_into(data, pos, len, &mut name_buf)?;
                work.note_global_name(classify_pdf_name(&name_buf, trunc));
                pos = next;
            }
            b']' | b'{' | b'}' | b')' | b'>' => {
                expect_trailer_dict = false;
                pos += 1;
            }
            _ => {
                let (tok1, after1) = read_pdf_word(data, pos, len);
                if tok1 == b"trailer" {
                    expect_trailer_dict = true;
                    pos = after1;
                    continue;
                }
                expect_trailer_dict = false;
                if tok1 == b"endobj" {
                    if let Some((obj_id, body_start)) = current_obj.take() {
                        work.total_objects += 1;
                        if work.total_objects > MAX_PDF_OBJECTS {
                            return Err("PDF exceeds maximum indirect object count".to_string());
                        }
                        objects.entry(obj_id).or_default().push(PdfIndirectObject {
                            body_start,
                            body_end: pos,
                        });
                    }
                    pos = after1;
                    continue;
                }
                if let Some(obj_num) =
                    std::str::from_utf8(tok1).ok().and_then(|s| s.parse::<u32>().ok())
                {
                    let p2 = skip_pdf_ws_and_comments(data, after1, len);
                    let (tok2, after2) = read_pdf_word(data, p2, len);
                    let p3 = skip_pdf_ws_and_comments(data, after2, len);
                    let (tok3, after3) = read_pdf_word(data, p3, len);
                    if tok3 == b"obj"
                        && let Some(gen_num) =
                            std::str::from_utf8(tok2).ok().and_then(|s| s.parse::<u16>().ok())
                    {
                        current_obj = Some(((obj_num, gen_num), after3));
                        pos = after3;
                        continue;
                    }
                }
                pos = after1;
            }
        }
    }

    let is_signed = work.has_local_sig
        || work.has_doc_mdp
        || work.has_sig_flags_nonzero
        || (work.saw_byte_range && work.saw_sig_keyword);

    Ok(PdfScanResult {
        is_encrypted: work.is_encrypted,
        is_signed,
        has_obj_stm: work.has_obj_stm,
        objects,
        info_obj_ids: work.info_obj_ids,
        inline_info_dicts: work.inline_info_dicts,
        metadata_obj_ids: work.metadata_obj_ids,
        id_arrays: work.id_arrays,
        id_obj_ids: work.id_obj_ids,
        streams,
    })
}

fn scrub_pdf_id_array(out: &mut [u8], arr_start: usize, arr_end: usize) -> Result<(), String> {
    if arr_end < arr_start + 2 || out[arr_start] != b'[' || out[arr_end - 1] != b']' {
        return Err("Malformed PDF trailer /ID array".to_string());
    }
    let inner_end = arr_end - 1;
    let mut pos = skip_pdf_ws_and_comments(out, arr_start + 1, inner_end);
    while pos < inner_end {
        if out[pos] == b'<' && out.get(pos + 1) != Some(&b'<') {
            let end = scan_pdf_hex_string(out, pos, inner_end)
                .ok_or_else(|| "Unclosed hex string in PDF /ID array".to_string())?;
            if end >= pos + 2 {
                out[pos + 1..end - 1].fill(b'0');
            }
            pos = end;
        } else if out[pos] == b'(' {
            let end = scan_pdf_literal_string(out, pos, inner_end)
                .ok_or_else(|| "Unclosed literal string in PDF /ID array".to_string())?;
            if end >= pos + 2 {
                out[pos + 1..end - 1].fill(b' ');
            }
            pos = end;
        } else {
            let (_, next) = read_pdf_word(out, pos, inner_end);
            if next == pos {
                pos += 1;
            } else {
                pos = next;
            }
        }
        pos = skip_pdf_ws_and_comments(out, pos, inner_end);
    }
    Ok(())
}

/// Fail-closed, stream-aware, bounded-memory in-place PDF metadata scrubber (`P0-29`).
///
/// - Refuses encrypted (`/Encrypt`), digitally signed (including nested `/DocMDP`,
///   `/Type`-less `/ByteRange`+`/Contents`, `/SubFilter`, `/DocTimeStamp`, `/SigFlags`),
///   or compressed object-stream (`/ObjStm`) PDFs unless `allow_unstripped_signed_pdf`
///   is `true`.
/// - Scopes `/Info` dictionary scrubbing strictly to `/Info` dictionary object(s)
///   referenced by trailer/xref across ALL incremental revisions (preserving
///   `/Outlines` / Bookmark `/Title` and structure elements!), resolves indirect
///   string references across all revisions, scrubs trailer `/ID` arrays, and scrubs
///   both `/Type /Metadata`/`/Subtype /XML` and `/Metadata <n> <g> R` streams.
pub fn strip_pdf_metadata_strict(
    data: &[u8],
    allow_unstripped_signed_pdf: bool,
) -> Result<Vec<u8>, String> {
    if !data.starts_with(b"%PDF-") || find_bytes(data, b"%%EOF", 0).is_none() {
        return Err("Invalid or truncated PDF document".to_string());
    }

    let PdfScanResult {
        is_encrypted,
        is_signed,
        has_obj_stm,
        objects,
        info_obj_ids,
        inline_info_dicts,
        metadata_obj_ids,
        id_arrays,
        id_obj_ids,
        streams,
    } = match scan_pdf_structure(data) {
        Ok(parsed) => parsed,
        Err(err) => {
            if allow_unstripped_signed_pdf {
                return Ok(data.to_vec());
            }
            return Err(err);
        }
    };

    if is_encrypted || is_signed || has_obj_stm {
        if allow_unstripped_signed_pdf {
            return Ok(data.to_vec());
        }
        let reason = if has_obj_stm {
            "PDF contains compressed object streams (/ObjStm) that cannot be safely metadata-scrubbed in-place"
        } else {
            "Encrypted or digitally signed PDF cannot be safely metadata-scrubbed without explicit opt-in"
        };
        return Err(reason.to_string());
    }

    let mut out = data.to_vec();
    let mut name_buf = Vec::with_capacity(64);

    // 1. Scrub ONLY `/Info` dictionaries referenced by trailer/xref (indirect across ALL
    //    incremental revisions, plus inline `/Info << ... >>`), leaving `/Outlines`
    //    bookmarks and non-Info dictionaries completely intact.
    let mut scrub_info_dict_span = |dict_start: usize, dict_end: usize| -> Result<(), String> {
        let fields = parse_pdf_dict_field_spans(data, dict_start, dict_end, &mut name_buf)?;
        for f in fields {
            if matches!(f.key_known, PdfKnownName::Type | PdfKnownName::Trapped) {
                continue;
            }
            match f.kind {
                PdfValueKind::LiteralString | PdfValueKind::HexString => {
                    if f.val_end >= f.val_start + 2 {
                        out[f.val_start + 1..f.val_end - 1].fill(b' ');
                    }
                }
                PdfValueKind::IndirectRef(obj_num, gen_num) => {
                    let Some(revisions) = objects.get(&(obj_num, gen_num)) else {
                        if allow_unstripped_signed_pdf {
                            continue;
                        }
                        return Err(format!(
                            "PDF /Info entry references unresolvable indirect object {obj_num} {gen_num} R"
                        ));
                    };
                    for target in revisions {
                        let body_pos =
                            skip_pdf_ws_and_comments(&out, target.body_start, target.body_end);
                        if body_pos < target.body_end
                            && out[body_pos] == b'('
                            && let Some(str_end) =
                                scan_pdf_literal_string(&out, body_pos, target.body_end)
                        {
                            out[body_pos + 1..str_end - 1].fill(b' ');
                            continue;
                        }
                        if body_pos < target.body_end
                            && out[body_pos] == b'<'
                            && let Some(str_end) =
                                scan_pdf_hex_string(&out, body_pos, target.body_end)
                        {
                            out[body_pos + 1..str_end - 1].fill(b' ');
                            continue;
                        }
                        if body_pos < target.body_end
                            && read_pdf_word(&out, body_pos, target.body_end).0 == b"null"
                        {
                            continue;
                        }
                        if !allow_unstripped_signed_pdf {
                            return Err(format!(
                                "PDF /Info entry references non-string indirect object {obj_num} {gen_num} R"
                            ));
                        }
                    }
                }
                PdfValueKind::Null => {}
                _ => {
                    if !allow_unstripped_signed_pdf {
                        return Err("PDF /Info entry has non-scrubbable value type".to_string());
                    }
                }
            }
        }
        Ok(())
    };

    for obj_id in &info_obj_ids {
        let Some(revisions) = objects.get(obj_id) else {
            if allow_unstripped_signed_pdf {
                return Ok(data.to_vec());
            }
            return Err(format!(
                "PDF trailer /Info references missing or compressed object {} {} R",
                obj_id.0, obj_id.1
            ));
        };
        for target in revisions {
            let body_pos = skip_pdf_ws_and_comments(data, target.body_start, target.body_end);
            if body_pos < target.body_end
                && read_pdf_word(data, body_pos, target.body_end).0 == b"null"
            {
                continue;
            }
            let Some(dict_end) = scan_balanced_pdf_dict(data, body_pos, target.body_end) else {
                if allow_unstripped_signed_pdf {
                    return Ok(data.to_vec());
                }
                return Err(format!(
                    "PDF /Info object {} {} R is not a valid dictionary",
                    obj_id.0, obj_id.1
                ));
            };
            scrub_info_dict_span(body_pos, dict_end)?;
        }
    }

    for &(start, end) in &inline_info_dicts {
        scrub_info_dict_span(start, end)?;
    }

    // 2. Scrub trailer/xref `/ID` fingerprint arrays (direct and indirect).
    for &(start, end) in &id_arrays {
        scrub_pdf_id_array(&mut out, start, end)?;
    }
    for obj_id in &id_obj_ids {
        if let Some(revisions) = objects.get(obj_id) {
            for target in revisions {
                let body_pos = skip_pdf_ws_and_comments(&out, target.body_start, target.body_end);
                if let Some(arr_end) = scan_balanced_pdf_array(&out, body_pos, target.body_end) {
                    scrub_pdf_id_array(&mut out, body_pos, arr_end)?;
                }
            }
        }
    }

    // 3. Scrub metadata streams (`/Type /Metadata`, `/Subtype /XML`, AND any stream
    //    object targeted by `/Metadata <n> <g> R` even if it omits `/Type`/`/Subtype`),
    //    never corrupting non-metadata streams (e.g., Image XObjects).
    let mut scrubbed_meta_objs: std::collections::HashSet<(u32, u16)> =
        std::collections::HashSet::new();
    for s in &streams {
        let is_meta_stream = s.explicit_metadata
            || s.enclosing_obj
                .is_some_and(|id| metadata_obj_ids.contains(&id));
        if !is_meta_stream {
            continue;
        }
        if let Some(id) = s.enclosing_obj {
            scrubbed_meta_objs.insert(id);
        }

        let fields = parse_pdf_dict_field_spans(data, s.dict_start, s.dict_end, &mut name_buf)?;
        for f in fields {
            if f.key_known == PdfKnownName::Filter {
                match f.kind {
                    PdfValueKind::Name => {
                        let (_, trunc) =
                            read_pdf_name_into(data, f.val_start, f.val_end, &mut name_buf)?;
                        if !trunc && is_allowed_removable_pdf_filter(&name_buf) {
                            out[f.key_start..f.val_end].fill(b' ');
                        } else if !allow_unstripped_signed_pdf {
                            return Err(
                                "PDF metadata stream uses unsupported or indirect /Filter"
                                    .to_string(),
                            );
                        } else {
                            return Ok(data.to_vec());
                        }
                    }
                    PdfValueKind::Array => {
                        validate_metadata_filter_array(data, f.val_start, f.val_end, &mut name_buf)?;
                        out[f.key_start..f.val_end].fill(b' ');
                    }
                    _ => {
                        if !allow_unstripped_signed_pdf {
                            return Err(
                                "PDF metadata stream uses unsupported or indirect /Filter"
                                    .to_string(),
                            );
                        }
                        return Ok(data.to_vec());
                    }
                }
            } else if f.key_known == PdfKnownName::DecodeParms {
                match f.kind {
                    PdfValueKind::Dict | PdfValueKind::Array | PdfValueKind::Null => {
                        out[f.key_start..f.val_end].fill(b' ');
                    }
                    _ => {
                        if !allow_unstripped_signed_pdf {
                            return Err(
                                "PDF metadata stream uses indirect /DecodeParms".to_string(),
                            );
                        }
                        return Ok(data.to_vec());
                    }
                }
            }
        }

        out[s.body_start..s.body_end].fill(b' ');
    }

    // Fail closed if any `/Metadata <n> <g> R` points to a missing/compressed object.
    for obj_id in &metadata_obj_ids {
        if scrubbed_meta_objs.contains(obj_id) {
            continue;
        }
        let is_null_only = objects.get(obj_id).is_some_and(|revs| {
            !revs.is_empty()
                && revs.iter().all(|r| {
                    let p = skip_pdf_ws_and_comments(data, r.body_start, r.body_end);
                    p < r.body_end && read_pdf_word(data, p, r.body_end).0 == b"null"
                })
        });
        if !is_null_only {
            if allow_unstripped_signed_pdf {
                return Ok(data.to_vec());
            }
            return Err(format!(
                "PDF /Metadata references missing or non-stream object {} {} R",
                obj_id.0, obj_id.1
            ));
        }
    }

    // 4. Scrub uncompressed XMP packets (`<?xpacket ... ?> ... <?xpacket end=...?>` and `<x:xmpmeta...></x:xmpmeta>`),
    //    failing closed in strict mode if an opening XMP marker has no closing marker.
    for (open_pat, close_pat) in [
        (&b"<?xpacket"[..], &b"<?xpacket end="[..]),
        (&b"<x:xmpmeta"[..], &b"</x:xmpmeta>"[..]),
    ] {
        let mut cursor = 0usize;
        while let Some(start) = find_bytes(&out, open_pat, cursor) {
            let Some(close_start) = find_bytes(&out, close_pat, start + open_pat.len()) else {
                if allow_unstripped_signed_pdf {
                    break;
                }
                return Err("Unclosed XMP metadata packet could not be safely scrubbed".to_string());
            };
            let end = if close_pat == b"<?xpacket end=" {
                let Some(qend) = find_bytes(&out, b"?>", close_start) else {
                    if allow_unstripped_signed_pdf {
                        break;
                    }
                    return Err("Unclosed <?xpacket end=...> tag in PDF".to_string());
                };
                qend + 2
            } else {
                close_start + close_pat.len()
            };
            out[start..end].fill(b' ');
            cursor = end;
        }
    }

    Ok(out)
}

/// Extract GPS `(latitude, longitude)` in decimal degrees from a JPEG's
/// `APP1` EXIF segment BEFORE [`strip_media_metadata`] removes it.
///
/// Used solely to offer an opt-in coarse city/geohash suggestion in the local
/// composer; raw EXIF is always stripped prior to upload.
pub fn extract_jpeg_exif_gps(data: &[u8]) -> Option<(f64, f64)> {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return None;
    }
    let mut pos = 2usize;
    while pos + 4 <= data.len() {
        if data[pos] != 0xFF {
            return None;
        }
        while pos < data.len() && data[pos] == 0xFF {
            pos += 1;
        }
        if pos >= data.len() {
            return None;
        }
        let marker = data[pos];
        pos += 1;
        if marker == 0xD9 || marker == 0xDA {
            return None;
        }
        if (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            continue;
        }
        if pos + 2 > data.len() {
            return None;
        }
        let seg_len = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
        if seg_len < 2 || pos + seg_len > data.len() {
            return None;
        }
        if marker == 0xE1 {
            let payload = &data[pos + 2..pos + seg_len];
            if payload.len() >= 14
                && &payload[0..6] == b"Exif\0\0"
                && let Some(coords) = parse_tiff_gps(&payload[6..])
            {
                return Some(coords);
            }
        }
        pos += seg_len;
    }
    None
}

fn parse_tiff_gps(tiff: &[u8]) -> Option<(f64, f64)> {
    if tiff.len() < 8 {
        return None;
    }
    let le = match &tiff[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let read_u16 = |off: usize| -> Option<u16> {
        let end = off.checked_add(2)?;
        let bytes: [u8; 2] = tiff.get(off..end)?.try_into().ok()?;
        Some(if le {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        })
    };
    let read_u32 = |off: usize| -> Option<u32> {
        let end = off.checked_add(4)?;
        let bytes: [u8; 4] = tiff.get(off..end)?.try_into().ok()?;
        Some(if le {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        })
    };
    if read_u16(2)? != 42 {
        return None;
    }
    let ifd0_off = usize::try_from(read_u32(4)?).ok()?;
    let ifd0_count = read_u16(ifd0_off)? as usize;
    let mut gps_ifd_off: Option<usize> = None;
    for i in 0..ifd0_count.min(256) {
        let entry = ifd0_off.checked_add(2)?.checked_add(i.checked_mul(12)?)?;
        if read_u16(entry)? == 0x8825 {
            gps_ifd_off = Some(usize::try_from(read_u32(entry.checked_add(8)?)?).ok()?);
            break;
        }
    }
    let gps_off = gps_ifd_off?;
    let gps_count = read_u16(gps_off)? as usize;

    let mut lat_ref: Option<u8> = None;
    let mut lon_ref: Option<u8> = None;
    let mut lat_dms: Option<[f64; 3]> = None;
    let mut lon_dms: Option<[f64; 3]> = None;

    let read_dms = |val_off: usize| -> Option<[f64; 3]> {
        let mut out = [0.0f64; 3];
        for (idx, slot) in out.iter_mut().enumerate() {
            let base = val_off.checked_add(idx.checked_mul(8)?)?;
            let num = read_u32(base)? as f64;
            let den = read_u32(base.checked_add(4)?)? as f64;
            if den == 0.0 || !num.is_finite() || !den.is_finite() {
                return None;
            }
            *slot = num / den;
        }
        Some(out)
    };

    for i in 0..gps_count.min(64) {
        let entry = gps_off.checked_add(2)?.checked_add(i.checked_mul(12)?)?;
        let tag = read_u16(entry)?;
        let ty = read_u16(entry.checked_add(2)?)?;
        let count = read_u32(entry.checked_add(4)?)?;
        let val_field = entry.checked_add(8)?;
        match tag {
            0x0001 if ty == 2 && count >= 1 => {
                lat_ref = tiff.get(val_field).copied();
            }
            0x0002 if ty == 5 && count >= 3 => {
                let off = usize::try_from(read_u32(val_field)?).ok()?;
                lat_dms = read_dms(off);
            }
            0x0003 if ty == 2 && count >= 1 => {
                lon_ref = tiff.get(val_field).copied();
            }
            0x0004 if ty == 5 && count >= 3 => {
                let off = usize::try_from(read_u32(val_field)?).ok()?;
                lon_dms = read_dms(off);
            }
            _ => {}
        }
    }

    let [ld, lm, ls] = lat_dms?;
    let [od, om, os] = lon_dms?;
    let mut lat = ld + lm / 60.0 + ls / 3600.0;
    let mut lon = od + om / 60.0 + os / 3600.0;
    if matches!(lat_ref, Some(b'S') | Some(b's')) {
        lat = -lat;
    }
    if matches!(lon_ref, Some(b'W') | Some(b'w')) {
        lon = -lon;
    }
    if !lat.is_finite()
        || !lon.is_finite()
        || !(-90.0..=90.0).contains(&lat)
        || !(-180.0..=180.0).contains(&lon)
        || (lat == 0.0 && lon == 0.0)
    {
        return None;
    }
    Some((lat, lon))
}

/// Fail-closed ID3v2 (including stacked tags) and trailing ID3v1 stripper.
fn strip_id3_metadata_strict(data: &[u8]) -> Result<Vec<u8>, String> {
    const MAX_STACKED_ID3_TAGS: usize = 16;
    let mut slice = data;
    let mut stripped_tags = 0usize;

    while slice.starts_with(b"ID3") {
        if stripped_tags >= MAX_STACKED_ID3_TAGS {
            return Err("Excessive stacked ID3v2 headers".to_string());
        }
        if slice.len() < 10 {
            return Err("Truncated ID3v2 header".to_string());
        }
        if (slice[6] | slice[7] | slice[8] | slice[9]) & 0x80 != 0 {
            return Err("Invalid ID3v2 synchsafe size byte".to_string());
        }
        let size = ((u32::from(slice[6])) << 21)
            | ((u32::from(slice[7])) << 14)
            | ((u32::from(slice[8])) << 7)
            | u32::from(slice[9]);
        let has_footer = (slice[5] & 0x10) != 0;
        let total = 10usize
            .checked_add(size as usize)
            .and_then(|v| v.checked_add(if has_footer { 10 } else { 0 }))
            .ok_or_else(|| "ID3v2 tag size overflow".to_string())?;
        if total >= slice.len() {
            return Err("Truncated or unbounded ID3v2 tag".to_string());
        }
        slice = &slice[total..];
        stripped_tags += 1;
    }

    if slice.len() > 128 && &slice[slice.len() - 128..slice.len() - 125] == b"TAG" {
        slice = &slice[..slice.len() - 128];
    }
    Ok(slice.to_vec())
}

/// Strip leading ID3v2 (including stacked headers) and trailing ID3v1 (128-byte `TAG...`) blocks from MP3 bytes.
pub fn strip_id3_metadata(data: &[u8]) -> Vec<u8> {
    let mut slice = data;
    for _ in 0..16 {
        if slice.len() >= 10
            && &slice[0..3] == b"ID3"
            && ((slice[6] | slice[7] | slice[8] | slice[9]) & 0x80) == 0
        {
            let size = ((u32::from(slice[6])) << 21)
                | ((u32::from(slice[7])) << 14)
                | ((u32::from(slice[8])) << 7)
                | u32::from(slice[9]);
            let has_footer = (slice[5] & 0x10) != 0;
            let total = 10usize
                .saturating_add(size as usize)
                .saturating_add(if has_footer { 10 } else { 0 });
            if total < slice.len() {
                slice = &slice[total..];
                continue;
            }
        }
        break;
    }
    // Trailing ID3v1 tag (128 bytes starting with "TAG").
    if slice.len() > 128 && &slice[slice.len() - 128..slice.len() - 125] == b"TAG" {
        slice = &slice[..slice.len() - 128];
    }
    slice.to_vec()
}

/// Maximum width or height (pixels) accepted for encrypted Marmot `0x8002` group avatars.
pub const MAX_AVATAR_DIMENSION_PX: u32 = 4_096;
/// Maximum total pixel count (`4096 * 4096`) accepted for encrypted Marmot `0x8002` group avatars.
pub const MAX_AVATAR_PIXELS: u64 = 16_777_216;

fn check_avatar_dim_bounds(width: u32, height: u32) -> Result<(), String> {
    if width == 0 || height == 0 {
        return Err("Avatar image has zero width or height".to_string());
    }
    if width > MAX_AVATAR_DIMENSION_PX || height > MAX_AVATAR_DIMENSION_PX {
        return Err(format!(
            "Avatar image dimensions {width}x{height} exceed {MAX_AVATAR_DIMENSION_PX}px bound"
        ));
    }
    let pixels = u64::from(width).saturating_mul(u64::from(height));
    if pixels > MAX_AVATAR_PIXELS {
        return Err(format!(
            "Avatar image pixel count {pixels} exceeds {MAX_AVATAR_PIXELS} bound"
        ));
    }
    Ok(())
}

/// Validates GIF Logical Screen Descriptor dimensions AND walks every `0x2C`
/// Image Descriptor block (when full GIF framing >= 13 bytes is present) so a
/// tiny `1x1` LSD cannot conceal an oversized `65535x65535` frame (`W2-P1-18`).
fn parse_and_validate_gif_dimensions(data: &[u8]) -> Result<(u32, u32), String> {
    const MAX_GIF_FRAMES: usize = 4_096;
    if data.len() < 10 || !(data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a")) {
        return Err("Invalid or truncated GIF header".to_string());
    }
    let lsd_w = u32::from(u16::from_le_bytes([data[6], data[7]]));
    let lsd_h = u32::from(u16::from_le_bytes([data[8], data[9]]));
    check_avatar_dim_bounds(lsd_w, lsd_h)?;

    if data.len() == 10 {
        return Ok((lsd_w, lsd_h));
    }
    if data.len() < 13 {
        return Err("Truncated GIF Logical Screen Descriptor".to_string());
    }
    let lsd_packed = data[10];
    let gct_size = if (lsd_packed & 0x80) != 0 {
        3usize
            .checked_mul(1usize << ((lsd_packed & 0x07) + 1))
            .ok_or("GIF global color table overflow")?
    } else {
        0
    };
    let mut pos = 13usize
        .checked_add(gct_size)
        .ok_or("GIF header size overflow")?;
    if pos > data.len() {
        return Err("Truncated GIF global color table".to_string());
    }

    let skip_sub_blocks = |buf: &[u8], start: usize| -> Result<usize, String> {
        let mut cur = start;
        loop {
            let block_len = *buf.get(cur).ok_or("Truncated GIF sub-block")? as usize;
            cur = cur.checked_add(1).ok_or("GIF sub-block overflow")?;
            if block_len == 0 {
                return Ok(cur);
            }
            cur = cur.checked_add(block_len).ok_or("GIF sub-block overflow")?;
            if cur > buf.len() {
                return Err("Truncated GIF sub-block payload".to_string());
            }
        }
    };

    let mut frame_count = 0usize;
    while pos < data.len() {
        match data[pos] {
            0x3B => break,
            0x2C => {
                frame_count += 1;
                if frame_count > MAX_GIF_FRAMES {
                    return Err("GIF exceeds maximum avatar frame count".to_string());
                }
                let desc_end = pos.checked_add(10).ok_or("GIF descriptor overflow")?;
                if desc_end > data.len() {
                    return Err("Truncated GIF image descriptor".to_string());
                }
                let left = u32::from(u16::from_le_bytes([data[pos + 1], data[pos + 2]]));
                let top = u32::from(u16::from_le_bytes([data[pos + 3], data[pos + 4]]));
                let fw = u32::from(u16::from_le_bytes([data[pos + 5], data[pos + 6]]));
                let fh = u32::from(u16::from_le_bytes([data[pos + 7], data[pos + 8]]));
                check_avatar_dim_bounds(fw, fh)?;
                let extent_w = left.saturating_add(fw);
                let extent_h = top.saturating_add(fh);
                check_avatar_dim_bounds(extent_w, extent_h)?;

                let img_packed = data[pos + 9];
                let lct_size = if (img_packed & 0x80) != 0 {
                    3usize
                        .checked_mul(1usize << ((img_packed & 0x07) + 1))
                        .ok_or("GIF LCT overflow")?
                } else {
                    0
                };
                let lzw_start = desc_end
                    .checked_add(lct_size)
                    .and_then(|v| v.checked_add(1))
                    .ok_or("GIF LZW offset overflow")?;
                if lzw_start > data.len() {
                    return Err("Truncated GIF frame LZW data".to_string());
                }
                pos = skip_sub_blocks(data, lzw_start)?;
            }
            0x21 => {
                let sub_start = pos.checked_add(2).ok_or("GIF extension overflow")?;
                if sub_start > data.len() {
                    return Err("Truncated GIF extension header".to_string());
                }
                pos = skip_sub_blocks(data, sub_start)?;
            }
            _ => return Err("Malformed GIF block introducer".to_string()),
        }
    }

    Ok((lsd_w, lsd_h))
}

/// Sniff actual image container magic bytes, verify they match `declared_mime`
/// (`image/png`, `image/jpeg`, `image/gif`, or `image/webp`), parse header and
/// per-frame dimensions without decoding the full pixel buffer, and enforce
/// `1..=4096` edge bounds and `<= 16.7M` total pixels.
pub fn validate_and_sniff_avatar_image(
    data: &[u8],
    declared_mime: &str,
) -> Result<(u32, u32, &'static str), String> {
    let lower = normalize_mime(declared_mime);
    let normalized = match lower.as_str() {
        "image/png" => "image/png",
        "image/jpeg" | "image/jpg" => "image/jpeg",
        "image/gif" => "image/gif",
        "image/webp" => "image/webp",
        other => return Err(format!("Unsupported avatar media type `{other}`")),
    };

    let (sniffed, width, height) = if data.len() >= 24
        && data.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10])
        && &data[12..16] == b"IHDR"
    {
        let w = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
        let h = u32::from_be_bytes([data[20], data[21], data[22], data[23]]);
        ("image/png", w, h)
    } else if data.len() >= 10 && (data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a")) {
        let (w, h) = parse_and_validate_gif_dimensions(data)?;
        ("image/gif", w, h)
    } else if data.len() >= 4 && data[0] == 0xFF && data[1] == 0xD8 {
        let (w, h) = parse_jpeg_dimensions(data)
            .ok_or_else(|| "Invalid or truncated JPEG header".to_string())?;
        ("image/jpeg", w, h)
    } else if data.len() >= 25 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        let (w, h) = parse_and_validate_webp_dimensions(data)?;
        ("image/webp", w, h)
    } else {
        return Err("Avatar bytes do not match any supported image container magic bytes".into());
    };

    if sniffed != normalized {
        return Err(format!(
            "Avatar MIME mismatch: declared `{normalized}` but magic bytes are `{sniffed}`"
        ));
    }
    check_avatar_dim_bounds(width, height)?;
    Ok((width, height, sniffed))
}

fn parse_jpeg_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    let mut pos = 2usize;
    while pos + 4 <= data.len() {
        if data[pos] != 0xFF {
            return None;
        }
        while pos < data.len() && data[pos] == 0xFF {
            pos += 1;
        }
        if pos >= data.len() {
            return None;
        }
        let marker = data[pos];
        pos += 1;
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        if (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            continue;
        }
        if pos + 2 > data.len() {
            return None;
        }
        let seg_len = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
        if seg_len < 2 || pos + seg_len > data.len() {
            return None;
        }
        let is_sof = matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        );
        if is_sof {
            if seg_len < 7 || pos + 7 > data.len() {
                return None;
            }
            let h = u32::from(u16::from_be_bytes([data[pos + 3], data[pos + 4]]));
            let w = u32::from(u16::from_be_bytes([data[pos + 5], data[pos + 6]]));
            return Some((w, h));
        }
        pos += seg_len;
    }
    None
}

fn read_le24(bytes: &[u8]) -> u32 {
    u32::from(bytes[0]) | (u32::from(bytes[1]) << 8) | (u32::from(bytes[2]) << 16)
}

fn parse_webp_vp8_payload_dims(payload: &[u8]) -> Option<(u32, u32)> {
    if payload.len() < 10 || payload[3..6] != [0x9D, 0x01, 0x2A] {
        return None;
    }
    let w = u32::from(u16::from_le_bytes([payload[6], payload[7]]) & 0x3FFF);
    let h = u32::from(u16::from_le_bytes([payload[8], payload[9]]) & 0x3FFF);
    Some((w, h))
}

fn parse_webp_vp8l_payload_dims(payload: &[u8]) -> Option<(u32, u32)> {
    if payload.len() < 5 || payload[0] != 0x2F {
        return None;
    }
    let bits = u32::from_le_bytes([payload[1], payload[2], payload[3], payload[4]]);
    let w = (bits & 0x3FFF) + 1;
    let h = ((bits >> 14) & 0x3FFF) + 1;
    Some((w, h))
}

/// Validates WebP header AND every `VP8 `, `VP8L`, and `ANMF` (header + nested
/// bitstream) chunk against [`MAX_AVATAR_DIMENSION_PX`] and [`MAX_AVATAR_PIXELS`],
/// accepting compact valid `>= 25`-byte `VP8L` files (`W2-P1-18`).
fn parse_and_validate_webp_dimensions(data: &[u8]) -> Result<(u32, u32), String> {
    const MAX_WEBP_CHUNKS: usize = 4_096;
    if data.len() < 25 || &data[0..4] != b"RIFF" || &data[8..12] != b"WEBP" {
        return Err("Invalid or truncated WebP header".to_string());
    }
    let riff_size = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
    let riff_end = 8usize
        .checked_add(riff_size)
        .ok_or("WebP RIFF size overflow")?;
    if riff_end < 25 || riff_end > data.len() {
        return Err("Truncated WebP RIFF container".to_string());
    }

    let first_fourcc = &data[12..16];
    let first_len = u32::from_le_bytes([data[16], data[17], data[18], data[19]]) as usize;
    let first_pay_end = 20usize
        .checked_add(first_len)
        .ok_or("WebP first chunk overflow")?;
    if first_pay_end > riff_end {
        return Err("Truncated WebP first chunk".to_string());
    }
    let first_payload = &data[20..first_pay_end];

    match first_fourcc {
        b"VP8 " => {
            let (w, h) = parse_webp_vp8_payload_dims(first_payload)
                .ok_or_else(|| "Invalid or truncated VP8 bitstream header".to_string())?;
            check_avatar_dim_bounds(w, h)?;
            Ok((w, h))
        }
        b"VP8L" => {
            let (w, h) = parse_webp_vp8l_payload_dims(first_payload)
                .ok_or_else(|| "Invalid or truncated VP8L bitstream header".to_string())?;
            check_avatar_dim_bounds(w, h)?;
            Ok((w, h))
        }
        b"VP8X" => {
            if first_len != 10 {
                return Err("Invalid WebP VP8X chunk length".to_string());
            }
            let canvas_w = 1 + read_le24(&first_payload[4..7]);
            let canvas_h = 1 + read_le24(&first_payload[7..10]);
            check_avatar_dim_bounds(canvas_w, canvas_h)?;

            let mut pos = 20usize
                .checked_add(first_len)
                .and_then(|v| v.checked_add(first_len & 1))
                .ok_or("WebP VP8X chunk offset overflow")?;
            let mut saw_image = false;
            let mut chunk_count = 0usize;

            while pos < riff_end {
                chunk_count += 1;
                if chunk_count > MAX_WEBP_CHUNKS {
                    return Err("WebP exceeds maximum chunk count".to_string());
                }
                if riff_end - pos < 8 {
                    return Err("Truncated WebP chunk header".to_string());
                }
                let fourcc = &data[pos..pos + 4];
                let clen = u32::from_le_bytes([
                    data[pos + 4],
                    data[pos + 5],
                    data[pos + 6],
                    data[pos + 7],
                ]) as usize;
                let pstart = pos.checked_add(8).ok_or("WebP chunk overflow")?;
                let pend = pstart.checked_add(clen).ok_or("WebP chunk overflow")?;
                let padded_end = pend.checked_add(clen & 1).ok_or("WebP chunk overflow")?;
                if padded_end > riff_end {
                    return Err("Truncated WebP chunk payload".to_string());
                }
                let payload = &data[pstart..pend];

                match fourcc {
                    b"VP8 " => {
                        let (w, h) = parse_webp_vp8_payload_dims(payload)
                            .ok_or("Invalid VP8 chunk in VP8X WebP")?;
                        check_avatar_dim_bounds(w, h)?;
                        saw_image = true;
                    }
                    b"VP8L" => {
                        let (w, h) = parse_webp_vp8l_payload_dims(payload)
                            .ok_or("Invalid VP8L chunk in VP8X WebP")?;
                        check_avatar_dim_bounds(w, h)?;
                        saw_image = true;
                    }
                    b"ANMF" => {
                        if payload.len() < 16 {
                            return Err("Truncated WebP ANMF frame header".to_string());
                        }
                        let frame_x = read_le24(&payload[0..3]).saturating_mul(2);
                        let frame_y = read_le24(&payload[3..6]).saturating_mul(2);
                        let frame_w = 1 + read_le24(&payload[6..9]);
                        let frame_h = 1 + read_le24(&payload[9..12]);
                        check_avatar_dim_bounds(frame_w, frame_h)?;
                        check_avatar_dim_bounds(
                            frame_x.saturating_add(frame_w),
                            frame_y.saturating_add(frame_h),
                        )?;

                        let mut spos = 16usize;
                        let mut saw_frame_bitstream = false;
                        while spos < payload.len() {
                            if payload.len() - spos < 8 {
                                return Err("Truncated WebP ANMF subchunk header".to_string());
                            }
                            let sfcc = &payload[spos..spos + 4];
                            let slen = u32::from_le_bytes([
                                payload[spos + 4],
                                payload[spos + 5],
                                payload[spos + 6],
                                payload[spos + 7],
                            ]) as usize;
                            let spstart = spos.checked_add(8).ok_or("ANMF subchunk overflow")?;
                            let spend = spstart.checked_add(slen).ok_or("ANMF subchunk overflow")?;
                            let spadded =
                                spend.checked_add(slen & 1).ok_or("ANMF subchunk overflow")?;
                            if spadded > payload.len() {
                                return Err("Truncated WebP ANMF subchunk payload".to_string());
                            }
                            match sfcc {
                                b"VP8 " => {
                                    let (w, h) = parse_webp_vp8_payload_dims(&payload[spstart..spend])
                                        .ok_or("Invalid VP8 subchunk in WebP ANMF")?;
                                    check_avatar_dim_bounds(w, h)?;
                                    saw_frame_bitstream = true;
                                }
                                b"VP8L" => {
                                    let (w, h) =
                                        parse_webp_vp8l_payload_dims(&payload[spstart..spend])
                                            .ok_or("Invalid VP8L subchunk in WebP ANMF")?;
                                    check_avatar_dim_bounds(w, h)?;
                                    saw_frame_bitstream = true;
                                }
                                _ => {}
                            }
                            spos = spadded;
                        }
                        if !saw_frame_bitstream {
                            return Err("WebP ANMF frame missing VP8/VP8L bitstream".to_string());
                        }
                        saw_image = true;
                    }
                    _ => {}
                }
                pos = padded_end;
            }

            if !saw_image {
                return Err("WebP VP8X container missing image payload chunk".to_string());
            }
            Ok((canvas_w, canvas_h))
        }
        _ => Err("Unsupported WebP primary chunk".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jpeg_stripper_removes_app1_exif_and_com_while_preserving_scan_data() {
        let mut jpeg = Vec::new();
        jpeg.extend_from_slice(&[0xFF, 0xD8]); // SOI
        // APP0 (JFIF) — keep
        jpeg.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x06, b'J', b'F', b'I', b'F']);
        // APP1 (EXIF GPS) — strip
        jpeg.extend_from_slice(&[0xFF, 0xE1, 0x00, 0x08, b'E', b'x', b'i', b'f', 0, 0]);
        // COM (comment) — strip
        jpeg.extend_from_slice(&[0xFF, 0xFE, 0x00, 0x06, b's', b'e', b'c', b'r']);
        // SOS + fake image data + EOI — keep verbatim
        jpeg.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x04, 0x11, 0x22, 0xAA, 0xBB, 0xFF, 0xD9]);

        let stripped = strip_jpeg_metadata(&jpeg).expect("valid jpeg");
        assert!(stripped.windows(4).any(|w| w == b"JFIF"));
        assert!(!stripped.windows(4).any(|w| w == b"Exif"));
        assert!(!stripped.windows(4).any(|w| w == b"secr"));
        assert!(stripped.ends_with(&[0xAA, 0xBB, 0xFF, 0xD9]));
    }

    #[test]
    fn png_stripper_removes_text_and_exif_chunks() {
        let mut png = crate::media_placeholder::encode_rgba_png(2, 2, &[255; 16]).unwrap();
        // Inject a tEXt chunk right before IEND (last 12 bytes).
        let iend = png.split_off(png.len() - 12);
        let payload = b"Author\0SecretGPS";
        png.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        png.extend_from_slice(b"tEXt");
        png.extend_from_slice(payload);
        png.extend_from_slice(&[0, 0, 0, 0]); // dummy crc
        png.extend_from_slice(&iend);

        let stripped = strip_png_metadata(&png).expect("valid png");
        assert!(!stripped.windows(9).any(|w| w == b"SecretGPS"));
        assert!(stripped.windows(4).any(|w| w == b"IHDR"));
        assert!(stripped.windows(4).any(|w| w == b"IDAT"));
        assert!(stripped.windows(4).any(|w| w == b"IEND"));
    }

    #[test]
    fn mp4_stripper_zeroes_udta_in_place_without_shifting_offsets() {
        let mut mp4 = Vec::new();
        // moov box (header 8 + udta 16 = 24)
        mp4.extend_from_slice(&24u32.to_be_bytes());
        mp4.extend_from_slice(b"moov");
        // udta box (header 8 + secret 8 = 16)
        mp4.extend_from_slice(&16u32.to_be_bytes());
        mp4.extend_from_slice(b"udta");
        mp4.extend_from_slice(b"GPSDATA!");
        // mdat box at offset 24
        mp4.extend_from_slice(&12u32.to_be_bytes());
        mp4.extend_from_slice(b"mdat");
        mp4.extend_from_slice(b"ABCD");

        let stripped = strip_mp4_metadata(&mp4);
        assert_eq!(stripped.len(), mp4.len(), "byte offsets must stay identical");
        assert_eq!(&stripped[12..16], b"free");
        assert!(!stripped.windows(8).any(|w| w == b"GPSDATA!"));
        assert_eq!(&stripped[24..36], &mp4[24..36], "mdat untouched at exact offset");
    }

    #[test]
    fn id3_stripper_removes_v2_and_v1_tags() {
        let mut mp3 = Vec::new();
        mp3.extend_from_slice(b"ID3\x03\x00\x00\x00\x00\x00\x04"); // 4-byte ID3v2 body
        mp3.extend_from_slice(b"META");
        mp3.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x00]); // MP3 frame
        mp3.extend_from_slice(b"TAG");
        mp3.extend_from_slice(&[b'X'; 125]);

        let stripped = strip_id3_metadata(&mp3);
        assert_eq!(stripped, vec![0xFF, 0xFB, 0x90, 0x00]);
    }

    #[test]
    fn jpeg_stripper_truncates_post_eoi_trailing_payload() {
        let mut jpeg = Vec::new();
        jpeg.extend_from_slice(&[0xFF, 0xD8]); // SOI
        // SOS header (len=4: 2 len bytes + 2 header bytes) + scan data with stuffed 0xFF 0x00 + EOI
        jpeg.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x04, 0x11, 0x22, 0xAA, 0xFF, 0x00, 0xBB, 0xFF, 0xD9]);
        // Trailing EXIF/XMP trailer appended past EOI
        jpeg.extend_from_slice(b"SECRET_TRAILER_GPS");

        let stripped = strip_jpeg_metadata(&jpeg).expect("valid jpeg");
        assert!(stripped.ends_with(&[0xFF, 0xD9]));
        assert!(!stripped.windows(6).any(|w| w == b"SECRET"));
        assert!(stripped.windows(4).any(|w| w == [0xAA, 0xFF, 0x00, 0xBB]));
    }

    #[test]
    fn webp_stripper_removes_exif_and_xmp_and_clears_vp8x_flags() {
        let mut body = Vec::new();
        // VP8X chunk (10 bytes): flags byte has EXIF (0x08) | XMP (0x04) | Alpha (0x10)
        body.extend_from_slice(b"VP8X");
        body.extend_from_slice(&10u32.to_le_bytes());
        body.extend_from_slice(&[0x1C, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        // VP8 image payload (4 bytes)
        body.extend_from_slice(b"VP8 ");
        body.extend_from_slice(&4u32.to_le_bytes());
        body.extend_from_slice(b"IMG!");
        // EXIF chunk (odd length 5 -> padded to 6)
        body.extend_from_slice(b"EXIF");
        body.extend_from_slice(&5u32.to_le_bytes());
        body.extend_from_slice(b"GPS12\0");
        // XMP chunk (4 bytes)
        body.extend_from_slice(b"XMP ");
        body.extend_from_slice(&4u32.to_le_bytes());
        body.extend_from_slice(b"<x/>");

        let mut webp = Vec::new();
        webp.extend_from_slice(b"RIFF");
        webp.extend_from_slice(&((4 + body.len()) as u32).to_le_bytes());
        webp.extend_from_slice(b"WEBP");
        webp.extend_from_slice(&body);

        let stripped = strip_media_metadata(&webp, "image/webp");
        assert!(&stripped[0..4] == b"RIFF" && &stripped[8..12] == b"WEBP");
        assert!(!stripped.windows(4).any(|w| w == b"EXIF"));
        assert!(!stripped.windows(4).any(|w| w == b"XMP "));
        assert!(!stripped.windows(5).any(|w| w == b"GPS12"));
        assert!(stripped.windows(4).any(|w| w == b"IMG!"));
        // VP8X flags byte is at offset 12 (RIFF+WEBP) + 8 (chunk hdr) = 20: Alpha (0x10) kept, EXIF/XMP cleared.
        assert_eq!(stripped[20], 0x10);
        let new_size = u32::from_le_bytes([stripped[4], stripped[5], stripped[6], stripped[7]]) as usize;
        assert_eq!(new_size + 8, stripped.len());
    }

    #[test]
    fn mp4_stripper_zeroes_mvhd_timestamps_and_uuid_boxes_in_place() {
        let mut moov_body = Vec::new();
        // mvhd version 0 box: 8 hdr + 4 (ver/flags) + 4 (ctime) + 4 (mtime) + 4 (timescale) = 24
        moov_body.extend_from_slice(&24u32.to_be_bytes());
        moov_body.extend_from_slice(b"mvhd");
        moov_body.extend_from_slice(&[0, 0, 0, 0]); // version 0, flags 0
        moov_body.extend_from_slice(&0x1234_5678u32.to_be_bytes()); // creation_time
        moov_body.extend_from_slice(&0x9ABC_DEF0u32.to_be_bytes()); // modification_time
        moov_body.extend_from_slice(&1000u32.to_be_bytes()); // timescale (must survive)
        // uuid box: 8 hdr + 8 payload = 16
        moov_body.extend_from_slice(&16u32.to_be_bytes());
        moov_body.extend_from_slice(b"uuid");
        moov_body.extend_from_slice(b"XMP_UUID");

        let mut mp4 = Vec::new();
        mp4.extend_from_slice(&((8 + moov_body.len()) as u32).to_be_bytes());
        mp4.extend_from_slice(b"moov");
        mp4.extend_from_slice(&moov_body);

        let stripped = strip_mp4_metadata(&mp4);
        assert_eq!(stripped.len(), mp4.len());
        // mvhd creation_time and modification_time zeroed, timescale preserved.
        assert_eq!(&stripped[20..28], &[0u8; 8]);
        assert_eq!(&stripped[28..32], &1000u32.to_be_bytes());
        // uuid box converted to free and zeroed.
        assert_eq!(&stripped[36..40], b"free");
        assert!(!stripped.windows(8).any(|w| w == b"XMP_UUID"));
    }

    #[test]
    fn jpeg_exif_gps_extractor_reads_dms_before_strip() {
        // Minimal little-endian TIFF with IFD0 -> GPS IFD (37°46'30" N, 122°25'10" W)
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II"); // little-endian
        tiff.extend_from_slice(&42u16.to_le_bytes());
        tiff.extend_from_slice(&8u32.to_le_bytes()); // IFD0 offset = 8
        // IFD0 at 8: 1 entry (2 + 12 + 4 = 18 -> ends at 26)
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend_from_slice(&0x8825u16.to_le_bytes()); // GPSInfoIFDPointer
        tiff.extend_from_slice(&4u16.to_le_bytes()); // LONG
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&26u32.to_le_bytes()); // GPS IFD offset = 26
        tiff.extend_from_slice(&0u32.to_le_bytes()); // next IFD = 0
        // GPS IFD at 26: 4 entries (2 + 48 + 4 = 54 -> ends at 80)
        tiff.extend_from_slice(&4u16.to_le_bytes());
        // LatRef = "N\0"
        tiff.extend_from_slice(&0x0001u16.to_le_bytes());
        tiff.extend_from_slice(&2u16.to_le_bytes());
        tiff.extend_from_slice(&2u32.to_le_bytes());
        tiff.extend_from_slice(b"N\0\0\0");
        // Lat = offset 80 (3 rationals = 24 bytes -> 80..104)
        tiff.extend_from_slice(&0x0002u16.to_le_bytes());
        tiff.extend_from_slice(&5u16.to_le_bytes());
        tiff.extend_from_slice(&3u32.to_le_bytes());
        tiff.extend_from_slice(&80u32.to_le_bytes());
        // LonRef = "W\0"
        tiff.extend_from_slice(&0x0003u16.to_le_bytes());
        tiff.extend_from_slice(&2u16.to_le_bytes());
        tiff.extend_from_slice(&2u32.to_le_bytes());
        tiff.extend_from_slice(b"W\0\0\0");
        // Lon = offset 104 (3 rationals = 24 bytes -> 104..128)
        tiff.extend_from_slice(&0x0004u16.to_le_bytes());
        tiff.extend_from_slice(&5u16.to_le_bytes());
        tiff.extend_from_slice(&3u32.to_le_bytes());
        tiff.extend_from_slice(&104u32.to_le_bytes());
        tiff.extend_from_slice(&0u32.to_le_bytes()); // next IFD
        // Lat rationals: 37/1, 46/1, 30/1
        for (n, d) in [(37u32, 1u32), (46, 1), (30, 1)] {
            tiff.extend_from_slice(&n.to_le_bytes());
            tiff.extend_from_slice(&d.to_le_bytes());
        }
        // Lon rationals: 122/1, 25/1, 10/1
        for (n, d) in [(122u32, 1u32), (25, 1), (10, 1)] {
            tiff.extend_from_slice(&n.to_le_bytes());
            tiff.extend_from_slice(&d.to_le_bytes());
        }

        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend_from_slice(&tiff);
        let seg_len = (app1.len() + 2) as u16;
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
        jpeg.extend_from_slice(&seg_len.to_be_bytes());
        jpeg.extend_from_slice(&app1);
        jpeg.extend_from_slice(&[0xFF, 0xD9]);

        let (lat, lon) = extract_jpeg_exif_gps(&jpeg).expect("extracts GPS");
        assert!((lat - 37.775).abs() < 1e-4);
        assert!((lon - (-122.419444)).abs() < 1e-4);

        let stripped = strip_jpeg_metadata(&jpeg).expect("strips");
        assert!(extract_jpeg_exif_gps(&stripped).is_none());
    }

    #[test]
    fn misdeclared_jpeg_mime_still_strips_png_and_webp_metadata() {
        let mut png = crate::media_placeholder::encode_rgba_png(2, 2, &[255; 16]).unwrap();
        let iend = png.split_off(png.len() - 12);
        let payload = b"Author\0CoverSecretGPS";
        png.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        png.extend_from_slice(b"tEXt");
        png.extend_from_slice(payload);
        png.extend_from_slice(&[0, 0, 0, 0]);
        png.extend_from_slice(&iend);

        let stripped_png = strip_media_metadata(&png, "image/jpeg");
        assert!(!stripped_png.windows(14).any(|w| w == b"CoverSecretGPS"));

        let mut body = Vec::new();
        body.extend_from_slice(b"VP8 ");
        body.extend_from_slice(&4u32.to_le_bytes());
        body.extend_from_slice(b"IMG!");
        body.extend_from_slice(b"EXIF");
        body.extend_from_slice(&6u32.to_le_bytes());
        body.extend_from_slice(b"GPS999");
        let mut webp = Vec::new();
        webp.extend_from_slice(b"RIFF");
        webp.extend_from_slice(&((4 + body.len()) as u32).to_le_bytes());
        webp.extend_from_slice(b"WEBP");
        webp.extend_from_slice(&body);

        let stripped_webp = strip_media_metadata(&webp, "image/jpeg");
        assert!(!stripped_webp.windows(6).any(|w| w == b"GPS999"));
    }

    #[test]
    fn avatar_sniff_validates_png_rejects_spoofed_mime_and_oversized_dimensions() {
        let png = crate::media_placeholder::encode_rgba_png(4, 3, &[255; 48]).unwrap();
        let (w, h, mime) = validate_and_sniff_avatar_image(&png, "image/png").expect("valid png");
        assert_eq!((w, h, mime), (4, 3, "image/png"));

        // Spoofed MIME (PNG bytes declared as JPEG) must fail.
        assert!(validate_and_sniff_avatar_image(&png, "image/jpeg").is_err());
        // SVG/HTML payloads must fail regardless of declared MIME.
        assert!(validate_and_sniff_avatar_image(b"<svg xmlns='http://www.w3.org/2000/svg'/>", "image/png").is_err());
        assert!(validate_and_sniff_avatar_image(b"<svg/>", "image/svg+xml").is_err());

        // Oversized PNG header (> 4096px) must fail before full pixel decode.
        let mut huge_png = png.clone();
        huge_png[16..20].copy_from_slice(&5000u32.to_be_bytes());
        assert!(validate_and_sniff_avatar_image(&huge_png, "image/png").is_err());

        // Zero dimension must fail.
        let mut zero_png = png;
        zero_png[20..24].copy_from_slice(&0u32.to_be_bytes());
        assert!(validate_and_sniff_avatar_image(&zero_png, "image/png").is_err());

        // GIF header validation works cleanly.
        let mut gif = b"GIF89a".to_vec();
        gif.extend_from_slice(&16u16.to_le_bytes());
        gif.extend_from_slice(&32u16.to_le_bytes());
        assert_eq!(
            validate_and_sniff_avatar_image(&gif, "image/gif").unwrap(),
            (16, 32, "image/gif")
        );
    }

    #[test]
    fn png_stripper_rejects_overflowing_chunk_lengths_without_panicking() {
        const PNG_SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
        for bad_len in [0xFFFF_FFF0u32, 0xFFFF_FFF8u32, u32::MAX] {
            let mut png = PNG_SIG.to_vec();
            png.extend_from_slice(&bad_len.to_be_bytes());
            png.extend_from_slice(b"IHDR");
            png.extend_from_slice(&[0u8; 16]);
            assert!(
                strip_png_metadata(&png).is_none(),
                "overflowing PNG chunk length {bad_len:#x} must fail closed"
            );
            assert_eq!(strip_media_metadata(&png, "image/png"), png);
        }
    }

    #[test]
    fn mp4_stripper_handles_malformed_64bit_and_zero_sizes_without_loop_or_panic() {
        // 64-bit box sizes that truncate to 0 or < header_len on 32-bit wasm32, plus invalid sizes.
        for bad_size64 in [0u64, 8u64, 15u64, 1u64 << 32, (1u64 << 32) + 4, u64::MAX] {
            for fourcc in [b"mdat", b"udta", b"moov"] {
                let mut mp4 = Vec::new();
                mp4.extend_from_slice(&1u32.to_be_bytes()); // size32 == 1 -> 64-bit size follows
                mp4.extend_from_slice(fourcc);
                mp4.extend_from_slice(&bad_size64.to_be_bytes());
                mp4.extend_from_slice(b"TRAILER!");
                let stripped = strip_mp4_metadata(&mp4);
                assert_eq!(stripped.len(), mp4.len());
            }
        }

        // size32 == 0 (extends to EOF) on a metadata box scrubs payload and terminates.
        let mut eof_udta = Vec::new();
        eof_udta.extend_from_slice(&0u32.to_be_bytes());
        eof_udta.extend_from_slice(b"udta");
        eof_udta.extend_from_slice(b"SECRET99");
        let stripped = strip_mp4_metadata(&eof_udta);
        assert_eq!(&stripped[4..8], b"free");
        assert_eq!(&stripped[8..], &[0u8; 8]);

        // size32 < 8 (invalid header) exits cleanly without looping.
        let mut tiny = Vec::new();
        tiny.extend_from_slice(&4u32.to_be_bytes());
        tiny.extend_from_slice(b"mdat");
        tiny.extend_from_slice(b"ABCD");
        assert_eq!(strip_mp4_metadata(&tiny), tiny);
        assert!(strip_mp4_metadata_strict(&tiny).is_err());
    }

    #[test]
    fn phase5_fail_closed_jpeg_png_webp_gif_allowlists_and_thumbnails() {
        // JPEG APP0 JFIF thumbnail must be stripped while clean JFIF survives.
        let mut jpeg = vec![0xFF, 0xD8];
        let mut jfif = b"JFIF\0\x01\x01\x00\x00\x01\x00\x01\x02\x02".to_vec(); // 2x2 thumbnail
        jfif.extend_from_slice(b"THUMBSECRET!");
        jpeg.extend_from_slice(&[0xFF, 0xE0]);
        jpeg.extend_from_slice(&((jfif.len() + 2) as u16).to_be_bytes());
        jpeg.extend_from_slice(&jfif);
        jpeg.extend_from_slice(&[0xFF, 0xD9]);
        let clean = strip_media_metadata_strict(&jpeg, "image/jpeg", false).expect("valid jpeg");
        assert!(!clean.windows(12).any(|w| w == b"THUMBSECRET!"));
        assert!(clean.windows(5).any(|w| w == b"JFIF\0"));

        // Truncated JPEG missing EOI must fail closed in strict mode.
        let truncated_jpeg = vec![0xFF, 0xD8, 0xFF, 0xDA, 0x00, 0x04, 0x11, 0x22, 0xAA];
        assert!(strip_media_metadata_strict(&truncated_jpeg, "image/jpeg", false).is_err());

        // PNG unknown ancillary chunk stripped; unknown critical chunk fails closed.
        let mut png = crate::media_placeholder::encode_rgba_png(2, 2, &[255; 16]).unwrap();
        let iend = png.split_off(png.len() - 12);
        let mut png_anc = png.clone();
        png_anc.extend_from_slice(&6u32.to_be_bytes());
        png_anc.extend_from_slice(b"xYZz"); // ancillary (lowercase first byte)
        png_anc.extend_from_slice(b"LEAKED");
        png_anc.extend_from_slice(&[0; 4]);
        png_anc.extend_from_slice(&iend);
        let clean_png = strip_media_metadata_strict(&png_anc, "image/png", false).expect("png");
        assert!(!clean_png.windows(6).any(|w| w == b"LEAKED"));

        let mut png_crit = png;
        png_crit.extend_from_slice(&4u32.to_be_bytes());
        png_crit.extend_from_slice(b"XYZZ"); // unknown critical chunk
        png_crit.extend_from_slice(b"CRIT");
        png_crit.extend_from_slice(&[0; 4]);
        png_crit.extend_from_slice(&iend);
        assert!(strip_media_metadata_strict(&png_crit, "image/png", false).is_err());

        // GIF strips Comment (0xFE) & XMP App Extension while keeping NETSCAPE2.0 loop.
        let mut gif = b"GIF89a".to_vec();
        gif.extend_from_slice(&[1, 0, 1, 0, 0, 0, 0]); // 1x1 LSD, no GCT
        // NETSCAPE2.0 application extension (keep)
        gif.extend_from_slice(&[0x21, 0xFF, 11]);
        gif.extend_from_slice(b"NETSCAPE2.0");
        gif.extend_from_slice(&[3, 1, 0, 0, 0]);
        // Comment extension (strip)
        gif.extend_from_slice(&[0x21, 0xFE, 6]);
        gif.extend_from_slice(b"SECRET");
        gif.push(0);
        // XMP application extension (strip)
        gif.extend_from_slice(&[0x21, 0xFF, 11]);
        gif.extend_from_slice(b"XMP DataXMP");
        gif.extend_from_slice(&[4, b'G', b'P', b'S', b'!', 0]);
        // Minimal image descriptor + trailer
        gif.extend_from_slice(&[0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 1, 0, 0, 0x3B]);
        let clean_gif = strip_media_metadata_strict(&gif, "image/gif", false).expect("gif");
        assert!(clean_gif.windows(11).any(|w| w == b"NETSCAPE2.0"));
        assert!(!clean_gif.windows(6).any(|w| w == b"SECRET"));
        assert!(!clean_gif.windows(4).any(|w| w == b"GPS!"));
    }

    #[test]
    fn phase5_mp4_extended_ebml_and_pdf_scrubbers() {
        // Extended ISO-BMFF: prft, hdlr name, and stsd compressorname scrubbed in-place.
        let mut hdlr_payload = vec![0u8; 24];
        hdlr_payload[8..12].copy_from_slice(b"vide");
        hdlr_payload.extend_from_slice(b"SecretCameraHandler\0");
        let mut stsd_payload = vec![0u8; 8];
        stsd_payload[4..8].copy_from_slice(&1u32.to_be_bytes());
        let mut avc1 = vec![0u8; 86];
        avc1[0..4].copy_from_slice(&86u32.to_be_bytes());
        avc1[4..8].copy_from_slice(b"avc1");
        avc1[50..62].copy_from_slice(b"AppleEncoder");
        stsd_payload.extend_from_slice(&avc1);

        let mut mp4 = Vec::new();
        // ftyp (12 bytes)
        mp4.extend_from_slice(&12u32.to_be_bytes());
        mp4.extend_from_slice(b"ftyp");
        mp4.extend_from_slice(b"isom");
        // prft (16 bytes)
        mp4.extend_from_slice(&16u32.to_be_bytes());
        mp4.extend_from_slice(b"prft");
        mp4.extend_from_slice(b"TIMECODE");
        // moov -> hdlr + stsd
        let mut moov_body = Vec::new();
        moov_body.extend_from_slice(&((8 + hdlr_payload.len()) as u32).to_be_bytes());
        moov_body.extend_from_slice(b"hdlr");
        moov_body.extend_from_slice(&hdlr_payload);
        moov_body.extend_from_slice(&((8 + stsd_payload.len()) as u32).to_be_bytes());
        moov_body.extend_from_slice(b"stsd");
        moov_body.extend_from_slice(&stsd_payload);
        mp4.extend_from_slice(&((8 + moov_body.len()) as u32).to_be_bytes());
        mp4.extend_from_slice(b"moov");
        mp4.extend_from_slice(&moov_body);

        let clean_mp4 = strip_media_metadata_strict(&mp4, "video/mp4", false).expect("mp4");
        assert_eq!(clean_mp4.len(), mp4.len());
        assert!(!clean_mp4.windows(8).any(|w| w == b"TIMECODE"));
        assert!(!clean_mp4.windows(19).any(|w| w == b"SecretCameraHandler"));
        assert!(!clean_mp4.windows(12).any(|w| w == b"AppleEncoder"));
        assert!(clean_mp4.windows(4).any(|w| w == b"vide"));

        // WebM / Matroska EBML: Info.WritingApp & Tags replaced in-place with Void (0xEC).
        let mut info = Vec::new();
        info.extend_from_slice(&[0x57, 0x41, 0x86]); // WritingApp (len 6)
        info.extend_from_slice(b"FFmpeg");
        let mut seg_body = Vec::new();
        seg_body.extend_from_slice(&[0x15, 0x49, 0xA9, 0x66, 0x80 | (info.len() as u8)]);
        seg_body.extend_from_slice(&info);
        seg_body.extend_from_slice(&[0x12, 0x54, 0xC3, 0x67, 0x86]); // Tags (len 6)
        seg_body.extend_from_slice(b"SECRET");
        let mut ebml = vec![0x1A, 0x45, 0xDF, 0xA3, 0x81, 0x00]; // EBML hdr (len 1)
        ebml.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x80 | (seg_body.len() as u8)]);
        ebml.extend_from_slice(&seg_body);

        let clean_ebml = strip_media_metadata_strict(&ebml, "video/webm", false).expect("webm");
        assert_eq!(clean_ebml.len(), ebml.len(), "EBML byte offsets must never shift");
        assert!(!clean_ebml.windows(6).any(|w| w == b"FFmpeg"));
        assert!(!clean_ebml.windows(6).any(|w| w == b"SECRET"));

        // PDF: scrubs /Author & XMP in-place preserving length; refuses signed/encrypted PDFs.
        let pdf = b"%PDF-1.7\n1 0 obj\n<< /Author (Alice Secret) /Title (Plan) >>\nendobj\n2 0 obj\n<< /Type /Metadata /Subtype /XML /Length 36 >>\nstream\n<?xpacket begin=\"\"?>SECRET<?xpacket end=\"w\"?>\nendstream\nendobj\ntrailer\n<< /Info 1 0 R >>\n%%EOF\n";
        let clean_pdf = strip_media_metadata_strict(pdf, "application/pdf", false).expect("pdf");
        assert_eq!(clean_pdf.len(), pdf.len(), "PDF xref offsets must stay intact");
        assert!(!clean_pdf.windows(12).any(|w| w == b"Alice Secret"));
        assert!(!clean_pdf.windows(6).any(|w| w == b"SECRET"));

        let signed_pdf = b"%PDF-1.7\n1 0 obj\n<< /Type /Sig /ByteRange [0 10 20 30] /Author (Bob) >>\nendobj\n%%EOF\n";
        assert!(strip_media_metadata_strict(signed_pdf, "application/pdf", false).is_err());
        assert_eq!(
            strip_media_metadata_strict(signed_pdf, "application/pdf", true).unwrap(),
            signed_pdf
        );
    }

    fn build_test_isobmff_box(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + payload.len());
        out.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
        out.extend_from_slice(fourcc);
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn avif_and_heic_preserve_meta_box_and_scrub_exif_and_xmp_extents() {
        for (major, compat, mime) in [
            (b"avif", b"mif1", "image/avif"),
            (b"heic", b"mif1", "image/heic"),
        ] {
            // Build ftyp box
            let mut ftyp_pay = Vec::new();
            ftyp_pay.extend_from_slice(major);
            ftyp_pay.extend_from_slice(&0u32.to_be_bytes());
            ftyp_pay.extend_from_slice(compat);
            let ftyp = build_test_isobmff_box(b"ftyp", &ftyp_pay);

            // Build hdlr (pict + secret camera handler name)
            let mut hdlr_pay = vec![0u8; 24];
            hdlr_pay[8..12].copy_from_slice(b"pict");
            hdlr_pay.extend_from_slice(b"SecretPhonePict\0");
            let hdlr = build_test_isobmff_box(b"hdlr", &hdlr_pay);

            // Build iinf v0 with 3 items: id=1 av01 (image), id=2 Exif, id=3 mime (XMP)
            let mut infe1 = vec![2, 0, 0, 0]; // version 2
            infe1.extend_from_slice(&1u16.to_be_bytes());
            infe1.extend_from_slice(&0u16.to_be_bytes());
            infe1.extend_from_slice(b"av01");
            infe1.push(0);
            let mut infe2 = vec![2, 0, 0, 0];
            infe2.extend_from_slice(&2u16.to_be_bytes());
            infe2.extend_from_slice(&0u16.to_be_bytes());
            infe2.extend_from_slice(b"Exif");
            infe2.push(0);
            let mut infe3 = vec![2, 0, 0, 0];
            infe3.extend_from_slice(&3u16.to_be_bytes());
            infe3.extend_from_slice(&0u16.to_be_bytes());
            infe3.extend_from_slice(b"mime");
            infe3.extend_from_slice(b"\0application/rdf+xml\0");

            let mut iinf_pay = vec![0, 0, 0, 0];
            iinf_pay.extend_from_slice(&3u16.to_be_bytes());
            iinf_pay.extend_from_slice(&build_test_isobmff_box(b"infe", &infe1));
            iinf_pay.extend_from_slice(&build_test_isobmff_box(b"infe", &infe2));
            iinf_pay.extend_from_slice(&build_test_isobmff_box(b"infe", &infe3));
            let iinf = build_test_isobmff_box(b"iinf", &iinf_pay);

            // Construct mdat payload: [IMAGE_BYTES][EXIF_SECRET_GPS][XMP_SECRET_DATA]
            let img_bytes = b"AV1_IMAGE_PIXEL_PAYLOAD!";
            let exif_bytes = b"\x00\x00\x00\x00EXIF_SECRET_GPS!";
            let xmp_bytes = b"<x:xmpmeta>XMP_SECRET!</x:xmpmeta>";
            let mut mdat_pay = Vec::new();
            mdat_pay.extend_from_slice(img_bytes);
            mdat_pay.extend_from_slice(exif_bytes);
            mdat_pay.extend_from_slice(xmp_bytes);
            let mdat = build_test_isobmff_box(b"mdat", &mdat_pay);

            // Pre-compute iloc box size (v0: offset_size=4, length_size=4, base=0, 3 items * 14 bytes = 42 + 8 = 50)
            let iloc_total_len = 8 + 8 + 3 * (2 + 2 + 2 + 4 + 4);
            let meta_total_len = 8 + 4 + hdlr.len() + iinf.len() + iloc_total_len;
            let mdat_payload_offset = (ftyp.len() + meta_total_len + 8) as u32;

            let img_off = mdat_payload_offset;
            let exif_off = img_off + img_bytes.len() as u32;
            let xmp_off = exif_off + exif_bytes.len() as u32;

            let mut iloc_pay = vec![0, 0, 0, 0, 0x44, 0x00]; // v0, off=4, len=4, base=0
            iloc_pay.extend_from_slice(&3u16.to_be_bytes());
            for (id, off, len) in [
                (1u16, img_off, img_bytes.len() as u32),
                (2u16, exif_off, exif_bytes.len() as u32),
                (3u16, xmp_off, xmp_bytes.len() as u32),
            ] {
                iloc_pay.extend_from_slice(&id.to_be_bytes());
                iloc_pay.extend_from_slice(&0u16.to_be_bytes()); // data_ref_idx = 0
                iloc_pay.extend_from_slice(&1u16.to_be_bytes()); // extent_count = 1
                iloc_pay.extend_from_slice(&off.to_be_bytes());
                iloc_pay.extend_from_slice(&len.to_be_bytes());
            }
            let iloc = build_test_isobmff_box(b"iloc", &iloc_pay);
            assert_eq!(iloc.len(), iloc_total_len);

            let mut meta_pay = vec![0, 0, 0, 0];
            meta_pay.extend_from_slice(&hdlr);
            meta_pay.extend_from_slice(&iinf);
            meta_pay.extend_from_slice(&iloc);
            let meta = build_test_isobmff_box(b"meta", &meta_pay);
            assert_eq!(meta.len(), meta_total_len);

            let mut file = Vec::new();
            file.extend_from_slice(&ftyp);
            file.extend_from_slice(&meta);
            file.extend_from_slice(&mdat);

            // Both strict and best-effort MUST preserve top-level `meta`, keep pixels intact,
            // and scrub EXIF, XMP, and handler name without shifting offsets.
            for stripped in [
                strip_media_metadata_strict(&file, mime, false).expect("strict avif/heic"),
                strip_media_metadata(&file, mime),
            ] {
                assert_eq!(stripped.len(), file.len(), "offsets must stay intact");
                assert_eq!(
                    &stripped[ftyp.len() + 4..ftyp.len() + 8],
                    b"meta",
                    "top-level meta box must NEVER be overwritten to free"
                );
                assert!(stripped.windows(4).any(|w| w == b"pict"));
                assert!(stripped.windows(img_bytes.len()).any(|w| w == img_bytes));
                assert!(!stripped.windows(15).any(|w| w == b"EXIF_SECRET_GPS"));
                assert!(!stripped.windows(11).any(|w| w == b"XMP_SECRET!"));
                assert!(!stripped.windows(15).any(|w| w == b"SecretPhonePict"));
            }
        }
    }

    #[test]
    fn pdf_strict_scrubber_rejects_objstm_resolves_indirect_info_and_preserves_xobjects() {
        // 1. /ObjStm must fail closed in strict mode (including #XX-escaped /ObjSt#6D).
        let objstm_pdf = b"%PDF-1.5\n1 0 obj\n<< /Type /ObjStm /N 1 /First 5 /Length 8 >>\nstream\n12345678\nendstream\nendobj\n%%EOF\n";
        assert!(strip_pdf_metadata_strict(objstm_pdf, false).is_err());
        let escaped_objstm = b"%PDF-1.5\n1 0 obj\n<< /Type /ObjSt#6D /Length 4 >>\nstream\n1234\nendstream\nendobj\n%%EOF\n";
        assert!(strip_pdf_metadata_strict(escaped_objstm, false).is_err());

        // 2. Indirect /Author 12 0 R string object is resolved and scrubbed in-place.
        let indirect_pdf = b"%PDF-1.7\n1 0 obj\n<< /Author 12 0 R /Creator (Tool) >>\nendobj\n12 0 obj\n(Secret Author Name)\nendobj\ntrailer\n<< /Info 1 0 R >>\n%%EOF\n";
        let clean_indirect = strip_pdf_metadata_strict(indirect_pdf, false).expect("resolves indirect");
        assert_eq!(clean_indirect.len(), indirect_pdf.len());
        assert!(!clean_indirect.windows(18).any(|w| w == b"Secret Author Name"));
        assert!(!clean_indirect.windows(4).any(|w| w == b"Tool"));

        // Missing indirect /Author object fails closed.
        let missing_ref_pdf = b"%PDF-1.7\n1 0 obj\n<< /Author 99 0 R >>\nendobj\ntrailer\n<< /Info 1 0 R >>\n%%EOF\n";
        assert!(strip_pdf_metadata_strict(missing_ref_pdf, false).is_err());

        // 3. Nested /DecodeParms << /Predictor 12 >> + multiline /Filter\n/FlateDecode
        //    and /Filter [ /FlateDecode ] are blanked cleanly; Image XObject referencing
        //    /Metadata 2 0 R is NOT corrupted.
        let complex_pdf = b"%PDF-1.7\n\
1 0 obj\n<< /Type /XObject /Subtype /Image /Metadata 2 0 R /Length 12 >>\nstream\nIMAGE_PIXELS\nendstream\nendobj\n\
2 0 obj\n<< /Type /Metadata /Subtype /XML /DecodeParms << /Predictor 12 >> /Filter\n/FlateDecode /Length 16 >>\nstream\nCOMPRESSED_XMP!!\nendstream\nendobj\n\
3 0 obj\n<< /Type /Metadata /Filter [ /ASCII85Decode /FlateDecode ] /Length 10 >>\nstream\nXMP_ARRAY!\nendstream\nendobj\n%%EOF\n";
        let clean_complex = strip_pdf_metadata_strict(complex_pdf, false).expect("complex pdf");
        assert_eq!(clean_complex.len(), complex_pdf.len());
        assert!(
            clean_complex.windows(12).any(|w| w == b"IMAGE_PIXELS"),
            "Image XObject stream must NOT be blanked"
        );
        assert!(!clean_complex.windows(16).any(|w| w == b"COMPRESSED_XMP!!"));
        assert!(!clean_complex.windows(10).any(|w| w == b"XMP_ARRAY!"));
        assert!(!clean_complex.windows(7).any(|w| w == b"/Filter"));
        assert!(!clean_complex.windows(12).any(|w| w == b"/DecodeParms"));

        // 4. Unknown /Filter on metadata stream fails closed instead of leaving active filter over spaces.
        let unknown_filter_pdf = b"%PDF-1.7\n2 0 obj\n<< /Type /Metadata /Subtype /XML /Filter /JBIG2Decode /Length 6 >>\nstream\nSECRET\nendstream\nendobj\n%%EOF\n";
        assert!(strip_pdf_metadata_strict(unknown_filter_pdf, false).is_err());

        // 5. Unclosed XMP packet fails closed in strict mode.
        let unclosed_xmp = b"%PDF-1.7\n1 0 obj\n<< /Title (ok) >>\nendobj\n<x:xmpmeta>UNCLOSED_SECRET\n%%EOF\n";
        assert!(strip_pdf_metadata_strict(unclosed_xmp, false).is_err());
    }

    fn build_valid_test_icc_profile() -> Vec<u8> {
        let tag_data = b"XYZ \0\0\0\0\0\0\x63\x68\0\0\x63\x68\0\0\x63\x68"; // 20 bytes
        let total_len = 132 + 12 + tag_data.len();
        let mut icc = vec![0u8; total_len];
        icc[0..4].copy_from_slice(&(total_len as u32).to_be_bytes());
        icc[16..20].copy_from_slice(b"RGB ");
        icc[20..24].copy_from_slice(b"XYZ ");
        icc[36..40].copy_from_slice(b"acsp");
        icc[128..132].copy_from_slice(&1u32.to_be_bytes()); // 1 tag
        icc[132..136].copy_from_slice(b"wtpt");
        icc[136..140].copy_from_slice(&144u32.to_be_bytes()); // offset
        icc[140..144].copy_from_slice(&(tag_data.len() as u32).to_be_bytes());
        icc[144..].copy_from_slice(tag_data);
        icc
    }

    #[test]
    fn p0_28_id3_polyglot_rejected_in_strict_mode_and_mime_params_normalized() {
        // ID3-prefixed JPEG with EXIF must NEVER pass through unstripped!
        let mut polyglot = b"ID3\x03\x00\x00\x00\x00\x00\x00".to_vec();
        polyglot.extend_from_slice(&[0xFF, 0xD8]);
        polyglot.extend_from_slice(&[0xFF, 0xE1, 0x00, 0x0A, b'E', b'x', b'i', b'f', b'G', b'P', b'S', b'!']);
        polyglot.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x04, 0x11, 0x22, 0xAA, 0xFF, 0xD9]);

        assert!(strip_media_metadata_strict(&polyglot, "image/jpeg", false).is_err());
        assert!(strip_media_metadata_strict(&polyglot, "audio/mpeg", false).is_err());
        assert!(strip_media_metadata_strict(&polyglot, "application/octet-stream", false).is_err());

        // Best-effort mode on audio/mpeg re-dispatches and scrubs the inner JPEG EXIF.
        let cleaned = strip_media_metadata(&polyglot, "audio/mpeg; charset=binary");
        assert!(!cleaned.windows(4).any(|w| w == b"GPS!"));

        // MIME parameter normalization works across JPEG, PDF, and avatar validation.
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1, 0x00, 0x08, b'E', b'x', b'i', b'f', 0, 0];
        jpeg.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x04, 0x11, 0x22, 0xAA, 0xFF, 0xD9]);
        let clean_jpeg =
            strip_media_metadata_strict(&jpeg, "image/jpeg; charset=binary", false).unwrap();
        assert!(!clean_jpeg.windows(4).any(|w| w == b"Exif"));

        let png = crate::media_placeholder::encode_rgba_png(4, 3, &[255; 48]).unwrap();
        assert_eq!(
            validate_and_sniff_avatar_image(&png, "image/png; charset=utf-8").unwrap(),
            (4, 3, "image/png")
        );
    }

    #[test]
    fn p0_29_pdf_preserves_outlines_detects_nested_sigs_handles_revisions_and_bounds_memory() {
        // 1. Outlines bookmark /Title preserved while trailer /Info /Title & /ID scrubbed across revisions.
        let pdf = b"%PDF-1.7\n\
1 0 obj\n<< /Author (Old Secret Author) /Title (Doc Secret Title) >>\nendobj\n\
2 0 obj\n<< /Type /Outlines /Title (Chapter 1 Bookmark) >>\nendobj\n\
3 0 obj\n<< /Metadata 4 0 R >>\nendobj\n\
4 0 obj\n<< /Length 14 >>\nstream\nUNTYPED_XMP_1!\nendstream\nendobj\n\
trailer\n<< /Info 1 0 R /ID [ <DEADBEEF01234567> <CAFEBABE89ABCDEF> ] >>\n\
1 0 obj\n<< /Author (New Secret Author) >>\nendobj\n\
trailer\n<< /Info 1 0 R >>\n%%EOF\n";
        let clean = strip_pdf_metadata_strict(pdf, false).expect("valid pdf");
        assert_eq!(clean.len(), pdf.len());
        assert!(
            clean.windows(18).any(|w| w == b"Chapter 1 Bookmark"),
            "Outlines bookmark /Title must be preserved"
        );
        assert!(!clean.windows(17).any(|w| w == b"Old Secret Author"));
        assert!(!clean.windows(17).any(|w| w == b"New Secret Author"));
        assert!(!clean.windows(16).any(|w| w == b"Doc Secret Title"));
        assert!(!clean.windows(14).any(|w| w == b"UNTYPED_XMP_1!"));
        assert!(!clean.windows(8).any(|w| w == b"DEADBEEF"));
        assert!(!clean.windows(8).any(|w| w == b"CAFEBABE"));

        // 2. Nested /DocMDP inside /Perms or /Reference array is detected and rejected.
        let nested_docmdp = b"%PDF-1.7\n1 0 obj\n<< /Perms << /DocMDP 2 0 R >> >>\nendobj\n%%EOF\n";
        assert!(strip_pdf_metadata_strict(nested_docmdp, false).is_err());

        let array_docmdp = b"%PDF-1.7\n1 0 obj\n<< /Reference [ << /TransformMethod /DocMDP >> ] >>\nendobj\n%%EOF\n";
        assert!(strip_pdf_metadata_strict(array_docmdp, false).is_err());

        // 3. /Type-less signature dictionary (/ByteRange + /Contents) nested inside /V is detected.
        let typeless_sig = b"%PDF-1.7\n1 0 obj\n<< /V << /ByteRange [0 10 20 30] /Contents <aabbcc> >> >>\nendobj\n%%EOF\n";
        assert!(strip_pdf_metadata_strict(typeless_sig, false).is_err());

        // 4. Heap-amplification bomb `<<////...>>` completes in bounded memory without exploding.
        let mut bomb = b"%PDF-1.7\n1 0 obj\n<<".to_vec();
        for _ in 0..10_000 {
            bomb.extend_from_slice(b"//");
        }
        bomb.extend_from_slice(b">>\nendobj\n%%EOF\n");
        let _ = strip_pdf_metadata_strict(&bomb, false);
    }

    #[test]
    fn p0_30_avif_rejects_zero_ext_len_duplicate_item_id_duplicate_iloc_and_extent_bomb() {
        // 1. Explicit ext_len == 0 with length_size == 4 MUST be rejected.
        let mut iloc_zero = vec![0, 0, 0, 0, 0x44, 0x00]; // v0, off=4, len=4
        iloc_zero.extend_from_slice(&1u16.to_be_bytes()); // 1 item
        iloc_zero.extend_from_slice(&2u16.to_be_bytes()); // item_id = 2
        iloc_zero.extend_from_slice(&0u16.to_be_bytes()); // dri = 0
        iloc_zero.extend_from_slice(&1u16.to_be_bytes()); // extent_count = 1
        iloc_zero.extend_from_slice(&100u32.to_be_bytes()); // offset = 100
        iloc_zero.extend_from_slice(&0u32.to_be_bytes()); // ext_len = 0 (EOF!)
        assert!(collect_iloc_zero_ranges(&iloc_zero, &[2], 512, &[], None).is_err());

        // 2. Duplicate item_id in iloc MUST be rejected.
        let mut iloc_dup = vec![0, 0, 0, 0, 0x44, 0x00];
        iloc_dup.extend_from_slice(&2u16.to_be_bytes()); // 2 items with same id=2
        for _ in 0..2 {
            iloc_dup.extend_from_slice(&2u16.to_be_bytes());
            iloc_dup.extend_from_slice(&0u16.to_be_bytes());
            iloc_dup.extend_from_slice(&1u16.to_be_bytes());
            iloc_dup.extend_from_slice(&100u32.to_be_bytes());
            iloc_dup.extend_from_slice(&16u32.to_be_bytes());
        }
        assert!(collect_iloc_zero_ranges(&iloc_dup, &[2], 512, &[], None).is_err());

        // 3. Zero-width repeated-extent CPU bomb MUST fail immediately.
        let mut iloc_bomb = vec![0, 0, 0, 0, 0x00, 0x00]; // off=0, len=0, base=0
        iloc_bomb.extend_from_slice(&1u16.to_be_bytes());
        iloc_bomb.extend_from_slice(&1u16.to_be_bytes());
        iloc_bomb.extend_from_slice(&0u16.to_be_bytes());
        iloc_bomb.extend_from_slice(&5000u16.to_be_bytes()); // exceeds MAX_TOTAL_ILOC_EXTENTS
        assert!(collect_iloc_zero_ranges(&iloc_bomb, &[], 512, &[], None).is_err());

        // 4. Duplicate iloc boxes inside meta MUST be rejected.
        let ftyp = build_test_isobmff_box(b"ftyp", b"avif\0\0\0\0mif1");
        let empty_iloc = build_test_isobmff_box(b"iloc", &[0, 0, 0, 0, 0x44, 0x00, 0, 0]);
        let mut meta_pay = vec![0, 0, 0, 0];
        meta_pay.extend_from_slice(&empty_iloc);
        meta_pay.extend_from_slice(&empty_iloc);
        let mut file = Vec::new();
        file.extend_from_slice(&ftyp);
        file.extend_from_slice(&build_test_isobmff_box(b"meta", &meta_pay));
        assert!(strip_heif_avif_metadata_strict(&file).is_err());
    }

    #[test]
    fn w2_p1_17_ebml_unknown_cluster_crc32_jpeg_app14_app2_mp4_tref_and_png_iend() {
        // 1. EBML unknown-size Cluster followed by Tags + sibling CRC-32:
        //    Tags MUST still be voided and Segment CRC-32 MUST be voided!
        let mut seg_body = Vec::new();
        // Segment CRC-32 (0xBF, len 4)
        seg_body.extend_from_slice(&[0xBF, 0x84, 0x11, 0x22, 0x33, 0x44]);
        // Unknown-size Cluster (0x1F43B675, size 0xFF = unknown) with one Timestamp child (0xE7 0x81 0x00)
        seg_body.extend_from_slice(&[0x1F, 0x43, 0xB6, 0x75, 0xFF, 0xE7, 0x81, 0x00]);
        // Trailing Tags (0x1254C367, len 6) AFTER unknown-size Cluster
        seg_body.extend_from_slice(&[0x12, 0x54, 0xC3, 0x67, 0x86]);
        seg_body.extend_from_slice(b"SECRET");
        let mut ebml = vec![0x1A, 0x45, 0xDF, 0xA3, 0x81, 0x00];
        ebml.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x80 | (seg_body.len() as u8)]);
        ebml.extend_from_slice(&seg_body);

        let clean_ebml = strip_ebml_metadata_strict(&ebml).expect("valid ebml");
        assert_eq!(clean_ebml.len(), ebml.len());
        assert!(!clean_ebml.windows(6).any(|w| w == b"SECRET"));
        // Segment's CRC-32 element at offset 11 must have been overwritten with Void (0xEC).
        assert_eq!(clean_ebml[11], 0xEC);

        // 2. JPEG preserves 12B Adobe APP14 and valid multi-chunk APP2 ICC_PROFILE\0, drops invalid APP2.
        let icc = build_valid_test_icc_profile();
        let (icc1, icc2) = icc.split_at(80);
        let mut jpeg = vec![0xFF, 0xD8];
        // Clean 12-byte Adobe APP14
        let adobe = b"Adobe\x00\x64\x00\x00\x00\x00\x02";
        jpeg.extend_from_slice(&[0xFF, 0xEE]);
        jpeg.extend_from_slice(&((adobe.len() + 2) as u16).to_be_bytes());
        jpeg.extend_from_slice(adobe);
        // Multi-chunk APP2 ICC_PROFILE\0 (1/2 and 2/2)
        for (seq, part) in [(1u8, icc1), (2u8, icc2)] {
            let mut pay = b"ICC_PROFILE\0".to_vec();
            pay.push(seq);
            pay.push(2);
            pay.extend_from_slice(part);
            jpeg.extend_from_slice(&[0xFF, 0xE2]);
            jpeg.extend_from_slice(&((pay.len() + 2) as u16).to_be_bytes());
            jpeg.extend_from_slice(&pay);
        }
        jpeg.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x04, 0x11, 0x22, 0xAA, 0xFF, 0xD9]);
        let clean_jpeg = strip_jpeg_metadata(&jpeg).expect("jpeg");
        assert!(clean_jpeg.windows(5).any(|w| w == b"Adobe"));
        assert!(clean_jpeg.windows(12).any(|w| w == b"ICC_PROFILE\0"));

        // 3. MP4 preserves structural `tref` box.
        let tref = build_test_isobmff_box(b"tref", b"chap1234");
        let moov = build_test_isobmff_box(b"moov", &tref);
        let clean_mp4 = strip_mp4_metadata_strict(&moov).expect("mp4");
        assert!(clean_mp4.windows(4).any(|w| w == b"tref"));
        assert!(clean_mp4.windows(8).any(|w| w == b"chap1234"));

        // 4. PNG non-zero IEND payload fails closed.
        let mut png = crate::media_placeholder::encode_rgba_png(2, 2, &[255; 16]).unwrap();
        png.truncate(png.len() - 12); // drop clean IEND
        png.extend_from_slice(&4u32.to_be_bytes());
        png.extend_from_slice(b"IEND");
        png.extend_from_slice(b"LEAK");
        png.extend_from_slice(&[0; 4]);
        assert!(strip_png_metadata(&png).is_none());
    }

    #[test]
    fn w2_p1_18_and_p2_14_webp_anmf_gif_frames_vp8l_25b_and_tiff_overflow() {
        // 1. Compact valid 25-byte VP8L WebP avatar is accepted (not rejected by old len < 30).
        let mut vp8l_25 = Vec::new();
        vp8l_25.extend_from_slice(b"RIFF");
        vp8l_25.extend_from_slice(&17u32.to_le_bytes()); // 4 (WEBP) + 8 (VP8L hdr) + 5 (payload) = 17
        vp8l_25.extend_from_slice(b"WEBP");
        vp8l_25.extend_from_slice(b"VP8L");
        vp8l_25.extend_from_slice(&5u32.to_le_bytes());
        let bits = 15u32 | (15u32 << 14); // 16x16
        vp8l_25.push(0x2F);
        vp8l_25.extend_from_slice(&bits.to_le_bytes());
        assert_eq!(vp8l_25.len(), 25);
        assert_eq!(
            validate_and_sniff_avatar_image(&vp8l_25, "image/webp").unwrap(),
            (16, 16, "image/webp")
        );

        // 2. WebP VP8X claiming 1x1 canvas but containing oversized 5000x5000 VP8L chunk fails closed.
        let mut bad_body = Vec::new();
        bad_body.extend_from_slice(b"VP8X");
        bad_body.extend_from_slice(&10u32.to_le_bytes());
        bad_body.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 0]); // 1x1 canvas
        bad_body.extend_from_slice(b"VP8L");
        bad_body.extend_from_slice(&5u32.to_le_bytes());
        let huge_bits = 4999u32 | (4999u32 << 14); // 5000x5000
        bad_body.push(0x2F);
        bad_body.extend_from_slice(&huge_bits.to_le_bytes());
        bad_body.push(0); // odd pad
        let mut bad_webp = b"RIFF".to_vec();
        bad_webp.extend_from_slice(&((4 + bad_body.len()) as u32).to_le_bytes());
        bad_webp.extend_from_slice(b"WEBP");
        bad_webp.extend_from_slice(&bad_body);
        assert!(validate_and_sniff_avatar_image(&bad_webp, "image/webp").is_err());

        // 3. WebP ANMF strips nested EXIF, zeroes odd pad bytes, rejects invalid ICCP & clears VP8X ICC bit.
        let mut anmf_pay = vec![0u8; 16]; // 1x1 frame at (0,0)
        // Nested VP8L (5 bytes + non-zero pad byte 0xFF)
        anmf_pay.extend_from_slice(b"VP8L");
        anmf_pay.extend_from_slice(&5u32.to_le_bytes());
        anmf_pay.push(0x2F);
        anmf_pay.extend_from_slice(&bits.to_le_bytes());
        anmf_pay.push(0xFF); // attacker odd pad byte
        // Nested EXIF smuggled inside ANMF!
        anmf_pay.extend_from_slice(b"EXIF");
        anmf_pay.extend_from_slice(&6u32.to_le_bytes());
        anmf_pay.extend_from_slice(b"SECRET");

        let mut anim_body = Vec::new();
        anim_body.extend_from_slice(b"VP8X");
        anim_body.extend_from_slice(&10u32.to_le_bytes());
        anim_body.extend_from_slice(&[0x22, 0, 0, 0, 0, 0, 0, 0, 0, 0]); // ICCP (0x20) + Anim (0x02)
        anim_body.extend_from_slice(b"ICCP");
        anim_body.extend_from_slice(&6u32.to_le_bytes());
        anim_body.extend_from_slice(b"FAKEIC"); // invalid ICC!
        anim_body.extend_from_slice(b"ANIM");
        anim_body.extend_from_slice(&6u32.to_le_bytes());
        anim_body.extend_from_slice(&[0; 6]);
        anim_body.extend_from_slice(b"ANMF");
        anim_body.extend_from_slice(&(anmf_pay.len() as u32).to_le_bytes());
        anim_body.extend_from_slice(&anmf_pay);
        let mut anim_webp = b"RIFF".to_vec();
        anim_webp.extend_from_slice(&((4 + anim_body.len()) as u32).to_le_bytes());
        anim_webp.extend_from_slice(b"WEBP");
        anim_webp.extend_from_slice(&anim_body);

        let clean_anim = strip_webp_metadata(&anim_webp).expect("clean anim webp");
        assert!(!clean_anim.windows(6).any(|w| w == b"SECRET"));
        assert!(!clean_anim.windows(6).any(|w| w == b"FAKEIC"));
        // VP8X ICCP flag (0x20) must be cleared; Anim (0x02) remains.
        assert_eq!(clean_anim[20], 0x02);
        // Odd pad byte after nested VP8L must be zeroed (not 0xFF).
        let vp8l_pos = clean_anim.windows(4).position(|w| w == b"VP8L").unwrap();
        assert_eq!(clean_anim[vp8l_pos + 8 + 5], 0x00);

        // 4. GIF 1x1 LSD concealing a 5000x5000 0x2C Image Descriptor is rejected.
        let mut bomb_gif = b"GIF89a".to_vec();
        bomb_gif.extend_from_slice(&[1, 0, 1, 0, 0, 0, 0]); // 1x1 LSD
        bomb_gif.push(0x2C);
        bomb_gif.extend_from_slice(&0u16.to_le_bytes()); // left
        bomb_gif.extend_from_slice(&0u16.to_le_bytes()); // top
        bomb_gif.extend_from_slice(&5000u16.to_le_bytes()); // width = 5000
        bomb_gif.extend_from_slice(&5000u16.to_le_bytes()); // height = 5000
        bomb_gif.extend_from_slice(&[0, 2, 1, 0, 0, 0x3B]);
        assert!(validate_and_sniff_avatar_image(&bomb_gif, "image/gif").is_err());

        // 5. GIF strips trailing sub-blocks smuggled inside 0xF9 GCE and 0xFF NETSCAPE2.0.
        let mut smug_gif = b"GIF89a".to_vec();
        smug_gif.extend_from_slice(&[1, 0, 1, 0, 0, 0, 0]);
        smug_gif.extend_from_slice(&[0x21, 0xF9, 4, 0, 0, 0, 0, 6]);
        smug_gif.extend_from_slice(b"GCELK!");
        smug_gif.push(0);
        smug_gif.extend_from_slice(&[0x21, 0xFF, 11]);
        smug_gif.extend_from_slice(b"NETSCAPE2.0");
        smug_gif.extend_from_slice(&[3, 1, 0, 0, 6]);
        smug_gif.extend_from_slice(b"APPLK!");
        smug_gif.push(0);
        smug_gif.extend_from_slice(&[0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 1, 0, 0, 0x3B]);
        let clean_gif = strip_gif_metadata(&smug_gif).expect("gif");
        assert!(!clean_gif.windows(6).any(|w| w == b"GCELK!"));
        assert!(!clean_gif.windows(6).any(|w| w == b"APPLK!"));

        // 6. TIFF GPS parser handles u32::MAX offsets cleanly without 32-bit overflow panic.
        let mut bad_tiff = b"II".to_vec();
        bad_tiff.extend_from_slice(&42u16.to_le_bytes());
        bad_tiff.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(parse_tiff_gps(&bad_tiff).is_none());
    }
}
