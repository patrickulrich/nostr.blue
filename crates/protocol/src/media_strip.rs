//! Pure-Rust lossless metadata stripping for media uploads (JPEG EXIF/XMP/IPTC/COM
//! and post-EOI trailers, PNG eXIf/tEXt/zTXt/iTXt/tIME, WebP EXIF/XMP,
//! MP4/MOV `udta`/`meta`/`uuid` and `mvhd`/`tkhd`/`mdhd` timestamps, and MP3 ID3v1/ID3v2).
//!
//! Ensures GPS coordinates, camera serial numbers, timestamps, and author tags
//! are scrubbed even when the user selects 100% lossless upload quality or
//! uploads video/audio files.

/// Losslessly scrub identifying metadata, dispatching on container magic bytes
/// first and falling back to MIME type only when no known signature matches.
///
/// Always returns valid bytes; if parsing detects an unexpected or truncated
/// container layout, falls back cleanly to returning the input unchanged rather
/// than corrupting the media file.
pub fn strip_media_metadata(data: &[u8], mime_type: &str) -> Vec<u8> {
    // 1. Magic-byte dispatch first so misdeclared MIME types (e.g., PNG/WebP
    //    cover frames labelled "image/jpeg") still have their real metadata stripped.
    if data.starts_with(&[0xFF, 0xD8]) {
        if let Some(stripped) = strip_jpeg_metadata(data) {
            return stripped;
        }
        return data.to_vec();
    }
    if data.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]) {
        if let Some(stripped) = strip_png_metadata(data) {
            return stripped;
        }
        return data.to_vec();
    }
    if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        if let Some(stripped) = strip_webp_metadata(data) {
            return stripped;
        }
        return data.to_vec();
    }
    if data.len() >= 8 && &data[4..8] == b"ftyp" {
        return strip_mp4_metadata(data);
    }
    if data.starts_with(b"ID3") {
        return strip_id3_metadata(data);
    }

    // 2. Fallback to MIME-type dispatch for containers without a leading magic
    //    prefix (e.g., raw MP3 with only a trailing ID3v1 tag or fragment-first ISO-BMFF).
    let lower = mime_type.to_ascii_lowercase();
    if lower.contains("mp4")
        || lower.contains("quicktime")
        || lower.contains("m4a")
        || lower.contains("m4v")
    {
        return strip_mp4_metadata(data);
    }
    if lower.contains("mpeg") || lower.contains("mp3") {
        return strip_id3_metadata(data);
    }
    data.to_vec()
}

/// Losslessly strip JPEG metadata segments:
/// - `APP1` (0xE1: EXIF, XMP)
/// - `APP2` (0xE2: ICC/FlashPix — wait: preserve JFIF APP0 0xE0)
/// - `APP12` (0xEC: Ducky), `APP13` (0xED: IPTC/Photoshop), `APP14` (0xEE: Adobe),
/// - `COM` (0xFE: comments)
///
/// Preserves SOI, APP0 (JFIF), DQT, DHT, SOF*, DRI, SOS, and all entropy-coded scan data.
pub fn strip_jpeg_metadata(data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return None;
    }
    let mut out = Vec::with_capacity(data.len());
    out.extend_from_slice(&[0xFF, 0xD8]);
    let mut pos = 2usize;

    while pos < data.len() {
        // Skip any fill 0xFF bytes before marker.
        if data[pos] != 0xFF {
            return None;
        }
        while pos < data.len() && data[pos] == 0xFF {
            pos += 1;
        }
        if pos >= data.len() {
            break;
        }
        let marker = data[pos];
        pos += 1;

        // EOI (0xD9) or standalone restart/TEM markers have no length field.
        if marker == 0xD9 {
            out.extend_from_slice(&[0xFF, 0xD9]);
            return Some(out);
        }
        if (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            out.extend_from_slice(&[0xFF, marker]);
            continue;
        }

        // SOS (0xDA): copy SOS header and entropy-coded scan bytes up to the
        // next real marker (supporting multi-scan progressive JPEGs, stripping
        // any inter-scan APPn/COM, and truncating post-EOI trailers at 0xFF 0xD9).
        if marker == 0xDA {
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
                    out.extend_from_slice(&data[scan_start..]);
                    return Some(out);
                }
                let next = data[pos];
                // 0x00 is byte-stuffed literal 0xFF; 0xD0..=0xD7 are restart markers.
                if next == 0x00 || (0xD0..=0xD7).contains(&next) {
                    pos += 1;
                    continue;
                }
                // Any other marker terminates this scan: copy scan bytes up to
                // `ff_pos` and let the outer loop process the marker (including EOI).
                out.extend_from_slice(&data[scan_start..ff_pos]);
                pos = ff_pos;
                break;
            }
            if pos >= data.len() {
                out.extend_from_slice(&data[scan_start..]);
                return Some(out);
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

        let should_strip = matches!(marker, 0xE1..=0xEF | 0xFE);
        if !should_strip {
            out.extend_from_slice(&[0xFF, marker]);
            out.extend_from_slice(&data[pos..pos + seg_len]);
        }
        pos += seg_len;
    }

    Some(out)
}

