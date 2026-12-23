//! Keyboard shortcuts component for /code section
//!
//! Provides two-key navigation chords:
//! - `g` then `i` → Global Issues
//! - `g` then `p` → Global Pull Requests
//! - `g` then `r` → Repositories
//! - `g` then `s` → Snippets
//! - `g` then `h` → Code Home
//! - `?` → Toggle shortcut help modal

#[allow(unused_imports)]
use crate::routes::Route;
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::Modal;
use dioxus::prelude::*;
#[cfg(feature = "web")]
use dioxus_core::use_drop;
#[cfg(feature = "web")]
use wasm_bindgen::prelude::*;
#[cfg(feature = "web")]
use wasm_bindgen::JsCast;

#[component]
pub fn CodeKeyboardShortcuts() -> Element {
    let open = use_signal(|| true);
    #[allow(unused_variables, unused_mut)]
    let mut pending_g_until = use_signal(|| 0u64);
    let mut show_help = use_signal(|| false);
    #[allow(unused_variables)]
    let nav = navigator();

    #[cfg(feature = "web")]
    let mut key_closure = use_signal(|| None::<Closure<dyn FnMut(web_sys::KeyboardEvent)>>);

    #[cfg(feature = "web")]
    use_effect(move || {
        let Some(window) = web_sys::window() else {
            return;
        };

        let closure = Closure::wrap(Box::new(move |event: web_sys::KeyboardEvent| {
            // Skip shortcuts when focus is inside an editable control.
            if let Some(target) = event.target()
                && let Some(element) = target.dyn_ref::<web_sys::HtmlElement>()
            {
                let tag = element.tag_name().to_lowercase();
                if tag == "input"
                    || tag == "textarea"
                    || tag == "select"
                    || element.is_content_editable()
                {
                    return;
                }
            }

            // Skip global shortcuts while another modal/dialog/sheet is active
            // (other than our own help modal).
            if !*show_help.peek()
                && let Some(doc) = web_sys::window().and_then(|w| w.document())
                && doc
                    .query_selector("[role='dialog'], [aria-modal='true']")
                    .ok()
                    .flatten()
                    .is_some()
            {
                return;
            }

            // Skip when modifier keys are held.
            if event.ctrl_key() || event.meta_key() || event.alt_key() {
                return;
            }

            let key = event.key();
            let now_ms = crate::platform::timestamp::now_millis();

            // Toggle `?` help modal.
            if key == "?" {
                event.prevent_default();
                let next = !*show_help.peek();
                show_help.set(next);
                pending_g_until.set(0);
                return;
            }

            // Let `Modal`'s own overlay-stack Escape handler close the help dialog.
            if *show_help.peek() {
                return;
            }

            let pending = *pending_g_until.peek() > now_ms;

            // Start 1s chord window on `g`. Using a deadline timestamp avoids
            // dropping a wasm_bindgen::Closure from inside itself (WASM UB).
            if key == "g" && !pending {
                event.prevent_default();
                pending_g_until.set(now_ms.saturating_add(1_000));
                return;
            }

            if pending {
                pending_g_until.set(0);
                let target_route = match key.as_str() {
                    "i" => Some(Route::CodeGlobalIssues {}),
                    "p" => Some(Route::CodeGlobalPulls {}),
                    "r" => Some(Route::CodeRepositories {}),
                    "s" => Some(Route::CodeSnippets {}),
                    "h" => Some(Route::CodeHome {}),
                    _ => None,
                };
                if let Some(route) = target_route {
                    event.prevent_default();
                    nav.push(route);
                }
            }
        }) as Box<dyn FnMut(_)>);

        if window
            .add_event_listener_with_callback("keydown", closure.as_ref().unchecked_ref())
            .is_ok()
        {
            key_closure.set(Some(closure));
        }
    });

    #[cfg(feature = "web")]
    use_drop(move || {
        if let Some(closure) = key_closure.write().take()
            && let Some(window) = web_sys::window()
        {
            let _ = window
                .remove_event_listener_with_callback("keydown", closure.as_ref().unchecked_ref());
        }
    });

    rsx! {
        if *show_help.read() {
            Modal {
                open: open,
                size: ModalSize::Md,
                class: "p-6".to_string(),
                on_close: Some(EventHandler::new(move |_| {
                    show_help.set(false);
                })),
                DialogTitle { class: "text-lg font-bold mb-4", "Keyboard Shortcuts" }

                div { class: "space-y-2 divide-y divide-border/50",
                    ShortcutRow { keys: "g then i", description: "Go to Global Issues" }
                    ShortcutRow { keys: "g then p", description: "Go to Global Pull Requests" }
                    ShortcutRow { keys: "g then r", description: "Go to Repositories" }
                    ShortcutRow { keys: "g then s", description: "Go to Snippets" }
                    ShortcutRow { keys: "g then h", description: "Go to Code Home" }
                    ShortcutRow { keys: "?", description: "Show this help" }
                    ShortcutRow { keys: "Esc", description: "Close dialogs" }
                }

                div { class: "mt-5 pt-4 border-t border-border text-xs text-muted-foreground text-center",
                    "Press Esc or click outside to close"
                }
            }
        }
    }
}

#[component]
fn ShortcutRow(keys: &'static str, description: &'static str) -> Element {
    rsx! {
        div { class: "flex items-center justify-between py-2",
            span { class: "font-mono text-xs bg-muted px-2 py-1 rounded border border-border",
                "{keys}"
            }
            span { class: "text-sm text-muted-foreground", "{description}" }
        }
    }
}
