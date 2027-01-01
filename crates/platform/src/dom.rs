//! Small things the page is asked directly, each written once: what a
//! pointer event landed on, a video's current frame as an image, a field's
//! text selected, an element focused.

/// Elements a click inside a card's body belongs to — a link, a form
/// control, a disclosure summary, media, anything marked interactive — so
/// the card's own on-click leaves the click to it.
pub const INTERACTIVE_ELEMENT_SELECTOR: &str = "a, button, input, textarea, select, summary, [role='button'], [role='link'], [contenteditable='true'], video, audio, iframe, [data-interactive]";

/// The same, for a card that is itself a button or a link. Its root
/// carries `data-card-root` and is left out: a press on a control inside
/// the card belongs to that control, and only a press anywhere else is
/// the card's own. Without the exclusion every press inside the card
/// matched the card itself, and a card with a key press never got one.
pub const CONTROL_IN_CARD_SELECTOR: &str = "a, button, input, textarea, select, summary, [role='button']:not([data-card-root]), [role='link']:not([data-card-root]), [tabindex]:not([tabindex='-1']):not([data-card-root]), [contenteditable='true'], video, audio, iframe, [data-interactive]";

/// Whether the event's target is one of `selector`, or sits inside one.
#[cfg(feature = "web")]
pub fn target_matches(event: &web_sys::Event, selector: &str) -> bool {
    use wasm_bindgen::JsCast;
    event
        .target()
        .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
        .and_then(|element| element.closest(selector).ok().flatten())
        .is_some()
}

/// Whether the user currently has non-empty text selected in the browser window.
/// Used to avoid triggering card navigation when finishing a text-selection drag.
#[cfg(feature = "web")]
pub fn has_text_selection() -> bool {
    use wasm_bindgen::{JsCast, JsValue};
    let Some(win) = web_sys::window() else {
        return false;
    };
    let Ok(get_sel) = js_sys::Reflect::get(&win, &JsValue::from_str("getSelection")) else {
        return false;
    };
    let Ok(func) = get_sel.dyn_into::<js_sys::Function>() else {
        return false;
    };
    let Ok(sel) = func.call0(&win) else {
        return false;
    };
    if sel.is_null() || sel.is_undefined() {
        return false;
    }
    let Ok(to_str) = js_sys::Reflect::get(&sel, &JsValue::from_str("toString")) else {
        return false;
    };
    let Ok(to_str_fn) = to_str.dyn_into::<js_sys::Function>() else {
        return false;
    };
    to_str_fn
        .call0(&sel)
        .ok()
        .and_then(|v| v.as_string())
        .is_some_and(|s| !s.is_empty())
}

/// A `document::eval` script that smoothly centers the element with `element_id`
/// in the viewport (no-op if the element is not mounted).
pub fn scroll_into_view_script(element_id: &str) -> String {
    let element_id = crate::editor_dom::js_string_literal(element_id);
    format!(
        r#"
        (function() {{
            var el = document.getElementById({element_id});
            if (el && el.scrollIntoView) {{
                el.scrollIntoView({{ behavior: 'smooth', block: 'center' }});
            }}
        }})();
        "#
    )
}