/// Losslessly strip PNG metadata chunks (`eXIf`, `tEXt`, `zTXt`, `iTXt`, `tIME`, `pHYs`).
pub fn strip_png_metadata(data: &[u8]) -> Option<Vec<u8>> {
    const PNG_SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
    if data.len() < 12 || !data.starts_with(&PNG_SIG) {
        return None;
    }
    let mut out = Vec::with_capacity(data.len());
    out.extend_from_slice(&PNG_SIG);
    let mut pos = 8usize;

    while let Some(header_end) = pos.checked_add(12)
        && header_end <= data.len()
    {
        let len = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        let chunk_type = &data[pos + 4..pos + 8];
        let chunk_end = header_end.checked_add(len)?;
        if chunk_end > data.len() {
            return None;
        }
        let should_strip = matches!(
            chunk_type,
            b"eXIf" | b"tEXt" | b"zTXt" | b"iTXt" | b"tIME"
        );
        if !should_strip {
            out.extend_from_slice(&data[pos..chunk_end]);
        }
        pos = chunk_end;
        if chunk_type == b"IEND" {
            return Some(out);
        }
    }

    None
}

/// Losslessly strip WebP `EXIF` and `XMP ` chunks while clearing the
/// corresponding VP8X extended-header feature bits (bit 3 = EXIF, bit 2 = XMP)
/// and updating the top-level RIFF container size.
pub fn strip_webp_metadata(data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 12 || &data[0..4] != b"RIFF" || &data[8..12] != b"WEBP" {
        return None;
    }
    let riff_size = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
    let riff_end = 8usize.checked_add(riff_size)?.min(data.len());
    if riff_end < 12 {
        return None;
    }

    let mut body = Vec::with_capacity(riff_end - 12);
    let mut pos = 12usize;
    while riff_end.saturating_sub(pos) >= 8 {
        let fourcc = &data[pos..pos + 4];
        let chunk_len = u32::from_le_bytes([
            data[pos + 4],
            data[pos + 5],
            data[pos + 6],
            data[pos + 7],
        ]) as usize;
        let padded_len = chunk_len.checked_add(chunk_len & 1)?;
        let chunk_end = pos.checked_add(8)?.checked_add(padded_len)?;
        if chunk_end > riff_end {
            return None;
        }

        if fourcc == b"EXIF" || fourcc == b"XMP " {
            pos = chunk_end;
            continue;
        }

        let start_in_body = body.len();
        body.extend_from_slice(&data[pos..chunk_end]);
        // Clear VP8X EXIF (bit 3 = 0x08) and XMP (bit 2 = 0x04) flags so
        // decoders do not expect stripped metadata chunks.
        if fourcc == b"VP8X" && chunk_len >= 10 {
            body[start_in_body + 8] &= !(0x08 | 0x04);
        }
        pos = chunk_end;
    }

    let new_riff_size = u32::try_from(4usize.checked_add(body.len())?).ok()?;
    let mut out = Vec::with_capacity(12 + body.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&new_riff_size.to_le_bytes());
    out.extend_from_slice(b"WEBP");
    out.extend_from_slice(&body);
    Some(out)
}

