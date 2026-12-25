//! Pure-Rust deterministic SVG identicons and geometric cover-art placeholders.
//!
//! Replaces all external third-party avatar/art API calls (such as DiceBear)
//! so user pubkeys and content seeds are never leaked over the network.

use base64::engine::general_purpose::STANDARD as BASE64_STD;
use base64::Engine;
use sha2::{Digest, Sha256};

/// Generate a deterministic 5×5 vertically-symmetric geometric SVG identicon
/// as a `data:image/svg+xml;base64,...` URI from any seed (e.g., hex pubkey).
pub fn identicon_data_url(seed: &str) -> String {
    let svg = identicon_svg(seed);
    format!("data:image/svg+xml;base64,{}", BASE64_STD.encode(svg.as_bytes()))
}

/// Generate a deterministic layered geometric shapes SVG placeholder
/// (for album/podcast/radio cover art) as a `data:image/svg+xml;base64,...` URI.
pub fn shapes_data_url(seed: &str) -> String {
    let svg = shapes_svg(seed);
    format!("data:image/svg+xml;base64,{}", BASE64_STD.encode(svg.as_bytes()))
}

/// Deterministic 5×5 symmetric SVG identicon markup.
pub fn identicon_svg(seed: &str) -> String {
    let hash = Sha256::digest(seed.as_bytes());
    let hue = ((u16::from(hash[0]) << 8 | u16::from(hash[1])) % 360) as u32;
    let sat = 55 + (u32::from(hash[2]) % 25); // 55..79%
    let fg_light = 42 + (u32::from(hash[3]) % 16); // 42..57%
    let bg_hue = (hue + 20) % 360;

    let mut rects = String::with_capacity(512);
    // 5 rows × 3 unique columns (mirrored horizontally across columns 0..5).
    for row in 0..5usize {
        for col in 0..3usize {
            let bit_idx = row * 3 + col;
            let byte = hash[4 + (bit_idx / 8)];
            let active = (byte >> (bit_idx % 8)) & 1 == 1;
            if active {
                let y = 1 + row;
                let x_left = 1 + col;
                rects.push_str(&format!(
                    r#"<rect x="{x_left}" y="{y}" width="1" height="1" rx="0.15"/>"#
                ));
                let mirror = 4 - col;
                if mirror != col {
                    let x_right = 1 + mirror;
                    rects.push_str(&format!(
                        r#"<rect x="{x_right}" y="{y}" width="1" height="1" rx="0.15"/>"#
                    ));
                }
            }
        }
    }

    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 7 7" shape-rendering="geometricPrecision"><rect width="7" height="7" fill="hsl({bg_hue},28%,92%)"/><g fill="hsl({hue},{sat}%,{fg_light}%)">{rects}</g></svg>"#
    )
}

/// Deterministic abstract geometric cover-art SVG markup.
pub fn shapes_svg(seed: &str) -> String {
    let hash = Sha256::digest(seed.as_bytes());
    let h1 = ((u16::from(hash[0]) << 8 | u16::from(hash[1])) % 360) as u32;
    let h2 = (h1 + 55 + (u32::from(hash[2]) % 70)) % 360;
    let h3 = (h1 + 170 + (u32::from(hash[3]) % 70)) % 360;

    let cx1 = 20 + (u32::from(hash[4]) % 60);
    let cy1 = 20 + (u32::from(hash[5]) % 60);
    let r1 = 22 + (u32::from(hash[6]) % 24);

    let cx2 = 15 + (u32::from(hash[7]) % 70);
    let cy2 = 15 + (u32::from(hash[8]) % 70);
    let r2 = 16 + (u32::from(hash[9]) % 22);

    let rx = 12 + (u32::from(hash[10]) % 45);
    let ry = 12 + (u32::from(hash[11]) % 45);
    let rw = 24 + (u32::from(hash[12]) % 32);
    let rot = u32::from(hash[13]) % 90;

    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100"><defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1"><stop offset="0%" stop-color="hsl({h1},62%,38%)"/><stop offset="100%" stop-color="hsl({h2},58%,24%)"/></linearGradient></defs><rect width="100" height="100" fill="url(#g)"/><circle cx="{cx1}" cy="{cy1}" r="{r1}" fill="hsl({h2},72%,62%)" fill-opacity="0.55"/><rect x="{rx}" y="{ry}" width="{rw}" height="{rw}" rx="8" transform="rotate({rot} 50 50)" fill="hsl({h3},74%,64%)" fill-opacity="0.45"/><circle cx="{cx2}" cy="{cy2}" r="{r2}" fill="hsl({h1},80%,76%)" fill-opacity="0.38"/></svg>"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identicon_is_deterministic_valid_svg_data_url() {
        let a = identicon_data_url("npub1testseed");
        let b = identicon_data_url("npub1testseed");
        let c = identicon_data_url("npub1otherseed");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert!(a.starts_with("data:image/svg+xml;base64,"));
        let decoded = BASE64_STD
            .decode(a.strip_prefix("data:image/svg+xml;base64,").unwrap())
            .unwrap();
        let text = String::from_utf8(decoded).unwrap();
        assert!(text.starts_with("<svg ") && text.ends_with("</svg>"));
    }

    #[test]
    fn shapes_cover_art_is_deterministic_valid_svg_data_url() {
        let a = shapes_data_url("music-track-1");
        let b = shapes_data_url("music-track-1");
        let c = shapes_data_url("music-track-2");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert!(a.starts_with("data:image/svg+xml;base64,"));
    }
}