/// A `document::eval` script that inspects a `<video>` element (`element_id`),
/// optionally seeks to a representative frame, draws it to a capped-resolution
/// offscreen `<canvas>`, and returns JSON:
/// `{ width, height, duration, posterBase64 }` (where `posterBase64` is raw
/// base64 JPEG bytes without the `data:` prefix, or `null` if the canvas is
/// CORS-tainted or no video frame is available).
///
/// `seek_secs`:
/// - `None`: if `currentTime < 0.05` and `duration > 0.35`, seeks briefly to
///   `Math.min(1.0, duration * 0.15)` to avoid capturing a fade-in black frame.
/// - `Some(s)` with `s < 0.0`: captures the exact current frame without seeking.
/// - `Some(s)` with `s >= 0.0`: seeks to `s` before capturing.
pub fn extract_video_upload_metadata_script(element_id: &str, seek_secs: Option<f64>) -> String {
    let element_id = crate::editor_dom::js_string_literal(element_id);
    let seek_expr = match seek_secs {
        None => "null".to_string(),
        Some(s) if s.is_finite() => format!("{s:.3}"),
        Some(_) => "-1".to_string(),
    };
    format!(
        r#"
        return (async function() {{
            const v = document.getElementById({element_id});
            if (!v) return null;
            const waitEvent = (el, ev, ms) => new Promise((resolve) => {{
                let done = false;
                const finish = () => {{ if (!done) {{ done = true; el.removeEventListener(ev, finish); resolve(); }} }};
                el.addEventListener(ev, finish, {{ once: true }});
                setTimeout(finish, ms);
            }});
            if (v.readyState < 1) {{
                await waitEvent(v, 'loadedmetadata', 2500);
            }}
            const width = v.videoWidth || 0;
            const height = v.videoHeight || 0;
            const duration = (typeof v.duration === 'number' && isFinite(v.duration) && v.duration > 0)
                ? v.duration
                : null;
            const reqSeek = {seek_expr};
            const prevTime = v.currentTime || 0;
            let didAutoSeek = false;
            try {{
                if (reqSeek === null) {{
                    if (prevTime < 0.05 && duration && duration > 0.35) {{
                        const target = Math.min(1.0, duration * 0.15);
                        v.currentTime = target;
                        didAutoSeek = true;
                        await waitEvent(v, 'seeked', 1800);
                    }}
                }} else if (reqSeek >= 0) {{
                    const target = duration ? Math.min(reqSeek, Math.max(0, duration - 0.05)) : reqSeek;
                    v.currentTime = target;
                    await waitEvent(v, 'seeked', 1800);
                }}
                if (v.readyState < 2) {{
                    await waitEvent(v, 'loadeddata', 1500);
                }}
            }} catch (_) {{}}
            let posterBase64 = null;
            if (width > 0 && height > 0 && v.readyState >= 2) {{
                try {{
                    const maxEdge = 720;
                    const scale = Math.min(1, maxEdge / Math.max(width, height));
                    const cw = Math.max(1, Math.round(width * scale));
                    const ch = Math.max(1, Math.round(height * scale));
                    const c = document.createElement('canvas');
                    c.width = cw;
                    c.height = ch;
                    const ctx = c.getContext('2d');
                    if (ctx) {{
                        ctx.drawImage(v, 0, 0, cw, ch);
                        const dataUrl = c.toDataURL('image/jpeg', 0.82);
                        const prefix = 'data:image/jpeg;base64,';
                        if (dataUrl && dataUrl.startsWith(prefix)) {{
                            posterBase64 = dataUrl.slice(prefix.length);
                        }}
                    }}
                }} catch (_) {{
                    posterBase64 = null;
                }}
            }}
            if (didAutoSeek) {{
                try {{ v.currentTime = prevTime; }} catch (_) {{}}
            }}
            return {{ width, height, duration, posterBase64 }};
        }})();
        "#
    )
}

/// A `document::eval` script that draws the current frame of the video
/// element `element_id` to a canvas and returns it as a JPEG data URL —
/// `null` when there is no such element or it has no frame yet.
#[cfg(test)]
pub fn video_poster_frame_script(element_id: &str) -> String {
    let element_id = crate::editor_dom::js_string_literal(element_id);
    format!(
        r#"
        return (function() {{
            var v = document.getElementById({element_id});
            if (!v || !v.videoWidth) return null;
            try {{
                var c = document.createElement('canvas');
                c.width = v.videoWidth; c.height = v.videoHeight;
                c.getContext('2d').drawImage(v, 0, 0);
                return c.toDataURL('image/jpeg', 0.7);
            }} catch(e) {{ return null; }}
        }})()
        "#
    )
}

