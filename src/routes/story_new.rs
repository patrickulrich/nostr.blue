//! The story composer: upload a photo or video, write directly on it with
//! draggable text stickers (fonts, colours, pill backgrounds, size and
//! rotation), add a caption, share — the post expires in 24 hours.
//!
//! Stickers are laid over the exact media rectangle and edited with the
//! same rendering code the viewer uses, so what you compose is what is
//! published.

use crate::components::stories::media_measure;
use crate::components::stories::text_overlay::{StoryStageFrame, StoryTextSticker};
use crate::components::MediaUploader;
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::stores::{auth_store, nostr_client, stories_store};
use crate::utils::stories as wire;
use dioxus::prelude::*;

const STAGE_BOX_ID: &str = "story-stage-box";
const PREVIEW_MEDIA_ID: &str = "story-preview-media";

/// Read the preview's intrinsic size into `aspect` (the stage) and
/// `media_size` (the story's `dim`). Intrinsic size only — a box is the
/// layout, not the media, and a wrong `dim` is worse than none.
fn measure_preview(mut aspect: Signal<Option<f64>>, mut media_size: Signal<Option<(u32, u32)>>) {
    spawn(async move {
        if let Some((w, h)) = media_measure::measure_media(PREVIEW_MEDIA_ID).await {
            media_size.set(Some((w, h)));
            aspect.set(Some(f64::from(w) / f64::from(h)));
        }
    });
}

