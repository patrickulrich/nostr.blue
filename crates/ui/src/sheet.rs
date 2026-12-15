//! A sheet: a dialog that slides in from one edge of the page.
//!
//! It is the `Sheet` to the `Modal`'s centred panel, on the same primitive
//! and — through [`overlay`] — the same stack: a sheet and a modal open
//! together sit one above the other in the order they were opened, a close
//! request is for the top one only, and focus goes back to the element that
//! had it when the sheet was shown.

use crate::overlay::{use_focus_return, use_overlay, OverlayShown};
use dioxus::prelude::*;
use dioxus_primitives::dialog::{
    self, DialogCtx, DialogDescriptionProps, DialogRootProps, DialogTitleProps,
};

/// The `z-index` of the sheet opened first — where `.sheet-root` sits, above
/// everything on the page but toasts.
const BASE_Z_INDEX: usize = 1000;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SheetSide {
    Top,
    #[default]
    Right,
    Bottom,
    Left,
}

impl SheetSide {
    fn as_str(self) -> &'static str {
        match self {
            Self::Top => "top",
            Self::Right => "right",
            Self::Bottom => "bottom",
            Self::Left => "left",
        }
    }
}

#[component]
pub fn Sheet(props: DialogRootProps) -> Element {
    let overlay = use_overlay(BASE_Z_INDEX);
    use_focus_return(overlay);

    let on_open_change = props.on_open_change;
    let open = props.open;
    // The primitive asks to close on Escape and on a press outside the sheet;
    // the overlay on top takes that, once per showing. A sheet answers by
    // setting `open` to `false` itself, and closing the dialog returns focus
    // outside its panel, which the primitive reads as another request.
    let take_or_pass = Callback::new(move |next: bool| {
        if next || overlay.take_close_request() {
            on_open_change.call(next);
            if !next && open.cloned() != Some(false) {
                // Still open: the caller kept it, and may be asked again.
                overlay.allow_close_again();
            }
        }
    });

    // The sheet's layer goes on its root, ahead of any style the caller gave.
    let mut attributes = props.attributes;
    let z_index = format!("z-index: {};", overlay.z_index());
    match attributes.iter_mut().find(|attribute| attribute.name == "style") {
        Some(style) => match &style.value {
            dioxus::dioxus_core::AttributeValue::Text(existing) => {
                style.value = dioxus::dioxus_core::AttributeValue::Text(format!("{z_index}{existing}"))
            }
            _ => style.value = dioxus::dioxus_core::AttributeValue::Text(z_index),
        },
        None => attributes.push(Attribute::new("style", z_index, None, false)),
    }
    let mut root_class = "sheet-root".to_string();
    if let Some(pos) = attributes.iter().position(|attribute| attribute.name == "class") {
        let existing = attributes.remove(pos);
        if let dioxus::dioxus_core::AttributeValue::Text(extra) = existing.value
            && !extra.is_empty()
        {
            root_class = format!("sheet-root {extra}");
        }
    }

    rsx! {
        document::Link { rel: "stylesheet", href: asset!("./sheet.css") }
        dialog::DialogRoot {
            class: root_class,
            id: props.id,
            is_modal: props.is_modal,
            open: props.open,
            default_open: props.default_open,
            on_open_change: take_or_pass,
            attributes,
            OverlayShown { overlay }
            {props.children}
        }
    }
}

#[component]
pub fn SheetContent(
    #[props(default = ReadSignal::new(Signal::new(None)))] id: ReadSignal<Option<String>>,
    #[props(default)] side: SheetSide,
    #[props(default)] class: Option<String>,
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    let class = class
        .map(|existing| format!("sheet {existing}"))
        .unwrap_or_else(|| "sheet".to_string());

    rsx! {
        dialog::DialogContent {
            class,
            id,
            "data-side": side.as_str(),
            attributes,
            {children}
        }
    }
}

#[component]
pub fn SheetHeader(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    rsx! {
        div { class: "sheet-header", ..attributes, {children} }
    }
}

#[component]
pub fn SheetFooter(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    children: Element,
) -> Element {
    rsx! {
        div { class: "sheet-footer", ..attributes, {children} }
    }
}

#[component]
pub fn SheetTitle(props: DialogTitleProps) -> Element {
    rsx! {
        dialog::DialogTitle {
            class: "sheet-title",
            id: props.id,
            attributes: props.attributes,
            {props.children}
        }
    }
}

#[component]
pub fn SheetDescription(props: DialogDescriptionProps) -> Element {
    rsx! {
        dialog::DialogDescription {
            class: "sheet-description",
            id: props.id,
            attributes: props.attributes,
            {props.children}
        }
    }
}

#[component]
pub fn SheetClose(
    #[props(extends = GlobalAttributes)] attributes: Vec<Attribute>,
    r#as: Option<Callback<Vec<Attribute>, Element>>,
    children: Element,
) -> Element {
    let ctx: DialogCtx = use_context();

    let mut attrs = attributes;
    attrs.push(Attribute::new(
        "onclick",
        dioxus::dioxus_core::AttributeValue::listener(move |_: Event<MouseData>| {
            ctx.set_open(false);
        }),
        None,
        false,
    ));

    if let Some(renderer) = r#as {
        renderer.call(attrs)
    } else {
        rsx! {
            button { ..attrs, {children} }
        }
    }
}
