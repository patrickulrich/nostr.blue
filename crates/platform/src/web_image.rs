//! Browser-native image decoding, EXIF orientation, resizing, cropping, thumbnail
//! RGBA extraction, and JPEG/PNG encoding on `wasm32` via `createImageBitmap` +
//! `HTMLCanvasElement`.
//!
//! Eliminates the `image` + `zune-jpeg` + `png` crates (~350 KiB raw / ~150 KiB
//! gzip) from the Web WASM bundle while adding native browser support for WebP,
//! AVIF, GIF, and EXIF orientation (`imageOrientation: "from-image"`).

#![cfg(all(feature = "web", target_arch = "wasm32"))]

use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;

/// Decoded RGBA thumbnail plus natural source dimensions.
pub struct PlaceholderRgba {
    pub natural_dim: (u32, u32),
    pub thumb64: (u32, u32, Vec<u8>),
    pub thumb32: (u32, u32, Vec<u8>),
}

/// Result of browser-side resize/EXIF-orient/re-encode for Blossom upload.
pub struct ReencodedWebImage {
    pub bytes: Vec<u8>,
    pub content_type: String,
    pub dim: (u32, u32),
    pub thumb64: (u32, u32, Vec<u8>),
    pub thumb32: (u32, u32, Vec<u8>),
}

fn bytes_to_blob(bytes: &[u8], mime: &str) -> Result<web_sys::Blob, String> {
    let uint8 = js_sys::Uint8Array::from(bytes);
    let parts = js_sys::Array::of1(&uint8.buffer());
    let opts = web_sys::BlobPropertyBag::new();
    if !mime.trim().is_empty() {
        opts.set_type(mime);
    }
    web_sys::Blob::new_with_buffer_source_sequence_and_options(&parts, &opts)
        .map_err(|e| format!("Failed to create image Blob: {e:?}"))
}

async fn create_oriented_bitmap(blob: &web_sys::Blob) -> Result<JsValue, String> {
    let window = web_sys::window().ok_or("no window")?;
    let create_fn: js_sys::Function =
        js_sys::Reflect::get(&window, &JsValue::from_str("createImageBitmap"))
            .map_err(|e| format!("createImageBitmap unavailable: {e:?}"))?
            .dyn_into()
            .map_err(|_| "createImageBitmap is not a function".to_string())?;
    let opts = js_sys::Object::new();
    let _ = js_sys::Reflect::set(
        &opts,
        &JsValue::from_str("imageOrientation"),
        &JsValue::from_str("from-image"),
    );
    let promise_val = create_fn
        .call2(&window, blob, &opts)
        .or_else(|_| create_fn.call1(&window, blob))
        .map_err(|e| format!("createImageBitmap call failed: {e:?}"))?;
    let promise: js_sys::Promise = promise_val
        .dyn_into()
        .map_err(|_| "createImageBitmap did not return a Promise".to_string())?;
    JsFuture::from(promise)
        .await
        .map_err(|e| format!("Failed to decode image in browser: {e:?}"))
}

fn close_bitmap(bitmap: &JsValue) {
    if let Ok(close_val) = js_sys::Reflect::get(bitmap, &JsValue::from_str("close"))
        && let Ok(close_fn) = close_val.dyn_into::<js_sys::Function>()
    {
        let _ = close_fn.call0(bitmap);
    }
}

fn bitmap_dimensions(bitmap: &JsValue) -> Result<(u32, u32), String> {
    let w = js_sys::Reflect::get(bitmap, &JsValue::from_str("width"))
        .ok()
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0) as u32;
    let h = js_sys::Reflect::get(bitmap, &JsValue::from_str("height"))
        .ok()
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0) as u32;
    if w == 0 || h == 0 {
        return Err("Decoded image has zero dimensions".to_string());
    }
    Ok((w, h))
}

fn new_canvas_2d(
    width: u32,
    height: u32,
) -> Result<(web_sys::HtmlCanvasElement, web_sys::CanvasRenderingContext2d), String> {
    let doc = web_sys::window()
        .and_then(|w| w.document())
        .ok_or("no document")?;
    let canvas: web_sys::HtmlCanvasElement = doc
        .create_element("canvas")
        .map_err(|e| format!("Failed to create canvas: {e:?}"))?
        .dyn_into()
        .map_err(|_| "Canvas cast failed".to_string())?;
    canvas.set_width(width);
    canvas.set_height(height);
    let ctx: web_sys::CanvasRenderingContext2d = canvas
        .get_context("2d")
        .map_err(|e| format!("Failed to acquire 2d context: {e:?}"))?
        .and_then(|c| c.dyn_into().ok())
        .ok_or("Canvas 2d context unavailable")?;
    Ok((canvas, ctx))
}

