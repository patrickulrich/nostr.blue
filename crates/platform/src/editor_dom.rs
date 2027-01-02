//! Imperative textarea DOM operations shared by all composers.
//!
//! The composer textareas are deliberately **uncontrolled**: the DOM element owns
//! the text, and Rust keeps a mirror signal in sync via `oninput`. Any programmatic
//! mutation (emoji/GIF/media/mention insert, clear) MUST go through this module so
//! the DOM value and the caret are written in one atomic step. This avoids the
//! controlled-`value` caret-reset race (a `node.value = x` write from a stale render
//! diff always strands the caret at the end of the textarea).
//!
//! - `web`: synchronous `web_sys` access.
//! - desktop/mobile WebView: async `document::eval` round-trips through the
//!   WebView IPC layer, with the payload JSON-escaped to make string embedding safe.

use nostrblue_protocol::text::{utf8_to_utf16_index, utf16_to_utf8_index};
#[cfg(feature = "web")]
use wasm_bindgen::JsCast;

/// Encode a string as a JavaScript string-literal expression (including quotes).
///
/// Uses serde_json escaping so quotes, newlines, backslashes and control
/// characters are safely embedded when interpolating into `document::eval` scripts.
pub fn js_string_literal(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string())
}

/// Build the WebView eval script that reads `selectionStart` from the
/// element with id `textarea_id`.
///
/// `js_string_literal` already yields a complete JS string literal (quotes
/// included), so it is interpolated bare. Wrapping it in extra quotes made
/// the lookup target an id that literally contained quote characters, so the
/// element was never found and the caret fell back to end-of-text.
pub fn caret_position_script(textarea_id: &str) -> String {
    format!(
        "return document.getElementById({})?.selectionStart ?? -1",
        js_string_literal(textarea_id)
    )
}

/// Build the WebView eval script that reads `[selectionStart, selectionEnd]`
/// from the element with id `textarea_id`, returning `null` when absent.
pub fn selection_range_script(textarea_id: &str) -> String {
    format!(
        "const el = document.getElementById({}); if (!el) return null; return [el.selectionStart ?? 0, el.selectionEnd ?? 0];",
        js_string_literal(textarea_id)
    )
}

/// Read the current selection range `(start, end)` as UTF-8 byte indices into
/// `text` synchronously on Web.
#[cfg(feature = "web")]
pub fn read_selection_range_sync(textarea_id: &str, text: &str) -> Option<(usize, usize)> {
    let textarea = textarea_element(textarea_id)?;
    let start_utf16 = textarea.selection_start().ok().flatten()? as usize;
    let end_utf16 = textarea
        .selection_end()
        .ok()
        .flatten()
        .map(|v| v as usize)
        .unwrap_or(start_utf16);
    let a = nostrblue_protocol::format::floor_char_boundary(
        text,
        utf16_to_utf8_index(text, start_utf16),
    );
    let b = nostrblue_protocol::format::floor_char_boundary(
        text,
        utf16_to_utf8_index(text, end_utf16),
    );
    Some(if a <= b { (a, b) } else { (b, a) })
}

/// Read the current selection range `(start, end)` as UTF-8 byte indices into
/// `text`, awaiting the WebView IPC round-trip on Desktop/Android.
pub async fn read_selection_range(textarea_id: &str, text: &str) -> Option<(usize, usize)> {
    #[cfg(feature = "web")]
    {
        read_selection_range_sync(textarea_id, text)
    }
    #[cfg(not(feature = "web"))]
    {
        let script = selection_range_script(textarea_id);
        let val = dioxus::prelude::document::eval(&script).await.ok()?;
        let arr = val.as_array()?;
        let start_utf16 = arr
            .first()
            .and_then(|v| v.as_u64().or_else(|| v.as_f64().filter(|&f| f >= 0.0).map(|f| f as u64)))?
            as usize;
        let end_utf16 = arr
            .get(1)
            .and_then(|v| v.as_u64().or_else(|| v.as_f64().filter(|&f| f >= 0.0).map(|f| f as u64)))
            .map(|v| v as usize)
            .unwrap_or(start_utf16);
        let a = nostrblue_protocol::format::floor_char_boundary(
            text,
            utf16_to_utf8_index(text, start_utf16),
        );
        let b = nostrblue_protocol::format::floor_char_boundary(
            text,
            utf16_to_utf8_index(text, end_utf16),
        );
        Some(if a <= b { (a, b) } else { (b, a) })
    }
}

/// Read the current caret (selection start) as a UTF-8 byte index into `text`.
///
/// Returns `None` when the element cannot be found or the platform cannot read
/// the selection synchronously.
#[cfg(feature = "web")]
pub fn read_caret_sync(textarea_id: &str, text: &str) -> Option<usize> {
    let textarea = textarea_element(textarea_id)?;
    let start = textarea.selection_start().ok().flatten()? as usize;
    Some(utf16_to_utf8_index(text, start))
}

#[cfg(feature = "web")]
fn textarea_element(textarea_id: &str) -> Option<web_sys::HtmlTextAreaElement> {
    web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.get_element_by_id(textarea_id))
        .and_then(|el| el.dyn_into::<web_sys::HtmlTextAreaElement>().ok())
}