/// The element with `id`.
#[cfg(feature = "web")]
fn element_with_id(id: &str) -> Option<web_sys::Element> {
    web_sys::window()?.document()?.get_element_by_id(id)
}

/// Select all the text of the text field (a textarea or an input) with
/// `id` — for a read-only field the user is meant to copy.
#[cfg(feature = "web")]
pub fn select_text(id: &str) {
    use wasm_bindgen::JsCast;
    let Some(element) = element_with_id(id) else {
        return;
    };
    if let Ok(field) = element.clone().dyn_into::<web_sys::HtmlTextAreaElement>() {
        field.select();
    } else if let Ok(field) = element.dyn_into::<web_sys::HtmlInputElement>() {
        field.select();
    }
}

/// Give keyboard focus to the element with `id`, when it can take it.
#[cfg(feature = "web")]
pub fn focus(id: &str) {
    if let Some(element) = element_with_id(id) {
        focus_element(&element);
    }
}

/// Give keyboard focus to `element`, when it can take it.
#[cfg(feature = "web")]
pub fn focus_element(element: &web_sys::Element) {
    use wasm_bindgen::JsCast;
    if let Ok(html_element) = element.clone().dyn_into::<web_sys::HtmlElement>() {
        let _ = html_element.focus();
    }
}

/// RAII DOM event listener that automatically calls `removeEventListener` on drop.
#[cfg(feature = "web")]
pub struct EventListener {
    target: web_sys::EventTarget,
    event_type: &'static str,
    callback: wasm_bindgen::closure::Closure<dyn FnMut(web_sys::Event)>,
}

