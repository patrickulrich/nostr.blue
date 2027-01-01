//! The share dialog.
//!
//! One dialog for everything that can be shared — a note, a video, an
//! episode, a track, a passage, a group, a repository. Its first page offers
//! the link (to copy, and — where `show_qr` is set, because the thing is met
//! in person — as a QR code), a post about it, and a private message. A post
//! is composed on a second page, with the link, the thing's own Nostr
//! reference, its media and its passage one button away.

use crate::components::icons::{
    ArrowLeftIcon, BarChartIcon, BookOpenIcon, CameraIcon, DownloadIcon, FileVideoIcon, HashIcon,
    ImageAltIcon, Link2Icon, MessageCircleIcon, MusicIcon, QuranIcon, RssIcon, SendIcon,
    ShareIcon, XIcon,
};
use crate::components::modal::{DialogDescription, DialogTitle, ModalSize};
use crate::components::{
    CopyButton, EmojiPicker, GifPicker, MediaUploader, Modal, PollCreatorModal, QrCodeSvg,
};
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::{dms, nostr_client};
use crate::utils::custom_emoji::{build_custom_emoji_tags, EmojiSelection};
use crate::utils::text::utf16_to_utf8_index;
use dioxus::prelude::*;
use nostr_sdk::prelude::{EventBuilder, Kind, PublicKey};
pub use nostrblue_shared_ui::ports::{PendingImageAttachment, ShareKind, ShareTarget};
use std::sync::atomic::{AtomicU32, Ordering};

/// Counts the dialogs, so that two open at once do not share an element id.
static NEXT_TEXTAREA_ID: AtomicU32 = AtomicU32::new(0);

fn share_kind_icon(kind: ShareKind) -> Element {
    match kind {
        ShareKind::Podcast | ShareKind::PodcastEpisode => {
            rsx! { RssIcon { class: "w-6 h-6 text-white" } }
        }
        ShareKind::MusicAlbum | ShareKind::MusicTrack | ShareKind::RadioStation => {
            rsx! { MusicIcon { class: "w-6 h-6 text-white" } }
        }
        ShareKind::BibleVerse => rsx! { BookOpenIcon { class: "w-6 h-6 text-white" } },
        ShareKind::QuranAyah => rsx! { QuranIcon { class: "w-6 h-6 text-white".to_string() } },
        ShareKind::Group | ShareKind::Repository | ShareKind::Event(_) => {
            rsx! { ShareIcon { class: "w-6 h-6 text-white" } }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ShareMode {
    Main,
    Nostr,
    Dm,
    ImageCard,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct QuoteCardTheme {
    id: &'static str,
    label: &'static str,
    bg_start: &'static str,
    bg_end: &'static str,
    card_fill: &'static str,
    border_color: &'static str,
    text_color: &'static str,
    muted_color: &'static str,
    accent_color: &'static str,
}

const QUOTE_CARD_THEMES: &[QuoteCardTheme] = &[
    QuoteCardTheme {
        id: "midnight",
        label: "Midnight",
        bg_start: "#0B1120",
        bg_end: "#1E293B",
        card_fill: "#111827",
        border_color: "#334155",
        text_color: "#F8FAFC",
        muted_color: "#94A3B8",
        accent_color: "#38BDF8",
    },
    QuoteCardTheme {
        id: "daylight",
        label: "Daylight",
        bg_start: "#F8FAFC",
        bg_end: "#E2E8F0",
        card_fill: "#FFFFFF",
        border_color: "#CBD5E1",
        text_color: "#0F172A",
        muted_color: "#475569",
        accent_color: "#2563EB",
    },
    QuoteCardTheme {
        id: "amber",
        label: "Bitcoin Amber",
        bg_start: "#1C140D",
        bg_end: "#2B1B0E",
        card_fill: "#23170D",
        border_color: "#78350F",
        text_color: "#FEF3C7",
        muted_color: "#D97706",
        accent_color: "#F59E0B",
    },
    QuoteCardTheme {
        id: "violet",
        label: "Nostr Violet",
        bg_start: "#1E1B4B",
        bg_end: "#3B0764",
        card_fill: "#241748",
        border_color: "#6D28D9",
        text_color: "#F5F3FF",
        muted_color: "#C4B5FD",
        accent_color: "#A78BFA",
    },
];

const QUOTE_CARD_WIDTH: u32 = 1200;
const QUOTE_CARD_HEIGHT: u32 = 720;

/// Escape text strictly for XML/SVG element bodies and attribute values,
/// stripping ASCII control characters (except tab/newline) so output is always
/// well-formed XML.
fn xml_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if c.is_control() && c != '\n' && c != '\t' => {}
            c => out.push(c),
        }
    }
    out
}

/// Word-wrap `text` into at most `max_lines` lines of `max_chars` characters,
/// preserving explicit line breaks and hard-breaking overlong unspaced tokens
/// (such as URLs or bech32 identifiers) with a trailing `…` when truncated.
fn wrap_quote_lines(text: &str, max_chars: usize, max_lines: usize) -> Vec<String> {
    let safe_max_chars = max_chars.max(4);
    let safe_max_lines = max_lines.max(1);
    let mut lines: Vec<String> = Vec::new();
    let mut truncated = false;

    'outer: for raw_para in text.replace("\r\n", "\n").split('\n') {
        let para = raw_para.trim();
        if para.is_empty() {
            if !lines.is_empty() && lines.last().is_some_and(|l| !l.is_empty()) {
                if lines.len() >= safe_max_lines {
                    truncated = true;
                    break 'outer;
                }
                lines.push(String::new());
            }
            continue;
        }
        let mut current = String::new();
        for word in para.split_whitespace() {
            let word_len = word.chars().count();
            if word_len > safe_max_chars {
                if !current.is_empty() {
                    if lines.len() >= safe_max_lines {
                        truncated = true;
                        break 'outer;
                    }
                    lines.push(std::mem::take(&mut current));
                }
                let mut chars = word.chars();
                loop {
                    let chunk: String = chars.by_ref().take(safe_max_chars).collect();
                    if chunk.is_empty() {
                        break;
                    }
                    if lines.len() >= safe_max_lines {
                        truncated = true;
                        break 'outer;
                    }
                    let chunk_len = chunk.chars().count();
                    if chunk_len == safe_max_chars {
                        lines.push(chunk);
                    } else {
                        current = chunk;
                    }
                }
                continue;
            }
            let next_len = if current.is_empty() {
                word_len
            } else {
                current.chars().count() + 1 + word_len
            };
            if next_len > safe_max_chars && !current.is_empty() {
                if lines.len() >= safe_max_lines {
                    truncated = true;
                    break 'outer;
                }
                lines.push(std::mem::take(&mut current));
            }
            if !current.is_empty() {
                current.push(' ');
            }
            current.push_str(word);
        }
        if !current.is_empty() {
            if lines.len() >= safe_max_lines {
                truncated = true;
                break 'outer;
            }
            lines.push(current);
        }
    }

    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    if truncated
        && let Some(last) = lines.last_mut()
        && !last.ends_with('…')
    {
        if last.chars().count() >= safe_max_chars {
            let shortened: String = last.chars().take(safe_max_chars.saturating_sub(1)).collect();
            *last = format!("{shortened}…");
        } else {
            last.push('…');
        }
    }
    lines
}

