//! Pre-upload photo crop, rotate (90° CW), and horizontal flip modal built on
//! `image` (native) or browser Canvas (`wasm32`) and `crates/ui::Modal`.
//!
//! Supports interactive corner drag handles (`nw`, `ne`, `sw`, `se`) and
//! interior drag-move via Dioxus `PointerEvent` (`touch-none`), rule-of-thirds
//! grid overlay, aspect-ratio presets, keyboard nudging/resizing, and slider
//! fallbacks for accessibility.

#[cfg(not(target_arch = "wasm32"))]
use std::io::Cursor;
use std::sync::atomic::{AtomicU64, Ordering};

use dioxus::prelude::*;
#[cfg(not(target_arch = "wasm32"))]
use image::GenericImageView;
use nostrblue_ui::{Modal, ModalBody, ModalFooter, ModalSize};

use crate::components::icons::{ArrowsExchangeIcon, CheckIcon, RotateCwIcon, SpinnerIcon};

/// Minimum normalized width or height of the interactive crop box (12%).
const MIN_CROP_SIZE: f32 = 0.12;

static NEXT_CROP_STAGE_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CropPreset {
    #[default]
    Original,
    Square,
    Portrait4x5,
    Portrait,
    Landscape16x9,
    Banner,
}

impl CropPreset {
    const ALL: [Self; 6] = [
        Self::Original,
        Self::Square,
        Self::Portrait4x5,
        Self::Portrait,
        Self::Landscape16x9,
        Self::Banner,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Original => "Original",
            Self::Square => "1:1",
            Self::Portrait4x5 => "4:5",
            Self::Portrait => "9:16",
            Self::Landscape16x9 => "16:9",
            Self::Banner => "3:1",
        }
    }

    fn ratio(self) -> Option<(u32, u32)> {
        match self {
            Self::Original => None,
            Self::Square => Some((1, 1)),
            Self::Portrait4x5 => Some((4, 5)),
            Self::Portrait => Some((9, 16)),
            Self::Landscape16x9 => Some((16, 9)),
            Self::Banner => Some((3, 1)),
        }
    }
}

/// Whether `mime` is a still raster image format supported by [`PhotoCropModal`]
/// on the active platform (excludes animated GIFs and vector SVGs so animations
/// and vector artwork are never destructively flattened).
pub fn is_croppable_image_mime(mime: &str) -> bool {
    let lower = mime.trim().to_ascii_lowercase();
    #[cfg(target_arch = "wasm32")]
    {
        matches!(
            lower.as_str(),
            "image/jpeg" | "image/jpg" | "image/png" | "image/webp"
        )
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        matches!(lower.as_str(), "image/jpeg" | "image/jpg" | "image/png")
    }
}

/// Normalized crop rectangle in `0.0..=1.0` coordinates relative to the
/// rotated and flipped image.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CropRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Default for CropRect {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            w: 1.0,
            h: 1.0,
        }
    }
}

impl CropRect {
    pub fn is_full(self) -> bool {
        self.x <= 0.001 && self.y <= 0.001 && self.w >= 0.999 && self.h >= 0.999
    }

