//! Pre-upload photo crop, rotate (90° CW), and horizontal flip modal built on
//! `image` (native) or browser Canvas (`wasm32`) and `crates/ui::Modal`.

#[cfg(not(target_arch = "wasm32"))]
use std::io::Cursor;

use dioxus::prelude::*;
#[cfg(not(target_arch = "wasm32"))]
use image::GenericImageView;
use nostrblue_ui::{Modal, ModalBody, ModalFooter, ModalSize};

use crate::components::icons::{ArrowsExchangeIcon, CheckIcon, RotateCwIcon, SpinnerIcon};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CropPreset {
    #[default]
    Original,
    Square,
    Portrait4x5,
    Landscape16x9,
}

impl CropPreset {
    const ALL: [Self; 4] = [
        Self::Original,
        Self::Square,
        Self::Portrait4x5,
        Self::Landscape16x9,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Original => "Original",
            Self::Square => "1:1",
            Self::Portrait4x5 => "4:5",
            Self::Landscape16x9 => "16:9",
        }
    }

    fn ratio(self) -> Option<(u32, u32)> {
        match self {
            Self::Original => None,
            Self::Square => Some((1, 1)),
            Self::Portrait4x5 => Some((4, 5)),
            Self::Landscape16x9 => Some((16, 9)),
        }
    }
}

/// Output produced by [`PhotoCropModal`] / [`apply_image_transform`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CroppedImage {
    pub bytes: Vec<u8>,
    pub mime_type: String,
    pub dim: Option<(u32, u32)>,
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
async fn apply_image_transform_web(
    raw_bytes: &[u8],
    mime_type: &str,
    quarter_turns: u8,
    flip_h: bool,
    preset: CropPreset,
    offset_x: f32,
    offset_y: f32,
) -> Result<CroppedImage, String> {
    let (bytes, out_mime, dims) = crate::platform::web_image::transform_and_crop_image(
        raw_bytes,
        mime_type,
        quarter_turns,
        flip_h,
        preset.ratio(),
        offset_x,
        offset_y,
    )
    .await?;
    Ok(CroppedImage {
        bytes,
        mime_type: out_mime,
        dim: Some(dims),
    })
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

#[component]
pub fn PhotoCropModal(
    bytes: Vec<u8>,
    mime_type: String,
    on_apply: EventHandler<CroppedImage>,
    on_cancel: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    let mut preset = use_signal(|| CropPreset::Original);
    let mut quarter_turns = use_signal(|| 0u8);
    let mut flip_h = use_signal(|| false);
    let mut offset_x = use_signal(|| 0.5f32);
    let mut offset_y = use_signal(|| 0.5f32);
    let mut applying = use_signal(|| false);
    let mut error_msg = use_signal(|| Option::<String>::None);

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
    let ox = *offset_x.read();
    let oy = *offset_y.read();

    let transform_css = format!(
        "transform: rotate({}deg) scaleX({}); object-position: {}% {}%;",
        (turns as u32) * 90,
        if flipped { -1 } else { 1 },
        (ox * 100.0).round() as u32,
        (oy * 100.0).round() as u32,
    );
    let frame_aspect_class = match cur_preset {
        CropPreset::Original => "max-h-[52vh]",
        CropPreset::Square => "aspect-square max-h-[52vh] mx-auto",
        CropPreset::Portrait4x5 => "aspect-[4/5] max-h-[52vh] mx-auto",
        CropPreset::Landscape16x9 => "aspect-video max-h-[52vh] mx-auto",
    };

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
        let pr = *preset.peek();
        let x = *offset_x.peek();
        let y = *offset_y.peek();
        spawn(async move {
            #[cfg(not(target_arch = "wasm32"))]
            let result = tokio::task::spawn_blocking(move || {
                apply_image_transform(&raw, &mime, qt, fh, pr, x, y)
            })
            .await
            .map_err(|e| format!("Transform worker failed: {e}"))
            .and_then(|r| r);

            #[cfg(target_arch = "wasm32")]
            let result = apply_image_transform_web(&raw, &mime, qt, fh, pr, x, y).await;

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

    rsx! {
        Modal {
            open,
            on_close: move |_| on_cancel.call(()),
            title: Some("Edit Photo".to_string()),
            size: Some(ModalSize::Lg),
            ModalBody {
                div { class: "space-y-4",
                // Live preview stage
                div { class: "w-full rounded-xl bg-black/90 flex items-center justify-center overflow-hidden p-2 min-h-[240px]",
                    div { class: "overflow-hidden rounded-lg flex items-center justify-center {frame_aspect_class}",
                        img {
                            src: "{preview_url}",
                            alt: "Crop preview",
                            class: if cur_preset == CropPreset::Original {
                                "max-w-full max-h-[50vh] object-contain transition-transform duration-200"
                            } else {
                                "w-full h-full object-cover transition-transform duration-200"
                            },
                            style: "{transform_css}",
                        }
                    }
                }

                // Aspect ratio presets + Rotate / Flip controls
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
                                onclick: move |_| preset.set(opt),
                                "{opt.label()}"
                            }
                        }
                    }
                    div { class: "flex items-center gap-1.5",
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium bg-muted hover:bg-accent transition cursor-pointer",
                            onclick: move |_| quarter_turns.with_mut(|t| *t = (*t + 1) % 4),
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

                // Framing sliders when cropped
                if cur_preset != CropPreset::Original {
                    div { class: "grid grid-cols-2 gap-3 pt-1",
                        label { class: "space-y-1",
                            span { class: "text-xs text-muted-foreground", "Horizontal framing" }
                            input {
                                r#type: "range",
                                min: "0",
                                max: "100",
                                value: "{(ox * 100.0).round() as u32}",
                                class: "w-full accent-primary",
                                oninput: move |e| {
                                    if let Ok(v) = e.value().parse::<f32>() {
                                        offset_x.set((v / 100.0).clamp(0.0, 1.0));
                                    }
                                },
                            }
                        }
                        label { class: "space-y-1",
                            span { class: "text-xs text-muted-foreground", "Vertical framing" }
                            input {
                                r#type: "range",
                                min: "0",
                                max: "100",
                                value: "{(oy * 100.0).round() as u32}",
                                class: "w-full accent-primary",
                                oninput: move |e| {
                                    if let Ok(v) = e.value().parse::<f32>() {
                                        offset_y.set((v / 100.0).clamp(0.0, 1.0));
                                    }
                                },
                            }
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
    }
}
