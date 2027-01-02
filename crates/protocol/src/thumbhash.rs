//! Pure-Rust zero-dependency ThumbHash decoder & tiny PNG data-URI encoder.
//!
//! Decodes compact MIP-04 `imeta` `thumbhash` base64 tokens directly into an
//! RGBA preview (`<= 32x32` pixels) and wraps it in a standards-compliant
//! uncompressed-DEFLATE PNG (`data:image/png;base64,...`) so encrypted images
//! render aspect-ratio-preserving blurred color previews on Web WASM, Desktop,
//! and Android without pulling the `image` crate into `main.wasm`.

use std::f32::consts::PI;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};

/// Decoded ThumbHash image with aspect ratio and tiny PNG data URI.
#[derive(Clone, Debug, PartialEq)]
pub struct DecodedThumbHash {
    pub width: u32,
    pub height: u32,
    pub aspect_ratio: f32,
    pub data_url: String,
}

/// Decode a base64-encoded ThumbHash (standard padded or unpadded) into raw
/// bytes, returning `None` if malformed or shorter than the 5-byte header.
pub fn decode_thumbhash_base64(raw: &str) -> Option<Vec<u8>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 160 {
        return None;
    }
    let bytes = STANDARD
        .decode(trimmed.as_bytes())
        .or_else(|_| STANDARD_NO_PAD.decode(trimmed.trim_end_matches('=').as_bytes()))
        .ok()?;
    if bytes.len() < 5 || bytes.len() > 100 {
        return None;
    }
    Some(bytes)
}

/// Compute the approximate aspect ratio (`width / height`) encoded in `hash`.
pub fn thumbhash_to_approximate_aspect_ratio(hash: &[u8]) -> Option<f32> {
    if hash.len() < 5 {
        return None;
    }
    let header = hash[3];
    let has_alpha = (hash[2] & 0x80) != 0;
    let is_landscape = (hash[4] & 0x80) != 0;
    let lx = if is_landscape {
        if has_alpha { 5 } else { 7 }
    } else {
        header & 7
    };
    let ly = if is_landscape {
        header & 7
    } else if has_alpha {
        5
    } else {
        7
    };
    if lx == 0 || ly == 0 {
        return None;
    }
    Some(lx as f32 / ly as f32)
}