fn draw_source_scaled(
    ctx: &web_sys::CanvasRenderingContext2d,
    source: &JsValue,
    dw: u32,
    dh: u32,
) -> Result<(), String> {
    let draw_fn: js_sys::Function = js_sys::Reflect::get(ctx, &JsValue::from_str("drawImage"))
        .map_err(|e| format!("drawImage missing: {e:?}"))?
        .dyn_into()
        .map_err(|_| "drawImage is not a function".to_string())?;
    let args = js_sys::Array::new();
    args.push(source);
    args.push(&JsValue::from_f64(0.0));
    args.push(&JsValue::from_f64(0.0));
    args.push(&JsValue::from_f64(dw as f64));
    args.push(&JsValue::from_f64(dh as f64));
    draw_fn
        .apply(ctx, &args)
        .map_err(|e| format!("drawImage failed: {e:?}"))?;
    Ok(())
}

fn fit_within(w: u32, h: u32, max_edge: u32) -> (u32, u32) {
    if w <= max_edge && h <= max_edge {
        return (w.max(1), h.max(1));
    }
    let scale = (max_edge as f64) / (w.max(h) as f64);
    (
        ((w as f64) * scale).round().max(1.0) as u32,
        ((h as f64) * scale).round().max(1.0) as u32,
    )
}

fn render_thumbnail_rgba(source: &JsValue, src_w: u32, src_h: u32, max_edge: u32) -> Result<(u32, u32, Vec<u8>), String> {
    let (tw, th) = fit_within(src_w, src_h, max_edge);
    let (_canvas, ctx) = new_canvas_2d(tw, th)?;
    draw_source_scaled(&ctx, source, tw, th)?;
    let img_data = ctx
        .get_image_data(0.0, 0.0, tw as f64, th as f64)
        .map_err(|e| format!("getImageData failed: {e:?}"))?;
    Ok((tw, th, img_data.data().0))
}

async fn canvas_to_bytes(
    canvas: &web_sys::HtmlCanvasElement,
    mime: &str,
    quality: Option<f64>,
) -> Result<Vec<u8>, String> {
    let promise = js_sys::Promise::new(&mut |resolve, reject| {
        let reject_cb = reject.clone();
        let cb = wasm_bindgen::closure::Closure::once_into_js(move |blob: JsValue| {
            if blob.is_null() || blob.is_undefined() {
                let _ = reject_cb
                    .call1(&JsValue::NULL, &JsValue::from_str("canvas.toBlob returned null"));
            } else {
                let _ = resolve.call1(&JsValue::NULL, &blob);
            }
        });
        let cb_fn: &js_sys::Function = cb.unchecked_ref();
        let res = if let Some(q) = quality {
            canvas.to_blob_with_type_and_encoder_options(cb_fn, mime, &JsValue::from_f64(q))
        } else {
            canvas.to_blob_with_type(cb_fn, mime)
        };
        if let Err(e) = res {
            let _ = reject.call1(&JsValue::NULL, &e);
        }
    });
    let blob_val = JsFuture::from(promise)
        .await
        .map_err(|e| format!("canvas.toBlob failed: {e:?}"))?;
    let blob: web_sys::Blob = blob_val
        .dyn_into()
        .map_err(|_| "toBlob result is not a Blob".to_string())?;
    let buf_val = JsFuture::from(blob.array_buffer())
        .await
        .map_err(|e| format!("Blob.arrayBuffer failed: {e:?}"))?;
    let uint8 = js_sys::Uint8Array::new(&buf_val);
    let mut out = vec![0u8; uint8.length() as usize];
    uint8.copy_to(&mut out);
    Ok(out)
}

/// Extract natural dimensions plus 64px and 32px RGBA buffers for ThumbHash & BlurHash.
pub async fn extract_placeholder_rgba(bytes: &[u8], mime: &str) -> Result<PlaceholderRgba, String> {
    let blob = bytes_to_blob(bytes, mime)?;
    let bitmap = create_oriented_bitmap(&blob).await?;
    let result = (|| {
        let (w, h) = bitmap_dimensions(&bitmap)?;
        let thumb64 = render_thumbnail_rgba(&bitmap, w, h, 64)?;
        let thumb32 = render_thumbnail_rgba(&bitmap, w, h, 32)?;
        Ok(PlaceholderRgba {
            natural_dim: (w, h),
            thumb64,
            thumb32,
        })
    })();
    close_bitmap(&bitmap);
    result
}