    pub fn clamped(self) -> Self {
        let w = self.w.clamp(MIN_CROP_SIZE, 1.0);
        let h = self.h.clamp(MIN_CROP_SIZE, 1.0);
        let x = self.x.clamp(0.0, (1.0 - w).max(0.0));
        let y = self.y.clamp(0.0, (1.0 - h).max(0.0));
        Self { x, y, w, h }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CropDragMode {
    Move,
    Nw,
    Ne,
    Sw,
    Se,
}

#[derive(Clone, Copy, Debug)]
struct CropDragState {
    mode: CropDragMode,
    start_client_x: f64,
    start_client_y: f64,
    start_rect: CropRect,
    stage_w: f64,
    stage_h: f64,
}

fn normalized_aspect_for_preset(preset: CropPreset, img_aspect: f32) -> Option<f32> {
    let (rw, rh) = preset.ratio()?;
    let safe_aspect = if img_aspect.is_finite() && img_aspect > 0.05 {
        img_aspect
    } else {
        1.0
    };
    Some(((rw as f32) / (rh as f32)) / safe_aspect)
}

fn initial_crop_for_preset(preset: CropPreset, img_aspect: f32) -> CropRect {
    let Some(norm_ar) = normalized_aspect_for_preset(preset, img_aspect) else {
        return CropRect::default();
    };
    let (w, h) = if norm_ar <= 1.0 {
        (norm_ar.clamp(MIN_CROP_SIZE, 1.0), 1.0)
    } else {
        (1.0, (1.0 / norm_ar).clamp(MIN_CROP_SIZE, 1.0))
    };
    CropRect {
        x: (1.0 - w) * 0.5,
        y: (1.0 - h) * 0.5,
        w,
        h,
    }
    .clamped()
}

fn update_crop_rect(
    start: CropRect,
    mode: CropDragMode,
    dx: f32,
    dy: f32,
    norm_aspect: Option<f32>,
) -> CropRect {
    if mode == CropDragMode::Move {
        return CropRect {
            x: (start.x + dx).clamp(0.0, (1.0 - start.w).max(0.0)),
            y: (start.y + dy).clamp(0.0, (1.0 - start.h).max(0.0)),
            w: start.w,
            h: start.h,
        };
    }

    let (ax, ay, moving_left, moving_top) = match mode {
        CropDragMode::Nw => (start.x + start.w, start.y + start.h, true, true),
        CropDragMode::Ne => (start.x, start.y + start.h, false, true),
        CropDragMode::Sw => (start.x + start.w, start.y, true, false),
        CropDragMode::Se => (start.x, start.y, false, false),
        CropDragMode::Move => unreachable!(),
    };
    let max_w = if moving_left { ax } else { 1.0 - ax }.max(MIN_CROP_SIZE);
    let max_h = if moving_top { ay } else { 1.0 - ay }.max(MIN_CROP_SIZE);

    let raw_w = if moving_left {
        (start.w - dx).clamp(MIN_CROP_SIZE, max_w)
    } else {
        (start.w + dx).clamp(MIN_CROP_SIZE, max_w)
    };
    let raw_h = if moving_top {
        (start.h - dy).clamp(MIN_CROP_SIZE, max_h)
    } else {
        (start.h + dy).clamp(MIN_CROP_SIZE, max_h)
    };

    let (w, h) = if let Some(ar) = norm_aspect.filter(|v| v.is_finite() && *v > 0.01) {
        let max_h_fit = max_h.min(max_w / ar);
        let min_h_fit = MIN_CROP_SIZE.max(MIN_CROP_SIZE / ar).min(max_h_fit);
        let candidate_h = if dx.abs() >= dy.abs() {
            raw_w / ar
        } else {
            raw_h
        };
        let h = candidate_h.clamp(min_h_fit, max_h_fit);
        let w = (h * ar).clamp(MIN_CROP_SIZE, max_w);
        (w, h)
    } else {
        (raw_w, raw_h)
    };

    let x = if moving_left { ax - w } else { ax };
    let y = if moving_top { ay - h } else { ay };
    CropRect { x, y, w, h }.clamped()
}

fn scale_crop_centered(cur: CropRect, target_scale: f32, norm_aspect: Option<f32>) -> CropRect {
    let scale = target_scale.clamp(MIN_CROP_SIZE, 1.0);
    let cx = cur.x + cur.w * 0.5;
    let cy = cur.y + cur.h * 0.5;
    let (w, h) = if let Some(ar) = norm_aspect.filter(|v| v.is_finite() && *v > 0.01) {
        if ar <= 1.0 {
            let min_h = MIN_CROP_SIZE.max(MIN_CROP_SIZE / ar).min(1.0);
            let h = scale.clamp(min_h, 1.0);
            let w = (h * ar).clamp(MIN_CROP_SIZE, 1.0);
            (w, h)
        } else {
            let min_w = MIN_CROP_SIZE.max(MIN_CROP_SIZE * ar).min(1.0);
            let w = scale.clamp(min_w, 1.0);
            let h = (w / ar).clamp(MIN_CROP_SIZE, 1.0);
            (w, h)
        }
    } else {
        let ratio = if cur.h > 0.001 { cur.w / cur.h } else { 1.0 };
        if ratio >= 1.0 {
            let w = scale;
            let h = (w / ratio).clamp(MIN_CROP_SIZE, 1.0);
            (w, h)
        } else {
            let h = scale;
            let w = (h * ratio).clamp(MIN_CROP_SIZE, 1.0);
            (w, h)
        }
    };
    CropRect {
        x: cx - w * 0.5,
        y: cy - h * 0.5,
        w,
        h,
    }
    .clamped()
}

/// Output produced by [`PhotoCropModal`] / [`apply_image_transform`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CroppedImage {
    pub bytes: Vec<u8>,
    pub mime_type: String,
    pub dim: Option<(u32, u32)>,
}

/// Apply rotation, optional horizontal flip, and normalized [`CropRect`] crop,
/// returning a [`CroppedImage`].
#[cfg(not(target_arch = "wasm32"))]
pub fn apply_image_transform_rect(
    raw_bytes: &[u8],
    mime_type: &str,
    quarter_turns: u8,
    flip_h: bool,
    rect: CropRect,
) -> Result<CroppedImage, String> {
    let mut img =
        image::load_from_memory(raw_bytes).map_err(|e| format!("Failed to decode image: {e}"))?;
    match quarter_turns % 4 {
        1 => img = img.rotate90(),
        2 => img = img.rotate180(),
        3 => img = img.rotate270(),
        _ => {}
    }
    if flip_h {
        img = img.fliph();
    }
    let rect = rect.clamped();
    if !rect.is_full() {
        let (w, h) = img.dimensions();
        let crop_x = (((w as f32) * rect.x).round() as u32).min(w.saturating_sub(1));
        let crop_y = (((h as f32) * rect.y).round() as u32).min(h.saturating_sub(1));
        let max_cw = w.saturating_sub(crop_x).max(1);
        let max_ch = h.saturating_sub(crop_y).max(1);
        let crop_w = (((w as f32) * rect.w).round().max(1.0) as u32).clamp(1, max_cw);
        let crop_h = (((h as f32) * rect.h).round().max(1.0) as u32).clamp(1, max_ch);
        img = img.crop_imm(crop_x, crop_y, crop_w, crop_h);
    }

    let dims = img.dimensions();
    let keep_png = mime_type.eq_ignore_ascii_case("image/png");
    let mut out = Cursor::new(Vec::new());
    if keep_png {
        img.write_to(&mut out, image::ImageFormat::Png)
            .map_err(|e| format!("Failed to encode PNG: {e}"))?;
        Ok(CroppedImage {
            bytes: out.into_inner(),
            mime_type: "image/png".to_string(),
            dim: Some(dims),
        })
    } else {
        let rgb = img.to_rgb8();
        let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 92);
        enc.encode_image(&rgb)
            .map_err(|e| format!("Failed to encode JPEG: {e}"))?;
        Ok(CroppedImage {
            bytes: out.into_inner(),
            mime_type: "image/jpeg".to_string(),
            dim: Some(dims),
        })
    }
}

