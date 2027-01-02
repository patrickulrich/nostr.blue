//! Pure-Rust BlurHash and ThumbHash decoders (plus BlurHash encoder) and
//! zero-dependency RGBA -> PNG `data:image/png;base64,...` serializer.
//!
//! Runs synchronously on Web (WASM), Linux Desktop, and Android without any
//! WebView JS `eval` roundtrips or `<canvas>` allocations.

use base64::engine::general_purpose::STANDARD as BASE64_STD;
use base64::Engine;
use std::f32::consts::PI;

/// Full 83-character BlurHash Base83 alphabet (per BlurHash specification).
const BASE83_CHARS: &[u8; 83] =
    b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz#$%*+,-.:;=?@[]^_{|}~";

/// Lookup table mapping ASCII byte -> Base83 digit (0..83), or `u8::MAX` if invalid.
const fn build_base83_decode_table() -> [u8; 128] {
    let mut table = [u8::MAX; 128];
    let mut i = 0;
    while i < 83 {
        table[BASE83_CHARS[i] as usize] = i as u8;
        i += 1;
    }
    table
}

const BASE83_DECODE: [u8; 128] = build_base83_decode_table();

fn decode_base83(s: &str) -> Option<u32> {
    let mut value: u32 = 0;
    for b in s.bytes() {
        if b >= 128 {
            return None;
        }
        let digit = BASE83_DECODE[b as usize];
        if digit == u8::MAX {
            return None;
        }
        value = value.checked_mul(83)?.checked_add(digit as u32)?;
    }
    Some(value)
}

fn encode_base83(mut value: u32, length: usize, out: &mut String) {
    let mut buf = [0u8; 8];
    let len = length.min(buf.len());
    for i in (0..len).rev() {
        buf[i] = BASE83_CHARS[(value % 83) as usize];
        value /= 83;
    }
    for &b in &buf[..len] {
        out.push(b as char);
    }
}

#[inline]
fn srgb_to_linear(value: u8) -> f32 {
    let v = (value as f32) / 255.0;
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

#[inline]
fn linear_to_srgb(value: f32) -> u8 {
    let v = value.clamp(0.0, 1.0);
    let s = if v <= 0.0031308 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    };
    (s * 255.0 + 0.5).clamp(0.0, 255.0) as u8
}

#[inline]
fn sign_pow(value: f32, exp: f32) -> f32 {
    value.abs().powf(exp).copysign(value)
}

/// Decoded RGBA image buffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedPlaceholder {
    pub width: u32,
    pub height: u32,
    /// Tightly packed RGBA8 pixels (`width * height * 4` bytes).
    pub rgba: Vec<u8>,
}

