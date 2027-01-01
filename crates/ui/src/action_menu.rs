//! The menu of actions on a note, a post, a pin: the three dots that open
//! it, and the panel that lists the actions.
//!
//! The parts are two components so a menu keeps its own shape — what it
//! lists, the modals it opens — while the trigger, the click-catcher behind
//! the panel, Escape, and the roles assistive technology reads are written
//! once. A row of the menu is a `button` with `role="menuitem"`.

use crate::overlay::{use_overlay, OverlayShown};
use dioxus::prelude::*;
use nostrblue_icons::MoreHorizontalIcon;
use std::sync::atomic::{AtomicU64, Ordering};

/// The class every row of a menu carries.
pub const MENU_ITEM_CLASS: &str =
    "w-full text-left px-4 py-2 hover:bg-accent transition-colors flex items-center gap-2";

const DEFAULT_PANEL_CLASS: &str =
    "absolute end-0 top-full mt-2 w-48 bg-background border border-border rounded-lg shadow-lg z-50 py-1 max-h-[70vh] overflow-y-auto";

static NEXT_ACTION_MENU_ID: AtomicU64 = AtomicU64::new(1);

fn next_action_menu_id() -> u64 {
    NEXT_ACTION_MENU_ID.fetch_add(1, Ordering::Relaxed)
}

const MEASURE_ACTION_MENU_JS: &str = r#"
const id = await dioxus.recv();
let panel = document.getElementById(id);
if (!panel) {
    await new Promise((resolve) => requestAnimationFrame(resolve));
    panel = document.getElementById(id);
}
if (!panel) {
    dioxus.send([false, false]);
    return;
}
const parent = panel.parentElement;
const trigger = (parent && parent.querySelector('[aria-haspopup="menu"]')) || parent || panel;
const triggerRect = trigger.getBoundingClientRect();
const panelRect = panel.getBoundingClientRect();
const vh = window.innerHeight || document.documentElement.clientHeight || 0;
const vw = window.innerWidth || document.documentElement.clientWidth || 0;
const menuHeight = Math.max(panelRect.height, panel.scrollHeight, 160);
// Reserve clearance for fixed bottom chrome (persistent audio player + mobile
// bottom navigation + safe-area inset) so bottom-of-list menus never clip.
const isMobile = vw > 0 && vw < 768;
const safeBottom = Number.parseFloat(
    window.getComputedStyle(document.documentElement).getPropertyValue('--safe-area-bottom')
) || 0;
const persistentPlayerOffset = (isMobile ? 132 : 88) + safeBottom;
const spaceBelow = vh - triggerRect.bottom - persistentPlayerOffset;
const spaceAbove = triggerRect.top - 16;
const flipUp = vh > 0 && spaceBelow < menuHeight && spaceAbove > spaceBelow;
const pad = 8;
let flipHorizontal = false;
if (vw > 0) {
    const isRtl = window.getComputedStyle(panel).direction === 'rtl';
    const alignedEnd = panel.dataset.align !== 'start';
    if (alignedEnd) {
        flipHorizontal = isRtl
            ? (panelRect.right > vw - pad && triggerRect.right - panelRect.width >= pad)
            : (panelRect.left < pad && triggerRect.left + panelRect.width <= vw - pad);
    } else {
        flipHorizontal = isRtl
            ? (panelRect.left < pad && triggerRect.left + panelRect.width <= vw - pad)
            : (panelRect.right > vw - pad && triggerRect.right - panelRect.width >= pad);
    }
}
dioxus.send([flipUp, flipHorizontal]);
"#;

