//! Opaque full-viewport lock backdrop for Privacy Lock gates.
//!
//! Lives in `nostrblue-ui` so application routes and components never spell raw
//! `fixed inset-0` overlay styling directly (`source_hygiene` Rule 9).
//!
//! Registers on the shared [`crate::overlay`] stack with base `z-index: 10000`
//! (strictly above `ToastProvider` `9999`, `Sheet` `1000`, and `MediaLightbox`
//! `120+`), traps keyboard `Tab` focus inside the lock card, restores focus via
//! [`crate::overlay::use_focus_return`], and either swallows `Escape` / Back
//! (`blocks_dismissal = true`, e.g. `App` lock) or invokes `on_cancel` for
//! scoped gates.

use crate::overlay::{use_focus_return, use_overlay, OverlayShown};
use crate::use_stale_guard::use_stale_guard;
use dioxus::prelude::*;
use std::sync::atomic::{AtomicU64, Ordering};

/// Base `z-index` for Privacy Lock backdrops — strictly above `ToastProvider`
/// (`9999`), `Sheet` (`1000`), `MediaLightbox` (`120+`), and `Modal` (`50+`).
const BASE_Z_INDEX: usize = 10_000;

static NEXT_BACKDROP_ID: AtomicU64 = AtomicU64::new(1);

fn next_backdrop_uid() -> u64 {
    NEXT_BACKDROP_ID.fetch_add(1, Ordering::Relaxed)
}