struct QuoteCardParams<'a> {
    author_name: &'a str,
    author_handle: &'a str,
    timestamp: Option<&'a str>,
    body_text: &'a str,
    footer_ref: &'a str,
}

fn build_note_quote_card_svg(params: &QuoteCardParams<'_>, theme: &QuoteCardTheme) -> String {
    let body_lines = wrap_quote_lines(params.body_text, 56, 8);
    let font_size: i32 = if body_lines.len() <= 3 {
        36
    } else if body_lines.len() <= 5 {
        31
    } else {
        26
    };
    let line_height = font_size + 14;
    let body_start_y: i32 = 246;

    let mut body_svg = String::new();
    for (idx, line) in body_lines.iter().enumerate() {
        if line.is_empty() {
            continue;
        }
        let y = body_start_y + (idx as i32) * line_height;
        body_svg.push_str(&format!(
            r#"  <text x="104" y="{y}" font-family="system-ui, -apple-system, 'Segoe UI', sans-serif" font-size="{font_size}" fill="{color}">{text}</text>
"#,
            color = theme.text_color,
            text = xml_escape(line),
        ));
    }

    let author_name_trimmed: String = params.author_name.trim().chars().take(42).collect();
    let author_handle_trimmed: String = params.author_handle.trim().chars().take(52).collect();
    let initial: String = author_name_trimmed
        .chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "N".to_string());
    let timestamp_svg = match params.timestamp.map(str::trim).filter(|t| !t.is_empty()) {
        Some(ts) => format!(
            r#"  <text x="1096" y="148" text-anchor="end" font-family="system-ui, -apple-system, sans-serif" font-size="22" fill="{muted}">{ts_esc}</text>"#,
            muted = theme.muted_color,
            ts_esc = xml_escape(ts),
        ),
        None => String::new(),
    };
    let footer_ref_trimmed: String = params.footer_ref.trim().chars().take(58).collect();

    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">
  <defs>
    <linearGradient id="nb-quote-bg" x1="0%" y1="0%" x2="100%" y2="100%">
      <stop offset="0%" stop-color="{bg0}" />
      <stop offset="100%" stop-color="{bg1}" />
    </linearGradient>
  </defs>
  <rect width="{w}" height="{h}" fill="url(#nb-quote-bg)" rx="32" />
  <rect x="52" y="52" width="1096" height="616" rx="24" fill="{card}" stroke="{border}" stroke-width="2" />
  <circle cx="136" cy="136" r="34" fill="{accent}" fill-opacity="0.18" stroke="{accent}" stroke-width="2" />
  <text x="136" y="147" text-anchor="middle" font-family="system-ui, -apple-system, sans-serif" font-weight="700" font-size="30" fill="{accent}">{initial_esc}</text>
  <text x="190" y="131" font-family="system-ui, -apple-system, sans-serif" font-weight="700" font-size="28" fill="{text}">{author_esc}</text>
  <text x="190" y="162" font-family="ui-monospace, SFMono-Regular, Menlo, monospace" font-size="20" fill="{muted}">{handle_esc}</text>
{timestamp_svg}
  <line x1="104" y1="194" x2="1096" y2="194" stroke="{border}" stroke-opacity="0.7" stroke-width="1.5" />
{body_svg}  <line x1="104" y1="586" x2="1096" y2="586" stroke="{border}" stroke-opacity="0.7" stroke-width="1.5" />
  <text x="104" y="632" font-family="system-ui, -apple-system, sans-serif" font-weight="700" font-size="22" fill="{accent}">nostr.blue</text>
  <text x="1096" y="632" text-anchor="end" font-family="ui-monospace, SFMono-Regular, Menlo, monospace" font-size="18" fill="{muted}">{footer_esc}</text>
</svg>"##,
        w = QUOTE_CARD_WIDTH,
        h = QUOTE_CARD_HEIGHT,
        bg0 = theme.bg_start,
        bg1 = theme.bg_end,
        card = theme.card_fill,
        border = theme.border_color,
        accent = theme.accent_color,
        text = theme.text_color,
        muted = theme.muted_color,
        initial_esc = xml_escape(&initial),
        author_esc = xml_escape(&author_name_trimmed),
        handle_esc = xml_escape(&author_handle_trimmed),
        timestamp_svg = timestamp_svg,
        body_svg = body_svg,
        footer_esc = xml_escape(&footer_ref_trimmed),
    )
}

