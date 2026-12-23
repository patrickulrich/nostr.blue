//! The expanded view of one weather alert.
use dioxus::prelude::*;
use nostrblue_services_api::weather::types::WeatherAlert;
use nostrblue_ui::modal::{DialogDescription, DialogTitle, Modal};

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
            div { class: "flex items-center justify-between gap-2 mb-4",
                div { class: "flex items-center gap-2 min-w-0",
                    nostrblue_icons::AlertTriangleIcon { class: "w-5 h-5 shrink-0 {alert.severity.text_class()}".to_string() }
                    DialogTitle { class: "font-semibold text-lg truncate {alert.severity.text_class()}",
                        "{alert.event}"
                    }
                }
                button {
                    r#type: "button",
                    aria_label: "Close alert",
                    class: "p-2 hover:bg-accent rounded-xl text-muted-foreground hover:text-foreground transition cursor-pointer shrink-0",
                    onclick: move |_| on_close.call(()),
                    nostrblue_icons::XIcon { class: "w-4 h-4".to_string() }
                }
            }
            if let Some(headline) = &alert.headline {
                p { class: "font-medium text-sm mb-2.5 text-foreground", "{headline}" }
            }
            if let Some(desc) = &alert.description {
                div { class: "text-sm text-muted-foreground mb-3 whitespace-pre-wrap max-h-60 overflow-auto leading-relaxed",
                    "{desc}"
                }
            }
            if let Some(instr) = &alert.instruction {
                div { class: "bg-accent/70 border border-border rounded-xl p-3.5 mb-3",
                    p { class: "text-xs font-semibold uppercase tracking-wide text-foreground mb-1",
                        "Recommended action"
                    }
                    p { class: "text-sm text-foreground/90 leading-relaxed", "{instr}" }
                }
            }
            if let Some(sender) = &alert.sender_name {
                p { class: "text-xs text-muted-foreground", "Issued by {sender}" }
            }
        }
    }
}
