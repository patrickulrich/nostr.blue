//! A modal dialog, on the dialog primitive.
//!
//! One blocking overlay with one panel. What the primitive gives every use
//! of it is what makes a dialog a dialog: the `dialog` role and
//! `aria-modal`, its name from its title, a focus trap, Escape, and a press
//! outside the panel.
//!
//! Open overlays stack, each one layer above the ones opened before it, and a
//! close request — Escape, a press on the backdrop — is for the top one only:
//! the primitive scopes its own Escape and outside-dismiss to one sub-tree,
//! so without that rule two dialogs open side by side would close together.
//! When the overlay goes away, focus goes back to the element that had it
//! when the overlay was shown. [`overlay`] carries those rules, and the
//! `Sheet` shares them.
//!
//! A modal does not close itself. Escape and the backdrop are *requests*,
//! and they go the way a close button goes: to `on_close`, where the caller
//! decides — it may refuse while a save or an upload is in progress — and
//! closes the modal itself, by taking it out of the tree or by setting `open`
//! to `false`.
//!
//! A caller lays out its own panel content — [`ModalHeader`], [`ModalBody`]
//! and [`ModalFooter`] are the usual parts, and [`DialogTitle`] and
//! [`DialogDescription`] give it a name and a description for assistive
//! technology — or it passes `title` and gets a header with a close button.
//! A dialog whose content has neither a `title` nor a `DialogTitle` needs a
//! `label`: a dialog without a name is announced as nothing.

use super::overlay::{use_focus_return, use_overlay, OverlayShown};
use dioxus::prelude::*;
use dioxus_primitives::dialog::{DialogContent, DialogRoot};

pub use dioxus_primitives::dialog::{DialogDescription, DialogTitle};

/// The `z-index` of the modal opened first — where the old `Modal` sat.
const BASE_Z_INDEX: usize = 50;

/// How wide a modal's panel is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModalSize {
    /// A question, a confirmation.
    Sm,
    /// A short form.
    Md,
    /// A form with a few fields.
    Lg,
    /// Settings, a table.
    Xl,
}

/// Where a modal's panel sits in the viewport.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ModalAnchor {
    /// Centred: a question, a form.
    #[default]
    Center,
    /// Near the top, leaving room below it — for a panel that is tall and
    /// scrolls, so that it reads from its first line and the last is reachable.
    Top,
}

impl ModalAnchor {
    /// The overlay: the backdrop, which is also the flex box that places the
    /// panel.
    fn overlay_class(self) -> &'static str {
        match self {
            Self::Center => "fixed inset-0 flex items-center justify-center p-4 bg-black/50 backdrop-blur-sm",
            Self::Top => "fixed inset-0 flex items-start justify-center pt-16 px-4 bg-black/50 backdrop-blur-sm",
        }
    }

    /// How tall the panel may be: it scrolls inside that.
    fn max_height_class(self) -> &'static str {
        match self {
            Self::Center => "max-h-[90vh]",
            Self::Top => "max-h-[calc(100vh-8rem)]",
        }
    }
}

impl ModalSize {
    /// The panel's width class. A panel without a size is as wide as its
    /// content.
    fn width_class(self) -> &'static str {
        match self {
            Self::Sm => "max-w-sm",
            Self::Md => "max-w-md",
            Self::Lg => "max-w-lg",
            Self::Xl => "max-w-2xl",
        }
    }
}

#[derive(Props, Clone, PartialEq)]
pub struct ModalProps {
    /// Whether the modal is shown. The caller sets it to `false` to close a
    /// modal it keeps in the tree; one it takes out of the tree needs nothing
    /// here but a signal that starts `true`.
    pub open: Signal<bool>,
    /// Asked to close — by its backdrop, Escape, or the close button of a
    /// `title` header. The caller decides, and closes the modal itself.
    #[props(default)]
    pub on_close: Option<EventHandler<()>>,
    /// The dialog's name, shown in a header with a close button and read by
    /// assistive technology as the dialog's name.
    #[props(default)]
    pub title: Option<String>,
    /// The dialog's name for assistive technology when it has no `title` and
    /// no `DialogTitle` in its content.
    #[props(default)]
    pub label: Option<String>,
    /// The panel's width. Without it the panel is as wide as its content.
    #[props(default)]
    pub size: Option<ModalSize>,
    /// Where the panel sits. Centred, unless it is tall and scrolls.
    #[props(default)]
    pub anchor: ModalAnchor,
    /// Whether the backdrop and Escape may ask to close it. Off for a dialog
    /// that must be answered.
    #[props(default = true)]
    pub dismissible: bool,
    /// Further classes for the panel.
    #[props(default)]
    pub class: Option<String>,
    /// The panel's content.
    pub children: Element,
}

