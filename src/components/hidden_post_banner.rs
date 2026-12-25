//! What a card says in place of a post it is hiding.

use crate::hooks::HiddenReason;
use dioxus::prelude::*;

/// The line a card shows in place of a hidden post: why it is hidden,
/// and the way to see it anyway. The click on that way stays inside the
/// card.
#[component]
pub fn HiddenPostBanner(
    reason: HiddenReason,
    #[props(default = "flex items-center gap-3 py-4".to_string())] class: String,
    on_show: EventHandler<()>,
) -> Element {
    rsx! {
        div { class: "{class}",
            div { class: "flex-1 text-muted-foreground text-sm", "{reason.label()}" }
            if reason.allow_reveal() {
                button {
                    class: "px-3 py-1 text-sm text-primary hover:underline",
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        on_show.call(());
                    },
                    "Show anyway"
                }
            }
        }
    }
}
