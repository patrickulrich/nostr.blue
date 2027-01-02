//! Lightweight accessible dialog primitive backing [`crate::Modal`] and [`crate::Sheet`].
//!
//! Provides ARIA dialog semantics (`role="dialog"`, `aria-modal`, `aria-labelledby`,
//! `aria-describedby`), Escape / backdrop close requests, and initial focus entry
//! without pulling in `nostrblue-ui` or its transitive logger/time crates.

use dioxus::prelude::*;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_DIALOG_ID: AtomicU64 = AtomicU64::new(1);

fn next_dialog_uid() -> u64 {
    NEXT_DIALOG_ID.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Copy)]
struct DialogContext {
    is_modal: ReadSignal<bool>,
    on_close_request: Callback<()>,
    title_id: Signal<Option<String>>,
    description_id: Signal<Option<String>>,
    default_title_id: Memo<String>,
    default_description_id: Memo<String>,
}

/// Returns `true` when the current component renders inside a [`DialogRoot`].
///
/// Uses non-hook `dioxus::core::try_consume_context` instead of `try_use_context`
/// so callers (such as `OverlayShown`) can evaluate this conditionally (e.g. on
/// the RHS of `||`) without violating Dioxus's rules of hooks.
pub(crate) fn has_dialog_context() -> bool {
    dioxus::core::try_consume_context::<DialogContext>().is_some()
}

#[derive(Props, Clone, PartialEq)]
pub struct DialogRootProps {
    #[props(default)]
    pub id: ReadSignal<Option<String>>,
    #[props(default = ReadSignal::new(Signal::new(true)))]
    pub is_modal: ReadSignal<bool>,
    #[props(default)]
    pub open: ReadSignal<Option<bool>>,
    #[props(default)]
    pub default_open: bool,
    #[props(default)]
    pub on_open_change: Callback<bool>,
    #[props(extends = GlobalAttributes)]
    pub attributes: Vec<Attribute>,
    pub children: Element,
}

#[component]
pub fn DialogRoot(props: DialogRootProps) -> Element {
    let uid = use_hook(next_dialog_uid);
    let mut uncontrolled_open = use_signal(|| props.default_open);
    let title_id = use_signal(|| None::<String>);
    let description_id = use_signal(|| None::<String>);
    let default_title_id = use_memo(move || format!("nb-dialog-title-{uid}"));
    let default_description_id = use_memo(move || format!("nb-dialog-desc-{uid}"));

    let open_prop = props.open;
    let on_open_change = props.on_open_change;
    let is_open = open_prop.cloned().unwrap_or_else(|| *uncontrolled_open.read());

    let on_close_request = use_callback(move |()| {
        if open_prop.cloned().is_none() {
            uncontrolled_open.set(false);
        }
        on_open_change.call(false);
    });

    use_context_provider(|| DialogContext {
        is_modal: props.is_modal,
        on_close_request,
        title_id,
        description_id,
        default_title_id,
        default_description_id,
    });

    if !is_open {
        return rsx! {};
    }

    let id_val = props.id.cloned();
    rsx! {
        div {
            id: id_val,
            "data-state": "open",
            onclick: move |_| on_close_request.call(()),
            onkeydown: move |e: KeyboardEvent| {
                if e.key() == Key::Escape {
                    e.stop_propagation();
                    on_close_request.call(());
                }
            },
            ..props.attributes,
            {props.children}
        }
    }
}

#[derive(Props, Clone, PartialEq)]
pub struct DialogContentProps {
    #[props(default)]
    pub id: ReadSignal<Option<String>>,
    #[props(default)]
    pub class: Option<String>,
    #[props(extends = GlobalAttributes)]
    pub attributes: Vec<Attribute>,
    pub children: Element,
}

