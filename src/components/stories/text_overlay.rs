//! Text stickers laid over a story's media, and the letterbox-aware frame
//! they are positioned in.
//!
//! Stickers carry their position as a fraction of the media's width/height
//! (`x`/`y`), so the frame reproduces the exact media rectangle at any
//! screen size and the stickers land on the same spot of the picture. The
//! font size is expressed in container query units (`cqw`, 1% of the frame
//! width) with a pixel fallback, so a sticker wraps the same way on every
//! device regardless of the user's font-size setting — the same rule the
//! composer edits by.

use super::media_measure;
use crate::utils::stories as wire;
use dioxus::prelude::*;
use std::sync::LazyLock;
use regex::Regex;

/// The frame: the exact rectangle the media occupies inside a
/// `w-full h-full` parent, with `container-type: inline-size` so stickers
/// can size themselves in `cqw`.
///
/// When the aspect is known and the engine supports container query units,
/// both dimensions derive from it — `width: min(100%, 100cqh × a)` against
/// a parent that is a size container, `height` from `aspect-ratio` — so the
/// frame is the picture, never a letterbox around it, and stickers (placed
/// in percent of the frame) land on the picture. Otherwise the frame keeps
/// the clamping layout, which letterboxes for some aspect ratios. With no
/// known aspect the frame fills the parent.
#[component]
pub fn StoryStageFrame(aspect: Option<f64>, children: Element) -> Element {
    // Detect container query support once, at first frame render.
    use_effect(|| {
        spawn(async {
            let _ = media_measure::supports_container_queries().await;
        });
    });
    let geometry = match aspect {
        Some(a) if media_measure::container_queries_supported() => format!(
            "aspect-ratio:{a:.5}; width:min(100%, calc(100cqh * {a:.5})); height:auto; \
             max-width:none; max-height:none; container-type:inline-size;"
        ),
        Some(a) if a >= 1.0 => format!(
            "aspect-ratio:{a:.5}; width:100%; height:auto; max-height:100%; \
             container-type:inline-size;"
        ),
        Some(a) => format!(
            "aspect-ratio:{a:.5}; height:100%; width:auto; max-width:100%; \
             container-type:inline-size;"
        ),
        None => "width:100%; height:100%; container-type:inline-size;".to_string(),
    };
    rsx! {
        div {
            class: "relative max-w-full max-h-full",
            style: "{geometry}",
            {children}
        }
    }
}

/// One text sticker, drawn exactly as it will be published. `on_hashtag`
/// makes the `#hashtags` inside tappable. Set `positioned: false` to wrap
/// it in your own positioned element (the composer does, to drag it).
#[component]
pub fn StoryTextSticker(
    text: wire::StoryText,
    on_hashtag: Option<EventHandler<String>>,
    #[props(default = true)] positioned: bool,
) -> Element {
    let style = sticker_style(&text);
    let segments = split_hashtags(&text.text);
    let placement = if positioned {
        format!(
            "left:{:.4}%; top:{:.4}%; transform:translate(-50%,-50%) rotate({:.4}rad); \
             max-width:{}%; touch-action:none;",
            text.x * 100.0,
            text.y * 100.0,
            text.rotation,
            wire::STORY_TEXT_MAX_WIDTH_PCT * 100.0
        )
    } else {
        "max-width:100%; touch-action:none;".to_string()
    };
    let class = if positioned {
        "absolute select-none"
    } else {
        "select-none"
    };
    rsx! {
        div {
            class: "{class}",
            style: "{placement}",
            div {
                style: "{style}",
                for (i, (chunk, is_tag)) in segments.iter().enumerate() {
                    if *is_tag {
                        span {
                            key: "{i}",
                            class: "cursor-pointer",
                            style: "text-decoration:underline; text-decoration-thickness:0.12em; text-underline-offset:0.15em;",
                            onclick: {
                                let tag = chunk.trim_start_matches('#').to_string();
                                move |evt: Event<MouseData>| {
                                    evt.stop_propagation();
                                    if let Some(cb) = &on_hashtag {
                                        cb.call(tag.clone());
                                    }
                                }
                            },
                            "{chunk}"
                        }
                    } else {
                        span { key: "{i}", "{chunk}" }
                    }
                }
            }
        }
    }
}