/// Decode raw ThumbHash bytes into `(width, height, rgba_bytes)` using Evan
/// Wallace's exact reference DCT reconstruction (max dimension 32 px).
pub fn thumbhash_to_rgba(hash: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if hash.len() < 5 {
        return None;
    }
    let header24 = (hash[0] as u32) | ((hash[1] as u32) << 8) | ((hash[2] as u32) << 16);
    let header16 = (hash[3] as u16) | ((hash[4] as u16) << 8);

    let l_dc = (header24 & 63) as f32 / 63.0;
    let p_dc = ((header24 >> 6) & 63) as f32 / 31.5 - 1.0;
    let q_dc = ((header24 >> 12) & 63) as f32 / 31.5 - 1.0;
    let l_scale = ((header24 >> 18) & 31) as f32 / 31.0;
    let has_alpha = (header24 >> 23) != 0;

    let p_scale = ((header16 >> 3) & 63) as f32 / 63.0;
    let q_scale = ((header16 >> 9) & 63) as f32 / 63.0;
    let is_landscape = (header16 >> 15) != 0;

    let lx = (if is_landscape {
        if has_alpha { 5 } else { 7 }
    } else {
        (header16 & 7) as usize
    })
    .max(3);
    let ly = (if is_landscape {
        (header16 & 7) as usize
    } else if has_alpha {
        5
    } else {
        7
    })
    .max(3);

    let (a_dc, a_scale) = if has_alpha {
        if hash.len() < 6 {
            return None;
        }
        ((hash[5] & 15) as f32 / 15.0, (hash[5] >> 4) as f32 / 15.0)
    } else {
        (1.0, 1.0)
    };

    let ac_start = if has_alpha { 6usize } else { 5usize };
    let mut ac_index = 0usize;

    let mut decode_channel = |nx: usize, ny: usize, scale: f32| -> Option<Vec<f32>> {
        let mut ac = Vec::new();
        for cy in 0..ny {
            let mut cx = if cy > 0 { 0 } else { 1 };
            while cx * ny < nx * (ny - cy) {
                let byte_idx = ac_start + (ac_index >> 1);
                if byte_idx >= hash.len() {
                    return None;
                }
                let nibble = ((hash[byte_idx] >> ((ac_index & 1) << 2)) & 15) as f32;
                ac.push((nibble / 7.5 - 1.0) * scale);
                ac_index += 1;
                cx += 1;
            }
        }
        Some(ac)
    };

    let l_ac = decode_channel(lx, ly, l_scale)?;
    let p_ac = decode_channel(3, 3, p_scale * 1.25)?;
    let q_ac = decode_channel(3, 3, q_scale * 1.25)?;
    let a_ac = if has_alpha {
        Some(decode_channel(5, 5, a_scale)?)
    } else {
        None
    };

    let ratio = thumbhash_to_approximate_aspect_ratio(hash)?;
    let (w, h) = if ratio > 1.0 {
        (32usize, (32.0 / ratio).round().clamp(1.0, 32.0) as usize)
    } else {
        ((32.0 * ratio).round().clamp(1.0, 32.0) as usize, 32usize)
    };

    let mut rgba = vec![0u8; w * h * 4];
    let mut fx = [0.0f32; 7];
    let mut fy = [0.0f32; 7];

    for y in 0..h {
        for x in 0..w {
            let mut l = l_dc;
            let mut p = p_dc;
            let mut q = q_dc;
            let mut a = a_dc;

            for (cx, slot) in fx
                .iter_mut()
                .enumerate()
                .take(lx.max(if has_alpha { 5 } else { 3 }))
            {
                *slot = (PI / w as f32 * (x as f32 + 0.5) * cx as f32).cos();
            }
            for (cy, slot) in fy
                .iter_mut()
                .enumerate()
                .take(ly.max(if has_alpha { 5 } else { 3 }))
            {
                *slot = (PI / h as f32 * (y as f32 + 0.5) * cy as f32).cos();
            }

            // Luma
            let mut j = 0usize;
            for (cy, &fy_val) in fy.iter().enumerate().take(ly) {
                let fy2 = fy_val * 2.0;
                let mut cx = if cy > 0 { 0 } else { 1 };
                while cx * ly < lx * (ly - cy) {
                    l += l_ac[j] * fx[cx] * fy2;
                    j += 1;
                    cx += 1;
                }
            }

            // Chroma (p, q)
            let mut j = 0usize;
            for (cy, &fy_val) in fy.iter().enumerate().take(3) {
                let fy2 = fy_val * 2.0;
                let mut cx = if cy > 0 { 0 } else { 1 };
                while cx < 3 - cy {
                    let f = fx[cx] * fy2;
                    p += p_ac[j] * f;
                    q += q_ac[j] * f;
                    j += 1;
                    cx += 1;
                }
            }

            // Alpha
            if let Some(ref a_ac_vals) = a_ac {
                let mut j = 0usize;
                for (cy, &fy_val) in fy.iter().enumerate().take(5) {
                    let fy2 = fy_val * 2.0;
                    let mut cx = if cy > 0 { 0 } else { 1 };
                    while cx < 5 - cy {
                        a += a_ac_vals[j] * fx[cx] * fy2;
                        j += 1;
                        cx += 1;
                    }
                }
            }

            let b = l - 2.0 / 3.0 * p;
            let r = (3.0 * l - b + q) * 0.5;
            let g = r - q;

            let idx = (y * w + x) * 4;
            rgba[idx] = (r.clamp(0.0, 1.0) * 255.0).round() as u8;
            rgba[idx + 1] = (g.clamp(0.0, 1.0) * 255.0).round() as u8;
            rgba[idx + 2] = (b.clamp(0.0, 1.0) * 255.0).round() as u8;
            rgba[idx + 3] = (a.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }

    Some((w as u32, h as u32, rgba))
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65521;
    let mut s1 = 1u32;
    let mut s2 = 0u32;
    for &byte in data {
        s1 = (s1 + byte as u32) % MOD;
        s2 = (s2 + s1) % MOD;
    }
    (s2 << 16) | s1
}

fn push_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], payload: &[u8]) {
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(payload);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// Encode a small RGBA bitmap (`<= 32x32`, i.e. <= 4,128 filtered bytes) as a
/// valid standard PNG using a single uncompressed DEFLATE stored block.
pub fn encode_rgba_to_png(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 || w > 64 || h > 64 || rgba.len() != w * h * 4 {
        return None;
    }
    let row_bytes = w * 4;
    let raw_len = h * (row_bytes + 1);
    if raw_len > u16::MAX as usize {
        return None;
    }

    let mut raw = Vec::with_capacity(raw_len);
    for row in rgba.chunks_exact(row_bytes) {
        raw.push(0u8); // Filter type 0 (None)
        raw.extend_from_slice(row);
    }

    // Zlib header (CMF=0x78, FLG=0x01: deflate 32K, no dict, valid FCHECK)
    // + final stored DEFLATE block (`BFINAL=1, BTYPE=00`) + Adler-32.
    let mut zlib = Vec::with_capacity(2 + 5 + raw.len() + 4);
    zlib.push(0x78);
    zlib.push(0x01);
    zlib.push(0x01);
    let len16 = raw.len() as u16;
    zlib.extend_from_slice(&len16.to_le_bytes());
    zlib.extend_from_slice(&(!len16).to_le_bytes());
    zlib.extend_from_slice(&raw);
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut png = Vec::with_capacity(8 + 25 + zlib.len() + 12 + 12);
    png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth 8
    ihdr[9] = 6; // color type RGBA
    ihdr[10] = 0; // compression deflate
    ihdr[11] = 0; // filter adaptive
    ihdr[12] = 0; // interlace none
    push_png_chunk(&mut png, b"IHDR", &ihdr);
    push_png_chunk(&mut png, b"IDAT", &zlib);
    push_png_chunk(&mut png, b"IEND", &[]);
    Some(png)
}

/// Decode a base64 ThumbHash string into a ready-to-render `data:image/png;base64,...`
/// preview plus its decoded dimensions and aspect ratio.
pub fn decode_thumbhash_data_url(thumbhash_b64: &str) -> Option<DecodedThumbHash> {
    let bytes = decode_thumbhash_base64(thumbhash_b64)?;
    let aspect_ratio = thumbhash_to_approximate_aspect_ratio(&bytes)?;
    let (width, height, rgba) = thumbhash_to_rgba(&bytes)?;
    let png = encode_rgba_to_png(width, height, &rgba)?;
    let b64 = STANDARD.encode(&png);
    Some(DecodedThumbHash {
        width,
        height,
        aspect_ratio,
        data_url: format!("data:image/png;base64,{b64}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_standard_and_unpadded_thumbhash_to_valid_png() {
        // Canonical opaque landscape ThumbHash test vector (25 bytes).
        let sample_padded = "1QcSHQRnh493V4dIh4eXh1h4kJUI";
        let sample_unpadded = sample_padded.trim_end_matches('=');

        let d1 = decode_thumbhash_data_url(sample_padded).expect("decode padded");
        let d2 = decode_thumbhash_data_url(sample_unpadded).expect("decode unpadded");
        assert_eq!(d1, d2);
        assert!(d1.width >= 1 && d1.width <= 32);
        assert!(d1.height >= 1 && d1.height <= 32);
        assert!(d1.aspect_ratio > 0.0);
        let b64_payload = d1
            .data_url
            .strip_prefix("data:image/png;base64,")
            .expect("png data uri prefix");
        let png = STANDARD.decode(b64_payload).expect("valid base64 png");
        assert!(png.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]));
        assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), d1.width);
        assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), d1.height);
    }

    #[test]
    fn rejects_invalid_or_truncated_thumbhash() {
        assert!(decode_thumbhash_data_url("").is_none());
        assert!(decode_thumbhash_data_url("AAAA").is_none());
        assert!(decode_thumbhash_data_url("!!!not-base64!!!").is_none());
    }
}