/// Apply rotation, optional horizontal flip, and aspect-ratio crop at normalized
/// anchor `(offset_x, offset_y)` in `0.0..=1.0`, returning a [`CroppedImage`].
#[cfg(not(target_arch = "wasm32"))]
pub fn apply_image_transform(
    raw_bytes: &[u8],
    mime_type: &str,
    quarter_turns: u8,
    flip_h: bool,
    preset: CropPreset,
    offset_x: f32,
    offset_y: f32,
) -> Result<CroppedImage, String> {
    let mut img =
        image::load_from_memory(raw_bytes).map_err(|e| format!("Failed to decode image: {e}"))?;
    match quarter_turns % 4 {
        1 => img = img.rotate90(),
        2 => img = img.rotate180(),
        3 => img = img.rotate270(),
        _ => {}
    }
    if flip_h {
        img = img.fliph();
    }
    if let Some((rw, rh)) = preset.ratio() {
        let (w, h) = img.dimensions();
        let target_ratio = f64::from(rw) / f64::from(rh);
        let cur_ratio = f64::from(w) / f64::from(h.max(1));
        let (crop_w, crop_h) = if cur_ratio > target_ratio {
            let cw = ((f64::from(h) * target_ratio).round() as u32).clamp(1, w);
            (cw, h)
        } else {
            let ch = ((f64::from(w) / target_ratio).round() as u32).clamp(1, h);
            (w, ch)
        };
        let max_x = w.saturating_sub(crop_w);
        let max_y = h.saturating_sub(crop_h);
        let x = ((max_x as f32) * offset_x.clamp(0.0, 1.0)).round() as u32;
        let y = ((max_y as f32) * offset_y.clamp(0.0, 1.0)).round() as u32;
        img = img.crop_imm(x.min(max_x), y.min(max_y), crop_w, crop_h);
    }

    let dims = img.dimensions();
    let keep_png = mime_type.eq_ignore_ascii_case("image/png");
    let mut out = Cursor::new(Vec::new());
    if keep_png {
        img.write_to(&mut out, image::ImageFormat::Png)
            .map_err(|e| format!("Failed to encode PNG: {e}"))?;
        Ok(CroppedImage {
            bytes: out.into_inner(),
            mime_type: "image/png".to_string(),
            dim: Some(dims),
        })
    } else {
        let rgb = img.to_rgb8();
        let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 92);
        enc.encode_image(&rgb)
            .map_err(|e| format!("Failed to encode JPEG: {e}"))?;
        Ok(CroppedImage {
            bytes: out.into_inner(),
            mime_type: "image/jpeg".to_string(),
            dim: Some(dims),
        })
    }
}

#[cfg(target_arch = "wasm32")]
async fn apply_image_transform_rect_web(
    raw_bytes: &[u8],
    mime_type: &str,
    quarter_turns: u8,
    flip_h: bool,
    rect: CropRect,
) -> Result<CroppedImage, String> {
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::JsFuture;

    let rect = rect.clamped();
    if rect.is_full() {
        let (bytes, out_mime, dims) = crate::platform::web_image::transform_and_crop_image(
            raw_bytes,
            mime_type,
            quarter_turns,
            flip_h,
            None,
            0.5,
            0.5,
        )
        .await?;
        return Ok(CroppedImage {
            bytes,
            mime_type: out_mime,
            dim: Some(dims),
        });
    }

    let parts = js_sys::Array::new();
    parts.push(&js_sys::Uint8Array::from(raw_bytes));
    let blob = web_sys::Blob::new_with_u8_array_sequence(&parts)
        .map_err(|e| format!("Failed to create image Blob: {e:?}"))?;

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
        .call2(&window, &blob, &opts)
        .or_else(|_| create_fn.call1(&window, &blob))
        .map_err(|e| format!("createImageBitmap call failed: {e:?}"))?;
    let promise: js_sys::Promise = promise_val
        .dyn_into()
        .map_err(|_| "createImageBitmap did not return a Promise".to_string())?;
    let bitmap = JsFuture::from(promise)
        .await
        .map_err(|e| format!("Failed to decode image in browser: {e:?}"))?;

    let res = async {
        let src_w = js_sys::Reflect::get(&bitmap, &JsValue::from_str("width"))
            .ok()
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0) as u32;
        let src_h = js_sys::Reflect::get(&bitmap, &JsValue::from_str("height"))
            .ok()
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0) as u32;
        if src_w == 0 || src_h == 0 {
            return Err("Decoded image has zero dimensions".to_string());
        }

        let turns = quarter_turns % 4;
        let (rot_w, rot_h) = if !turns.is_multiple_of(2) {
            (src_h, src_w)
        } else {
            (src_w, src_h)
        };

        let doc = window.document().ok_or("no document")?;
        let new_canvas = |w: u32, h: u32| -> Result<
            (web_sys::HtmlCanvasElement, web_sys::CanvasRenderingContext2d),
            String,
        > {
            let canvas: web_sys::HtmlCanvasElement = doc
                .create_element("canvas")
                .map_err(|e| format!("Failed to create canvas: {e:?}"))?
                .dyn_into()
                .map_err(|_| "Canvas cast failed".to_string())?;
            canvas.set_width(w);
            canvas.set_height(h);
            let ctx: web_sys::CanvasRenderingContext2d = canvas
                .get_context("2d")
                .map_err(|e| format!("Failed to acquire 2d context: {e:?}"))?
                .and_then(|c| c.dyn_into().ok())
                .ok_or("Canvas 2d context unavailable")?;
            Ok((canvas, ctx))
        };

        // Step 1: rotate + flip onto intermediate canvas.
        let (rot_canvas, rot_ctx) = new_canvas(rot_w, rot_h)?;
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

        // Step 2: apply normalized CropRect.
        let sx = (((rot_w as f32) * rect.x).round() as u32).min(rot_w.saturating_sub(1));
        let sy = (((rot_h as f32) * rect.y).round() as u32).min(rot_h.saturating_sub(1));
        let max_cw = rot_w.saturating_sub(sx).max(1);
        let max_ch = rot_h.saturating_sub(sy).max(1);
        let crop_w = (((rot_w as f32) * rect.w).round().max(1.0) as u32).clamp(1, max_cw);
        let crop_h = (((rot_h as f32) * rect.h).round().max(1.0) as u32).clamp(1, max_ch);

        let (crop_canvas, crop_ctx) = new_canvas(crop_w, crop_h)?;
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

        let keep_png = mime_type.eq_ignore_ascii_case("image/png");
        let (out_mime, quality) = if keep_png {
            ("image/png", None)
        } else {
            ("image/jpeg", Some(0.92))
        };

        let blob_promise = js_sys::Promise::new(&mut |resolve, reject| {
            let reject_cb = reject.clone();
            let cb = wasm_bindgen::closure::Closure::once_into_js(move |b: JsValue| {
                if b.is_null() || b.is_undefined() {
                    let _ = reject_cb.call1(
                        &JsValue::NULL,
                        &JsValue::from_str("canvas.toBlob returned null"),
                    );
                } else {
                    let _ = resolve.call1(&JsValue::NULL, &b);
                }
            });
            let cb_fn: &js_sys::Function = cb.unchecked_ref();
            let call_res = if let Some(q) = quality {
                crop_canvas.to_blob_with_type_and_encoder_options(
                    cb_fn,
                    out_mime,
                    &JsValue::from_f64(q),
                )
            } else {
                crop_canvas.to_blob_with_type(cb_fn, out_mime)
            };
            if let Err(e) = call_res {
                let _ = reject.call1(&JsValue::NULL, &e);
            }
        });
        let out_blob_val = JsFuture::from(blob_promise)
            .await
            .map_err(|e| format!("canvas.toBlob failed: {e:?}"))?;
        let out_blob: web_sys::Blob = out_blob_val
            .dyn_into()
            .map_err(|_| "toBlob result is not a Blob".to_string())?;
        let buf_val = JsFuture::from(out_blob.array_buffer())
            .await
            .map_err(|e| format!("Blob.arrayBuffer failed: {e:?}"))?;
        let uint8 = js_sys::Uint8Array::new(&buf_val);
        let mut out_bytes = vec![0u8; uint8.length() as usize];
        uint8.copy_to(&mut out_bytes);

        Ok(CroppedImage {
            bytes: out_bytes,
            mime_type: out_mime.to_string(),
            dim: Some((crop_w, crop_h)),
        })
    }
    .await;

    if let Ok(close_val) = js_sys::Reflect::get(&bitmap, &JsValue::from_str("close"))
        && let Ok(close_fn) = close_val.dyn_into::<js_sys::Function>()
    {
        let _ = close_fn.call0(&bitmap);
    }
    res
}

