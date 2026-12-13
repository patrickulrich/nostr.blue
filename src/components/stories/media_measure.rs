//! DOM measurement shared by the story composer and viewer.
//!
//! Two questions need the browser: the intrinsic pixel size of a media
//! element (so a story can carry `dim` and stickers can be placed against
//! the picture), and whether the engine supports container query units
//! (so the stage frame can derive both of its dimensions from the media's
//! aspect ratio instead of clamping one axis).

use dioxus::prelude::*;
use std::sync::atomic::{AtomicU8, Ordering};

/// 0 = not yet detected, 1 = supported, 2 = unsupported.
static CONTAINER_QUERIES: AtomicU8 = AtomicU8::new(0);

/// The intrinsic pixel size of the image or video element with `id`:
/// `naturalWidth`/`naturalHeight` for an image, `videoWidth`/`videoHeight`
/// for a video. `None` when the element is missing or has not loaded.
/// Never reads a bounding box: a box is the layout, not the media.
pub async fn measure_media(id: &str) -> Option<(u32, u32)> {
    let script = format!(
        "const el=document.getElementById({id});\
         if(!el)return null;\
         const w=el.naturalWidth||el.videoWidth||0,h=el.naturalHeight||el.videoHeight||0;\
         return (w>0&&h>0)?[w,h]:null;",
        id = serde_json::to_string(id).unwrap_or_default(),
    );
    let value = document::eval(&script).await.ok()?;
    let dims = value.as_array()?;
    let width = u32::try_from(dims.first()?.as_u64()?).ok()?;
    let height = u32::try_from(dims.get(1)?.as_u64()?).ok()?;
    Some((width, height))
}

/// Detect container query unit support once (`cqh`): every later call is a
/// cache hit. When unsupported, one log line is emitted so the fallback
/// frame is explainable from the console.
pub async fn supports_container_queries() -> bool {
    if let Some(known) = container_queries_detected() {
        return known;
    }
    let supported = document::eval(r#"return CSS.supports("width: 1cqh")"#)
        .await
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !supported {
        log::info!("Stories: container query units unsupported; stage frame falls back to the clamping layout");
    }
    CONTAINER_QUERIES.store(if supported { 1 } else { 2 }, Ordering::Release);
    supported
}

/// `Some(known)` once detection has run.
fn container_queries_detected() -> Option<bool> {
    match CONTAINER_QUERIES.load(Ordering::Acquire) {
        1 => Some(true),
        2 => Some(false),
        _ => None,
    }
}

/// Synchronous read for the frame. Until detection has run, support is
/// assumed: every target engine (Chromium, Android WebView, WebKitGTK)
/// has shipped container query units since 2023, so the honest fallback
/// would only ever flash for a frame.
pub fn container_queries_supported() -> bool {
    container_queries_detected().unwrap_or(true)
}