#[cfg(feature = "web")]
impl EventListener {
    /// Attach a repeating DOM event listener to `target`.
    pub fn new<F>(target: &web_sys::EventTarget, event_type: &'static str, mut callback: F) -> Self
    where
        F: FnMut(&web_sys::Event) + 'static,
    {
        use wasm_bindgen::JsCast;
        let closure = wasm_bindgen::closure::Closure::<dyn FnMut(web_sys::Event)>::new(
            move |event: web_sys::Event| callback(&event),
        );
        let _ = target
            .add_event_listener_with_callback(event_type, closure.as_ref().unchecked_ref());
        Self {
            target: target.clone(),
            event_type,
            callback: closure,
        }
    }

    /// Attach a passive (`{ passive: true }`) repeating DOM event listener to
    /// `target`. Required for high-frequency `scroll`/`touch*`/`wheel` listeners
    /// so the browser compositor never blocks waiting for `preventDefault()`.
    pub fn new_passive<F>(
        target: &web_sys::EventTarget,
        event_type: &'static str,
        mut callback: F,
    ) -> Self
    where
        F: FnMut(&web_sys::Event) + 'static,
    {
        use wasm_bindgen::JsCast;
        let closure = wasm_bindgen::closure::Closure::<dyn FnMut(web_sys::Event)>::new(
            move |event: web_sys::Event| callback(&event),
        );
        let opts = web_sys::AddEventListenerOptions::new();
        opts.set_passive(true);
        let _ = target.add_event_listener_with_callback_and_add_event_listener_options(
            event_type,
            closure.as_ref().unchecked_ref(),
            &opts,
        );
        Self {
            target: target.clone(),
            event_type,
            callback: closure,
        }
    }

    /// Attach a one-shot DOM event listener to `target`.
    pub fn once<F>(target: &web_sys::EventTarget, event_type: &'static str, callback: F) -> Self
    where
        F: FnOnce(&web_sys::Event) + 'static,
    {
        let mut callback = Some(callback);
        Self::new(target, event_type, move |event| {
            if let Some(cb) = callback.take() {
                cb(event);
            }
        })
    }
}

#[cfg(feature = "web")]
impl Drop for EventListener {
    fn drop(&mut self) {
        use wasm_bindgen::JsCast;
        let _ = self.target.remove_event_listener_with_callback(
            self.event_type,
            self.callback.as_ref().unchecked_ref(),
        );
    }
}

/// RAII `ResizeObserver` wrapper that automatically disconnects on drop.
///
/// Delivers `(target_element, border_or_content_height_px)` whenever an
/// observed element mounts or changes size — avoiding synchronous
/// `getBoundingClientRect()` sweeps on scroll.
#[cfg(feature = "web")]
pub struct ElementResizeObserver {
    observer: web_sys::ResizeObserver,
    _callback: wasm_bindgen::closure::Closure<dyn FnMut(js_sys::Array)>,
}

#[cfg(feature = "web")]
impl ElementResizeObserver {
    /// Create a new `ResizeObserver` invoking `on_resize(element, height_px)`
    /// for each resized entry.
    pub fn new<F>(mut on_resize: F) -> Result<Self, String>
    where
        F: FnMut(web_sys::Element, f64) + 'static,
    {
        use wasm_bindgen::JsCast;
        let closure = wasm_bindgen::closure::Closure::<dyn FnMut(js_sys::Array)>::new(
            move |entries: js_sys::Array| {
                for val in entries.iter() {
                    if let Ok(entry) = val.dyn_into::<web_sys::ResizeObserverEntry>() {
                        let target = entry.target();
                        let height = entry.content_rect().height();
                        on_resize(target, height);
                    }
                }
            },
        );
        let observer = web_sys::ResizeObserver::new(closure.as_ref().unchecked_ref())
            .map_err(|e| format!("Failed to construct ResizeObserver: {e:?}"))?;
        Ok(Self {
            observer,
            _callback: closure,
        })
    }

    /// Create a new `ResizeObserver` invoking `on_batch` once per browser
    /// ResizeObserver delivery with all `(element, height_px)` entries in the
    /// batch (avoiding N reactive signal bumps per frame).
    pub fn new_batched<F>(mut on_batch: F) -> Result<Self, String>
    where
        F: FnMut(Vec<(web_sys::Element, f64)>) + 'static,
    {
        use wasm_bindgen::JsCast;
        let closure = wasm_bindgen::closure::Closure::<dyn FnMut(js_sys::Array)>::new(
            move |entries: js_sys::Array| {
                let mut batch = Vec::with_capacity(entries.length() as usize);
                for val in entries.iter() {
                    if let Ok(entry) = val.dyn_into::<web_sys::ResizeObserverEntry>() {
                        let target = entry.target();
                        let height = entry.content_rect().height();
                        batch.push((target, height));
                    }
                }
                if !batch.is_empty() {
                    on_batch(batch);
                }
            },
        );
        let observer = web_sys::ResizeObserver::new(closure.as_ref().unchecked_ref())
            .map_err(|e| format!("Failed to construct ResizeObserver: {e:?}"))?;
        Ok(Self {
            observer,
            _callback: closure,
        })
    }

    /// Begin observing `element` for size changes.
    pub fn observe(&self, element: &web_sys::Element) {
        self.observer.observe(element);
    }

    /// Stop observing `element`.
    #[allow(dead_code)]
    pub fn unobserve(&self, element: &web_sys::Element) {
        self.observer.unobserve(element);
    }

    /// Disconnect from all currently observed elements.
    pub fn disconnect(&self) {
        self.observer.disconnect();
    }
}

#[cfg(feature = "web")]
impl Drop for ElementResizeObserver {
    fn drop(&mut self) {
        self.observer.disconnect();
    }
}

#[cfg(all(feature = "web", target_arch = "wasm32"))]
#[wasm_bindgen::prelude::wasm_bindgen(inline_js = r#"
export async function ensure_script_loaded_js(src) {
    window.__nbScripts = window.__nbScripts || new Map();
    const existing = window.__nbScripts.get(src);
    if (existing) {
        return await existing;
    }
    const existingEl = Array.from(document.scripts).find(
        (s) => s.getAttribute('src') === src && s.dataset.nbLoaded === '1'
    );
    if (existingEl) {
        return;
    }
    const promise = new Promise((resolve, reject) => {
        const script = document.createElement('script');
        script.src = src;
        script.async = true;
        script.onload = () => {
            script.dataset.nbLoaded = '1';
            resolve();
        };
        script.onerror = () => {
            window.__nbScripts.delete(src);
            script.remove();
            reject(new Error('Failed to load script: ' + src));
        };
        (document.head || document.documentElement).appendChild(script);
    });
    window.__nbScripts.set(src, promise);
    return await promise;
}

export async function fetch_text_asset_js(url) {
    const resp = await fetch(url);
    if (!resp.ok) {
        throw new Error('Asset fetch failed (' + resp.status + '): ' + url);
    }
    return await resp.text();
}
"#)]
extern "C" {
    #[wasm_bindgen::prelude::wasm_bindgen(catch)]
    async fn ensure_script_loaded_js(src: &str) -> Result<wasm_bindgen::JsValue, wasm_bindgen::JsValue>;
    #[wasm_bindgen::prelude::wasm_bindgen(catch)]
    async fn fetch_text_asset_js(url: &str) -> Result<wasm_bindgen::JsValue, wasm_bindgen::JsValue>;
}

/// Idempotently load a classic JS script (`src`, e.g. `"/hls-manager.js"`) on
/// web, deduplicating concurrent callers via a cached `Promise` on
/// `window.__nbScripts`. On failure the failed entry is evicted so a later
/// retry can succeed.
#[cfg(feature = "web")]
pub async fn ensure_script_loaded(src: &str) -> Result<(), String> {
    #[cfg(target_arch = "wasm32")]
    {
        ensure_script_loaded_js(src)
            .await
            .map(|_| ())
            .map_err(|e| format!("Failed to load {src}: {e:?}"))
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = src;
        Err("ensure_script_loaded requires wasm32".to_string())
    }
}

/// Read a bundled UTF-8 text asset (e.g. a Dioxus `asset!(...)` URL or path)
/// across all targets:
/// - `web` (`wasm32`): `fetch()` with `resp.ok` verification (so SPA 404 HTML
///   is never mistaken for asset content).
/// - `native` (Desktop / Android): `dioxus::asset_resolver::read_asset_bytes`
///   (reads from the app bundle on desktop or Android `AssetManager`).
#[allow(unreachable_code)]
pub async fn read_bundled_text_asset(asset_url: &str) -> Result<String, String> {
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        let url = if asset_url.starts_with('/') {
            asset_url.to_string()
        } else {
            format!("/{asset_url}")
        };
        let val = fetch_text_asset_js(&url)
            .await
            .map_err(|e| format!("Failed to fetch asset {url}: {e:?}"))?;
        return val
            .as_string()
            .ok_or_else(|| format!("Asset {url} returned non-string text"));
    }
    #[cfg(feature = "native")]
    {
        let bytes = dioxus::asset_resolver::read_asset_bytes(asset_url)
            .await
            .map_err(|e| format!("Failed to read bundled asset {asset_url}: {e}"))?;
        return String::from_utf8(bytes)
            .map_err(|e| format!("Bundled asset {asset_url} is not valid UTF-8: {e}"));
    }
    #[cfg(all(feature = "web", not(target_arch = "wasm32")))]
    {
        let _ = asset_url;
        return Err("read_bundled_text_asset on web feature requires wasm32".to_string());
    }
    Err(format!("Unsupported platform for bundled asset {asset_url}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The frame script addresses its element through a JS string literal,
    /// so an id cannot break out of it.
    #[test]
    fn frame_script_quotes_the_element_id() {
        let script = video_poster_frame_script("vid\"; alert(1); //");
        assert!(script.contains(r#"getElementById("vid\"; alert(1); //")"#), "{script}");
        assert!(script.contains("toDataURL('image/jpeg', 0.7)"));
        assert!(script.starts_with('\n'));
        assert!(script.trim_start().starts_with("return (function() {"));
    }
}