fn preview_uri_for(bytes: &[u8], mime: &str) -> (String, bool) {
    if let Some(obj) = crate::platform::download::create_object_url(bytes, mime) {
        return (obj, true);
    }
    use base64::engine::general_purpose::STANDARD as BASE64_STD;
    use base64::Engine;
    (
        format!("data:{mime};base64,{}", BASE64_STD.encode(bytes)),
        false,
    )
}

fn start_crop_drag(
    mode: CropDragMode,
    evt: PointerEvent,
    mut drag_state: Signal<Option<CropDragState>>,
    mut stage_size: Signal<(f64, f64)>,
    crop_rect: Signal<CropRect>,
    stage_mounted: Signal<Option<std::rc::Rc<MountedData>>>,
) {
    evt.stop_propagation();
    let coords = evt.client_coordinates();
    let (sw, sh) = *stage_size.peek();
    let start_rect = *crop_rect.peek();
    drag_state.set(Some(CropDragState {
        mode,
        start_client_x: coords.x,
        start_client_y: coords.y,
        start_rect,
        stage_w: sw.max(1.0),
        stage_h: sh.max(1.0),
    }));
    if let Some(mounted) = stage_mounted.peek().clone() {
        spawn(async move {
            if let Ok(r) = mounted.get_client_rect().await
                && r.width() > 0.0
                && r.height() > 0.0
            {
                stage_size.set((r.width(), r.height()));
                let current = *drag_state.peek();
                if let Some(mut st) = current {
                    st.stage_w = r.width();
                    st.stage_h = r.height();
                    drag_state.set(Some(st));
                }
            }
        });
    }
}

