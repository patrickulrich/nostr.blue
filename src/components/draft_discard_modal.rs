use crate::components::modal::{DialogDescription, DialogTitle, Modal, ModalSize};
use dioxus::prelude::*;

#[derive(Props, Clone, PartialEq)]
pub struct DraftDiscardModalProps {
    pub on_save: EventHandler<()>,
    pub on_discard: EventHandler<()>,
    pub on_continue: EventHandler<()>,
}

/// The three ways out of leaving a draft: save it, discard it, or keep
/// editing. Rendered by its caller only while the question stands.
#[component]
pub fn DraftDiscardModal(props: DraftDiscardModalProps) -> Element {
    let open = use_signal(|| true);
    rsx! {
        Modal {
            open,
            on_close: Some(EventHandler::new(move |_| props.on_continue.call(()))),
            size: ModalSize::Sm,
            class: "p-6 rounded-lg",
            DialogTitle { class: "text-lg font-semibold mb-2", "Unsaved Content" }
            DialogDescription {
                class: "text-sm text-muted-foreground mb-6",
                "You have content that will be lost. What would you like to do?"
            }
            div { class: "flex flex-col gap-2",
                button {
                    class: "w-full px-4 py-2 bg-primary text-primary-foreground rounded-lg font-medium hover:bg-primary/90 transition",
                    onclick: move |_| props.on_save.call(()),
                    "Save Draft"
                }
                button {
                    class: "w-full px-4 py-2 border border-border rounded-lg font-medium hover:bg-accent transition",
                    onclick: move |_| props.on_discard.call(()),
                    "Discard"
                }
                button {
                    class: "w-full px-4 py-2 text-muted-foreground hover:text-foreground hover:bg-accent rounded-lg transition",
                    onclick: move |_| props.on_continue.call(()),
                    "Continue Editing"
                }
            }
        }
    }
}