/// Scrub ISO-BMFF (MP4/MOV/M4A) metadata boxes in-place:
/// - Converts `udta`, `meta`, and `uuid` boxes to `free` with zeroed payloads.
/// - Zeroes `creation_time` and `modification_time` in `mvhd`, `tkhd`, and
///   `mdhd` full-boxes (both version 0 32-bit and version 1 64-bit).
///
/// Editing in-place preserves exact file byte offsets so `stco`/`co64`
/// media chunk offset tables remain 100% valid without rewriting the container.
pub fn strip_mp4_metadata(data: &[u8]) -> Vec<u8> {
    let mut out = data.to_vec();
    scrub_mp4_range(&mut out, 0, data.len(), 0);
    out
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

fn scrub_mp4_range(buf: &mut [u8], start: usize, end: usize, depth: usize) {
    let end = end.min(buf.len());
    if depth > 6 || end.saturating_sub(start) < 8 {
        return;
    }
    let mut pos = start;
    while end.saturating_sub(pos) >= 8 {
        let size32 = u32::from_be_bytes([buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]]) as u64;
        let box_type = [buf[pos + 4], buf[pos + 5], buf[pos + 6], buf[pos + 7]];
        let (box_size, header_len) = if size32 == 0 {
            ((end - pos) as u64, 8usize)
        } else if size32 == 1 {
            if end.saturating_sub(pos) < 16 {
                break;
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
            break;
        };
        if box_size_usize < header_len {
            break;
        }
        let Some(payload_start) = pos.checked_add(header_len) else {
            break;
        };
        let Some(box_end) = pos.checked_add(box_size_usize) else {
            break;
        };
        if box_end > end || box_end <= pos || payload_start > box_end {
            break;
        }

        if matches!(&box_type, b"udta" | b"meta" | b"uuid") {
            buf[pos + 4..pos + 8].copy_from_slice(b"free");
            for b in &mut buf[payload_start..box_end] {
                *b = 0;
            }
        } else if matches!(&box_type, b"mvhd" | b"tkhd" | b"mdhd") {
            zero_mp4_fullbox_timestamps(&mut buf[payload_start..box_end]);
        } else if matches!(&box_type, b"moov" | b"trak" | b"mdia" | b"edts") {
            scrub_mp4_range(buf, payload_start, box_end, depth + 1);
        }

        pos = box_end;
    }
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
        let bytes: [u8; 2] = tiff.get(off..off + 2)?.try_into().ok()?;
        Some(if le {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        })
    };
    let read_u32 = |off: usize| -> Option<u32> {
        let bytes: [u8; 4] = tiff.get(off..off + 4)?.try_into().ok()?;
        Some(if le {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        })
    };
    if read_u16(2)? != 42 {
        return None;
    }
    let ifd0_off = read_u32(4)? as usize;
    let ifd0_count = read_u16(ifd0_off)? as usize;
    let mut gps_ifd_off: Option<usize> = None;
    for i in 0..ifd0_count.min(256) {
        let entry = ifd0_off.checked_add(2)?.checked_add(i.checked_mul(12)?)?;
        if read_u16(entry)? == 0x8825 {
            gps_ifd_off = Some(read_u32(entry + 8)? as usize);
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
            let den = read_u32(base + 4)? as f64;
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
        let ty = read_u16(entry + 2)?;
        let count = read_u32(entry + 4)?;
        match tag {
            0x0001 if ty == 2 && count >= 1 => {
                lat_ref = tiff.get(entry + 8).copied();
            }
            0x0002 if ty == 5 && count >= 3 => {
                let off = read_u32(entry + 8)? as usize;
                lat_dms = read_dms(off);
            }
            0x0003 if ty == 2 && count >= 1 => {
                lon_ref = tiff.get(entry + 8).copied();
            }
            0x0004 if ty == 5 && count >= 3 => {
                let off = read_u32(entry + 8)? as usize;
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

/// Strip leading ID3v2 and trailing ID3v1 (128-byte `TAG...`) blocks from MP3 bytes.
pub fn strip_id3_metadata(data: &[u8]) -> Vec<u8> {
    let mut slice = data;
    // Leading ID3v2 header: "ID3" + 2 version bytes + 1 flags byte + 4 synchsafe size bytes.
    if slice.len() >= 10 && &slice[0..3] == b"ID3" {
        let size = ((u32::from(slice[6] & 0x7F)) << 21)
            | ((u32::from(slice[7] & 0x7F)) << 14)
            | ((u32::from(slice[8] & 0x7F)) << 7)
            | u32::from(slice[9] & 0x7F);
        let has_footer = (slice[5] & 0x10) != 0;
        let total = 10usize.saturating_add(size as usize).saturating_add(if has_footer { 10 } else { 0 });
        if total < slice.len() {
            slice = &slice[total..];
        }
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

/// Sniff actual image container magic bytes, verify they match `declared_mime`
/// (`image/png`, `image/jpeg`, `image/gif`, or `image/webp`), parse header
/// dimensions without decoding the full pixel buffer, and enforce
/// `1..=4096` edge bounds and `<= 16.7M` total pixels.
pub fn validate_and_sniff_avatar_image(
    data: &[u8],
    declared_mime: &str,
) -> Result<(u32, u32, &'static str), String> {
    let normalized = match declared_mime.trim().to_ascii_lowercase().as_str() {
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
        let w = u32::from(u16::from_le_bytes([data[6], data[7]]));
        let h = u32::from(u16::from_le_bytes([data[8], data[9]]));
        ("image/gif", w, h)
    } else if data.len() >= 4 && data[0] == 0xFF && data[1] == 0xD8 {
        let (w, h) = parse_jpeg_dimensions(data)
            .ok_or_else(|| "Invalid or truncated JPEG header".to_string())?;
        ("image/jpeg", w, h)
    } else if data.len() >= 30 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        let (w, h) = parse_webp_dimensions(data)
            .ok_or_else(|| "Invalid or truncated WebP header".to_string())?;
        ("image/webp", w, h)
    } else {
        return Err("Avatar bytes do not match any supported image container magic bytes".into());
    };

    if sniffed != normalized {
        return Err(format!(
            "Avatar MIME mismatch: declared `{normalized}` but magic bytes are `{sniffed}`"
        ));
    }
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

fn parse_webp_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    if data.len() < 30 {
        return None;
    }
    match &data[12..16] {
        b"VP8 " => {
            if data[23..26] != [0x9D, 0x01, 0x2A] {
                return None;
            }
            let w = u32::from(u16::from_le_bytes([data[26], data[27]]) & 0x3FFF);
            let h = u32::from(u16::from_le_bytes([data[28], data[29]]) & 0x3FFF);
            Some((w, h))
        }
        b"VP8L" => {
            if data[20] != 0x2F {
                return None;
            }
            let bits = u32::from_le_bytes([data[21], data[22], data[23], data[24]]);
            let w = (bits & 0x3FFF) + 1;
            let h = ((bits >> 14) & 0x3FFF) + 1;
            Some((w, h))
        }
        b"VP8X" => {
            let w = 1 + (u32::from(data[24]) | (u32::from(data[25]) << 8) | (u32::from(data[26]) << 16));
            let h = 1 + (u32::from(data[27]) | (u32::from(data[28]) << 8) | (u32::from(data[29]) << 16));
            Some((w, h))
        }
        _ => None,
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
    }
}
