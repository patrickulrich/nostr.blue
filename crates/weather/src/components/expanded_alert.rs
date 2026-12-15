//! The expanded view of one weather alert.
use nostrblue_ui::modal::{DialogDescription, DialogTitle, Modal};
use nostrblue_services_api::weather::types::WeatherAlert;
use dioxus::prelude::*;

/// One alert, opened. It has its own close button and is not dismissed by a
/// press outside it or by Escape: an alert's instructions are worth reading
/// to the end.
#[component]
pub fn ExpandedAlert(alert: WeatherAlert, on_close: EventHandler<()>) -> Element {
    let open = use_signal(|| true);
    rsx! {
        Modal {
            open,
            dismissible: false,
            on_close: Some(on_close),
            class: "rounded-2xl max-w-lg w-full max-h-[80vh] overflow-auto p-6".to_string(),
            DialogDescription {
                class: "sr-only",
                "A weather alert, with its headline, description, instructions and source."
            }
                div { class: "flex items-center justify-between mb-4",
                    DialogTitle { class: "font-semibold text-lg {alert.severity.text_class()}", "{alert.event}" }
                    button {
                        class: "p-2 hover:bg-accent rounded-lg",
                        onclick: move |_| on_close.call(()),
                        "\u{2715}"
                    }
                }
                if let Some(headline) = &alert.headline {
                    p { class: "font-medium mb-2", "{headline}" }
                }
                if let Some(desc) = &alert.description {
                    div { class: "text-sm text-muted-foreground mb-3 whitespace-pre-wrap max-h-60 overflow-auto", "{desc}" }
                }
                if let Some(instr) = &alert.instruction {
                    div { class: "bg-accent rounded-lg p-3 mb-3",
                        p { class: "text-xs font-semibold mb-1", "Instructions" }
                        p { class: "text-sm", "{instr}" }
                    }
                }
                if let Some(sender) = &alert.sender_name {
                    p { class: "text-xs text-muted-foreground", "Source: {sender}" }
                }
        }
    }
}
