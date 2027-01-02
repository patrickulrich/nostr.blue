//! Minimal lazy Web Worker QR decoder (`rqrr`) used only on browsers without
//! native `BarcodeDetector` support (e.g. Firefox, desktop Safari).

use wasm_bindgen::prelude::*;

/// Decode the first valid QR code payload from a grayscale luminance buffer
/// (`width * height` bytes, row-major). Returns `None` if no QR code is found.
#[wasm_bindgen]
pub fn decode_qr_luma(width: u32, height: u32, luma: &[u8]) -> Option<String> {
    let w = width as usize;
    let h = height as usize;
    let expected = w.checked_mul(h)?;
    if w == 0 || h == 0 || luma.len() < expected {
        return None;
    }
    let mut prepared = rqrr::PreparedImage::prepare_from_greyscale(w, h, |x, y| luma[y * w + x]);
    for grid in &prepared.detect_grids() {
        if let Ok((_meta, content)) = grid.decode() {
            let trimmed = content.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}