/// Resize (capped at `max_edge`), apply EXIF orientation via `createImageBitmap`,
/// and re-encode as PNG (when PNG with alpha or `quality >= 100`) or JPEG.
pub async fn reencode_image_for_upload(
    bytes: &[u8],
    content_type: &str,
    max_edge: u32,
    quality: u8,
) -> Result<ReencodedWebImage, String> {
    let blob = bytes_to_blob(bytes, content_type)?;
    let bitmap = create_oriented_bitmap(&blob).await?;
    let res = async {
        let (w, h) = bitmap_dimensions(&bitmap)?;
        let (tw, th) = if quality < 100 && (w > max_edge || h > max_edge) {
            fit_within(w, h, max_edge)
        } else {
            (w, h)
        };
        let (canvas, ctx) = new_canvas_2d(tw, th)?;
        draw_source_scaled(&ctx, &bitmap, tw, th)?;
        let canvas_val: JsValue = canvas.clone().into();
        let thumb64 = render_thumbnail_rgba(&canvas_val, tw, th, 64)?;
        let thumb32 = render_thumbnail_rgba(&canvas_val, tw, th, 32)?;

        let is_png = content_type.to_ascii_lowercase().contains("png");
        let has_alpha = is_png && thumb64.2.as_chunks::<4>().0.iter().any(|px| px[3] < 255);
        let keep_png = is_png && (has_alpha || quality >= 100);
        let (out_mime, out_bytes) = if keep_png {
            ("image/png".to_string(), canvas_to_bytes(&canvas, "image/png", None).await?)
        } else {
            let eff_q = if quality >= 100 { 95 } else { quality.clamp(1, 100) };
            (
                "image/jpeg".to_string(),
                canvas_to_bytes(&canvas, "image/jpeg", Some(f64::from(eff_q) / 100.0)).await?,
            )
        };
        Ok(ReencodedWebImage {
            bytes: out_bytes,
            content_type: out_mime,
            dim: (tw, th),
            thumb64,
            thumb32,
        })
    }
    .await;
    close_bitmap(&bitmap);
    res
}

/// Apply 90° CW quarter-turns, optional horizontal flip, and aspect-ratio crop on Web Canvas.
pub async fn transform_and_crop_image(
    bytes: &[u8],
    mime_type: &str,
    quarter_turns: u8,
    flip_h: bool,
    aspect_ratio: Option<(u32, u32)>,
    offset_x: f32,
    offset_y: f32,
) -> Result<(Vec<u8>, String, (u32, u32)), String> {
    let blob = bytes_to_blob(bytes, mime_type)?;
    let bitmap = create_oriented_bitmap(&blob).await?;
    let res = async {
        let (src_w, src_h) = bitmap_dimensions(&bitmap)?;
        let turns = quarter_turns % 4;
        let (rot_w, rot_h) = if turns % 2 == 1 {
            (src_h, src_w)
        } else {
            (src_w, src_h)
        };

        // Step 1: render rotated + flipped image onto intermediate canvas.
        let (rot_canvas, rot_ctx) = new_canvas_2d(rot_w, rot_h)?;
        rot_ctx.save();
        rot_ctx
            .translate(f64::from(rot_w) / 2.0, f64::from(rot_h) / 2.0)
            .map_err(|e| format!("canvas translate failed: {e:?}"))?;
        if flip_h {
            rot_ctx
                .scale(-1.0, 1.0)
                .map_err(|e| format!("canvas scale failed: {e:?}"))?;
        }
        if turns > 0 {
            rot_ctx
                .rotate(f64::from(turns) * std::f64::consts::FRAC_PI_2)
                .map_err(|e| format!("canvas rotate failed: {e:?}"))?;
        }
        let draw_fn: js_sys::Function =
            js_sys::Reflect::get(&rot_ctx, &JsValue::from_str("drawImage"))
                .map_err(|e| format!("drawImage missing: {e:?}"))?
                .dyn_into()
                .map_err(|_| "drawImage not callable".to_string())?;
        let args = js_sys::Array::new();
        args.push(&bitmap);
        args.push(&JsValue::from_f64(-(f64::from(src_w) / 2.0)));
        args.push(&JsValue::from_f64(-(f64::from(src_h) / 2.0)));
        args.push(&JsValue::from_f64(f64::from(src_w)));
        args.push(&JsValue::from_f64(f64::from(src_h)));
        draw_fn
            .apply(&rot_ctx, &args)
            .map_err(|e| format!("rotated drawImage failed: {e:?}"))?;
        rot_ctx.restore();

        // Step 2: optional aspect-ratio crop.
        let (final_canvas, final_dims) = if let Some((rw, rh)) = aspect_ratio {
            let target_ratio = f64::from(rw) / f64::from(rh);
            let cur_ratio = f64::from(rot_w) / f64::from(rot_h.max(1));
            let (crop_w, crop_h) = if cur_ratio > target_ratio {
                let cw = ((f64::from(rot_h) * target_ratio).round() as u32).clamp(1, rot_w);
                (cw, rot_h)
            } else {
                let ch = ((f64::from(rot_w) / target_ratio).round() as u32).clamp(1, rot_h);
                (rot_w, ch)
            };
            let max_x = rot_w.saturating_sub(crop_w);
            let max_y = rot_h.saturating_sub(crop_h);
            let sx = (((max_x as f32) * offset_x.clamp(0.0, 1.0)).round() as u32).min(max_x);
            let sy = (((max_y as f32) * offset_y.clamp(0.0, 1.0)).round() as u32).min(max_y);
            let (crop_canvas, crop_ctx) = new_canvas_2d(crop_w, crop_h)?;
            crop_ctx
                .draw_image_with_html_canvas_element_and_sw_and_sh_and_dx_and_dy_and_dw_and_dh(
                    &rot_canvas,
                    f64::from(sx),
                    f64::from(sy),
                    f64::from(crop_w),
                    f64::from(crop_h),
                    0.0,
                    0.0,
                    f64::from(crop_w),
                    f64::from(crop_h),
                )
                .map_err(|e| format!("crop drawImage failed: {e:?}"))?;
            (crop_canvas, (crop_w, crop_h))
        } else {
            (rot_canvas, (rot_w, rot_h))
        };

        let keep_png = mime_type.eq_ignore_ascii_case("image/png");
        let (out_mime, out_bytes) = if keep_png {
            (
                "image/png".to_string(),
                canvas_to_bytes(&final_canvas, "image/png", None).await?,
            )
        } else {
            (
                "image/jpeg".to_string(),
                canvas_to_bytes(&final_canvas, "image/jpeg", Some(0.92)).await?,
            )
        };
        Ok((out_bytes, out_mime, final_dims))
    }
    .await;
    close_bitmap(&bitmap);
    res
}