#[cfg(all(feature = "web", target_arch = "wasm32"))]
async fn rasterize_svg_to_png_web(svg: &str, width: u32, height: u32) -> Result<Vec<u8>, String> {
    use wasm_bindgen::{closure::Closure, JsCast, JsValue};
    use wasm_bindgen_futures::JsFuture;

    let window = web_sys::window().ok_or("No browser window available")?;
    let document = window.document().ok_or("No document available")?;

    let obj_url = crate::platform::download::create_object_url(
        svg.as_bytes(),
        "image/svg+xml;charset=utf-8",
    )
    .ok_or("Failed to allocate SVG object URL")?;

    let img_el = document
        .create_element("img")
        .map_err(|e| format!("Failed to create img element: {e:?}"))?;
    let load_promise = js_sys::Promise::new(&mut |resolve, reject| {
        let on_load = Closure::once_into_js(move || {
            let _ = resolve.call0(&JsValue::NULL);
        });
        let reject_for_err = reject.clone();
        let on_err = Closure::once_into_js(move || {
            let _ = reject_for_err.call1(
                &JsValue::NULL,
                &JsValue::from_str("Failed to decode SVG for PNG export"),
            );
        });
        let _ = js_sys::Reflect::set(&img_el, &JsValue::from_str("onload"), &on_load);
        let _ = js_sys::Reflect::set(&img_el, &JsValue::from_str("onerror"), &on_err);
        if let Err(e) = img_el.set_attribute("src", &obj_url) {
            let _ = reject.call1(&JsValue::NULL, &e);
        }
    });

    let load_res = JsFuture::from(load_promise).await;
    crate::platform::download::revoke_object_url(Some(&obj_url));
    load_res.map_err(|e| format!("SVG render error: {e:?}"))?;

    let canvas: web_sys::HtmlCanvasElement = document
        .create_element("canvas")
        .map_err(|e| format!("Failed to create canvas: {e:?}"))?
        .dyn_into()
        .map_err(|_| "Canvas cast failed".to_string())?;
    canvas.set_width(width);
    canvas.set_height(height);
    let ctx: web_sys::CanvasRenderingContext2d = canvas
        .get_context("2d")
        .map_err(|e| format!("Canvas 2D context error: {e:?}"))?
        .and_then(|c| c.dyn_into().ok())
        .ok_or("Canvas 2D context unavailable")?;

    let draw_fn: js_sys::Function = js_sys::Reflect::get(&ctx, &JsValue::from_str("drawImage"))
        .map_err(|e| format!("drawImage missing: {e:?}"))?
        .dyn_into()
        .map_err(|_| "drawImage is not callable".to_string())?;
    let args = js_sys::Array::new();
    args.push(&img_el);
    args.push(&JsValue::from_f64(0.0));
    args.push(&JsValue::from_f64(0.0));
    args.push(&JsValue::from_f64(f64::from(width)));
    args.push(&JsValue::from_f64(f64::from(height)));
    draw_fn
        .apply(&ctx, &args)
        .map_err(|e| format!("Canvas drawImage failed: {e:?}"))?;

    let blob_promise = js_sys::Promise::new(&mut |resolve, reject| {
        let reject_cb = reject.clone();
        let cb = Closure::once_into_js(move |blob_val: JsValue| {
            if blob_val.is_null() || blob_val.is_undefined() {
                let _ = reject_cb.call1(
                    &JsValue::NULL,
                    &JsValue::from_str("canvas.toBlob returned null"),
                );
            } else {
                let _ = resolve.call1(&JsValue::NULL, &blob_val);
            }
        });
        let cb_fn: &js_sys::Function = cb.unchecked_ref();
        if let Err(e) = canvas.to_blob_with_type(cb_fn, "image/png") {
            let _ = reject.call1(&JsValue::NULL, &e);
        }
    });
    let blob_val = JsFuture::from(blob_promise)
        .await
        .map_err(|e| format!("PNG export failed: {e:?}"))?;
    let blob: web_sys::Blob = blob_val
        .dyn_into()
        .map_err(|_| "toBlob result is not a Blob".to_string())?;
    let ab_val = JsFuture::from(blob.array_buffer())
        .await
        .map_err(|e| format!("PNG buffer read failed: {e:?}"))?;
    let uint8 = js_sys::Uint8Array::new(&ab_val);
    let mut bytes = vec![0u8; uint8.length() as usize];
    uint8.copy_to(&mut bytes);
    Ok(bytes)
}

#[cfg(all(feature = "web", target_arch = "wasm32"))]
fn render_quote_card_png_button(
    svg_for_png_dl: String,
    is_exporting: bool,
    mut exporting_png: Signal<bool>,
    mut card_status: Signal<Option<Result<String, String>>>,
) -> Element {
    rsx! {
        button {
            r#type: "button",
            disabled: is_exporting,
            class: "flex-1 inline-flex items-center justify-center gap-2 px-4 py-2 rounded-lg bg-primary text-primary-foreground text-sm font-semibold hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer",
            onclick: move |_| {
                if *exporting_png.peek() {
                    return;
                }
                let svg_text = svg_for_png_dl.clone();
                exporting_png.set(true);
                card_status.set(None);
                spawn(async move {
                    match rasterize_svg_to_png_web(&svg_text, QUOTE_CARD_WIDTH, QUOTE_CARD_HEIGHT)
                        .await
                    {
                        Ok(png_bytes) => {
                            match crate::platform::download::save_bytes(
                                "nostr-quote-card.png",
                                &png_bytes,
                                "image/png",
                            ) {
                                Ok(()) => card_status.set(Some(Ok(
                                    "Quote card PNG downloaded".to_string(),
                                ))),
                                Err(e) => card_status.set(Some(Err(e))),
                            }
                        }
                        Err(e) => card_status.set(Some(Err(e))),
                    }
                    exporting_png.set(false);
                });
            },
            DownloadIcon { class: "w-4 h-4".to_string() }
            if is_exporting { "Exporting PNG…" } else { "Download PNG" }
        }
    }
}

#[cfg(not(all(feature = "web", target_arch = "wasm32")))]
fn render_quote_card_png_button(
    _svg_for_png_dl: String,
    _is_exporting: bool,
    _exporting_png: Signal<bool>,
    _card_status: Signal<Option<Result<String, String>>>,
) -> Element {
    rsx! {}
}

/// Which link is shown and copied: the page, or the thing's Nostr reference.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Link {
    Web,
    Nostr,
}

/// The caret's place in the text area, as an offset into its text in bytes.
fn caret_offset(textarea_id: &str, text: &str) -> usize {
    utf16_to_utf8_index(text, caret_utf16(textarea_id).unwrap_or(0))
}

#[cfg(feature = "web")]
fn caret_utf16(textarea_id: &str) -> Option<usize> {
    use wasm_bindgen::JsCast;

    let window = web_sys::window()?;
    let document = window.document()?;
    let element = document.get_element_by_id(textarea_id)?;
    let textarea = element.dyn_ref::<web_sys::HtmlTextAreaElement>()?;
    textarea
        .selection_start()
        .ok()
        .flatten()
        .map(|at| at as usize)
}

#[cfg(not(feature = "web"))]
fn caret_utf16(_textarea_id: &str) -> Option<usize> {
    None
}

/// Put `text` at the caret; `spaced` sets a space before it when something is
/// already there, and one after.
fn insert(mut into: Signal<String>, mut caret: Signal<usize>, text: String, spaced: bool) {
    let mut current = into.read().clone();
    let wanted = (*caret.read()).min(current.len());
    let at = if current.is_char_boundary(wanted) {
        wanted
    } else {
        (0..=wanted)
            .rev()
            .find(|&i| current.is_char_boundary(i))
            .unwrap_or(0)
    };
    let piece = if spaced {
        let lead = if at > 0
            && current[..at]
                .chars()
                .last()
                .is_some_and(|before| !before.is_whitespace())
        {
            " "
        } else {
            ""
        };
        format!("{lead}{text} ")
    } else {
        text
    };
    current.insert_str(at, &piece);
    caret.set(at + piece.len());
    into.set(current);
}

