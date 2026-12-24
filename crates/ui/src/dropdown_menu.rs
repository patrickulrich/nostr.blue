//! Accessible dropdown menu primitive (local replacement for `nostrblue-ui::dropdown_menu`).

use crate::popover::PopoverBackdrop;
use dioxus::prelude::*;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_MENU_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy)]
struct DropdownMenuContext {
    menu_id: u64,
    is_open: Memo<bool>,
    set_open: Callback<bool>,
}

#[component]
pub fn DropdownMenu(
    #[props(default)] open: Option<bool>,
    #[props(default)] default_open: bool,
    #[props(default)] on_open_change: Option<EventHandler<bool>>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let menu_id = use_hook(|| NEXT_MENU_ID.fetch_add(1, Ordering::Relaxed));
    let mut uncontrolled = use_signal(|| default_open);
    let mut controlled = use_signal(|| open);
    if *controlled.peek() != open {
        controlled.set(open);
    }

    let is_open = use_memo(move || {
        controlled
            .read()
            .unwrap_or_else(|| *uncontrolled.read())
    });

    let set_open = use_callback(move |next: bool| {
        if controlled.peek().is_none() {
            uncontrolled.set(next);
        }
        if let Some(handler) = on_open_change {
            handler.call(next);
        }
    });

    use_context_provider(|| DropdownMenuContext {
        menu_id,
        is_open,
        set_open,
    });

    rsx! {
        div {
            "data-state": if *is_open.read() { "open" } else { "closed" },
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn DropdownMenuTrigger(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_context::<DropdownMenuContext>();
    let open = *ctx.is_open.read();
    rsx! {
        button {
            r#type: "button",
            "aria-haspopup": "menu",
            "aria-expanded": if open { "true" } else { "false" },
            onclick: move |e: MouseEvent| {
                e.stop_propagation();
                let next = !*ctx.is_open.peek();
                ctx.set_open.call(next);
            },
            onkeydown: move |e: KeyboardEvent| match e.key() {
                Key::Escape if *ctx.is_open.peek() => {
                    e.stop_propagation();
                    ctx.set_open.call(false);
                }
                Key::ArrowDown if !*ctx.is_open.peek() => {
                    e.prevent_default();
                    ctx.set_open.call(true);
                }
                _ => {}
            },
            ..attributes,
            {children}
        }
    }
}

#[component]
pub fn DropdownMenuContent(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_context::<DropdownMenuContext>();
    if !*ctx.is_open.read() {
        return rsx! {};
    }
    let menu_dom_id = format!("nb-dropdown-menu-{}", ctx.menu_id);
    let menu_dom_id_for_key = menu_dom_id.clone();
    let on_backdrop_close = use_callback(move |()| ctx.set_open.call(false));

    rsx! {
        PopoverBackdrop {
            z_class: "z-30".to_string(),
            on_close: on_backdrop_close,
        }
        div {
            id: "{menu_dom_id}",
            role: "menu",
            tabindex: "-1",
            onclick: move |e: MouseEvent| e.stop_propagation(),
            onkeydown: move |e: KeyboardEvent| {
                let dir: Option<&'static str> = match e.key() {
                    Key::Escape => {
                        e.stop_propagation();
                        ctx.set_open.call(false);
                        return;
                    }
                    Key::ArrowDown => Some("next"),
                    Key::ArrowUp => Some("prev"),
                    Key::Home => Some("first"),
                    Key::End => Some("last"),
                    _ => None,
                };
                if let Some(dir) = dir {
                    e.prevent_default();
                    let id = menu_dom_id_for_key.clone();
                    spawn(async move {
                        let eval = document::eval(
                            r#"
                            const [id, dir] = await dioxus.recv();
                            const menu = document.getElementById(id);
                            if (!menu) return;
                            const items = Array.from(menu.querySelectorAll('[role="menuitem"]:not([disabled])'));
                            if (!items.length) return;
                            const idx = items.indexOf(document.activeElement);
                            let next = 0;
                            if (dir === 'next') next = idx < 0 ? 0 : (idx + 1) % items.length;
                            else if (dir === 'prev') next = idx <= 0 ? items.length - 1 : idx - 1;
                            else if (dir === 'last') next = items.length - 1;
                            items[next].focus();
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
pub fn DropdownMenuItem<T: Clone + PartialEq + 'static>(
    value: T,
    index: usize,
    #[props(default)] disabled: bool,
    on_select: EventHandler<T>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let ctx = use_context::<DropdownMenuContext>();
    let _ = index;
    rsx! {
        button {
            r#type: "button",
            role: "menuitem",
            disabled,
            onclick: move |e: MouseEvent| {
                e.stop_propagation();
                if disabled {
                    return;
                }
                on_select.call(value.clone());
                ctx.set_open.call(false);
            },
            ..attributes,
            {children}
        }
    }
}
