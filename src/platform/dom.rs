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
pub const CONTROL_IN_CARD_SELECTOR: &str = "a, button, input, textarea, select, summary, [role='button']:not([data-card-root]), [role='link']:not([data-card-root]), [tabindex]:not([data-card-root]), [contenteditable='true'], video, audio, iframe, [data-interactive]";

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

/// A `document::eval` script that draws the current frame of the video
/// element `element_id` to a canvas and returns it as a JPEG data URL —
/// `null` when there is no such element or it has no frame yet.
pub fn video_poster_frame_script(element_id: &str) -> String {
    let element_id = crate::platform::editor_dom::js_string_literal(element_id);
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
