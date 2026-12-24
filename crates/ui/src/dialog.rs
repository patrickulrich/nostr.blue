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
        .any(|a| a.name == "aria-label" || a.name == "aria_label" || a.name == "aria-labelledby");
    let effective_labelled_by = if has_explicit_aria_label {
        None
    } else {
        labelled_by
    };

    // Move keyboard focus into the dialog on mount so Escape works immediately.
    // Ancestor `use_focus_return` effects run before child effects, preserving focus return.
    let focus_id = id_str.clone();
    use_effect(move || {
        let target_id = focus_id.clone();
        spawn(async move {
            let eval = document::eval(
                r#"
                const id = await dioxus.recv();
                const el = document.getElementById(id);
                if (el && !el.contains(document.activeElement)) {
                    const autoFocus = el.querySelector('[autofocus]');
                    if (autoFocus && typeof autoFocus.focus === 'function') {
                        autoFocus.focus({ preventScroll: true });
                    } else if (typeof el.focus === 'function') {
                        el.focus({ preventScroll: true });
                    }
                }
                "#,
            );
            let _ = eval.send(target_id);
        });
    });

    rsx! {
        div {
            id: "{id_str}",
            role: "dialog",
            "aria-modal": if is_modal { "true" } else { "false" },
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
        if let Some(mut c) = ctx
            && c.title_id.peek().as_ref() != id_for_effect.as_ref()
        {
            c.title_id.set(id_for_effect.clone());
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
        if let Some(mut c) = ctx
            && c.description_id.peek().as_ref() != id_for_effect.as_ref()
        {
            c.description_id.set(id_for_effect.clone());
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
