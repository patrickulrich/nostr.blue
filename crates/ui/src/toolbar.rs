//! Lightweight accessible toolbar primitive with roving arrow-key navigation
//! (local replacement for `nostrblue-ui::toolbar`).

use dioxus::prelude::*;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_TOOLBAR_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy)]
struct ToolbarContext {
    disabled: ReadSignal<bool>,
}

#[component]
pub fn Toolbar(
    #[props(default)] disabled: ReadSignal<bool>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let uid = use_hook(|| NEXT_TOOLBAR_ID.fetch_add(1, Ordering::Relaxed));
    let dom_id = format!("nb-toolbar-{uid}");
    let dom_id_for_key = dom_id.clone();

    use_context_provider(|| ToolbarContext { disabled });

    rsx! {
        div {
            id: "{dom_id}",
            role: "toolbar",
            onkeydown: move |e: KeyboardEvent| {
                let dir: Option<&'static str> = match e.key() {
                    Key::ArrowRight => Some("next"),
                    Key::ArrowLeft => Some("prev"),
                    Key::Home => Some("first"),
                    Key::End => Some("last"),
                    _ => None,
                };
                if let Some(dir) = dir {
                    e.prevent_default();
                    let id = dom_id_for_key.clone();
                    spawn(async move {
                        let eval = document::eval(
                            r#"
                            const [id, dir] = await dioxus.recv();
                            const bar = document.getElementById(id);
                            if (!bar) return;
                            const btns = Array.from(bar.querySelectorAll('button:not([disabled])'));
                            if (!btns.length) return;
                            const idx = btns.indexOf(document.activeElement);
                            let next = 0;
                            if (dir === 'next') next = idx < 0 ? 0 : (idx + 1) % btns.length;
                            else if (dir === 'prev') next = idx <= 0 ? btns.length - 1 : idx - 1;
                            else if (dir === 'last') next = btns.length - 1;
                            btns[next].focus();
                            "#,
                        );
                        let _ = eval.send((id, dir));
                    });
                }
            },
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn ToolbarButton(
    index: usize,
    #[props(default)] disabled: bool,
    on_click: EventHandler<MouseEvent>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = try_use_context::<ToolbarContext>();
    let parent_disabled = ctx.map(|c| *c.disabled.read()).unwrap_or(false);
    let _ = index;
    rsx! {
        button {
            r#type: "button",
            disabled: disabled || parent_disabled,
            onclick: move |e: MouseEvent| {
                if !disabled && !parent_disabled {
                    on_click.call(e);
                }
            },
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn ToolbarSeparator(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
) -> Element {
    rsx! {
        div {
            role: "separator",
            "aria-orientation": "vertical",
            ..attributes,
        }
    }
}
