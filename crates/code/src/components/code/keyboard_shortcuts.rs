//! Cross-platform keyboard shortcuts component for `/code` (Web WASM & Desktop).
//!
//! Provides two-key navigation chords via a static `document::eval` listener:
//! - `g` then `i` → Global Issues
//! - `g` then `p` → Global Pull Requests
//! - `g` then `r` → Repositories
//! - `g` then `s` → Snippets
//! - `g` then `h` → Code Home
//! - `?` → Toggle shortcut help modal

use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::Modal;
use dioxus::prelude::*;
use dioxus::core::use_drop;

const CODE_SHORTCUTS_JS: &str = r#"
window.__nbCodeKeysCleanup?.();
let pendingGUntil = 0;
const handler = (e) => {
  if (e.ctrlKey || e.metaKey || e.altKey) return;
  const t = e.target;
  if (
    t &&
    (t.tagName === 'INPUT' ||
      t.tagName === 'TEXTAREA' ||
      t.tagName === 'SELECT' ||
      t.isContentEditable)
  ) {
    return;
  }
  const helpOpen = !!document.querySelector("[data-code-shortcuts-help='true']");
  const otherDialog =
    !helpOpen && !!document.querySelector("[role='dialog'], [aria-modal='true']");
  if (otherDialog) return;

  const key = e.key;
  const now = Date.now();
  if (key === '?') {
    e.preventDefault();
    pendingGUntil = 0;
    dioxus.send('help');
    return;
  }
  if (helpOpen) return;

  const pending = pendingGUntil > now;
  if (key === 'g' && !pending) {
    e.preventDefault();
    pendingGUntil = now + 1000;
    return;
  }
  if (pending) {
    pendingGUntil = 0;
    const routes = { i: 'issues', p: 'pulls', r: 'repos', s: 'snippets', h: 'home' };
    if (routes[key]) {
      e.preventDefault();
      dioxus.send(routes[key]);
    }
  }
};
window.addEventListener('keydown', handler);
window.__nbCodeKeysCleanup = () => {
  window.removeEventListener('keydown', handler);
  delete window.__nbCodeKeysCleanup;
};
"#;

#[component]
pub fn CodeKeyboardShortcuts() -> Element {
    let open = use_signal(|| true);
    let mut show_help = use_signal(|| false);
    let nav = navigator();

    use_effect(move || {
        spawn(async move {
            let mut eval = document::eval(CODE_SHORTCUTS_JS);
            while let Ok(cmd) = eval.recv::<String>().await {
                match cmd.as_str() {
                    "help" => {
                        let next = !*show_help.peek();
                        show_help.set(next);
                    }
                    "issues" => {
                        nav.push(crate::route_paths::code_global_issues());
                    }
                    "pulls" => {
                        nav.push(crate::route_paths::code_global_pulls());
                    }
                    "repos" => {
                        nav.push(crate::route_paths::code_repositories());
                    }
                    "snippets" => {
                        nav.push(crate::route_paths::code_snippets());
                    }
                    "home" => {
                        nav.push(crate::route_paths::code_home());
                    }
                    _ => {}
                }
            }
        });
    });

    use_drop(move || {
        let _ = document::eval("window.__nbCodeKeysCleanup?.()");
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
                div { "data-code-shortcuts-help": "true",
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