/// Add `text` after what is written, a space apart.
fn append(mut into: Signal<String>, text: &str, mut caret: Signal<usize>) {
    let mut current = into.read().clone();
    if !current.is_empty() {
        current.push(' ');
    }
    current.push_str(text);
    caret.set(current.len());
    into.set(current);
}

/// Upload a pending image attachment to the user's Blossom server and register
/// its NIP-92 `imeta` metadata so the published note carries full image tags.
async fn upload_pending_image_to_blossom(
    attachment: PendingImageAttachment,
) -> Result<String, String> {
    let meta = crate::stores::blossom_store::upload_file_with_meta(
        attachment.bytes,
        attachment.content_type.clone(),
        None,
    )
    .await?;
    let url = meta.url.clone();
    let mut imeta: crate::stores::media::imeta::ImetaAttachment = meta.into();
    if imeta.dim.is_none() {
        imeta.dim = attachment.dim;
    }
    if imeta.alt.is_none() {
        imeta.alt = attachment.alt;
    }
    crate::stores::media::imeta::register_attachment(imeta);
    Ok(url)
}

fn format_dm_with_optional_image(base_message: String, image_url: Option<&str>) -> String {
    match image_url {
        Some(url) if !url.trim().is_empty() => format!("{base_message}\n\n{url}"),
        _ => base_message,
    }
}