#[component]
pub fn DialogContent(props: DialogContentProps) -> Element {
    let uid = use_hook(next_dialog_uid);
    let ctx = try_use_context::<DialogContext>();
    let id_str = props
        .id
        .cloned()
        .unwrap_or_else(|| format!("nb-dialog-content-{uid}"));
    let is_modal = ctx.map(|c| *c.is_modal.read()).unwrap_or(true);
    let labelled_by = ctx.and_then(|c| c.title_id.read().clone());
    let described_by = ctx.and_then(|c| c.description_id.read().clone());
    let has_explicit_aria_label = props
        .attributes
        .iter()
        .any(|a| {
            matches!(a.name, "aria-label" | "aria_label" | "aria-labelledby")
                && !matches!(a.value, dioxus::core::AttributeValue::None)
        });
    let effective_labelled_by = if has_explicit_aria_label {
        None
    } else {
        labelled_by
    };
    let fallback_aria_label = if !has_explicit_aria_label && effective_labelled_by.is_none() {
        Some("Dialog")
    } else {
        None
    };

    // Move keyboard focus into the dialog on mount, trap Tab/Shift+Tab within
    // modal dialogs, and listen for document-level Escape so Escape works even
    // if focus is temporarily outside the dialog container.
    // Ancestor `use_focus_return` effects run before child effects, preserving focus return.
    let focus_id = id_str.clone();
    let drop_id = id_str.clone();
    use_effect(move || {
        let target_id = focus_id.clone();
        let mut eval = document::eval(
            r#"
            const [id, isModal] = await dioxus.recv();
            const el = document.getElementById(id);
            if (!el) return;
            window.__nbDialogCleanups = window.__nbDialogCleanups || {};
            if (typeof window.__nbDialogCleanups[id] === 'function') {
                window.__nbDialogCleanups[id]();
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
            const cleanup = () => {
                document.removeEventListener('keydown', onKeyDown, true);
                if (window.__nbDialogCleanups) delete window.__nbDialogCleanups[id];
            };
            const isFlexOrGridParent = (node) => {
                const parent = node && node.parentElement;
                if (!parent) return false;
                const display = window.getComputedStyle(parent).display;
                return (
                    display === 'flex' ||
                    display === 'inline-flex' ||
                    display === 'grid' ||
                    display === 'inline-grid'
                );
            };
            const createsStackingContext = (node, style, numericZ, zApplies) => {
                const pos = style.position;
                if (pos === 'fixed' || pos === 'sticky') return true;
                if (numericZ && zApplies) return true;
                const opacity = Number.parseFloat(style.opacity);
                if (Number.isFinite(opacity) && opacity < 1) return true;
                if (
                    style.isolation === 'isolate' ||
                    (style.transform && style.transform !== 'none') ||
                    (style.filter && style.filter !== 'none') ||
                    (style.backdropFilter && style.backdropFilter !== 'none') ||
                    (style.perspective && style.perspective !== 'none') ||
                    (style.clipPath && style.clipPath !== 'none') ||
                    (style.mask && style.mask !== 'none') ||
                    (style.mixBlendMode && style.mixBlendMode !== 'normal')
                ) {
                    return true;
                }
                const contain = style.contain || '';
                if (/\b(layout|paint|strict|content)\b/.test(contain)) return true;
                const willChange = style.willChange || '';
                if (/\b(opacity|transform|filter|backdrop-filter|perspective|clip-path|mask|isolation|mix-blend-mode|z-index)\b/.test(willChange)) {
                    return true;
                }
                return false;
            };
            const getStackingPath = (node) => {
                const chain = [];
                let cur = node;
                while (cur && cur !== document.body && cur !== document.documentElement) {
                    chain.push(cur);
                    cur = cur.parentElement;
                }
                chain.reverse();
                const path = [];
                for (let i = 0; i < chain.length; i++) {
                    const current = chain[i];
                    const style = window.getComputedStyle(current);
                    const z = Number.parseInt(style.zIndex, 10);
                    const numericZ = Number.isFinite(z);
                    const zApplies = style.position !== 'static' || isFlexOrGridParent(current);
                    if (createsStackingContext(current, style, numericZ, zApplies)) {
                        path.push({ el: current, z: (numericZ && zApplies) ? z : 0 });
                    }
                }
                return path;
            };
            const compareDialogs = (a, pathA, b, pathB) => {
                const len = Math.min(pathA.length, pathB.length);
                for (let i = 0; i < len; i++) {
                    if (pathA[i].el === pathB[i].el) continue;
                    if (pathA[i].z !== pathB[i].z) return pathA[i].z - pathB[i].z;
                    const rel = pathA[i].el.compareDocumentPosition(pathB[i].el);
                    return (rel & Node.DOCUMENT_POSITION_FOLLOWING) ? -1 : 1;
                }
                if (pathA.length !== pathB.length) {
                    if (pathA.length > pathB.length) {
                        return pathA[len].z < 0 ? -1 : 1;
                    }
                    return pathB[len].z < 0 ? 1 : -1;
                }
                if (a.contains(b)) return -1;
                if (b.contains(a)) return 1;
                const rel = a.compareDocumentPosition(b);
                return (rel & Node.DOCUMENT_POSITION_FOLLOWING) ? -1 : 1;
            };
            const getTopDialog = () => {
                const dialogs = Array.from(document.querySelectorAll('[role="dialog"]')).filter(
                    (d) => d.isConnected
                );
                if (!dialogs.length) return null;
                let best = dialogs[0];
                let bestPath = getStackingPath(best);
                for (let i = 1; i < dialogs.length; i++) {
                    const d = dialogs[i];
                    const path = getStackingPath(d);
                    if (compareDialogs(d, path, best, bestPath) > 0) {
                        best = d;
                        bestPath = path;
                    }
                }
                return best;
            };
            const onKeyDown = (e) => {
                if (!el.isConnected) {
                    cleanup();
                    return;
                }
                if (e.key === 'Escape') {
                    // Only intercept document-level Escape when focus escaped the dialog
                    // (in-dialog Escape is handled directly by Dioxus onkeydown).
                    // Always stop propagation on the topmost dialog so non-dismissible
                    // top modals consume Escape instead of letting it fall through to
                    // lower dialogs or global layout listeners.
                    if (getTopDialog() === el && !el.contains(document.activeElement)) {
                        e.preventDefault();
                        e.stopPropagation();
                        e.stopImmediatePropagation();
                        dioxus.send('escape');
                    }
                    return;
                }
                if (!isModal || e.key !== 'Tab') return;
                if (getTopDialog() !== el) return;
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
            window.__nbDialogCleanups[id] = cleanup;
            document.addEventListener('keydown', onKeyDown, true);
            "#,
        );
        let _ = eval.send((target_id, is_modal));
        spawn(async move {
            while let Ok(msg) = eval.recv::<String>().await {
                if msg == "escape"
                    && let Some(c) = ctx
                {
                    c.on_close_request.call(());
                }
            }
        });
    });
    use_drop(move || {
        let eval = document::eval(
            r#"
            const id = await dioxus.recv();
            if (window.__nbDialogCleanups && typeof window.__nbDialogCleanups[id] === 'function') {
                window.__nbDialogCleanups[id]();
            }
            "#,
        );
        let _ = eval.send(drop_id);
    });

    rsx! {
        div {
            id: "{id_str}",
            role: "dialog",
            "aria-modal": if is_modal { "true" } else { "false" },
            "aria-label": fallback_aria_label,
            "aria-labelledby": effective_labelled_by,
            "aria-describedby": described_by,
            tabindex: "-1",
            class: props.class,
            onclick: move |e: MouseEvent| e.stop_propagation(),
            onkeydown: move |e: KeyboardEvent| {
                if e.key() == Key::Escape {
                    e.stop_propagation();
                    if let Some(c) = ctx {
                        c.on_close_request.call(());
                    }
                }
            },
            ..props.attributes,
            {props.children}
        }
    }
}

#[derive(Props, Clone, PartialEq)]
pub struct DialogTitleProps {
    #[props(default)]
    pub id: ReadSignal<Option<String>>,
    #[props(extends = GlobalAttributes)]
    pub attributes: Vec<Attribute>,
    pub children: Element,
}

#[component]
pub fn DialogTitle(props: DialogTitleProps) -> Element {
    let ctx = try_use_context::<DialogContext>();
    let resolved_id = props
        .id
        .cloned()
        .or_else(|| ctx.map(|c| c.default_title_id.read().clone()));

    let id_for_effect = resolved_id.clone();
    use_effect(move || {
        if let Some(mut c) = ctx {
            let differs = c.title_id.peek().as_ref() != id_for_effect.as_ref();
            if differs {
                c.title_id.set(id_for_effect.clone());
            }
        }
    });
    use_drop(move || {
        if let Some(mut c) = ctx
            && let Ok(mut w) = c.title_id.try_write()
        {
            *w = None;
        }
    });

    rsx! {
        h2 { id: resolved_id, ..props.attributes, {props.children} }
    }
}

#[derive(Props, Clone, PartialEq)]
pub struct DialogDescriptionProps {
    #[props(default)]
    pub id: ReadSignal<Option<String>>,
    #[props(extends = GlobalAttributes)]
    pub attributes: Vec<Attribute>,
    pub children: Element,
}

#[component]
pub fn DialogDescription(props: DialogDescriptionProps) -> Element {
    let ctx = try_use_context::<DialogContext>();
    let resolved_id = props
        .id
        .cloned()
        .or_else(|| ctx.map(|c| c.default_description_id.read().clone()));

    let id_for_effect = resolved_id.clone();
    use_effect(move || {
        if let Some(mut c) = ctx {
            let differs = c.description_id.peek().as_ref() != id_for_effect.as_ref();
            if differs {
                c.description_id.set(id_for_effect.clone());
            }
        }
    });
    use_drop(move || {
        if let Some(mut c) = ctx
            && let Ok(mut w) = c.description_id.try_write()
        {
            *w = None;
        }
    });

    rsx! {
        p { id: resolved_id, ..props.attributes, {props.children} }
    }
}