/// Inline style of a sticker's text, matching the wire format exactly:
/// size in `cqw` (pixel fallback), font, colour, pill/veil background.
pub fn sticker_style(text: &wire::StoryText) -> String {
    let size_pct = wire::STORY_TEXT_BASE_SIZE_PCT * text.scale.clamp(
        wire::STORY_TEXT_MIN_SCALE,
        wire::STORY_TEXT_MAX_SCALE,
    ) * 100.0;
    let font = font_css(text.font);
    let color = format!("#{:06x}", text.color & 0xFFFFFF);
    let (letters, background, extra) = match text.background {
        wire::StoryTextBackground::None => (
            color.clone(),
            String::new(),
            "text-shadow:0 1px 8px rgba(0,0,0,0.55);".to_string(),
        ),
        wire::StoryTextBackground::Solid => {
            let on = contrast_color(text.color);
            (
                on,
                format!(
                    "background:{color}; border-radius:0.35em; padding:0.25em 0.5em;"
                ),
                String::new(),
            )
        }
        wire::StoryTextBackground::Veil => (
            color.clone(),
            "background:rgba(0,0,0,0.55); border-radius:0.35em; padding:0.25em 0.5em;"
                .to_string(),
            String::new(),
        ),
    };
    format!(
        "font-family:{font}; text-align:center; white-space:pre-wrap; \
         overflow-wrap:break-word; line-height:1.2; \
         font-size:{:.0}px; font-size:{:.4}cqw; {background}{extra}\
         color:{letters};",
        22.0 * text.scale,
        size_pct,
    )
}

fn font_css(font: wire::StoryTextFont) -> &'static str {
    match font {
        wire::StoryTextFont::Classic => {
            "system-ui,-apple-system,'Segoe UI',sans-serif; font-weight:600"
        }
        wire::StoryTextFont::Bold => {
            "system-ui,-apple-system,'Segoe UI',sans-serif; font-weight:900"
        }
        wire::StoryTextFont::Serif => "Georgia,'Times New Roman',serif; font-weight:700",
        wire::StoryTextFont::Mono => "'Courier New',Courier,monospace; font-weight:600",
        wire::StoryTextFont::Italic => {
            "system-ui,-apple-system,'Segoe UI',sans-serif; font-weight:600; font-style:italic"
        }
    }
}

/// Letter colour that stays readable on a pill painted in `rgb`.
/// WCAG relative luminance: light pills get dark letters, dark pills white.
pub fn contrast_color(rgb: u32) -> String {
    fn channel(value: f64) -> f64 {
        let c = value / 255.0;
        if c <= 0.039_28 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }
    let r = channel(f64::from((rgb >> 16) & 0xFF));
    let g = channel(f64::from((rgb >> 8) & 0xFF));
    let b = channel(f64::from(rgb & 0xFF));
    let luminance = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    if luminance > 0.5 {
        "#111111".to_string()
    } else {
        "#ffffff".to_string()
    }
}

/// Splits a sticker's text into `(chunk, is_hashtag)` segments.
pub fn split_hashtags(text: &str) -> Vec<(String, bool)> {
    static HASHTAG: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?u)#[\p{L}\p{M}\p{N}_]+").unwrap());
    let mut out = Vec::new();
    let mut last = 0;
    for m in HASHTAG.find_iter(text) {
        if m.start() > last {
            out.push((text[last..m.start()].to_string(), false));
        }
        out.push((m.as_str().to_string(), true));
        last = m.end();
    }
    if last < text.len() {
        out.push((text[last..].to_string(), false));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashtags_are_split_from_plain_words() {
        let segments = split_hashtags("Sun #sea and #東京!");
        assert_eq!(
            segments,
            vec![
                ("Sun ".to_string(), false),
                ("#sea".to_string(), true),
                (" and ".to_string(), false),
                ("#東京".to_string(), true),
                ("!".to_string(), false),
            ]
        );
        assert!(split_hashtags("plain").iter().all(|(_, t)| !t));
        assert!(split_hashtags("").is_empty());
    }

    #[test]
    fn light_pills_get_dark_letters_and_vice_versa() {
        assert_eq!(contrast_color(0xFFFFFF), "#111111");
        assert_eq!(contrast_color(0xFFFFCC), "#111111");
        assert_eq!(contrast_color(0x000000), "#ffffff");
        assert_eq!(contrast_color(0x34C759), "#ffffff");
    }

    #[test]
    fn sticker_style_carries_the_wire_format_values() {
        let text = wire::StoryText {
            text: "hi".to_string(),
            scale: 2.0,
            color: 0xFFCC00,
            background: wire::StoryTextBackground::Solid,
            font: wire::StoryTextFont::Bold,
            ..Default::default()
        };
        let style = sticker_style(&text);
        assert!(style.contains("font-size:12.4000cqw"), "style was {style}");
        assert!(style.contains("background:#ffcc00"), "style was {style}");
        assert!(style.contains("border-radius:0.35em"), "style was {style}");
        assert!(style.contains("font-weight:900"), "style was {style}");
        // A light yellow pill gets dark letters.
        assert!(style.contains("color:#111111"), "style was {style}");
        // Scale is clamped on the wire range.
        let clamped = sticker_style(&wire::StoryText {
            scale: 99.0,
            ..Default::default()
        });
        assert!(clamped.contains(&format!(
            "font-size:{:.4}cqw",
            wire::STORY_TEXT_BASE_SIZE_PCT * wire::STORY_TEXT_MAX_SCALE * 100.0
        )));
    }
}