/// Opaque full-screen blocking dialog overlay rendered over locked scopes
/// (`App`, `Messages`, `Wallet`, `KeyBackup`).
#[component]
pub fn PrivacyLockBackdrop(
    /// Accessible dialog name read by assistive technology.
    #[props(default = "Privacy Lock".to_string())]
    aria_label: String,
    /// Optional additional utility classes for the backdrop container.
    #[props(default)]
    class: Option<String>,
    /// When `true` (e.g. `LockScope::App`), consumes `Escape` and Android
    /// hardware Back without dismissing the lock screen or any lower overlay.
    /// When `false`, `Escape` and hardware Back invoke `on_cancel` if provided.
    #[props(default = true)]
    blocks_dismissal: bool,
    /// Optional cancel handler for scoped gates (`Messages`, `Wallet`,
    /// `KeyBackup`). Ignored when `blocks_dismissal` is `true`.
    #[props(default)]
    on_cancel: Option<EventHandler<()>>,
    /// Lock screen card content.
    children: Element,
) -> Element {
    let overlay = use_overlay(BASE_Z_INDEX);
    use_focus_return(overlay);

    let uid = use_hook(next_backdrop_uid);
    let id_str = format!("nb-privacy-lock-{uid}");
    let extra = class.unwrap_or_default();

    let cancel_cb = use_callback(move |()| {
        if !blocks_dismissal
            && let Some(handler) = on_cancel
        {
            handler.call(());
        }
    });
    let effective_on_close = (!blocks_dismissal && on_cancel.is_some()).then_some(cancel_cb);
    let effective_blocks_dismissal = blocks_dismissal || on_cancel.is_none();

    let focus_id = id_str.clone();
    let drop_id = id_str.clone();
    let trap_guard = use_stale_guard();
    use_effect(use_reactive(&blocks_dismissal, move |is_blocking| {
        let stamp = trap_guard.bump();
        let target_id = focus_id.clone();
        let mut eval = document::eval(
            r#"
            const [id, blocksDismissal] = await dioxus.recv();
            const el = document.getElementById(id);
            if (!el) return;
            window.__nbPrivacyLockCleanups = window.__nbPrivacyLockCleanups || {};
            if (typeof window.__nbPrivacyLockCleanups[id] === 'function') {
                window.__nbPrivacyLockCleanups[id]();
            }
            const FOCUSABLE = 'a[href], area[href], button:not([disabled]), input:not([disabled]):not([type="hidden"]), select:not([disabled]), textarea:not([disabled]), iframe, [tabindex]:not([tabindex="-1"]), [contenteditable="true"]';
            if (!el.contains(document.activeElement)) {
                const autoFocus = el.querySelector('[autofocus]');
                if (autoFocus && typeof autoFocus.focus === 'function') {
                    autoFocus.focus({ preventScroll: true });
                } else if (typeof el.focus === 'function') {
                    el.focus({ preventScroll: true });
                }
            }
            const getDialogZ = (node) => {
                let maxZ = 0;
                let cur = node;
                while (cur && cur !== document.body && cur !== document.documentElement) {
                    const style = window.getComputedStyle(cur);
                    if (style.position !== 'static') {
                        const z = Number.parseInt(style.zIndex, 10);
                        if (Number.isFinite(z)) maxZ = Math.max(maxZ, z);
                    }
                    cur = cur.parentElement;
                }
                return maxZ;
            };
            const getTopDialog = () => {
                const dialogs = Array.from(document.querySelectorAll('[role="dialog"]')).filter(
                    (d) => d.isConnected
                );
                if (!dialogs.length) return null;
                let best = dialogs[0];
                let bestZ = getDialogZ(best);
                for (let i = 1; i < dialogs.length; i++) {
                    const d = dialogs[i];
                    const z = getDialogZ(d);
                    if (z > bestZ || best.contains(d) || (z === bestZ && !d.contains(best))) {
                        best = d;
                        bestZ = z;
                    }
                }
                return best;
            };
            const cleanup = () => {
                document.removeEventListener('keydown', onKeyDown, true);
                if (window.__nbPrivacyLockCleanups) delete window.__nbPrivacyLockCleanups[id];
            };
            const onKeyDown = (e) => {
                if (!el.isConnected) {
                    cleanup();
                    return;
                }
                if (getTopDialog() !== el) return;
                if (e.key === 'Escape') {
                    e.preventDefault();
                    e.stopPropagation();
                    e.stopImmediatePropagation();
                    if (!blocksDismissal) {
                        dioxus.send('escape');
                    }
                    return;
                }
                if (e.key !== 'Tab') return;
                const nodes = Array.from(el.querySelectorAll(FOCUSABLE)).filter((n) => {
                    const style = window.getComputedStyle(n);
                    return style.display !== 'none' && style.visibility !== 'hidden' && n.offsetParent !== null;
                });
                if (nodes.length === 0) {
                    e.preventDefault();
                    el.focus({ preventScroll: true });
                    return;
                }
                const first = nodes[0];
                const last = nodes[nodes.length - 1];
                const active = document.activeElement;
                if (e.shiftKey) {
                    if (active === first || active === el || !el.contains(active)) {
                        e.preventDefault();
                        last.focus();
                    }
                } else if (active === last || !el.contains(active)) {
                    e.preventDefault();
                    first.focus();
                }
            };
            window.__nbPrivacyLockCleanups[id] = cleanup;
            document.addEventListener('keydown', onKeyDown, true);
            "#,
        );
        let _ = eval.send((target_id, is_blocking));
        spawn(async move {
            while let Ok(msg) = eval.recv::<String>().await {
                if trap_guard.is_stale(stamp) {
                    break;
                }
                if msg == "escape" && !is_blocking {
                    cancel_cb.call(());
                }
            }
        });
    }));

    use_drop(move || {
        let eval = document::eval(
            r#"
            const id = await dioxus.recv();
            if (window.__nbPrivacyLockCleanups && typeof window.__nbPrivacyLockCleanups[id] === 'function') {
                window.__nbPrivacyLockCleanups[id]();
            }
            "#,
        );
        let _ = eval.send(drop_id);
    });

    rsx! {
        div {
            id: "{id_str}",
            class: "fixed inset-0 bg-background/95 backdrop-blur-xl flex items-center justify-center p-4 {extra}",
            style: "z-index: {overlay.z_index()}",
            role: "dialog",
            aria_modal: "true",
            aria_label: "{aria_label}",
            tabindex: "-1",
            onclick: move |e: MouseEvent| e.stop_propagation(),
            onkeydown: move |e: KeyboardEvent| {
                if e.key() == Key::Escape {
                    e.stop_propagation();
                }
            },
            OverlayShown {
                overlay,
                on_close: effective_on_close,
                blocks_dismissal: Some(effective_blocks_dismissal),
            }
            {children}
        }
    }
}