/// Colours offered for sticker letters.
const PALETTE: [u32; 10] = [
    0xFFFFFF, 0x000000, 0xFF3B30, 0xFF9500, 0xFFCC00, 0x34C759, 0x00C7BE, 0x007AFF, 0xAF52DE,
    0xFF2D92,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PickMode {
    Choose,
    Photo,
    Video,
}

#[component]
pub fn StoryNew() -> Element {
    let navigator = navigator();
    let mut mode = use_signal(|| PickMode::Choose);
    let mut media_url = use_signal(String::new);
    let mut is_video = use_signal(|| false);
    let mut caption = use_signal(String::new);
    let mut overlays = use_signal(Vec::<wire::StoryText>::new);
    // Index of the sticker being edited, if any.
    let mut editing = use_signal(|| None::<usize>);
    // (sticker, pointer start x/y px, sticker start x/y fraction).
    let mut drag = use_signal(|| None::<(usize, f64, f64, f64, f64)>);
    let mut stage_size = use_signal(|| None::<(f64, f64)>);
    let mut aspect = use_signal(|| None::<f64>);
    // The media's intrinsic pixel size, when known: published as `dim`.
    let mut media_size = use_signal(|| None::<(u32, u32)>);
    let mut publishing = use_signal(|| false);
    let mut error_message = use_signal(|| None::<String>);

    let content_hash = use_memo(move || {
        let overlays_repr = format!("{:?}", overlays.read().as_slice());
        calculate_multi_hash(&[
            &media_url.read(),
            if *is_video.read() { "video" } else { "photo" },
            &caption.read(),
            &overlays_repr,
        ])
    });
    let unsaved = use_unsaved_changes(content_hash);

    let is_authenticated = auth_store::AUTH_STATE.read().is_authenticated;
    use_effect(move || {
        if !is_authenticated {
            navigator.push(crate::routes::Route::Photos {});
        }
    });
    if !is_authenticated {
        return rsx! {
            div { class: "flex items-center justify-center min-h-dynamic-screen",
                "Redirecting..."
            }
        };
    }

    // Measure the media's intrinsic size (for the stage and `dim`) and the
    // stage's pixel size (to turn drag deltas into fractions). The media has
    // usually not loaded when the URL changes, so the preview element's
    // `onload`/`onloadedmetadata` re-run the measurement once it has.
    let url_for_measure = media_url.read().clone();
    use_effect(use_reactive(&url_for_measure, move |url: String| {
        if url.is_empty() {
            aspect.set(None);
            stage_size.set(None);
            media_size.set(None);
            return;
        }
        measure_preview(aspect, media_size);
        measure_stage(stage_size);
    }));

    let has_media = !media_url.read().is_empty();
    let selected = (*editing.read()).filter(|&i| i < overlays.read().len());
    let can_publish = has_media && !*publishing.read() && *nostr_client::HAS_SIGNER.read();
    let caption_value = caption.read().clone();
    let mode_now = *mode.read();
    let video_mode = mode_now == PickMode::Video;
    let accept = if video_mode { "video/*" } else { "image/*" };
    let preview_src = media_url.read().clone();
    let stickers: Vec<(usize, String, wire::StoryText)> = overlays
        .read()
        .iter()
        .enumerate()
        .map(|(i, s)| {
            (
                i,
                format!(
                    "left:{:.4}%; top:{:.4}%; \
                     transform:translate(-50%,-50%) rotate({:.4}rad);",
                    s.x * 100.0,
                    s.y * 100.0,
                    s.rotation
                ),
                s.clone(),
            )
        })
        .collect();

    let do_publish = move |_| {
        if !can_publish {
            return;
        }
        publishing.set(true);
        error_message.set(None);
        let caption = caption.read().clone();
        let url = media_url.read().clone();
        let is_video = *is_video.read();
        let overlays = overlays.read().clone();
        let dim = *media_size.read();
        spawn(async move {
            match nostr_client::publish_story_tracked(caption, url, is_video, dim, overlays)
                .await
            {
                Ok(result) => {
                    unsaved.mark_saved(*content_hash.read());
                    // The story joins the rail at once.
                    if let Some(event) = &result.event {
                        stories_store::add_published(event);
                    }
                    navigator.push(crate::routes::Route::Photos {});
                }
                Err(e) => {
                    log::error!("Failed to publish story: {e}");
                    error_message.set(Some(e));
                    publishing.set(false);
                }
            }
        });
    };

    rsx! {
        div { class: "min-h-dynamic-screen bg-background flex flex-col",
            // Header.
            div { class: "border-b border-border bg-background sticky top-0 z-10",
                div { class: "max-w-4xl mx-auto px-4 py-3 flex items-center gap-3",
                    button {
                        class: "p-2 -ml-2 hover:bg-accent rounded-full transition",
                        aria_label: "Back",
                        onclick: move |_| navigator.go_back(),
                        svg {
                            "aria-hidden": "true",
                            class: "w-6 h-6",
                            view_box: "0 0 24 24",
                            fill: "none",
                            stroke: "currentColor",
                            stroke_width: "2",
                            stroke_linecap: "round",
                            stroke_linejoin: "round",
                            path { d: "M15 18l-6-6 6-6" }
                        }
                    }
                    h1 { class: "text-xl font-bold flex-1", "New story" }
                    if has_media {
                        button {
                            class: if can_publish {
                                "px-5 py-2 bg-primary text-primary-foreground font-semibold \
                                 rounded-full transition hover:bg-primary/90"
                            } else {
                                "px-5 py-2 bg-muted text-muted-foreground font-semibold \
                                 rounded-full cursor-not-allowed"
                            },
                            disabled: !can_publish,
                            onclick: do_publish,
                            if *publishing.read() { "Sharing…" } else { "Share" }
                        }
                    }
                }
            }

            div { class: "max-w-4xl w-full mx-auto px-4 py-6 flex-1 flex flex-col gap-4",
                if let Some(err) = error_message.read().as_ref() {
                    div { class: "p-3 rounded-lg bg-red-100 dark:bg-red-900/20 border border-red-300 dark:border-red-800 text-red-800 dark:text-red-200 text-sm",
                        "{err}"
                    }
                }

                if !has_media {
                    // Pick a photo or a video.
                    if mode_now == PickMode::Choose {
                        div { class: "flex flex-col items-center gap-6 py-16 text-center",
                            div { class: "w-16 h-16 rounded-full bg-accent flex items-center justify-center",
                                svg {
                                    "aria-hidden": "true",
                                    class: "w-8 h-8 text-muted-foreground",
                                    view_box: "0 0 24 24",
                                    fill: "none",
                                    stroke: "currentColor",
                                    stroke_width: "1.5",
                                    path { d: "M12 16v-4m0-4h.01M21 12a9 9 0 11-18 0 9 9 0 0118 0z" }
                                }
                            }
                            p { class: "text-lg", "Share a moment that lasts 24 hours" }
                            div { class: "flex flex-wrap justify-center gap-3",
                                button {
                                    class: "px-5 py-2.5 rounded-full border border-border hover:bg-accent transition",
                                    onclick: move |_| mode.set(PickMode::Photo),
                                    "Photo"
                                }
                                button {
                                    class: "px-5 py-2.5 rounded-full border border-border hover:bg-accent transition",
                                    onclick: move |_| mode.set(PickMode::Video),
                                    "Video"
                                }
                            }
                        }
                    } else {
                        div { class: "flex flex-col items-center gap-4 py-8",
                            MediaUploader {
                                accept,
                                button_label: if video_mode { "Upload video".to_string() } else { "Upload photo".to_string() },
                                max_bytes: if video_mode { 100 * 1024 * 1024 } else { 10 * 1024 * 1024 },
                                on_upload: move |url: String| {
                                    is_video.set(video_mode);
                                    media_url.set(url);
                                    overlays.set(Vec::new());
                                    editing.set(None);
                                },
                            }
                            button {
                                class: "text-sm text-muted-foreground hover:underline",
                                onclick: move |_| mode.set(PickMode::Choose),
                                "Change type"
                            }
                        }
                    }
                } else {
                    // The stage with its stickers.
                    div {
                        class: "relative w-full max-w-md mx-auto aspect-9/16 bg-black \
                                rounded-xl overflow-hidden",
                        // `container-type: size` lets the frame derive both of
                        // its dimensions from the media's aspect (`cqh`).
                        div {
                            class: "absolute inset-0 flex items-center justify-center",
                            style: "container-type: size;",
                            StoryStageFrame {
                                aspect: *aspect.read(),
                                div {
                                    id: "{STAGE_BOX_ID}",
                                    class: "relative w-full h-full",
                                    onpointermove: move |evt: Event<PointerData>| {
                                        let Some((i, start_x, start_y, orig_x, orig_y)) = *drag.read() else {
                                            return;
                                        };
                                        let Some((w, h)) = *stage_size.read() else { return; };
                                        if w <= 0.0 || h <= 0.0 {
                                            return;
                                        }
                                        let coords = evt.data().client_coordinates();
                                        let dx = (coords.x - start_x) / w;
                                        let dy = (coords.y - start_y) / h;
                                        if let Some(sticker) = overlays.write().get_mut(i) {
                                            sticker.x = (orig_x + dx).clamp(0.0, 1.0);
                                            sticker.y = (orig_y + dy).clamp(0.0, 1.0);
                                        }
                                    },
                                    onpointerup: move |_| drag.set(None),
                                    onpointercancel: move |_| drag.set(None),
                                    if *is_video.read() {
                                        video {
                                            id: "{PREVIEW_MEDIA_ID}",
                                            class: "w-full h-full object-contain",
                                            src: "{preview_src}",
                                            controls: true,
                                            "playsinline": "true",
                                            onloadedmetadata: move |_evt| {
                                                measure_preview(aspect, media_size);
                                            },
                                        }
                                    } else {
                                        img {
                                            id: "{PREVIEW_MEDIA_ID}",
                                            class: "w-full h-full object-contain",
                                            src: "{preview_src}",
                                            alt: "Story preview",
                                            onload: move |_| {
                                                measure_preview(aspect, media_size);
                                            },
                                        }
                                    }
                                    for (i, placement, sticker) in stickers.into_iter() {
                                        div {
                                            key: "{i}",
                                            class: "absolute cursor-grab active:cursor-grabbing",
                                            style: "{placement}",
                                            onpointerdown: {
                                                let mut drag = drag;
                                                move |evt: Event<PointerData>| {
                                                    evt.stop_propagation();
                                                    let coords = evt.data().client_coordinates();
                                                    let sticker =
                                                        overlays.read().get(i).cloned();
                                                    if let Some(sticker) = sticker {
                                                        drag.set(Some((
                                                            i,
                                                            coords.x,
                                                            coords.y,
                                                            sticker.x,
                                                            sticker.y,
                                                        )));
                                                    }
                                                    editing.set(Some(i));
                                                    measure_stage(stage_size);
                                                }
                                            },
                                            div {
                                                class: if selected == Some(i) {
                                                    "ring-2 ring-white/70 ring-offset-0 rounded-md"
                                                } else {
                                                    ""
                                                },
                                                StoryTextSticker {
                                                    text: sticker.clone(),
                                                    positioned: false,
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        button {
                            class: "absolute bottom-3 right-3 px-4 py-2 rounded-full \
                                    bg-black/60 text-white text-sm hover:bg-black/80 \
                                    transition backdrop-blur-sm",
                            onclick: move |_| {
                                if overlays.read().len() >= wire::STORY_TEXT_MAX_COUNT {
                                    return;
                                }
                                let n = overlays.read().len();
                                overlays.write().push(wire::StoryText {
                                    text: String::new(),
                                    y: 0.3 + 0.1 * ((n % 5) as f64),
                                    ..Default::default()
                                });
                                editing.set(Some(n));
                            },
                            "+ Text"
                        }
                    }

                    // Sticker tools.
                    if let Some(i) = selected {
                        StickerTools {
                            index: i,
                            overlays: overlays,
                            on_remove: move |i: usize| {
                                overlays.write().remove(i);
                                editing.set(None);
                            },
                        }
                    }

                    div {
                        label { class: "block text-sm font-medium mb-2", "Caption" }
                        textarea {
                            class: "w-full px-4 py-2 bg-background border border-border \
                                    rounded-lg focus:outline-hidden focus:ring-2 \
                                    focus:ring-primary/60 resize-none",
                            rows: 2,
                            maxlength: "2200",
                            placeholder: "Say something…",
                            value: "{caption_value}",
                            oninput: move |e| caption.set(e.value()),
                        }
                    }
                }
            }
        }
    }
}

fn measure_stage(mut stage_size: Signal<Option<(f64, f64)>>) {
    spawn(async move {
        let script = format!(
            "const el=document.getElementById({id});\
             if(el){{const r=el.getBoundingClientRect();return [r.width,r.height];}}\
             return null;",
            id = serde_json::to_string(STAGE_BOX_ID).unwrap_or_default(),
        );
        if let Ok(value) = document::eval(&script).await {
            if let Some(dims) = value.as_array() {
                let w = dims.first().and_then(|v| v.as_f64());
                let h = dims.get(1).and_then(|v| v.as_f64());
                if let (Some(w), Some(h)) = (w, h) {
                    stage_size.set(Some((w, h)));
                }
            }
        }
    });
}

fn update_sticker(
    mut overlays: Signal<Vec<wire::StoryText>>,
    index: usize,
    change: impl FnOnce(&mut wire::StoryText),
) {
    if let Some(sticker) = overlays.write().get_mut(index) {
        change(sticker);
    }
}

/// Editing tools for the selected sticker: text, fonts, colours, pill,
/// size, rotation, delete.
#[component]
fn StickerTools(
    index: usize,
    mut overlays: Signal<Vec<wire::StoryText>>,
    on_remove: EventHandler<usize>,
) -> Element {
    let overlays = overlays;
    let sticker = overlays.read().get(index).cloned().unwrap_or_default();
    let max_chars = wire::STORY_TEXT_MAX_CHARS;
    let min_scale = wire::STORY_TEXT_MIN_SCALE;
    let max_scale = wire::STORY_TEXT_MAX_SCALE;
    let swatches: Vec<(u32, String)> = PALETTE
        .iter()
        .map(|&c| {
            let border = if sticker.color == c { "#ffffff" } else { "transparent" };
            (c, format!("background:#{c:06x}; border-color:{border};"))
        })
        .collect();
    let font_names = [
        (wire::StoryTextFont::Classic, "Classic"),
        (wire::StoryTextFont::Bold, "Bold"),
        (wire::StoryTextFont::Serif, "Serif"),
        (wire::StoryTextFont::Mono, "Mono"),
        (wire::StoryTextFont::Italic, "Italic"),
    ];
    rsx! {
        div { class: "p-4 rounded-xl border border-border bg-card space-y-3",
            div { class: "flex gap-2",
                input {
                    class: "flex-1 px-3 py-2 bg-background border border-border rounded-lg \
                            focus:outline-hidden focus:ring-2 focus:ring-primary/60",
                    r#type: "text",
                    maxlength: "{max_chars}",
                    placeholder: "Write on your story… #hashtags stay tappable",
                    value: "{sticker.text}",
                    oninput: move |e| {
                        let value = e.value();
                        update_sticker(overlays, index, move |s| s.text = value);
                    },
                }
                button {
                    class: "px-3 py-2 rounded-lg text-red-600 dark:text-red-400 \
                            hover:bg-red-500/10 transition",
                    aria_label: "Remove text",
                    onclick: move |_| on_remove.call(index),
                    "Remove"
                }
            }
            div { class: "flex flex-wrap gap-2",
                for (font, name) in font_names {
                    button {
                        key: "{name}",
                        class: if sticker.font == font {
                            "px-3 py-1.5 rounded-full bg-primary text-primary-foreground text-sm transition"
                        } else {
                            "px-3 py-1.5 rounded-full border border-border text-sm hover:bg-accent transition"
                        },
                        onclick: move |_| update_sticker(overlays, index, move |s| s.font = font),
                        "{name}"
                    }
                }
            }
            div { class: "flex flex-wrap gap-2 items-center",
                for (color, swatch_style) in swatches.iter() {
                    button {
                        key: "{color}",
                        class: "w-7 h-7 rounded-full border-2 transition",
                        style: "{swatch_style}",
                        aria_label: "Text colour",
                        onclick: {
                            let color = *color;
                            move |_| {
                                update_sticker(overlays, index, move |s| s.color = color);
                            }
                        },
                    }
                }
            }
            div { class: "flex flex-wrap items-center gap-2",
                button {
                    class: "px-3 py-1.5 rounded-full border border-border text-sm hover:bg-accent transition",
                    onclick: move |_| {
                        update_sticker(overlays, index, move |s| {
                            s.background = match s.background {
                                wire::StoryTextBackground::None => wire::StoryTextBackground::Solid,
                                wire::StoryTextBackground::Solid => wire::StoryTextBackground::Veil,
                                wire::StoryTextBackground::Veil => wire::StoryTextBackground::None,
                            }
                        });
                    },
                    "Background: {sticker.background.as_str()}"
                }
                button {
                    class: "px-3 py-1.5 rounded-full border border-border text-sm hover:bg-accent transition",
                    aria_label: "Rotate left",
                    onclick: move |_| {
                        update_sticker(overlays, index, move |s| s.rotation -= std::f64::consts::PI / 12.0);
                    },
                    "↺"
                }
                button {
                    class: "px-3 py-1.5 rounded-full border border-border text-sm hover:bg-accent transition",
                    aria_label: "Rotate right",
                    onclick: move |_| {
                        update_sticker(overlays, index, move |s| s.rotation += std::f64::consts::PI / 12.0);
                    },
                    "↻"
                }
                input {
                    class: "flex-1 min-w-[120px] accent-primary",
                    r#type: "range",
                    min: "{min_scale}",
                    max: "{max_scale}",
                    step: "0.05",
                    value: "{sticker.scale}",
                    aria_label: "Text size",
                    oninput: move |e| {
                        let Ok(v) = e.value().parse::<f64>() else { return };
                        update_sticker(overlays, index, move |s| s.scale = v.clamp(
                            wire::STORY_TEXT_MIN_SCALE,
                            wire::STORY_TEXT_MAX_SCALE,
                        ));
                    },
                }
            }
        }
    }
}