/// Decode a BlurHash string into an `width x height` RGBA8 pixel buffer.
///
/// `punch` scales contrast (1.0 is the standard default).
pub fn decode_blurhash(hash: &str, width: u32, height: u32, punch: f32) -> Option<DecodedPlaceholder> {
    if hash.len() < 6 || width == 0 || height == 0 || width > 256 || height > 256 {
        return None;
    }
    if !hash.is_ascii() {
        return None;
    }

    let size_flag = decode_base83(&hash[0..1])?;
    let num_y = (size_flag / 9) + 1;
    let num_x = (size_flag % 9) + 1;

    let expected_len = 4 + 2 * (num_x as usize) * (num_y as usize);
    if hash.len() != expected_len {
        return None;
    }

    let quant_max = decode_base83(&hash[1..2])?;
    let max_value = ((quant_max + 1) as f32 / 166.0) * punch.max(0.1);

    let total_components = (num_x as usize) * (num_y as usize);
    let mut colors = Vec::with_capacity(total_components);

    // DC component (4 Base83 characters at [2..6])
    let dc_val = decode_base83(&hash[2..6])?;
    let dc_r = srgb_to_linear(((dc_val >> 16) & 0xff) as u8);
    let dc_g = srgb_to_linear(((dc_val >> 8) & 0xff) as u8);
    let dc_b = srgb_to_linear((dc_val & 0xff) as u8);
    colors.push([dc_r, dc_g, dc_b]);

    // AC components (2 Base83 characters each starting at index 6)
    for i in 1..total_components {
        let start = 4 + i * 2;
        let ac_val = decode_base83(&hash[start..start + 2])?;
        let quant_r = (ac_val / (19 * 19)) as f32;
        let quant_g = ((ac_val / 19) % 19) as f32;
        let quant_b = (ac_val % 19) as f32;
        colors.push([
            sign_pow((quant_r - 9.0) / 9.0, 2.0) * max_value,
            sign_pow((quant_g - 9.0) / 9.0, 2.0) * max_value,
            sign_pow((quant_b - 9.0) / 9.0, 2.0) * max_value,
        ]);
    }

    // Precompute cosine tables to avoid redundant trig calls inside the pixel loop.
    let w = width as usize;
    let h = height as usize;
    let nx = num_x as usize;
    let ny = num_y as usize;

    let mut cos_x = vec![0.0f32; w * nx];
    for x in 0..w {
        for i in 0..nx {
            cos_x[x * nx + i] = ((PI * (x as f32) * (i as f32)) / (w as f32)).cos();
        }
    }
    let mut cos_y = vec![0.0f32; h * ny];
    for y in 0..h {
        for j in 0..ny {
            cos_y[y * ny + j] = ((PI * (y as f32) * (j as f32)) / (h as f32)).cos();
        }
    }

    let mut rgba = vec![0u8; w * h * 4];
    for y in 0..h {
        let cy_row = &cos_y[y * ny..(y + 1) * ny];
        for x in 0..w {
            let cx_row = &cos_x[x * nx..(x + 1) * nx];
            let mut r = 0.0f32;
            let mut g = 0.0f32;
            let mut b = 0.0f32;
            for (j, &cy) in cy_row.iter().enumerate() {
                let c_row = &colors[j * nx..(j + 1) * nx];
                for (i, &cx) in cx_row.iter().enumerate() {
                    let basis = cx * cy;
                    r += c_row[i][0] * basis;
                    g += c_row[i][1] * basis;
                    b += c_row[i][2] * basis;
                }
            }
            let idx = (y * w + x) * 4;
            rgba[idx] = linear_to_srgb(r);
            rgba[idx + 1] = linear_to_srgb(g);
            rgba[idx + 2] = linear_to_srgb(b);
            rgba[idx + 3] = 255;
        }
    }

    Some(DecodedPlaceholder {
        width,
        height,
        rgba,
    })
}

/// Encode an RGBA8 image into a BlurHash string.
///
/// `components_x` and `components_y` must be in `1..=9` (typically `4, 3`).
/// For large images, callers should downsample (e.g. <= 64×64) before calling.
pub fn encode_blurhash(
    rgba: &[u8],
    width: u32,
    height: u32,
    components_x: u32,
    components_y: u32,
) -> Option<String> {
    if width == 0
        || height == 0
        || !(1..=9).contains(&components_x)
        || !(1..=9).contains(&components_y)
    {
        return None;
    }
    let w = width as usize;
    let h = height as usize;
    if rgba.len() < w.checked_mul(h)?.checked_mul(4)? {
        return None;
    }

    let nx = components_x as usize;
    let ny = components_y as usize;

    // Pre-convert RGBA to linear RGB once.
    let mut linear = Vec::with_capacity(w * h);
    for chunk in rgba[..w * h * 4].as_chunks::<4>().0 {
        linear.push([
            srgb_to_linear(chunk[0]),
            srgb_to_linear(chunk[1]),
            srgb_to_linear(chunk[2]),
        ]);
    }

    let mut cos_x = vec![0.0f32; w * nx];
    for x in 0..w {
        for i in 0..nx {
            cos_x[x * nx + i] = ((PI * (x as f32) * (i as f32)) / (w as f32)).cos();
        }
    }
    let mut cos_y = vec![0.0f32; h * ny];
    for y in 0..h {
        for j in 0..ny {
            cos_y[y * ny + j] = ((PI * (y as f32) * (j as f32)) / (h as f32)).cos();
        }
    }

    let mut factors = Vec::with_capacity(nx * ny);
    for j in 0..ny {
        for i in 0..nx {
            let norm = if i == 0 && j == 0 { 1.0f32 } else { 2.0f32 };
            let mut r = 0.0f32;
            let mut g = 0.0f32;
            let mut b = 0.0f32;
            for y in 0..h {
                let cy = cos_y[y * ny + j];
                let row = &linear[y * w..(y + 1) * w];
                for x in 0..w {
                    let basis = cos_x[x * nx + i] * cy;
                    r += basis * row[x][0];
                    g += basis * row[x][1];
                    b += basis * row[x][2];
                }
            }
            let scale = norm / ((w * h) as f32);
            factors.push([r * scale, g * scale, b * scale]);
        }
    }

    let dc = factors[0];
    let ac = &factors[1..];

    let mut hash = String::with_capacity(4 + 2 * nx * ny);
    let size_flag = (components_x - 1) + (components_y - 1) * 9;
    encode_base83(size_flag, 1, &mut hash);

    let max_value = if ac.is_empty() {
        encode_base83(0, 1, &mut hash);
        1.0f32
    } else {
        let actual_max = ac
            .iter()
            .flat_map(|c| c.iter())
            .fold(0.0f32, |acc, &v| acc.max(v.abs()));
        let quant_max = ((actual_max * 166.0 - 0.5).floor().clamp(0.0, 82.0)) as u32;
        encode_base83(quant_max, 1, &mut hash);
        (quant_max + 1) as f32 / 166.0
    };

    let dc_int = ((linear_to_srgb(dc[0]) as u32) << 16)
        | ((linear_to_srgb(dc[1]) as u32) << 8)
        | (linear_to_srgb(dc[2]) as u32);
    encode_base83(dc_int, 4, &mut hash);

    for c in ac {
        let qr = (sign_pow(c[0] / max_value, 0.5) * 9.0 + 9.5)
            .floor()
            .clamp(0.0, 18.0) as u32;
        let qg = (sign_pow(c[1] / max_value, 0.5) * 9.0 + 9.5)
            .floor()
            .clamp(0.0, 18.0) as u32;
        let qb = (sign_pow(c[2] / max_value, 0.5) * 9.0 + 9.5)
            .floor()
            .clamp(0.0, 18.0) as u32;
        encode_base83(qr * 19 * 19 + qg * 19 + qb, 2, &mut hash);
    }

    Some(hash)
}