/// A modal dialog: a blocking overlay with one panel.
#[component]
pub fn Modal(props: ModalProps) -> Element {
    let open = props.open;
    let overlay = use_overlay(BASE_Z_INDEX);
    use_focus_return(overlay);

    let shown = *open.read();
    let dismissible = props.dismissible;
    let on_close = props.on_close;
    // The primitive asks to close on Escape and on a press outside the panel.
    // That is a request like any other: it goes to the caller, which decides.
    // Once the caller has closed a modal it kept in the tree, the focus the
    // dialog returns outside its panel reads as another request, and is not.
    let on_open_change = move |next: bool| {
        if !next && dismissible && shown && overlay.is_top() {
            if let Some(on_close) = on_close {
                on_close.call(());
            }
        }
    };

    let (width, caller_class) = match (props.size, props.class.as_deref()) {
        (Some(size), Some(class)) => (format!("w-full {}", size.width_class()), class.to_string()),
        (Some(size), None) => (format!("w-full {}", size.width_class()), String::new()),
        (None, Some(class)) => (String::new(), class.to_string()),
        (None, None) => (String::new(), String::new()),
    };
    // The caller's radius, if it brings one, is the panel's.
    let radius = if caller_class.contains("rounded-") { "" } else { " rounded-lg" };
    let (overlay_class, max_height) = (props.anchor.overlay_class(), props.anchor.max_height_class());
    // A `DialogTitle` in the content takes precedence over this name.
    let name = props
        .title
        .clone()
        .or_else(|| props.label.clone())
        .unwrap_or_else(|| "Dialog".to_string());
    let close = move |_| {
        if dismissible {
            if let Some(on_close) = on_close {
                on_close.call(());
            }
        }
    };

    rsx! {
        DialogRoot {
            // A modal kept in the tree while closed is hidden by the primitive.
            open: shown,
            on_open_change,
            class: overlay_class,
            style: "z-index: {overlay.z_index()}",
            DialogContent {
                class: "bg-card border border-border shadow-xl {max_height} overflow-auto{radius} {width} {caller_class}",
                aria_label: name,
                OverlayShown { overlay }
                if let Some(title) = props.title.clone() {
                    ModalHeader { title, on_close: EventHandler::new(close) }
                }
                {props.children}
            }
        }
    }
}

#[derive(Props, Clone, PartialEq)]
pub struct ModalHeaderProps {
    /// The dialog's title.
    pub title: String,
    /// Called by the close button.
    pub on_close: EventHandler<()>,
}

/// A header with the dialog's title — which names the dialog for assistive
/// technology — and a close button. Inside a `Modal`.
#[component]
pub fn ModalHeader(props: ModalHeaderProps) -> Element {
    rsx! {
        div { class: "flex items-center justify-between p-4 border-b border-border",
            DialogTitle { class: "text-lg font-bold", "{props.title}" }
            button {
                class: "p-2 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition",
                aria_label: "Close",
                onclick: move |_| props.on_close.call(()),
                svg {
                    class: "w-5 h-5",
                    fill: "none",
                    stroke: "currentColor",
                    stroke_width: "2",
                    view_box: "0 0 24 24",
                    path {
                        stroke_linecap: "round",
                        stroke_linejoin: "round",
                        d: "M6 18L18 6M6 6l12 12",
                    }
                }
            }
        }
    }
}

#[derive(Props, Clone, PartialEq)]
pub struct ModalBodyProps {
    pub children: Element,
}

/// Modal body content area
#[component]
pub fn ModalBody(props: ModalBodyProps) -> Element {
    rsx! {
        div { class: "p-4", {props.children} }
    }
}

#[derive(Props, Clone, PartialEq)]
pub struct ModalFooterProps {
    pub children: Element,
}

/// Modal footer for actions
#[component]
pub fn ModalFooter(props: ModalFooterProps) -> Element {
    rsx! {
        div { class: "flex items-center justify-end gap-3 p-4 border-t border-border",
            {props.children}
        }
    }
}