/// Shares `target`. See the module.
#[component]
pub fn ShareModal(
    target: ShareTarget,
    /// Show the link as a QR code too, for the things met in person.
    #[props(default)]
    show_qr: bool,
    /// Optional author display name for the "Share as Image" quote card.
    #[props(default)]
    quote_author_name: Option<String>,
    /// Optional author handle or short npub for the "Share as Image" quote card.
    #[props(default)]
    quote_author_handle: Option<String>,
    /// Optional human-readable timestamp for the "Share as Image" quote card.
    #[props(default)]
    quote_timestamp: Option<String>,
    on_close: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    let mut share_mode = use_signal(|| ShareMode::Main);
    let mut link = use_signal(|| Link::Web);
    let mut quote_theme_idx = use_signal(|| 0usize);
    let exporting_png = use_signal(|| false);
    let mut card_status = use_signal(|| Option::<Result<String, String>>::None);
    let mut nostr_text = use_signal(String::new);
    let mut dm_recipient = use_signal(String::new);
    let mut is_publishing = use_signal(|| false);
    let mut uploading_attachment = use_signal(|| false);
    let mut uploaded_image_url = use_signal(|| Option::<String>::None);
    let mut include_dm_image = use_signal(|| target.pending_image_attachment.is_some());
    let mut dm_error = use_signal(|| Option::<String>::None);
    let mut nostr_error = use_signal(|| Option::<String>::None);
    let mut show_image_uploader = use_signal(|| false);
    let mut show_poll_modal = use_signal(|| false);
    let cursor_position = use_signal(|| 0usize);
    let textarea_id = use_signal(|| {
        format!(
            "share-textarea-{}",
            NEXT_TEXTAREA_ID.fetch_add(1, Ordering::Relaxed)
        )
    });
    let has_signer = *HAS_SIGNER.read();

    let shown_link = match (*link.read(), target.nostr_uri.as_deref()) {
        (Link::Nostr, Some(reference)) => reference.to_string(),
        _ => target.url.clone(),
    };
    let title = target.title.clone();
    let url = target.url.clone();
    let kind_label = target.kind.label();
    let kind_lower = kind_label.to_lowercase();
    let share_title = target.kind.title();
    let placeholder = target.kind.placeholder();
    // Owned, so that a handler can keep them.
    let passage = target.text.clone();
    let has_quote_card = passage.as_deref().is_some_and(|t| !t.trim().is_empty());
    let media_url = target.media_url.clone();
    let nostr_uri = target.nostr_uri.clone();
    let pending_image = target.pending_image_attachment.clone();
    let has_pending_image = pending_image.is_some();

    let handle_image_uploaded = move |media_url: String| {
        if !*is_publishing.read() {
            insert(nostr_text, cursor_position, media_url, true);
        }
    };
    let handle_emoji_selected = move |selection: EmojiSelection| {
        if !*is_publishing.read() {
            insert(nostr_text, cursor_position, selection.insertion_text(), false);
        }
    };
    let handle_gif_selected = move |gif_url: String| {
        if !*is_publishing.read() {
            insert(nostr_text, cursor_position, gif_url, true);
        }
    };
    let handle_poll_created = move |nevent_ref: String| {
        insert(nostr_text, cursor_position, nevent_ref, true);
        show_poll_modal.set(false);
    };
    let handle_share_to_nostr = move |_| {
        if *is_publishing.read() || !*HAS_SIGNER.read() {
            return;
        }
        let text = nostr_text.read().trim().to_string();
        if text.is_empty() {
            return;
        }
        is_publishing.set(true);
        spawn(async move {
            // A client check first, as every publish path does.
            if nostr_client::get_client().is_none() {
                log::error!("Client not initialized");
                nostr_error.set(Some("Failed to initialize Nostr client".to_string()));
                is_publishing.set(false);
                return;
            }
            let mut tags = build_custom_emoji_tags(&text);
            let imeta_tags = crate::stores::media::imeta::to_nostr_tags(
                crate::stores::media::imeta::take_imeta_tags_for(&text),
            );
            tags.extend(imeta_tags);
            let builder = EventBuilder::new(Kind::TextNote, &text).tags(tags);
            let posted = match crate::stores::publish_queue::signing::sign_event_builder(builder)
                .await
            {
                Ok(event) => {
                    crate::stores::publish_queue::enqueue(
                        event,
                        crate::stores::publish_queue::types::QueueEventType::Other(
                            "share".to_string(),
                        ),
                        None,
                        std::collections::HashMap::new(),
                    )
                    .await;
                    Ok(())
                }
                Err(e) => Err(format!("Failed to post to Nostr: {e}")),
            };
            match posted {
                Ok(()) => {
                    nostr_error.set(None);
                    nostr_text.set(String::new());
                    share_mode.set(ShareMode::Main);
                    on_close.call(());
                }
                Err(error) => {
                    log::error!("{error}");
                    nostr_error.set(Some(error));
                }
            }
            is_publishing.set(false);
        });
    };
    let handle_send_dm = {
        let target = target.clone();
        move |_| {
            if *is_publishing.read() || !*HAS_SIGNER.read() {
                return;
            }
            let recipient = dm_recipient.read().trim().to_string();
            if recipient.is_empty() {
                return;
            }
            is_publishing.set(true);
            let target = target.clone();
            spawn(async move {
                let recipient_hex = match PublicKey::parse(&recipient) {
                    Ok(pubkey) => pubkey.to_hex(),
                    Err(_) => {
                        log::error!("Invalid recipient pubkey supplied");
                        dm_error.set(Some(
                            "Invalid recipient. Please enter a valid npub or hex public key."
                                .to_string(),
                        ));
                        is_publishing.set(false);
                        return;
                    }
                };
                let attach_img = *include_dm_image.read();
                let dm_image_url = if attach_img {
                    if let Some(existing) = uploaded_image_url.read().clone() {
                        Some(existing)
                    } else if let Some(att) = target.pending_image_attachment.clone() {
                        match upload_pending_image_to_blossom(att).await {
                            Ok(img_url) => {
                                uploaded_image_url.set(Some(img_url.clone()));
                                Some(img_url)
                            }
                            Err(e) => {
                                log::error!("Failed to upload card attachment for DM: {e}");
                                dm_error.set(Some(format!("Failed to upload image to Blossom: {e}")));
                                is_publishing.set(false);
                                return;
                            }
                        }
                    } else {
                        None
                    }
                } else {
                    None
                };
                let message = format_dm_with_optional_image(
                    target.kind.dm_message(&target.url),
                    dm_image_url.as_deref(),
                );
                match dms::send_dm(recipient_hex.clone(), message).await {
                    Ok(_) => {
                        dm_error.set(None);
                        dm_recipient.set(String::new());
                        share_mode.set(ShareMode::Main);
                        on_close.call(());
                    }
                    Err(e) => {
                        log::error!("Failed to send DM to {recipient_hex}: {e}");
                        dm_error.set(Some(format!("Failed to send message: {e}")));
                    }
                }
                is_publishing.set(false);
            });
        }
    };
    // After an event in the text area: the caret is where it left it.
    let sync_caret = move |textarea_id: String| {
        if !*is_publishing.read() {
            let mut caret = cursor_position;
            let text = nostr_text.read().clone();
            caret.set(caret_offset(&textarea_id, &text));
        }
    };

    rsx! {
        Modal {
            open,
            size: ModalSize::Md,
            class: "max-h-[80vh] overflow-y-auto scrollbar-hide".to_string(),
            on_close: move |_| {
                if !*is_publishing.read() && !*uploading_attachment.read() {
                    on_close.call(());
                }
            },
            div { class: "sticky top-0 bg-card border-b border-border px-6 py-4 flex items-center justify-between z-10",
                div { class: "flex items-center gap-2",
                    if *share_mode.read() != ShareMode::Main {
                        button {
                            class: "text-muted-foreground hover:text-foreground transition p-1",
                            onclick: move |_| share_mode.set(ShareMode::Main),
                            ArrowLeftIcon { class: "w-4 h-4" }
                        }
                    }
                    ShareIcon { class: "w-5 h-5" }
                    DialogTitle { class: "text-lg font-semibold ml-2",
                        match *share_mode.read() {
                            ShareMode::Main => share_title.clone(),
                            ShareMode::Nostr => "Share to Nostr".to_string(),
                            ShareMode::Dm => "Send via DM".to_string(),
                            ShareMode::ImageCard => "Share as Image".to_string(),
                        }
                    }
                }
                button {
                    r#type: "button",
                    class: if *is_publishing.read() {
                        "p-1.5 rounded-full text-muted-foreground transition opacity-50 cursor-not-allowed"
                    } else {
                        "p-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                    },
                    disabled: *is_publishing.read(),
                    aria_label: "Close share modal",
                    onclick: move |_| on_close.call(()),
                    XIcon { class: "w-5 h-5".to_string() }
                }
            }
            div { class: "p-6 space-y-4",
                if *share_mode.read() == ShareMode::Main {
                    DialogDescription {
                        class: "sr-only",
                        "Sharing {title}, a {kind_label}"
                    }
                    if show_qr {
                        div { class: "flex flex-col items-center gap-3",
                            QrCodeSvg {
                                value: shown_link.clone(),
                                label: "A QR code with the link".to_string(),
                                class: "w-[200px] h-[200px]".to_string(),
                            }
                            if target.nostr_uri.is_some() {
                                div { class: "flex gap-1 border-b border-border",
                                    for (tab, name) in [(Link::Web, "Web URL"), (Link::Nostr, "Nostr")] {
                                        button {
                                            key: "{name}",
                                            r#type: "button",
                                            class: if *link.read() == tab {
                                                "px-3 py-2 text-sm font-medium text-primary border-b-2 border-primary -mb-px"
                                            } else {
                                                "px-3 py-2 text-sm text-muted-foreground hover:text-foreground transition -mb-px"
                                            },
                                            onclick: move |_| link.set(tab),
                                            "{name}"
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        div { class: "bg-accent rounded-lg p-4 flex items-center gap-3",
                            if let Some(image_url) = uploaded_image_url
                                .read()
                                .clone()
                                .or_else(|| target.image_url.clone())
                            {
                                img {
                                    src: "{image_url}",
                                    alt: "{title}",
                                    class: "w-12 h-12 rounded-lg object-cover shrink-0",
                                }
                            } else {
                                div { class: "w-12 h-12 bg-gradient-to-br from-purple-500 to-pink-500 rounded-lg flex items-center justify-center shrink-0",
                                    {share_kind_icon(target.kind)}
                                }
                            }
                            div { class: "flex-1 min-w-0",
                                p { class: "font-medium truncate", "{title}" }
                                p { class: "text-sm text-muted-foreground",
                                    if has_pending_image {
                                        "nostr.blue {kind_label} · Verse Card (.svg) ready"
                                    } else {
                                        "nostr.blue {kind_label}"
                                    }
                                }
                            }
                        }
                    }
                    div { class: "flex gap-2",
                        input {
                            class: "flex-1 px-3 py-2 bg-background border border-border rounded-lg text-sm text-muted-foreground truncate",
                            readonly: true,
                            value: "{shown_link}",
                            "aria-label": "The link",
                        }
                        CopyButton { value: shown_link.clone() }
                    }
                    div { class: "space-y-2",
                        p { class: "text-sm font-medium mb-3", "Choose how to share" }
                        if has_quote_card {
                            button {
                                r#type: "button",
                                class: "w-full flex items-start gap-3 p-3 rounded-lg border border-border hover:bg-accent transition cursor-pointer",
                                onclick: move |_| {
                                    card_status.set(None);
                                    share_mode.set(ShareMode::ImageCard);
                                },
                                ImageAltIcon { class: "w-5 h-5 text-blue-500 shrink-0 mt-0.5".to_string() }
                                div { class: "text-left",
                                    p { class: "font-medium", "Share as Image" }
                                    p { class: "text-xs text-muted-foreground",
                                        "Download a themed quote card"
                                    }
                                }
                            }
                        }
                        button {
                            class: if has_signer { "w-full flex items-start gap-3 p-3 rounded-lg border border-border hover:bg-accent transition" } else { "w-full flex items-start gap-3 p-3 rounded-lg border border-border opacity-50 cursor-not-allowed" },
                            onclick: move |_| share_mode.set(ShareMode::Nostr),
                            disabled: !has_signer || *is_publishing.read(),
                            MessageCircleIcon { class: "w-5 h-5 text-purple-500 shrink-0 mt-0.5" }
                            div { class: "text-left",
                                p { class: "font-medium", "Share to Nostr" }
                                p { class: "text-xs text-muted-foreground",
                                    if has_signer { "Post about this {kind_lower}" } else { "Login required" }
                                }
                            }
                        }
                        button {
                            class: if has_signer { "w-full flex items-start gap-3 p-3 rounded-lg border border-border hover:bg-accent transition" } else { "w-full flex items-start gap-3 p-3 rounded-lg border border-border opacity-50 cursor-not-allowed" },
                            onclick: move |_| share_mode.set(ShareMode::Dm),
                            disabled: !has_signer || *is_publishing.read(),
                            SendIcon { class: "w-5 h-5 text-pink-500 shrink-0 mt-0.5" }
                            div { class: "text-left",
                                p { class: "font-medium", "Share via DM" }
                                p { class: "text-xs text-muted-foreground",
                                    if has_signer { "Send privately to someone" } else { "Login required" }
                                }
                            }
                        }
                    }
                }
                if *share_mode.read() == ShareMode::ImageCard
                    && let Some(ref quote_body) = passage
                {
                    {
                        let active_theme_idx = (*quote_theme_idx.read()).min(QUOTE_CARD_THEMES.len() - 1);
                        let theme = &QUOTE_CARD_THEMES[active_theme_idx];
                        let author_name = quote_author_name
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or(&title);
                        let author_handle = quote_author_handle
                            .as_deref()
                            .filter(|s| !s.trim().is_empty())
                            .or(nostr_uri.as_deref())
                            .unwrap_or(&url);
                        let footer_ref = nostr_uri.as_deref().unwrap_or(&url);
                        let svg = build_note_quote_card_svg(
                            &QuoteCardParams {
                                author_name,
                                author_handle,
                                timestamp: quote_timestamp.as_deref(),
                                body_text: quote_body,
                                footer_ref,
                            },
                            theme,
                        );
                        let svg_data_uri = {
                            use base64::Engine as _;
                            format!(
                                "data:image/svg+xml;base64,{}",
                                base64::engine::general_purpose::STANDARD.encode(svg.as_bytes())
                            )
                        };
                        let svg_for_png_dl = svg.clone();
                        let svg_for_svg_dl = svg;
                        let is_exporting = *exporting_png.read();
                        rsx! {
                            div { class: "space-y-4",
                                div { class: "rounded-xl overflow-hidden border border-border bg-muted/30 shadow-xs",
                                    img {
                                        src: "{svg_data_uri}",
                                        alt: "Quote card preview",
                                        class: "w-full h-auto block",
                                    }
                                }
                                div { class: "flex flex-wrap items-center gap-2",
                                    span { class: "text-xs font-medium text-muted-foreground mr-1", "Theme:" }
                                    for (idx, theme_opt) in QUOTE_CARD_THEMES.iter().enumerate() {
                                        button {
                                            key: "{theme_opt.id}",
                                            r#type: "button",
                                            class: if active_theme_idx == idx {
                                                "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-semibold border border-primary bg-primary/10 text-foreground transition cursor-pointer"
                                            } else {
                                                "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium border border-border bg-background hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer"
                                            },
                                            onclick: move |_| {
                                                quote_theme_idx.set(idx);
                                                card_status.set(None);
                                            },
                                            span {
                                                class: "w-3 h-3 rounded-full border border-border/80 shrink-0",
                                                style: "background: linear-gradient(135deg, {theme_opt.bg_start}, {theme_opt.accent_color});",
                                            }
                                            "{theme_opt.label}"
                                        }
                                    }
                                }
                                div { class: "flex flex-wrap gap-2",
                                    {render_quote_card_png_button(
                                        svg_for_png_dl,
                                        is_exporting,
                                        exporting_png,
                                        card_status,
                                    )}
                                    button {
                                        r#type: "button",
                                        disabled: is_exporting,
                                        class: if cfg!(all(feature = "web", target_arch = "wasm32")) {
                                            "inline-flex items-center justify-center gap-2 px-4 py-2 rounded-lg border border-border bg-background hover:bg-accent text-foreground text-sm font-medium disabled:opacity-50 transition cursor-pointer"
                                        } else {
                                            "flex-1 inline-flex items-center justify-center gap-2 px-4 py-2 rounded-lg bg-primary text-primary-foreground text-sm font-semibold hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer"
                                        },
                                        onclick: move |_| {
                                            match crate::platform::download::save_file(
                                                "nostr-quote-card.svg",
                                                &svg_for_svg_dl,
                                                "image/svg+xml",
                                            ) {
                                                Ok(()) => card_status.set(Some(Ok(
                                                    "Quote card SVG saved".to_string(),
                                                ))),
                                                Err(e) => card_status.set(Some(Err(e))),
                                            }
                                        },
                                        DownloadIcon { class: "w-4 h-4".to_string() }
                                        "Download SVG"
                                    }
                                }
                                if let Some(ref status) = *card_status.read() {
                                    match status {
                                        Ok(msg) => rsx! {
                                            p { class: "text-xs text-emerald-600 dark:text-emerald-400", "{msg}" }
                                        },
                                        Err(err) => rsx! {
                                            p { class: "text-xs text-destructive", "{err}" }
                                        },
                                    }
                                }
                            }
                        }
                    }
                }
                if *share_mode.read() == ShareMode::Nostr {
                    div { class: "space-y-3",
                        if *show_image_uploader.read() {
                            div { class: "mb-3",
                                MediaUploader {
                                    on_upload: handle_image_uploaded,
                                    button_label: "Upload Media",
                                }
                            }
                        }
                        label { class: "text-sm font-medium", "Compose your note" }
                        textarea {
                            id: "{textarea_id}",
                            class: if *is_publishing.read() {
                                "w-full min-h-[120px] p-3 bg-muted border border-border rounded-lg resize-none cursor-not-allowed opacity-70"
                            } else {
                                "w-full min-h-[120px] p-3 bg-background border border-border rounded-lg resize-none focus:outline-hidden focus:ring-2 focus:ring-primary"
                            },
                            placeholder: "{placeholder}",
                            value: "{nostr_text}",
                            disabled: *is_publishing.read(),
                            oninput: move |e| {
                                if *is_publishing.read() {
                                    return;
                                }
                                nostr_text.set(e.value().to_string());
                                nostr_error.set(None);
                                sync_caret(textarea_id.read().clone());
                            },
                            onclick: move |_| sync_caret(textarea_id.read().clone()),
                            onkeyup: move |_| sync_caret(textarea_id.read().clone()),
                        }
                        if let Some(error) = nostr_error.read().as_ref() {
                            div { class: "mt-2 p-2 bg-red-500/10 border border-red-500/20 rounded text-sm text-red-500",
                                "{error}"
                            }
                        }
                        div { class: "flex flex-wrap gap-2",
                            if let (Some(passage), Some(button)) = (passage, target.kind.passage_button()) {
                                button {
                                    class: "px-3 py-1.5 text-sm border border-border rounded-md hover:bg-accent transition flex items-center gap-1",
                                    disabled: *is_publishing.read(),
                                    onclick: move |_| {
                                        let quoted = format!("{passage}\n\n— {}", title.clone());
                                        let mut current = nostr_text.read().clone();
                                        if !current.is_empty() {
                                            current.push_str("\n\n");
                                        }
                                        current.push_str(&quoted);
                                        let mut caret = cursor_position;
                                        caret.set(current.len());
                                        nostr_text.set(current);
                                    },
                                    BookOpenIcon { class: "w-3 h-3" }
                                    "{button}"
                                }
                            }
                            button {
                                class: "px-3 py-1.5 text-sm border border-border rounded-md hover:bg-accent transition flex items-center gap-1",
                                disabled: *is_publishing.read(),
                                onclick: move |_| append(nostr_text, &url, cursor_position),
                                Link2Icon { class: "w-3 h-3" }
                                "Add Link"
                            }
                            if let Some(attachment) = pending_image.clone() {
                                button {
                                    r#type: "button",
                                    class: "px-3 py-1.5 text-sm border border-border rounded-md hover:bg-accent transition flex items-center gap-1 disabled:opacity-50",
                                    disabled: *is_publishing.read() || *uploading_attachment.read(),
                                    onclick: move |_| {
                                        if *is_publishing.read() || *uploading_attachment.read() {
                                            return;
                                        }
                                        if let Some(existing_url) = uploaded_image_url.read().clone() {
                                            append(nostr_text, &existing_url, cursor_position);
                                            return;
                                        }
                                        let att = attachment.clone();
                                        uploading_attachment.set(true);
                                        nostr_error.set(None);
                                        spawn(async move {
                                            match upload_pending_image_to_blossom(att).await {
                                                Ok(img_url) => {
                                                    uploaded_image_url.set(Some(img_url.clone()));
                                                    append(nostr_text, &img_url, cursor_position);
                                                }
                                                Err(e) => {
                                                    log::error!("Blossom verse card upload failed: {e}");
                                                    nostr_error.set(Some(format!(
                                                        "Failed to upload image to Blossom: {e}"
                                                    )));
                                                }
                                            }
                                            uploading_attachment.set(false);
                                        });
                                    },
                                    ImageAltIcon { class: "w-3 h-3".to_string() }
                                    if *uploading_attachment.read() {
                                        "Uploading..."
                                    } else {
                                        "Add Image"
                                    }
                                }
                            }
                            if let Some(media_url) = media_url {
                                button {
                                    class: "px-3 py-1.5 text-sm border border-border rounded-md hover:bg-accent transition flex items-center gap-1",
                                    disabled: *is_publishing.read(),
                                    onclick: move |_| append(nostr_text, &media_url, cursor_position),
                                    FileVideoIcon { class: "w-3 h-3" }
                                    "Media URL"
                                }
                            }
                            if let Some(reference) = nostr_uri {
                                button {
                                    class: "px-3 py-1.5 text-sm border border-border rounded-md hover:bg-accent transition flex items-center gap-1",
                                    disabled: *is_publishing.read(),
                                    onclick: move |_| append(nostr_text, &reference, cursor_position),
                                    HashIcon { class: "w-3 h-3" }
                                    "Nostr Event"
                                }
                            }
                        }
                        div { class: "flex items-center gap-2",
                            button {
                                class: if *is_publishing.read() {
                                    "p-2 rounded-full opacity-50 cursor-not-allowed"
                                } else if *show_image_uploader.read() {
                                    "p-2 rounded-full bg-primary text-primary-foreground transition"
                                } else {
                                    "p-2 rounded-full hover:bg-accent transition"
                                },
                                title: "Add media",
                                aria_label: "Add media",
                                disabled: *is_publishing.read(),
                                onclick: move |_| {
                                    if !*is_publishing.read() {
                                        let shown = *show_image_uploader.read();
                                        show_image_uploader.set(!shown);
                                    }
                                },
                                CameraIcon { class: "w-5 h-5" }
                            }
                            if !*is_publishing.read() {
                                EmojiPicker {
                                    on_emoji_selected: handle_emoji_selected,
                                    icon_only: true,
                                }
                                GifPicker {
                                    on_gif_selected: handle_gif_selected,
                                    icon_only: true,
                                }
                            }
                            button {
                                class: if *is_publishing.read() {
                                    "p-2 rounded-full opacity-50 cursor-not-allowed"
                                } else {
                                    "p-2 rounded-full hover:bg-accent transition"
                                },
                                title: "Create poll",
                                aria_label: "Create poll",
                                disabled: *is_publishing.read(),
                                onclick: move |_| show_poll_modal.set(true),
                                BarChartIcon { class: "w-5 h-5" }
                            }
                        }
                        button {
                            class: if nostr_text.read().trim().is_empty() || *is_publishing.read() { "w-full px-4 py-2 bg-muted text-muted-foreground rounded-lg cursor-not-allowed flex items-center justify-center gap-2" } else { "w-full px-4 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition flex items-center justify-center gap-2" },
                            onclick: handle_share_to_nostr,
                            disabled: nostr_text.read().trim().is_empty() || *is_publishing.read(),
                            MessageCircleIcon { class: "w-4 h-4" }
                            span {
                                if *is_publishing.read() {
                                    "Posting..."
                                } else {
                                    "Post to Nostr"
                                }
                            }
                        }
                    }
                }
                if *share_mode.read() == ShareMode::Dm {
                    div { class: "space-y-3",
                        div {
                            label { class: "text-sm font-medium", "Send to npub or hex pubkey" }
                            input {
                                class: "w-full mt-2 p-3 bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-primary",
                                r#type: "text",
                                placeholder: "npub1... or hex pubkey",
                                value: "{dm_recipient}",
                                oninput: move |e| {
                                    dm_recipient.set(e.value().to_string());
                                    dm_error.set(None);
                                },
                            }
                            if let Some(error) = dm_error.read().as_ref() {
                                div { class: "mt-2 p-2 bg-red-500/10 border border-red-500/20 rounded text-sm text-red-500",
                                    "{error}"
                                }
                            }
                        }
                        if has_pending_image {
                            label { class: "flex items-center gap-2.5 p-3 rounded-lg bg-muted/40 border border-border/70 cursor-pointer text-sm",
                                input {
                                    r#type: "checkbox",
                                    class: "rounded border-border",
                                    checked: *include_dm_image.read(),
                                    disabled: *is_publishing.read(),
                                    onchange: move |e| include_dm_image.set(e.checked()),
                                }
                                span { class: "text-foreground",
                                    if uploaded_image_url.read().is_some() {
                                        "Include Verse Card image"
                                    } else {
                                        "Include Verse Card image (uploads to Blossom)"
                                    }
                                }
                            }
                        }
                        button {
                            class: if dm_recipient.read().trim().is_empty() || *is_publishing.read() { "w-full px-4 py-2 bg-muted text-muted-foreground rounded-lg cursor-not-allowed flex items-center justify-center gap-2" } else { "w-full px-4 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition flex items-center justify-center gap-2" },
                            onclick: handle_send_dm,
                            disabled: dm_recipient.read().trim().is_empty() || *is_publishing.read(),
                            SendIcon { class: "w-4 h-4" }
                            span {
                                if *is_publishing.read() {
                                    "Sending..."
                                } else {
                                    "Send Message"
                                }
                            }
                        }
                    }
                }
            }
        }
        PollCreatorModal { show: show_poll_modal, on_poll_created: handle_poll_created }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The words around a thing follow from its kind: an episode is an
    /// episode in the title, in the placeholder and in a message, and the two
    /// passages have their own.
    #[test]
    fn the_words_follow_from_the_kind() {
        let episode = ShareKind::PodcastEpisode;
        assert_eq!(episode.title(), "Share Episode");
        assert_eq!(episode.placeholder(), "Share your thoughts about this episode...");
        assert_eq!(
            episode.dm_message("https://nostr.blue/x"),
            "Check out this episode on nostr.blue: https://nostr.blue/x"
        );
        assert_eq!(episode.passage_button(), None);
        assert_eq!(ShareKind::Event("Video").title(), "Share Video");
        assert_eq!(ShareKind::BibleVerse.title(), "Share Verses");
        assert_eq!(ShareKind::BibleVerse.passage_button(), Some("Add Verse"));
        assert_eq!(
            ShareKind::QuranAyah.dm_message("u"),
            "Check out this Quran passage on nostr.blue: u"
        );
    }

    /// A text goes in at the caret, with a space either side when it is a
    /// link and nothing when it is an emoji — and never inside a character.
    #[test]
    fn text_goes_in_at_the_caret() {
        in_runtime(|| {
            let text = Signal::new("ab".to_string());
            let mut caret = Signal::new(1usize);
            insert(text, caret, "https://x.y".to_string(), true);
            assert_eq!(*text.read(), "a https://x.y b");
            assert_eq!(*caret.read(), "a https://x.y ".len());
            insert(text, caret, "🙂".to_string(), false);
            assert_eq!(*text.read(), "a https://x.y 🙂b");
            append(text, "nostr:note1", caret);
            assert_eq!(*text.read(), "a https://x.y 🙂b nostr:note1");
            // A caret that points into the middle of the emoji moves to its start.
            caret.set("a https://x.y 🙂".len() - 1);
            insert(text, caret, "!".to_string(), false);
            assert_eq!(*text.read(), "a https://x.y !🙂b nostr:note1");
        });
    }

    #[test]
    fn dm_message_appends_blossom_image_url_when_attached() {
        let base = ShareKind::BibleVerse.dm_message("https://nostr.blue/faith/bible/BSB/JHN/3");
        assert_eq!(
            format_dm_with_optional_image(base.clone(), None),
            base
        );
        assert_eq!(
            format_dm_with_optional_image(
                base.clone(),
                Some("https://blossom.primal.net/abc123.svg")
            ),
            format!("{base}\n\nhttps://blossom.primal.net/abc123.svg")
        );
    }

    #[test]
    fn quote_card_xml_escaping_and_wrapping_are_safe_and_bounded() {
        assert_eq!(
            xml_escape("<script>alert(\"x\" & 'y')</script>\x07"),
            "&lt;script&gt;alert(&quot;x&quot; &amp; &apos;y&apos;)&lt;/script&gt;"
        );

        let wrapped = wrap_quote_lines("First line\nSecond line with many words that should wrap cleanly", 18, 3);
        assert_eq!(wrapped.len(), 3);
        assert_eq!(wrapped[0], "First line");
        assert!(wrapped[2].ends_with('…'));

        let long_token = "https://example.com/very-long-unspaced-segment-1234567890";
        let hard_wrapped = wrap_quote_lines(long_token, 20, 4);
        assert!(hard_wrapped.iter().all(|l| l.chars().count() <= 20));
        assert!(hard_wrapped.len() >= 2);

        let svg = build_note_quote_card_svg(
            &QuoteCardParams {
                author_name: "Alice <Admin> & Co",
                author_handle: "@alice@example.com",
                timestamp: Some("2026-01-01 12:00"),
                body_text: "Hello <world> & \"friends\" — 'nostr' works!",
                footer_ref: "nostr:note1abc",
            },
            &QUOTE_CARD_THEMES[0],
        );
        assert!(svg.starts_with("<svg "));
        assert!(svg.ends_with("</svg>"));
        assert!(svg.contains("Alice &lt;Admin&gt; &amp; Co"));
        assert!(svg.contains("Hello &lt;world&gt; &amp; &quot;friends&quot;"));
        assert!(svg.contains("nostr.blue"));
        assert!(!svg.contains("<world>"));
        assert!(!svg.contains("<Admin>"));
    }

    fn in_runtime(body: impl FnOnce()) {
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let runtime = vdom.runtime();
        let _guard = dioxus::core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(ScopeId::ROOT, body);
    }
}