/// Resolve the panel's CSS class list with RTL-safe logical alignment (`end-0`),
/// optional upward flip (`bottom-full mb-1.5`), and optional horizontal viewport clamp.
/// Returns `(resolved_class, aligned_end)`.
fn resolve_panel_class(
    custom_class: Option<&str>,
    flip_up: bool,
    flip_horizontal: bool,
) -> (String, bool) {
    let base = custom_class.unwrap_or(DEFAULT_PANEL_CLASS);
    let tokens: Vec<&str> = base.split_whitespace().collect();
    let is_positioned = tokens
        .iter()
        .any(|tok| matches!(*tok, "absolute" | "fixed"));
    let explicitly_up = tokens.contains(&"bottom-full");
    let has_end = tokens
        .iter()
        .any(|tok| matches!(*tok, "end-0" | "right-0"));
    let has_start = tokens
        .iter()
        .any(|tok| matches!(*tok, "start-0" | "left-0"));
    let base_aligned_end = has_end || !has_start;

    let mut out: Vec<&str> = Vec::with_capacity(tokens.len() + 2);
    for tok in tokens {
        if flip_up
            && is_positioned
            && !explicitly_up
            && matches!(tok, "top-full" | "mt-1" | "mt-1.5" | "mt-2" | "mt-3")
        {
            continue;
        }
        let mapped = match tok {
            "right-0" | "end-0" => {
                if flip_horizontal && is_positioned && has_end && !has_start {
                    "start-0"
                } else {
                    "end-0"
                }
            }
            "left-0" | "start-0" => {
                if flip_horizontal && is_positioned && has_start && !has_end {
                    "end-0"
                } else {
                    tok
                }
            }
            other => other,
        };
        out.push(mapped);
    }

    if flip_up && is_positioned && !explicitly_up {
        out.push("bottom-full");
        out.push("mb-1.5");
    }

    let aligned_end = if flip_horizontal && is_positioned && (has_end ^ has_start) {
        !base_aligned_end
    } else {
        base_aligned_end
    };

    (out.join(" "), aligned_end)
}

/// The three dots. `is_open` is the menu's own signal: the trigger says
/// whether it is expanded, and Escape on it closes the menu.
#[component]
pub fn ActionMenuTrigger(
    /// What the menu acts on, for assistive technology: "Note actions".
    label: String,
    is_open: Signal<bool>,
    #[props(default)]
    class: Option<String>,
    #[props(default = "h-5 w-5".to_string())]
    icon_class: String,
) -> Element {
    rsx! {
        button {
            r#type: "button",
            class: class.unwrap_or_else(|| {
                "p-2 rounded-full hover:bg-accent transition-colors text-muted-foreground hover:text-foreground"
                    .to_string()
            }),
            aria_label: "{label}",
            "aria-haspopup": "menu",
            "aria-expanded": "{is_open}",
            onclick: move |e: MouseEvent| {
                e.stop_propagation();
                let next = !*is_open.peek();
                is_open.set(next);
            },
            onkeydown: move |e: KeyboardEvent| match e.key() {
                Key::Escape if *is_open.peek() => {
                    e.stop_propagation();
                    is_open.set(false);
                }
                // Stop Enter/Space bubbling to card-level `role="button"` keydown handlers on native.
                Key::Enter => {
                    e.stop_propagation();
                }
                Key::Character(ref key) if key == " " => {
                    e.stop_propagation();
                }
                _ => {}
            },
            MoreHorizontalIcon { class: icon_class, filled: false }
        }
    }
}

