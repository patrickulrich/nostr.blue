use crate::components::modal::{DialogDescription, DialogTitle, Modal, ModalSize};
use dioxus::prelude::*;

/// A two-answer question: confirm or cancel, on the dialog primitive.
///
/// Rendered by its caller only for as long as the question stands, so it has
/// no `open`: it is shown from its first render until the caller drops it.
#[component]
pub fn ConfirmModal(
    /// The question's title.
    title: String,
    /// What is being asked or warned about.
    message: String,
    #[props(default)]
    confirm_text: Option<String>,
    #[props(default)]
    cancel_text: Option<String>,
    on_confirm: EventHandler<()>,
    on_cancel: EventHandler<()>,
    /// Confirming is the destructive step (a delete, a discard): it is drawn
    /// so.
    #[props(default = true)]
    destructive: bool,
    /// The confirm action is running. Neither button can be pressed and the
    /// dialog cannot be dismissed until it is over.
    #[props(default)]
    busy: bool,
) -> Element {
    let open = use_signal(|| true);
    let on_cancel = on_cancel;
    let confirm_class = if destructive {
        "px-4 py-2 bg-destructive text-destructive-foreground rounded-lg hover:bg-destructive/90 \
         disabled:opacity-50 transition"
    } else {
        "px-4 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 \
         disabled:opacity-50 transition"
    };
    rsx! {
        Modal {
            open,
            dismissible: !busy,
            on_close: move |_| on_cancel.call(()),
            size: ModalSize::Sm,
            class: "p-6 rounded-xl".to_string(),
            DialogTitle { class: "text-lg font-bold mb-2", "{title}" }
            DialogDescription {
                class: "text-muted-foreground mb-6 whitespace-pre-line",
                "{message}"
            }
            div { class: "flex gap-3 justify-end",
                button {
                    class: "px-4 py-2 rounded-lg hover:bg-accent transition disabled:opacity-50",
                    disabled: busy,
                    onclick: move |_| on_cancel.call(()),
                    {cancel_text.clone().unwrap_or_else(|| "Cancel".to_string())}
                }
                button {
                    class: "{confirm_class}",
                    disabled: busy,
                    onclick: move |_| on_confirm.call(()),
                    {confirm_text.clone().unwrap_or_else(|| "Confirm".to_string())}
                }
            }
        }
    }
}