/// Read the caret (selection start) as a UTF-8 byte index into `text`, awaiting
/// the WebView IPC round-trip when the platform requires it. Falls back to
/// `fallback` (the last tracked caret) when the read fails.
pub async fn read_caret(textarea_id: &str, text: &str, fallback: usize) -> usize {
    #[cfg(feature = "web")]
    {
        read_caret_sync(textarea_id, text)
            .unwrap_or_else(|| nostrblue_protocol::format::floor_char_boundary(text, fallback))
    }
    #[cfg(not(feature = "web"))]
    {
        let script = caret_position_script(textarea_id);
        match dioxus::prelude::document::eval(&script).await {
            Ok(v) => {
                let pos = v.as_f64().filter(|&p| p >= 0.0).map(|p| p as usize);
                match pos {
                    Some(p) => utf16_to_utf8_index(text, p),
                    None => nostrblue_protocol::format::floor_char_boundary(text, fallback),
                }
            }
            Err(_) => nostrblue_protocol::format::floor_char_boundary(text, fallback),
        }
    }
}

/// Place the caret at `position` (a UTF-8 byte index into `content`) without
/// changing the textarea's value, and focus it.
#[cfg(feature = "web")]
pub fn place_caret_sync(textarea_id: &str, content: &str, position: usize) {
    if let Some(textarea) = textarea_element(textarea_id) {
        let safe_pos = nostrblue_protocol::format::floor_char_boundary(content, position);
        let utf16_pos = utf8_to_utf16_index(content, safe_pos) as u32;
        let _ = textarea.set_selection_range(utf16_pos, utf16_pos);
        let _ = textarea.focus();
    }
}

/// Place the caret at `position_utf8` (UTF-8 byte index into `content`) and
/// focus the textarea across Web, Desktop, and Android.
pub async fn place_caret(textarea_id: &str, content: &str, position_utf8: usize) {
    #[cfg(feature = "web")]
    {
        place_caret_sync(textarea_id, content, position_utf8);
    }
    #[cfg(not(feature = "web"))]
    {
        let safe_pos = nostrblue_protocol::format::floor_char_boundary(content, position_utf8);
        let utf16 = utf8_to_utf16_index(content, safe_pos);
        let script = format!(
            "const el = document.getElementById({id}); \
             if (el) {{ el.focus(); el.setSelectionRange({caret}, {caret}); }}",
            id = js_string_literal(textarea_id),
            caret = utf16,
        );
        let _ = dioxus::prelude::document::eval(&script).await;
    }
}

/// Atomically write `value` and place the caret at `caret_utf8` (UTF-8 byte index
/// into `value`), refocusing the textarea.
#[cfg(feature = "web")]
pub fn write_value_and_caret_sync(textarea_id: &str, value: &str, caret_utf8: usize) {
    if let Some(textarea) = textarea_element(textarea_id) {
        textarea.set_value(value);
        let utf16 = utf8_to_utf16_index(value, caret_utf8) as u32;
        let _ = textarea.set_selection_range(utf16, utf16);
        let _ = textarea.focus();
    }
}

/// Atomically write `value` and place the caret at `caret_utf8`, refocusing the
/// textarea. Awaits the WebView IPC round-trip on desktop/mobile.
pub async fn write_value_and_caret(textarea_id: &str, value: &str, caret_utf8: usize) {
    #[cfg(feature = "web")]
    {
        write_value_and_caret_sync(textarea_id, value, caret_utf8);
    }
    #[cfg(not(feature = "web"))]
    {
        let utf16 = utf8_to_utf16_index(value, caret_utf8);
        let script = format!(
            "const el = document.getElementById({id}); \
             if (el) {{ el.value = {value}; el.setSelectionRange({caret}, {caret}); el.focus(); }}",
            id = js_string_literal(textarea_id),
            value = js_string_literal(value),
            caret = utf16,
        );
        let _ = dioxus::prelude::document::eval(&script).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn js_string_literal_escapes_quotes_and_newlines() {
        assert_eq!(js_string_literal("plain"), "\"plain\"");
        assert_eq!(js_string_literal("a\"b"), "\"a\\\"b\"");
        assert_eq!(js_string_literal("line1\nline2"), "\"line1\\nline2\"");
        assert_eq!(js_string_literal("back\\slash"), "\"back\\\\slash\"");
    }

    #[test]
    fn caret_position_script_looks_up_the_bare_id() {
        // The id must appear as exactly one JS string literal — no extra
        // quotes around it (the old form looked up `"id"` including quotes).
        assert_eq!(
            caret_position_script("id"),
            r#"return document.getElementById("id")?.selectionStart ?? -1"#
        );
        assert_eq!(
            caret_position_script("composer"),
            r#"return document.getElementById("composer")?.selectionStart ?? -1"#
        );
    }

    #[test]
    fn caret_position_script_escapes_the_id() {
        let script = caret_position_script("a\"b");
        assert!(
            script.contains(r#"getElementById("a\"b")"#),
            "quote in id must stay escaped: {script}"
        );
        assert!(!script.contains("getElementById('"), "no extra quoting: {script}");
    }

    #[test]
    fn js_string_literal_handles_control_chars_and_unicode() {
        assert_eq!(js_string_literal("\u{1}"), "\"\\u0001\"");
        assert_eq!(js_string_literal("\u{1F600}"), "\"😀\"");
    }

    #[test]
    fn selection_range_script_escapes_id_and_returns_tuple() {
        let script = selection_range_script("editor\"1");
        assert!(script.contains(r#"getElementById("editor\"1")"#));
        assert!(script.contains("selectionStart"));
        assert!(script.contains("selectionEnd"));
    }
}
