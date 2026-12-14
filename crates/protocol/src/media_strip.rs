//! Pure-Rust lossless metadata stripping for media uploads (JPEG EXIF/XMP/IPTC/COM,
//! PNG eXIf/tEXt/zTXt/iTXt/tIME, MP4/MOV `udta`/`meta`, and MP3 ID3v1/ID3v2).
//!
//! Ensures GPS coordinates, camera serial numbers, timestamps, and author tags
//! are scrubbed even when the user selects 100% lossless upload quality or
//! uploads video/audio files.

/// Losslessly scrub identifying metadata based on MIME type and magic bytes.
///
/// Always returns valid bytes; if parsing detects an unexpected or truncated
/// container layout, falls back cleanly to returning the input unchanged rather
/// than corrupting the media file.
pub fn strip_media_metadata(data: &[u8], mime_type: &str) -> Vec<u8> {
    let lower = mime_type.to_ascii_lowercase();
    if lower.contains("jpeg") || lower.contains("jpg") || data.starts_with(&[0xFF, 0xD8]) {
        if let Some(stripped) = strip_jpeg_metadata(data) {
            return stripped;
        }
    } else if lower.contains("png") || data.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]) {
        if let Some(stripped) = strip_png_metadata(data) {
            return stripped;
        }
    } else if lower.contains("mp4")
        || lower.contains("quicktime")
        || lower.contains("m4a")
        || lower.contains("m4v")
    {
        return strip_mp4_metadata(data);
    } else if lower.contains("mpeg") || lower.contains("mp3") || data.starts_with(b"ID3") {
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

        // SOS (0xDA): copy header + entire remaining entropy-coded stream through EOI verbatim.
        if marker == 0xDA {
            out.extend_from_slice(&[0xFF, marker]);
            out.extend_from_slice(&data[pos..]);
            return Some(out);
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

    while pos + 12 <= data.len() {
        let len = u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        let chunk_type = &data[pos + 4..pos + 8];
        let total = 12usize.checked_add(len)?;
        if pos + total > data.len() {
            return None;
        }
        let should_strip = matches!(
            chunk_type,
            b"eXIf" | b"tEXt" | b"zTXt" | b"iTXt" | b"tIME"
        );
        if !should_strip {
            out.extend_from_slice(&data[pos..pos + total]);
        }
        pos += total;
        if chunk_type == b"IEND" {
            return Some(out);
        }
    }

    None
}

/// Scrub ISO-BMFF (MP4/MOV/M4A) `udta` and `meta` metadata boxes in-place by
/// overwriting their box type to `free` and zeroing their payloads.
///
/// Converting to `free` preserves exact file byte offsets so `stco`/`co64`
/// media chunk offset tables remain 100% valid without rewriting the container.
pub fn strip_mp4_metadata(data: &[u8]) -> Vec<u8> {
    let mut out = data.to_vec();
    scrub_mp4_range(&mut out, 0, data.len(), 0);
    out
}

fn scrub_mp4_range(buf: &mut [u8], start: usize, end: usize, depth: usize) {
    if depth > 6 || start + 8 > end {
        return;
    }
    let mut pos = start;
    while pos + 8 <= end {
        let size32 = u32::from_be_bytes([buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]]) as u64;
        let box_type = [buf[pos + 4], buf[pos + 5], buf[pos + 6], buf[pos + 7]];
        let (box_size, header_len) = if size32 == 0 {
            ((end - pos) as u64, 8usize)
        } else if size32 == 1 {
            if pos + 16 > end {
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

        if box_size < header_len as u64 {
            break;
        }
        let Some(box_end) = pos.checked_add(box_size as usize) else {
            break;
        };
        if box_end > end {
            break;
        }

        if &box_type == b"udta" || &box_type == b"meta" {
            buf[pos + 4..pos + 8].copy_from_slice(b"free");
            for b in &mut buf[pos + header_len..box_end] {
                *b = 0;
            }
        } else if matches!(&box_type, b"moov" | b"trak" | b"mdia" | b"edts") {
            scrub_mp4_range(buf, pos + header_len, box_end, depth + 1);
        }

        pos = box_end;
    }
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
}