#[component]
pub fn PhotoCropModal(
    bytes: Vec<u8>,
    mime_type: String,
    #[props(default)] initial_preset: Option<CropPreset>,
    on_apply: EventHandler<CroppedImage>,
    on_cancel: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    let resolved_initial = initial_preset.unwrap_or_default();
    let mut preset = use_signal(move || resolved_initial);
    let mut quarter_turns = use_signal(|| 0u8);
    let mut flip_h = use_signal(|| false);
    let mut crop_rect = use_signal(move || initial_crop_for_preset(resolved_initial, 4.0 / 3.0));
    let mut initial_preset_applied_for_dim =
        use_signal(move || resolved_initial == CropPreset::Original);
    let mut natural_dim = use_signal(|| Option::<(u32, u32)>::None);
    let mut stage_size = use_signal(|| (320.0f64, 320.0f64));
    let mut stage_mounted: Signal<Option<std::rc::Rc<MountedData>>> = use_signal(|| None);
    let mut drag_state = use_signal(|| Option::<CropDragState>::None);
    let mut applying = use_signal(|| false);
    let mut error_msg = use_signal(|| Option::<String>::None);

    let img_dom_id = use_hook(|| {
        format!(
            "nb-photo-crop-img-{}",
            NEXT_CROP_STAGE_ID.fetch_add(1, Ordering::Relaxed)
        )
    });

    let preview_pair = use_hook(|| preview_uri_for(&bytes, &mime_type));
    let preview_url = preview_pair.0.clone();
    let preview_is_obj = preview_pair.1;
    let preview_to_revoke = preview_url.clone();
    use_drop(move || {
        if preview_is_obj {
            crate::platform::download::revoke_object_url(Some(&preview_to_revoke));
        }
    });

    let turns = *quarter_turns.read();
    let flipped = *flip_h.read();
    let cur_preset = *preset.read();
    let rect = *crop_rect.read();
    let (nat_w, nat_h) = (*natural_dim.read()).unwrap_or((4, 3));
    let (eff_w, eff_h) = if !turns.is_multiple_of(2) {
        (nat_h.max(1), nat_w.max(1))
    } else {
        (nat_w.max(1), nat_h.max(1))
    };
    let effective_aspect = (eff_w as f32) / (eff_h as f32);
    let norm_aspect = normalized_aspect_for_preset(cur_preset, effective_aspect);

    // Re-measure stage box whenever orientation or image dimensions change.
    use_effect(use_reactive(&(turns, nat_w, nat_h), move |_| {
        let mounted_opt = stage_mounted.peek().clone();
        if let Some(mounted) = mounted_opt {
            spawn(async move {
                if let Ok(r) = mounted.get_client_rect().await
                    && r.width() > 0.0
                    && r.height() > 0.0
                {
                    stage_size.set((r.width(), r.height()));
                }
            });
        }
    }));

    let img_transform_style = {
        let deg = (turns as u32) * 90;
        let sx = if flipped { -1 } else { 1 };
        if !turns.is_multiple_of(2) {
            let w_pct = (f64::from(nat_w.max(1)) / f64::from(nat_h.max(1))) * 100.0;
            let h_pct = (f64::from(nat_h.max(1)) / f64::from(nat_w.max(1))) * 100.0;
            format!(
                "width: {w_pct:.3}%; height: {h_pct:.3}%; transform: translate(-50%, -50%) scaleX({sx}) rotate({deg}deg);"
            )
        } else {
            format!(
                "width: 100%; height: 100%; transform: translate(-50%, -50%) scaleX({sx}) rotate({deg}deg);"
            )
        }
    };

    let stage_style = format!(
        "aspect-ratio: {eff_w} / {eff_h}; width: min(100%, calc(48vh * {effective_aspect:.4}));"
    );
    let crop_box_style = format!(
        "left: {:.3}%; top: {:.3}%; width: {:.3}%; height: {:.3}%;",
        rect.x * 100.0,
        rect.y * 100.0,
        rect.w * 100.0,
        rect.h * 100.0,
    );

    let handle_pointer_move = move |evt: PointerEvent| {
        let Some(st) = *drag_state.peek() else {
            return;
        };
        evt.stop_propagation();
        let coords = evt.client_coordinates();
        let dx = ((coords.x - st.start_client_x) / st.stage_w.max(1.0)) as f32;
        let dy = ((coords.y - st.start_client_y) / st.stage_h.max(1.0)) as f32;
        let next = update_crop_rect(st.start_rect, st.mode, dx, dy, norm_aspect);
        initial_preset_applied_for_dim.set(true);
        crop_rect.set(next);
    };

    // Slider mappings (kept in sync with pointer handles for full accessibility).
    let max_x_span = (1.0 - rect.w).max(0.0);
    let max_y_span = (1.0 - rect.h).max(0.0);
    let slider_x_pct = if max_x_span > 0.001 {
        ((rect.x / max_x_span) * 100.0).round().clamp(0.0, 100.0) as u32
    } else {
        50
    };
    let slider_y_pct = if max_y_span > 0.001 {
        ((rect.y / max_y_span) * 100.0).round().clamp(0.0, 100.0) as u32
    } else {
        50
    };
    let slider_scale_pct = (rect.w.max(rect.h) * 100.0)
        .round()
        .clamp((MIN_CROP_SIZE * 100.0).round(), 100.0) as u32;

    let bytes_for_apply = bytes.clone();
    let mime_for_apply = mime_type.clone();
    let handle_apply = move |_| {
        if *applying.peek() {
            return;
        }
        applying.set(true);
        error_msg.set(None);
        let raw = bytes_for_apply.clone();
        let mime = mime_for_apply.clone();
        let qt = *quarter_turns.peek();
        let fh = *flip_h.peek();
        let final_rect = *crop_rect.peek();
        spawn(async move {
            #[cfg(not(target_arch = "wasm32"))]
            let result = tokio::task::spawn_blocking(move || {
                apply_image_transform_rect(&raw, &mime, qt, fh, final_rect)
            })
            .await
            .map_err(|e| format!("Transform worker failed: {e}"))
            .and_then(|r| r);

            #[cfg(target_arch = "wasm32")]
            let result =
                apply_image_transform_rect_web(&raw, &mime, qt, fh, final_rect).await;

            match result {
                Ok(cropped) => {
                    applying.set(false);
                    on_apply.call(cropped);
                }
                Err(e) => {
                    applying.set(false);
                    error_msg.set(Some(e));
                }
            }
        });
    };

    let img_id_for_load = img_dom_id.clone();

    rsx! {
        Modal {
            open,
            on_close: move |_| on_cancel.call(()),
            title: Some("Edit Photo".to_string()),
            size: Some(ModalSize::Lg),
            ModalBody {
                div { class: "space-y-4",
                // Live interactive crop stage (`PointerEvent` + `touch-none`)
                div {
                    class: "w-full rounded-xl bg-black/95 flex items-center justify-center overflow-hidden p-4 min-h-[260px] select-none touch-none",
                    onpointermove: handle_pointer_move,
                    onpointerup: move |_| {
                        if drag_state.peek().is_some() {
                            drag_state.set(None);
                        }
                    },
                    onpointercancel: move |_| {
                        if drag_state.peek().is_some() {
                            drag_state.set(None);
                        }
                    },
                    onpointerleave: move |_| {
                        if drag_state.peek().is_some() {
                            drag_state.set(None);
                        }
                    },
                    div {
                        class: "relative overflow-hidden rounded-lg bg-black touch-none",
                        style: "{stage_style}",
                        onmounted: move |evt| {
                            let data = evt.data();
                            stage_mounted.set(Some(data.clone()));
                            spawn(async move {
                                if let Ok(r) = data.get_client_rect().await
                                    && r.width() > 0.0
                                    && r.height() > 0.0
                                {
                                    stage_size.set((r.width(), r.height()));
                                }
                            });
                        },
                        img {
                            id: "{img_dom_id}",
                            src: "{preview_url}",
                            alt: "Crop preview",
                            draggable: "false",
                            class: "absolute top-1/2 left-1/2 max-w-none max-h-none object-cover pointer-events-none select-none",
                            style: "{img_transform_style}",
                            onload: move |_| {
                                let id_json = serde_json::to_string(&img_id_for_load)
                                    .unwrap_or_else(|_| "\"\"".to_string());
                                let mounted_opt = stage_mounted.peek().clone();
                                spawn(async move {
                                    let js = format!(
                                        "const el = document.getElementById({id_json}); return el ? [el.naturalWidth || 0, el.naturalHeight || 0] : [0, 0];"
                                    );
                                    if let Ok(val) = document::eval(&js).await
                                        && let Some(arr) = val.as_array()
                                        && arr.len() == 2
                                    {
                                        let nw = arr[0].as_u64().unwrap_or(0) as u32;
                                        let nh = arr[1].as_u64().unwrap_or(0) as u32;
                                        if nw > 0 && nh > 0 {
                                            natural_dim.set(Some((nw, nh)));
                                            let needs_initial_fit =
                                                !*initial_preset_applied_for_dim.peek();
                                            if needs_initial_fit {
                                                initial_preset_applied_for_dim.set(true);
                                                let active_p = *preset.peek();
                                                if active_p != CropPreset::Original {
                                                    let cur_turns = *quarter_turns.peek();
                                                    let eff_ar = if !cur_turns.is_multiple_of(2) {
                                                        (nh as f32) / (nw as f32)
                                                    } else {
                                                        (nw as f32) / (nh as f32)
                                                    };
                                                    crop_rect.set(initial_crop_for_preset(
                                                        active_p, eff_ar,
                                                    ));
                                                }
                                            }
                                        }
                                    }
                                    if let Some(mounted) = mounted_opt
                                        && let Ok(r) = mounted.get_client_rect().await
                                        && r.width() > 0.0
                                        && r.height() > 0.0
                                    {
                                        stage_size.set((r.width(), r.height()));
                                    }
                                });
                            },
                        }

                        // Draggable interior crop box + rule-of-thirds grid + 4 corner handles
                        div {
                            class: "absolute border-2 border-white shadow-[0_0_0_9999px_rgba(0,0,0,0.55)] cursor-move touch-none focus:outline-hidden focus:ring-2 focus:ring-primary",
                            style: "{crop_box_style}",
                            tabindex: "0",
                            role: "region",
                            aria_label: "Crop area. Drag to move, drag corners to resize, or use arrow keys (hold Shift to resize).",
                            onpointerdown: move |evt: PointerEvent| {
                                start_crop_drag(
                                    CropDragMode::Move,
                                    evt,
                                    drag_state,
                                    stage_size,
                                    crop_rect,
                                    stage_mounted,
                                );
                            },
                            onkeydown: move |evt: KeyboardEvent| {
                                let step = 0.02f32;
                                let shift = evt.modifiers().shift();
                                let cur = *crop_rect.peek();
                                let next = match evt.key() {
                                    Key::ArrowLeft => Some(if shift {
                                        update_crop_rect(cur, CropDragMode::Se, -step, 0.0, norm_aspect)
                                    } else {
                                        update_crop_rect(cur, CropDragMode::Move, -step, 0.0, norm_aspect)
                                    }),
                                    Key::ArrowRight => Some(if shift {
                                        update_crop_rect(cur, CropDragMode::Se, step, 0.0, norm_aspect)
                                    } else {
                                        update_crop_rect(cur, CropDragMode::Move, step, 0.0, norm_aspect)
                                    }),
                                    Key::ArrowUp => Some(if shift {
                                        update_crop_rect(cur, CropDragMode::Se, 0.0, -step, norm_aspect)
                                    } else {
                                        update_crop_rect(cur, CropDragMode::Move, 0.0, -step, norm_aspect)
                                    }),
                                    Key::ArrowDown => Some(if shift {
                                        update_crop_rect(cur, CropDragMode::Se, 0.0, step, norm_aspect)
                                    } else {
                                        update_crop_rect(cur, CropDragMode::Move, 0.0, step, norm_aspect)
                                    }),
                                    _ => None,
                                };
                                if let Some(updated) = next {
                                    evt.prevent_default();
                                    evt.stop_propagation();
                                    crop_rect.set(updated);
                                }
                            },

                            // Subtle rule-of-thirds grid overlay
                            div { class: "absolute inset-0 pointer-events-none",
                                div { class: "absolute top-0 bottom-0 left-1/3 w-px bg-white/35" }
                                div { class: "absolute top-0 bottom-0 left-2/3 w-px bg-white/35" }
                                div { class: "absolute left-0 right-0 top-1/3 h-px bg-white/35" }
                                div { class: "absolute left-0 right-0 top-2/3 h-px bg-white/35" }
                            }

                            // Corner drag handle: NW (top-left)
                            button {
                                r#type: "button",
                                aria_label: "Resize top-left corner",
                                class: "absolute -top-3 -left-3 w-7 h-7 flex items-center justify-center cursor-nwse-resize touch-none z-10",
                                onpointerdown: move |evt: PointerEvent| {
                                    start_crop_drag(
                                        CropDragMode::Nw,
                                        evt,
                                        drag_state,
                                        stage_size,
                                        crop_rect,
                                        stage_mounted,
                                    );
                                },
                                span { class: "w-3.5 h-3.5 border-t-[3px] border-l-[3px] border-white rounded-tl-[2px] drop-shadow" }
                            }
                            // Corner drag handle: NE (top-right)
                            button {
                                r#type: "button",
                                aria_label: "Resize top-right corner",
                                class: "absolute -top-3 -right-3 w-7 h-7 flex items-center justify-center cursor-nesw-resize touch-none z-10",
                                onpointerdown: move |evt: PointerEvent| {
                                    start_crop_drag(
                                        CropDragMode::Ne,
                                        evt,
                                        drag_state,
                                        stage_size,
                                        crop_rect,
                                        stage_mounted,
                                    );
                                },
                                span { class: "w-3.5 h-3.5 border-t-[3px] border-r-[3px] border-white rounded-tr-[2px] drop-shadow" }
                            }
                            // Corner drag handle: SW (bottom-left)
                            button {
                                r#type: "button",
                                aria_label: "Resize bottom-left corner",
                                class: "absolute -bottom-3 -left-3 w-7 h-7 flex items-center justify-center cursor-nesw-resize touch-none z-10",
                                onpointerdown: move |evt: PointerEvent| {
                                    start_crop_drag(
                                        CropDragMode::Sw,
                                        evt,
                                        drag_state,
                                        stage_size,
                                        crop_rect,
                                        stage_mounted,
                                    );
                                },
                                span { class: "w-3.5 h-3.5 border-b-[3px] border-l-[3px] border-white rounded-bl-[2px] drop-shadow" }
                            }
                            // Corner drag handle: SE (bottom-right)
                            button {
                                r#type: "button",
                                aria_label: "Resize bottom-right corner",
                                class: "absolute -bottom-3 -right-3 w-7 h-7 flex items-center justify-center cursor-nwse-resize touch-none z-10",
                                onpointerdown: move |evt: PointerEvent| {
                                    start_crop_drag(
                                        CropDragMode::Se,
                                        evt,
                                        drag_state,
                                        stage_size,
                                        crop_rect,
                                        stage_mounted,
                                    );
                                },
                                span { class: "w-3.5 h-3.5 border-b-[3px] border-r-[3px] border-white rounded-br-[2px] drop-shadow" }
                            }
                        }
                    }
                }

                // Aspect ratio presets + Rotate / Flip / Reset controls
                div { class: "flex flex-wrap items-center justify-between gap-2",
                    div { class: "flex items-center gap-1.5 flex-wrap",
                        for opt in CropPreset::ALL {
                            button {
                                key: "{opt.label()}",
                                r#type: "button",
                                class: if cur_preset == opt {
                                    "px-3 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground transition cursor-pointer"
                                } else {
                                    "px-3 py-1.5 rounded-full text-xs font-medium bg-muted text-muted-foreground hover:text-foreground transition cursor-pointer"
                                },
                                onclick: move |_| {
                                    initial_preset_applied_for_dim.set(true);
                                    preset.set(opt);
                                    crop_rect.set(initial_crop_for_preset(opt, effective_aspect));
                                },
                                "{opt.label()}"
                            }
                        }
                        if !rect.is_full() {
                            button {
                                r#type: "button",
                                class: "px-2.5 py-1.5 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                onclick: move |_| {
                                    initial_preset_applied_for_dim.set(true);
                                    preset.set(CropPreset::Original);
                                    crop_rect.set(CropRect::default());
                                },
                                "Reset"
                            }
                        }
                    }
                    div { class: "flex items-center gap-1.5",
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium bg-muted hover:bg-accent transition cursor-pointer",
                            onclick: move |_| {
                                let next_turns = (*quarter_turns.peek() + 1) % 4;
                                quarter_turns.set(next_turns);
                                let next_aspect = if !next_turns.is_multiple_of(2) {
                                    (nat_h.max(1) as f32) / (nat_w.max(1) as f32)
                                } else {
                                    (nat_w.max(1) as f32) / (nat_h.max(1) as f32)
                                };
                                crop_rect.set(initial_crop_for_preset(*preset.peek(), next_aspect));
                            },
                            RotateCwIcon { class: "w-3.5 h-3.5".to_string() }
                            "Rotate"
                        }
                        button {
                            r#type: "button",
                            class: if flipped {
                                "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium bg-primary/15 text-primary transition cursor-pointer"
                            } else {
                                "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium bg-muted hover:bg-accent transition cursor-pointer"
                            },
                            onclick: move |_| flip_h.with_mut(|f| *f = !*f),
                            ArrowsExchangeIcon { class: "w-3.5 h-3.5".to_string() }
                            "Flip"
                        }
                    }
                }

                // Keyboard & slider fallback controls (synced live with corner handles)
                div { class: "grid grid-cols-1 sm:grid-cols-3 gap-3 pt-1",
                    label { class: "space-y-1",
                        span { class: "text-xs text-muted-foreground", "Crop size ({slider_scale_pct}%)" }
                        input {
                            r#type: "range",
                            min: "12",
                            max: "100",
                            value: "{slider_scale_pct}",
                            class: "w-full accent-primary",
                            oninput: move |e| {
                                if let Ok(v) = e.value().parse::<f32>() {
                                    let cur = *crop_rect.peek();
                                    crop_rect.set(scale_crop_centered(cur, v / 100.0, norm_aspect));
                                }
                            },
                        }
                    }
                    label { class: "space-y-1",
                        span { class: "text-xs text-muted-foreground", "Horizontal position" }
                        input {
                            r#type: "range",
                            min: "0",
                            max: "100",
                            disabled: max_x_span <= 0.001,
                            value: "{slider_x_pct}",
                            class: "w-full accent-primary disabled:opacity-40",
                            oninput: move |e| {
                                if let Ok(v) = e.value().parse::<f32>() {
                                    let mut cur = *crop_rect.peek();
                                    let span = (1.0 - cur.w).max(0.0);
                                    cur.x = ((v / 100.0).clamp(0.0, 1.0)) * span;
                                    crop_rect.set(cur.clamped());
                                }
                            },
                        }
                    }
                    label { class: "space-y-1",
                        span { class: "text-xs text-muted-foreground", "Vertical position" }
                        input {
                            r#type: "range",
                            min: "0",
                            max: "100",
                            disabled: max_y_span <= 0.001,
                            value: "{slider_y_pct}",
                            class: "w-full accent-primary disabled:opacity-40",
                            oninput: move |e| {
                                if let Ok(v) = e.value().parse::<f32>() {
                                    let mut cur = *crop_rect.peek();
                                    let span = (1.0 - cur.h).max(0.0);
                                    cur.y = ((v / 100.0).clamp(0.0, 1.0)) * span;
                                    crop_rect.set(cur.clamped());
                                }
                            },
                        }
                    }
                }

                if let Some(err) = error_msg.read().as_ref() {
                    p { class: "text-xs text-destructive", "{err}" }
                }
                }
            }
            ModalFooter {
                div { class: "flex items-center justify-end gap-2 w-full",
                    button {
                        r#type: "button",
                        class: "px-4 py-2 rounded-full text-sm font-medium text-muted-foreground hover:bg-accent transition cursor-pointer",
                        onclick: move |_| on_cancel.call(()),
                        "Cancel"
                    }
                    button {
                        r#type: "button",
                        disabled: *applying.read(),
                        class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-full bg-primary text-primary-foreground text-sm font-medium hover:opacity-90 disabled:opacity-50 transition cursor-pointer",
                        onclick: handle_apply,
                        if *applying.read() {
                            SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                            "Applying..."
                        } else {
                            CheckIcon { class: "w-4 h-4".to_string() }
                            "Apply"
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_transform_rotates_flips_and_crops_to_presets() {
        let png = nostrblue_protocol::media_placeholder::encode_rgba_png(
            40,
            20,
            &vec![128u8; 40 * 20 * 4],
        )
        .expect("png");

        // Rotate 90° turns 40x20 into 20x40
        let out =
            apply_image_transform(&png, "image/png", 1, false, CropPreset::Original, 0.5, 0.5)
                .expect("rotate");
        assert_eq!(out.mime_type, "image/png");
        assert_eq!(out.dim, Some((20, 40)));

        // 1:1 square crop on 40x20 produces 20x20 JPEG when input is image/jpeg
        let out =
            apply_image_transform(&png, "image/jpeg", 0, true, CropPreset::Square, 0.5, 0.5)
                .expect("square");
        assert_eq!(out.mime_type, "image/jpeg");
        assert_eq!(out.dim, Some((20, 20)));

        // 4:5 portrait crop on 40x20 produces 16x20
        let out = apply_image_transform(
            &png,
            "image/png",
            0,
            false,
            CropPreset::Portrait4x5,
            0.5,
            0.5,
        )
        .expect("portrait");
        assert_eq!(out.dim, Some((16, 20)));

        // 3:1 banner crop on 60x40 produces 60x20
        let banner_png = nostrblue_protocol::media_placeholder::encode_rgba_png(
            60,
            40,
            &vec![128u8; 60 * 40 * 4],
        )
        .expect("banner png");
        let banner_out = apply_image_transform(
            &banner_png,
            "image/png",
            0,
            false,
            CropPreset::Banner,
            0.5,
            0.5,
        )
        .expect("banner");
        assert_eq!(banner_out.dim, Some((60, 20)));

        // 9:16 story portrait crop on 40x32 produces 18x32
        let story_png = nostrblue_protocol::media_placeholder::encode_rgba_png(
            40,
            32,
            &vec![128u8; 40 * 32 * 4],
        )
        .expect("story png");
        let story_out = apply_image_transform(
            &story_png,
            "image/png",
            0,
            false,
            CropPreset::Portrait,
            0.5,
            0.5,
        )
        .expect("story portrait");
        assert_eq!(story_out.dim, Some((18, 32)));
    }

    #[test]
    fn banner_and_portrait_presets_and_mime_classifier() {
        assert_eq!(CropPreset::Banner.ratio(), Some((3, 1)));
        assert_eq!(CropPreset::Portrait.ratio(), Some((9, 16)));
        let banner_rect = initial_crop_for_preset(CropPreset::Banner, 1.5);
        assert!((banner_rect.w - 1.0).abs() < 1e-5);
        assert!((banner_rect.h - 0.5).abs() < 1e-5);
        assert!((banner_rect.y - 0.25).abs() < 1e-5);

        assert!(is_croppable_image_mime("image/jpeg"));
        assert!(is_croppable_image_mime("IMAGE/PNG"));
        assert!(!is_croppable_image_mime("image/gif"));
        assert!(!is_croppable_image_mime("image/svg+xml"));
        assert!(!is_croppable_image_mime("video/mp4"));
    }

    #[test]
    fn crop_rect_handles_drag_move_and_corner_resizing_with_clamping() {
        let full = CropRect::default();
        // Freeform NW drag shrinks from top-left while keeping bottom-right anchored at (1, 1).
        let nw = update_crop_rect(full, CropDragMode::Nw, 0.2, 0.1, None);
        assert!((nw.x - 0.2).abs() < 1e-5);
        assert!((nw.y - 0.1).abs() < 1e-5);
        assert!((nw.w - 0.8).abs() < 1e-5);
        assert!((nw.h - 0.9).abs() < 1e-5);

        // Interior move stays strictly inside 0.0..=1.0.
        let moved = update_crop_rect(nw, CropDragMode::Move, -0.5, 0.5, None);
        assert_eq!(moved.x, 0.0);
        assert!((moved.y - 0.1).abs() < 1e-5);
        assert!((moved.w - 0.8).abs() < 1e-5);

        // Aspect-locked SE drag preserves `w / h == norm_aspect` on a 2:1 image with 1:1 preset.
        let sq_init = initial_crop_for_preset(CropPreset::Square, 2.0);
        assert!((sq_init.w - 0.5).abs() < 1e-5);
        assert!((sq_init.h - 1.0).abs() < 1e-5);
        let se_locked = update_crop_rect(sq_init, CropDragMode::Se, -0.2, -0.1, Some(0.5));
        assert!(((se_locked.w / se_locked.h) - 0.5).abs() < 1e-4);

        // Rect crop applies cleanly on native image buffers.
        let png = nostrblue_protocol::media_placeholder::encode_rgba_png(
            40,
            20,
            &vec![200u8; 40 * 20 * 4],
        )
        .expect("png");
        let cropped = apply_image_transform_rect(
            &png,
            "image/png",
            0,
            false,
            CropRect {
                x: 0.25,
                y: 0.25,
                w: 0.5,
                h: 0.5,
            },
        )
        .expect("rect crop");
        assert_eq!(cropped.dim, Some((20, 10)));
    }
}