/// Decode raw image bytes to a grayscale `(width, height, luma)` buffer capped at `max_edge`,
/// plus optionally probe native `BarcodeDetector` for QR codes before any WASM fallback.
pub async fn decode_qr_or_luma(
    bytes: &[u8],
    max_edge: u32,
) -> Result<Result<String, (u32, u32, Vec<u8>)>, String> {
    let blob = bytes_to_blob(bytes, "")?;
    let bitmap = create_oriented_bitmap(&blob).await?;
    let res = async {
        if let Some(decoded) = try_native_barcode_detector(&bitmap).await {
            return Ok(Ok(decoded));
        }
        let (w, h) = bitmap_dimensions(&bitmap)?;
        let (tw, th) = fit_within(w, h, max_edge);
        let (_canvas, ctx) = new_canvas_2d(tw, th)?;
        draw_source_scaled(&ctx, &bitmap, tw, th)?;
        let img_data = ctx
            .get_image_data(0.0, 0.0, tw as f64, th as f64)
            .map_err(|e| format!("getImageData failed: {e:?}"))?;
        let rgba = img_data.data().0;
        let mut luma = Vec::with_capacity((tw * th) as usize);
        for px in rgba.as_chunks::<4>().0 {
            let y = (0.299 * f32::from(px[0])
                + 0.587 * f32::from(px[1])
                + 0.114 * f32::from(px[2])) as u8;
            luma.push(y);
        }
        Ok(Err((tw, th, luma)))
    }
    .await;
    close_bitmap(&bitmap);
    res
}

/// Try decoding a QR code from an `ImageBitmap` or `HtmlCanvasElement` using the
/// browser's native `BarcodeDetector` API (available in Chromium/Edge/Android).
/// Returns `None` when unsupported or no QR code is detected in this source.
pub async fn try_native_barcode_detector(source: &JsValue) -> Option<String> {
    let window = web_sys::window()?;
    let ctor_val = js_sys::Reflect::get(&window, &JsValue::from_str("BarcodeDetector")).ok()?;
    let ctor: js_sys::Function = ctor_val.dyn_into().ok()?;
    let opts = js_sys::Object::new();
    let formats = js_sys::Array::of1(&JsValue::from_str("qr_code"));
    let _ = js_sys::Reflect::set(&opts, &JsValue::from_str("formats"), &formats);
    let detector = js_sys::Reflect::construct(&ctor, &js_sys::Array::of1(&opts)).ok()?;
    let detect_fn: js_sys::Function =
        js_sys::Reflect::get(&detector, &JsValue::from_str("detect"))
            .ok()?
            .dyn_into()
            .ok()?;
    let promise: js_sys::Promise = detect_fn.call1(&detector, source).ok()?.dyn_into().ok()?;
    let results_val = JsFuture::from(promise).await.ok()?;
    let results: js_sys::Array = results_val.dyn_into().ok()?;
    for item in results.iter() {
        if let Some(raw) = js_sys::Reflect::get(&item, &JsValue::from_str("rawValue"))
            .ok()
            .and_then(|v| v.as_string())
        {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}