/// The open menu: a click anywhere else closes it, Escape closes it, Android
/// hardware Back closes it via [`OverlayShown`], no click inside it reaches
/// the card it sits on, and it automatically flips upward when near the
/// bottom of the viewport. The caller mounts it only while the menu is open.
#[component]
pub fn ActionMenuPanel(
    label: String,
    is_open: Signal<bool>,
    #[props(default)]
    class: Option<String>,
    children: Element,
) -> Element {
    let overlay = use_overlay(50);
    let close_menu = use_callback(move |()| {
        is_open.set(false);
    });
    let panel_id = use_hook(|| format!("nb-action-menu-{}", next_action_menu_id()));
    let mut flip_up = use_signal(|| false);
    let mut flip_horizontal = use_signal(|| false);

    let panel_id_for_measure = panel_id.clone();
    use_effect(move || {
        if !*is_open.read() {
            flip_up.set(false);
            flip_horizontal.set(false);
            return;
        }
        // Skip DOM measurement in headless VirtualDom unit tests where no
        // Document renderer is registered on the root scope.
        let has_document = dioxus::core::try_consume_context::<
            std::rc::Rc<dyn dioxus::document::Document>,
        >()
        .is_some();
        if !has_document {
            return;
        }
        let id = panel_id_for_measure.clone();
        spawn(async move {
            let mut eval = document::eval(MEASURE_ACTION_MENU_JS);
            if eval.send(id).is_ok()
                && let Ok((next_flip_up, next_flip_h)) = eval.recv::<(bool, bool)>().await
            {
                if let Ok(mut w) = flip_up.try_write() {
                    *w = next_flip_up;
                }
                if let Ok(mut w) = flip_horizontal.try_write() {
                    *w = next_flip_h;
                }
            }
        });
    });

    let (panel_class, aligned_end) =
        resolve_panel_class(class.as_deref(), *flip_up.read(), *flip_horizontal.read());
    let open_now = *is_open.read();

    rsx! {
        if open_now {
            OverlayShown {
                overlay,
                on_close: Some(close_menu),
            }
        }
        div {
            class: "fixed inset-0 z-40",
            onclick: move |e: MouseEvent| {
                e.stop_propagation();
                is_open.set(false);
            },
        }
        div {
            id: "{panel_id}",
            "data-align": if aligned_end { "end" } else { "start" },
            class: "{panel_class}",
            role: "menu",
            aria_label: "{label}",
            tabindex: "-1",
            onclick: move |e: MouseEvent| e.stop_propagation(),
            onkeydown: move |e: KeyboardEvent| match e.key() {
                Key::Escape => {
                    e.stop_propagation();
                    is_open.set(false);
                }
                // Stop Enter/Space bubbling to card-level `role="button"` keydown handlers on native.
                Key::Enter => {
                    e.stop_propagation();
                }
                Key::Character(ref key) if key == " " => {
                    e.stop_propagation();
                }
                _ => {}
            },
            {children}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn default_panel_uses_rtl_safe_end_alignment_and_flips_upward() {
        let (normal, aligned_end) = resolve_panel_class(None, false, false);
        assert!(normal.contains("end-0"), "expected end-0 in {normal}");
        assert!(!normal.contains("right-0"), "unexpected right-0 in {normal}");
        assert!(aligned_end);

        let (flipped, aligned_end_up) = resolve_panel_class(None, true, false);
        assert!(flipped.contains("bottom-full"));
        assert!(flipped.contains("mb-1.5"));
        assert!(!flipped.contains("top-full"));
        assert!(!flipped.contains("mt-2"));
        assert!(aligned_end_up);
    }

    #[test]
    fn custom_class_normalizes_right_0_and_preserves_explicit_bottom_full() {
        let (normalized, aligned_end) = resolve_panel_class(
            Some("absolute right-0 mt-1.5 w-52 bg-background z-50"),
            true,
            false,
        );
        assert!(normalized.contains("end-0"));
        assert!(!normalized.contains("right-0"));
        assert!(normalized.contains("bottom-full"));
        assert!(normalized.contains("mb-1.5"));
        assert!(!normalized.contains("mt-1.5"));
        assert!(aligned_end);

        let (clamped, aligned_end_clamped) = resolve_panel_class(
            Some("absolute end-0 mt-1.5 w-52 bg-background z-50"),
            false,
            true,
        );
        assert!(clamped.contains("start-0"));
        assert!(!clamped.contains("end-0"));
        assert!(!aligned_end_clamped);

        let (already_up, _) = resolve_panel_class(
            Some("absolute bottom-full left-0 mb-1 bg-card z-50"),
            true,
            false,
        );
        assert_eq!(already_up, "absolute bottom-full left-0 mb-1 bg-card z-50");
    }

    #[test]
    fn open_action_menu_panel_closes_on_overlay_back_request() {
        thread_local! {
            static OPEN_SIG: Cell<Option<Signal<bool>>> = const { Cell::new(None) };
        }
        OPEN_SIG.with(|slot| slot.set(None));

        #[allow(non_snake_case)]
        fn App() -> Element {
            let is_open = use_signal(|| true);
            OPEN_SIG.with(|slot| slot.set(Some(is_open)));
            rsx! {
                if *is_open.read() {
                    ActionMenuPanel {
                        label: "Episode actions".to_string(),
                        is_open,
                        button {
                            r#type: "button",
                            role: "menuitem",
                            "Play"
                        }
                    }
                }
            }
        }

        let mut vdom = VirtualDom::new(App);
        vdom.rebuild_in_place();
        vdom.render_immediate(&mut dioxus::core::NoOpMutations);

        assert!(
            crate::overlay::request_close_topmost(),
            "open ActionMenuPanel must consume Android hardware Back via OverlayShown"
        );
        let is_open = OPEN_SIG.with(|slot| slot.get().unwrap());
        assert!(!*is_open.peek(), "Back request must close the menu");

        // Re-render to unmount ActionMenuPanel and remove its OverlayShown stack entry.
        vdom.render_immediate(&mut dioxus::core::NoOpMutations);
        assert!(
            !crate::overlay::request_close_topmost(),
            "closed ActionMenuPanel must leave the overlay stack"
        );
    }
}