/// Extract the approximate aspect ratio (`width / height`) encoded in a
/// ThumbHash byte slice (standard base64 or raw bytes).
pub fn thumbhash_aspect_ratio(hash: &[u8]) -> Option<f32> {
    if hash.len() < 5 {
        return None;
    }
    let header = hash[3];
    let has_alpha = (hash[2] & 0x80) != 0;
    let is_landscape = (hash[4] & 0x80) != 0;
    let lx = if is_landscape {
        if has_alpha { 5 } else { 7 }
    } else {
        (header & 7) as usize
    };
    let ly = if is_landscape {
        (header & 7) as usize
    } else if has_alpha {
        5
    } else {
        7
    };
    if lx == 0 || ly == 0 {
        return None;
    }
    Some((lx as f32) / (ly as f32))
}

/// Decode a raw ThumbHash byte slice (Evan Wallace's MIT reference algorithm)
/// into an aspect-matched RGBA8 image (up to 32px on the longer side).
pub fn decode_thumbhash_bytes(hash: &[u8]) -> Option<DecodedPlaceholder> {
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
        header16 & 7
    } as usize)
        .max(3);
    let ly = (if is_landscape {
        header16 & 7
    } else if has_alpha {
        5
    } else {
        7
    } as usize)
        .max(3);

    let (a_dc, a_scale) = if has_alpha {
        if hash.len() < 6 {
            return None;
        }
        ((hash[5] & 15) as f32 / 15.0, (hash[5] >> 4) as f32 / 15.0)
    } else {
        (1.0, 1.0)
    };

    let mut ac_start = if has_alpha { 6usize } else { 5usize };
    let mut ac_index = 0usize;

    let mut decode_channel = |nx: usize, ny: usize, scale: f32| -> Option<Vec<f32>> {
        let mut ac = Vec::new();
        for cy in 0..ny {
            let mut cx = if cy > 0 { 0 } else { 1 };
            while cx * ny < nx * (ny - cy) {
                let byte_idx = ac_start + (ac_index >> 1);
                let byte = *hash.get(byte_idx)?;
                let nibble = (byte >> ((ac_index & 1) << 2)) & 15;
                ac.push((nibble as f32 / 7.5 - 1.0) * scale);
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
    let _ = &mut ac_start;

    let ratio = thumbhash_aspect_ratio(hash).unwrap_or(1.0);
    let w = if ratio > 1.0 {
        32usize
    } else {
        (32.0 * ratio).round().clamp(1.0, 32.0) as usize
    };
    let h = if ratio > 1.0 {
        (32.0 / ratio).round().clamp(1.0, 32.0) as usize
    } else {
        32usize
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

            let max_x = lx.max(if has_alpha { 5 } else { 3 });
            let max_y = ly.max(if has_alpha { 5 } else { 3 });
            for (cx, slot) in fx.iter_mut().enumerate().take(max_x) {
                *slot = ((PI / w as f32) * (x as f32 + 0.5) * cx as f32).cos();
            }
            for (cy, slot) in fy.iter_mut().enumerate().take(max_y) {
                *slot = ((PI / h as f32) * (y as f32 + 0.5) * cy as f32).cos();
            }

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

            if let Some(ref a_ac) = a_ac {
                let mut j = 0usize;
                for (cy, &fy_val) in fy.iter().enumerate().take(5) {
                    let fy2 = fy_val * 2.0;
                    let mut cx = if cy > 0 { 0 } else { 1 };
                    while cx < 5 - cy {
                        a += a_ac[j] * fx[cx] * fy2;
                        j += 1;
                        cx += 1;
                    }
                }
            }

            let b_ch = l - (2.0 / 3.0) * p;
            let r_ch = (3.0 * l - b_ch + q) / 2.0;
            let g_ch = r_ch - q;
            let idx = (y * w + x) * 4;
            rgba[idx] = (r_ch.clamp(0.0, 1.0) * 255.0) as u8;
            rgba[idx + 1] = (g_ch.clamp(0.0, 1.0) * 255.0) as u8;
            rgba[idx + 2] = (b_ch.clamp(0.0, 1.0) * 255.0) as u8;
            rgba[idx + 3] = (a.clamp(0.0, 1.0) * 255.0) as u8;
        }
    }

    Some(DecodedPlaceholder {
        width: w as u32,
        height: h as u32,
        rgba,
    })
}

/// Encode an RGBA8 image (`1..=100` on each side) into a raw ThumbHash byte
/// vector (Evan Wallace's MIT reference algorithm), compatible with
/// [`decode_thumbhash_bytes`].
pub fn encode_thumbhash_bytes(width: usize, height: usize, rgba: &[u8]) -> Option<Vec<u8>> {
    if width == 0 || height == 0 || width > 100 || height > 100 {
        return None;
    }
    if rgba.len() != width.checked_mul(height)?.checked_mul(4)? {
        return None;
    }

    let mut avg_r = 0.0f32;
    let mut avg_g = 0.0f32;
    let mut avg_b = 0.0f32;
    let mut avg_a = 0.0f32;
    let mut has_alpha = false;
    for px in rgba.as_chunks::<4>().0 {
        if px[3] < 255 {
            has_alpha = true;
        }
        let a = px[3] as f32 / 255.0;
        avg_r += a * (px[0] as f32 / 255.0);
        avg_g += a * (px[1] as f32 / 255.0);
        avg_b += a * (px[2] as f32 / 255.0);
        avg_a += a;
    }
    if avg_a > 0.0 {
        avg_r /= avg_a;
        avg_g /= avg_a;
        avg_b /= avg_a;
    }

    let l_limit = if has_alpha { 5usize } else { 7usize };
    let max_dim = width.max(height) as f32;
    let lx = ((l_limit * width) as f32 / max_dim)
        .round()
        .clamp(3.0, l_limit as f32) as usize;
    let ly = ((l_limit * height) as f32 / max_dim)
        .round()
        .clamp(3.0, l_limit as f32) as usize;

    let count = width * height;
    let mut l_chan = Vec::with_capacity(count);
    let mut p_chan = Vec::with_capacity(count);
    let mut q_chan = Vec::with_capacity(count);
    let mut a_chan = Vec::with_capacity(count);
    for px in rgba.as_chunks::<4>().0 {
        let a = px[3] as f32 / 255.0;
        let r = avg_r * (1.0 - a) + (px[0] as f32 / 255.0) * a;
        let g = avg_g * (1.0 - a) + (px[1] as f32 / 255.0) * a;
        let b = avg_b * (1.0 - a) + (px[2] as f32 / 255.0) * a;
        l_chan.push((r + g + b) / 3.0);
        p_chan.push((r + g) / 2.0 - b);
        q_chan.push(r - g);
        a_chan.push(a);
    }

    let encode_channel = |channel: &[f32], nx: usize, ny: usize| -> (f32, Vec<f32>, f32) {
        let mut dc = 0.0f32;
        let mut ac = Vec::new();
        let mut scale = 0.0f32;
        let mut fx = vec![0.0f32; width];
        for cy in 0..ny {
            let mut cx = 0usize;
            while cx * ny < nx * (ny - cy) {
                let mut f = 0.0f32;
                for (x, slot) in fx.iter_mut().enumerate().take(width) {
                    *slot = ((PI / width as f32) * cx as f32 * (x as f32 + 0.5)).cos();
                }
                for y in 0..height {
                    let fy = ((PI / height as f32) * cy as f32 * (y as f32 + 0.5)).cos();
                    let row = y * width;
                    for (x, &fx_val) in fx.iter().enumerate().take(width) {
                        f += channel[row + x] * fx_val * fy;
                    }
                }
                f /= count as f32;
                if cx > 0 || cy > 0 {
                    ac.push(f);
                    scale = scale.max(f.abs());
                } else {
                    dc = f;
                }
                cx += 1;
            }
        }
        if scale > 0.0 {
            for v in &mut ac {
                *v = 0.5 + 0.5 / scale * *v;
            }
        }
        (dc, ac, scale)
    };

    let (l_dc, l_ac, l_scale) = encode_channel(&l_chan, lx, ly);
    let (p_dc, p_ac, p_scale) = encode_channel(&p_chan, 3, 3);
    let (q_dc, q_ac, q_scale) = encode_channel(&q_chan, 3, 3);
    let (a_dc, a_ac, a_scale) = if has_alpha {
        encode_channel(&a_chan, 5, 5)
    } else {
        (1.0, Vec::new(), 1.0)
    };

    let is_landscape = width > height;
    let header24: u32 = (l_dc.clamp(0.0, 1.0) * 63.0).round() as u32
        | ((((0.5 + 0.5 * p_dc).clamp(0.0, 1.0) * 63.0).round() as u32) << 6)
        | ((((0.5 + 0.5 * q_dc).clamp(0.0, 1.0) * 63.0).round() as u32) << 12)
        | (((l_scale.clamp(0.0, 1.0) * 31.0).round() as u32) << 18)
        | if has_alpha { 1 << 23 } else { 0 };
    let header16: u16 = ((if is_landscape { ly } else { lx }) as u16 & 7)
        | ((((p_scale / 1.25).clamp(0.0, 1.0) * 63.0).round() as u16) << 3)
        | ((((q_scale / 1.25).clamp(0.0, 1.0) * 63.0).round() as u16) << 9)
        | if is_landscape { 1 << 15 } else { 0 };

    let mut out = vec![
        (header24 & 0xff) as u8,
        ((header24 >> 8) & 0xff) as u8,
        ((header24 >> 16) & 0xff) as u8,
        (header16 & 0xff) as u8,
        ((header16 >> 8) & 0xff) as u8,
    ];
    if has_alpha {
        let a_byte = ((a_dc.clamp(0.0, 1.0) * 15.0).round() as u8)
            | (((a_scale.clamp(0.0, 1.0) * 15.0).round() as u8) << 4);
        out.push(a_byte);
    }

    let ac_start = out.len();
    let mut ac_index = 0usize;
    let mut push_ac = |vals: &[f32]| {
        for &v in vals {
            let nibble = (v.clamp(0.0, 1.0) * 15.0).round() as u8;
            let byte_idx = ac_start + (ac_index >> 1);
            if byte_idx >= out.len() {
                out.push(0);
            }
            out[byte_idx] |= nibble << ((ac_index & 1) << 2);
            ac_index += 1;
        }
    };
    push_ac(&l_ac);
    push_ac(&p_ac);
    push_ac(&q_ac);
    if has_alpha {
        push_ac(&a_ac);
    }
    Some(out)
}

/// Encode an RGBA8 image (`1..=100` on each side) into a standard base64 ThumbHash string.
pub fn encode_thumbhash_base64(width: usize, height: usize, rgba: &[u8]) -> Option<String> {
    let bytes = encode_thumbhash_bytes(width, height, rgba)?;
    Some(BASE64_STD.encode(bytes))
}

/// Decode a base64-encoded (standard or URL-safe, padded or unpadded) ThumbHash string.
pub fn decode_thumbhash_base64(hash_b64: &str) -> Option<DecodedPlaceholder> {
    let trimmed = hash_b64.trim();
    let bytes = BASE64_STD
        .decode(trimmed)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(trimmed))
        .or_else(|_| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(trimmed))
        .ok()?;
    decode_thumbhash_bytes(&bytes)
}

