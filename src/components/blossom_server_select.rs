//! Choosing which Blossom server to upload to.

use crate::stores::blossom_store;
use crate::utils::format::display_server_url;
use dioxus::prelude::*;

/// A menu of the configured Blossom servers, with the one in use selected.
#[component]
pub fn BlossomServerSelect(
    selected: Signal<String>,
    #[props(default)]
    label: Option<String>,
    #[props(default)]
    disabled: bool,
    /// The menu's classes.
    #[props(default)]
    class: Option<String>,
) -> Element {
    let label = label.unwrap_or_else(|| "Blossom Server".to_string());
    rsx! {
        div { class: "space-y-2",
            label { class: "block text-sm font-medium text-foreground", "{label}" }
            select {
                class: class.unwrap_or_else(|| {
                    "w-full px-3 py-2 border border-border rounded-lg bg-background text-foreground \
                     focus:outline-hidden focus:ring-2 focus:ring-primary"
                        .to_string()
                }),
                disabled,
                "aria-label": "{label}",
                onchange: move |event| selected.set(event.value()),
                {
                    let servers = blossom_store::get_servers();
                    let current = selected.read().clone();
                    rsx! {
                        for server in servers.iter() {
                            option {
                                value: "{server}",
                                selected: *server == current,
                                "{display_server_url(server)}"
                            }
                        }
                    }
                }
            }
        }
    }
}