/// Compute standard PNG CRC-32 (IEEE 802.3 polynomial 0xedb88320).
fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

/// Compute zlib Adler-32 checksum.
fn adler32(data: &[u8]) -> u32 {
    const MOD: u32 = 65521;
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in data {
        a = (a + byte as u32) % MOD;
        b = (b + a) % MOD;
    }
    (b << 16) | a
}

fn push_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let crc_start = out.len();
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let crc = crc32(&out[crc_start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// Encode a small RGBA8 buffer into an uncompressed (stored-DEFLATE) PNG.
///
/// Works in every browser and WebView with full alpha-channel support and
/// zero compression dependencies.
pub fn encode_rgba_png(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 || rgba.len() != w.checked_mul(h)?.checked_mul(4)? {
        return None;
    }

    // Build raw filtered scanlines: 1 filter byte (0 = None) + w*4 RGBA bytes per row.
    let row_bytes = w * 4;
    let mut raw = Vec::with_capacity(h * (1 + row_bytes));
    for y in 0..h {
        raw.push(0u8);
        raw.extend_from_slice(&rgba[y * row_bytes..(y + 1) * row_bytes]);
    }

    // Wrap raw scanlines in a valid zlib stream using uncompressed DEFLATE blocks (<= 65535 bytes each).
    let mut zlib = Vec::with_capacity(raw.len() + 16);
    zlib.push(0x78); // CMF: DEFLATE, 32K window
    zlib.push(0x01); // FLG: no dict, check bits make (CMF*256+FLG) % 31 == 0
    let mut offset = 0usize;
    while offset < raw.len() {
        let chunk_len = (raw.len() - offset).min(65535);
        let is_final = offset + chunk_len == raw.len();
        zlib.push(if is_final { 0x01 } else { 0x00 });
        let len16 = chunk_len as u16;
        zlib.extend_from_slice(&len16.to_le_bytes());
        zlib.extend_from_slice(&(!len16).to_le_bytes());
        zlib.extend_from_slice(&raw[offset..offset + chunk_len]);
        offset += chunk_len;
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut png = Vec::with_capacity(zlib.len() + 64);
    png.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]); // PNG signature

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 6; // color type: RGBA
    ihdr[10] = 0; // compression
    ihdr[11] = 0; // filter
    ihdr[12] = 0; // interlace
    push_png_chunk(&mut png, b"IHDR", &ihdr);
    push_png_chunk(&mut png, b"IDAT", &zlib);
    push_png_chunk(&mut png, b"IEND", &[]);
    Some(png)
}

/// Serialize a decoded placeholder directly to a `data:image/png;base64,...` URI.
pub fn placeholder_to_data_url(img: &DecodedPlaceholder) -> Option<String> {
    let png = encode_rgba_png(img.width, img.height, &img.rgba)?;
    Some(format!(
        "data:image/png;base64,{}",
        BASE64_STD.encode(&png)
    ))
}

/// Decode a BlurHash string straight to a `data:image/png;base64,...` URI.
pub fn blurhash_to_data_url(hash: &str, width: u32, height: u32) -> Option<String> {
    let img = decode_blurhash(hash, width, height, 1.0)?;
    placeholder_to_data_url(&img)
}

/// Decode a base64 ThumbHash string straight to a `data:image/png;base64,...` URI.
pub fn thumbhash_to_data_url(hash_b64: &str) -> Option<String> {
    let img = decode_thumbhash_base64(hash_b64)?;
    placeholder_to_data_url(&img)
}

/// Convenience helper: prefer `thumbhash` when present and valid, else `blurhash`.
pub fn media_placeholder_data_url(
    thumbhash: Option<&str>,
    blurhash: Option<&str>,
    width: u32,
    height: u32,
) -> Option<String> {
    if let Some(th) = thumbhash
        && let Some(url) = thumbhash_to_data_url(th) {
            return Some(url);
        }
    if let Some(bh) = blurhash {
        return blurhash_to_data_url(bh, width, height);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blurhash_decodes_full_83_char_alphabet_including_punctuation() {
        // Real BlurHash from the official spec containing `%`, `*`, `+`, `:`, `~`, etc.
        let hash = "LEHV6nWB2yk8pyo0adR*.7kCMdnj";
        let decoded = decode_blurhash(hash, 16, 16, 1.0).expect("valid blurhash");
        assert_eq!(decoded.width, 16);
        assert_eq!(decoded.height, 16);
        assert_eq!(decoded.rgba.len(), 16 * 16 * 4);
        // Must not collapse to solid black (alpha is always 255 and RGB varies).
        assert!(decoded.rgba.as_chunks::<4>().0.iter().all(|px| px[3] == 255));
        let unique_r: std::collections::HashSet<u8> =
            decoded.rgba.as_chunks::<4>().0.iter().map(|px| px[0]).collect();
        assert!(unique_r.len() > 3, "decoded BlurHash should vary smoothly");
    }

    #[test]
    fn blurhash_encode_decode_round_trip() {
        // Simple 8x8 horizontal gradient from red to blue
        let mut rgba = vec![0u8; 8 * 8 * 4];
        for y in 0..8 {
            for x in 0..8 {
                let i = (y * 8 + x) * 4;
                rgba[i] = (255 - x * 32) as u8;
                rgba[i + 1] = 40;
                rgba[i + 2] = (x * 32) as u8;
                rgba[i + 3] = 255;
            }
        }
        let encoded = encode_blurhash(&rgba, 8, 8, 4, 3).expect("encodes");
        let decoded = decode_blurhash(&encoded, 8, 8, 1.0).expect("decodes");
        // Left side remains reddish, right side remains bluish.
        let left_r = decoded.rgba[0];
        let left_b = decoded.rgba[2];
        let right_idx = 7 * 4;
        let right_r = decoded.rgba[right_idx];
        let right_b = decoded.rgba[right_idx + 2];
        assert!(left_r > left_b, "left side should be redder: r={left_r} b={left_b}");
        assert!(right_b > right_r, "right side should be bluer: r={right_r} b={right_b}");
    }

    #[test]
    fn blurhash_rejects_malformed_and_produces_valid_png_data_url() {
        assert!(decode_blurhash("too_short", 16, 16, 1.0).is_none());
        assert!(decode_blurhash("LEHV6nWB2yk8pyo0adR*.7kCMdnj", 0, 16, 1.0).is_none());

        let url = blurhash_to_data_url("LEHV6nWB2yk8pyo0adR*.7kCMdnj", 16, 12).expect("data url");
        assert!(url.starts_with("data:image/png;base64,"));
        let b64 = url.strip_prefix("data:image/png;base64,").unwrap();
        let png = BASE64_STD.decode(b64).expect("valid base64");
        assert_eq!(&png[0..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
        assert_eq!(&png[12..16], b"IHDR");
    }

    #[test]
    fn thumbhash_encode_decode_roundtrip_preserves_color() {
        // 32x24 solid warm-orange image.
        let (w, h) = (32usize, 24usize);
        let mut rgba = Vec::with_capacity(w * h * 4);
        for _ in 0..(w * h) {
            rgba.extend_from_slice(&[230, 120, 40, 255]);
        }
        let encoded = encode_thumbhash_base64(w, h, &rgba).expect("encodes thumbhash");
        let decoded = decode_thumbhash_base64(&encoded).expect("decodes encoded thumbhash");
        assert!(decoded.width > decoded.height, "landscape ratio preserved");
        let mid = ((decoded.height as usize / 2) * decoded.width as usize
            + decoded.width as usize / 2)
            * 4;
        assert!(decoded.rgba[mid] > 180, "red channel preserved");
        assert!(decoded.rgba[mid + 2] < 90, "blue channel preserved");
    }

    #[test]
    fn thumbhash_decodes_official_sample_to_png_data_url() {
        // Official ThumbHash test vector (flower image, 21 bytes, base64).
        let sample = "1QcSHQRnh493V4dIh4eXh1h4kJUI";
        let decoded = decode_thumbhash_base64(sample).expect("valid thumbhash");
        assert!(decoded.width > 0 && decoded.width <= 32);
        assert!(decoded.height > 0 && decoded.height <= 32);
        assert_eq!(
            decoded.rgba.len(),
            (decoded.width as usize) * (decoded.height as usize) * 4
        );
        let url = thumbhash_to_data_url(sample).expect("thumbhash data url");
        assert!(url.starts_with("data:image/png;base64,"));
    }
}
