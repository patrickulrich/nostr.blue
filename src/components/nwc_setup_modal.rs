use crate::components::icons::{CheckIcon, LockIcon, XIcon, ZapIcon};
use crate::stores::nwc_store;
use dioxus::prelude::*;
use crate::components::modal::DialogTitle;
use crate::components::Modal;
use crate::components::modal::ModalSize;
/// NWC setup modal for connecting wallet
#[component]
pub fn NwcSetupModal(
    /// Handler to close the modal
    on_close: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    let mut nwc_uri = use_signal(String::new);
    let mut is_connecting = use_signal(|| false);
    let mut connection_error = use_signal(|| Option::<String>::None);
    let mut connection_success = use_signal(|| false);
    let handle_connect = move |_| {
        spawn(async move {
            is_connecting.set(true);
            connection_error.set(None);
            connection_success.set(false);
            let uri = nwc_uri.read().clone();
            match nwc_store::connect_nwc(&uri, true).await {
                Ok(()) => {
                    log::info!("NWC connected successfully");
                    connection_success.set(true);
                    spawn(async move {
                        crate::platform::timer::sleep_ms(1500).await;
                        on_close.call(());
                    });
                }
                Err(e) => {
                    log::error!("Failed to connect NWC: {}", e);
                    connection_error.set(Some(e));
                    is_connecting.set(false);
                }
            }
        });
    };
    rsx! {
        Modal {
            open: open,
            size: ModalSize::Md,
            class: "p-6".to_string(),
            on_close: Some(EventHandler::new(move |_| on_close.call(()))),
            div { class: "flex items-center justify-between mb-4",
                DialogTitle { class: "text-xl font-bold text-foreground flex items-center gap-2",
                    ZapIcon { class: "w-5 h-5 text-amber-500".to_string() }
                    "Connect Nostr Wallet"
                }
                button {
                    r#type: "button",
                    aria_label: "Close",
                    class: "p-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                    onclick: move |_| on_close.call(()),
                    XIcon { class: "w-5 h-5".to_string() }
                }
            }
            div { class: "mb-4 text-sm text-muted-foreground",
                p { class: "mb-2",
                    "Paste your Nostr Wallet Connect URI to enable lightning payments."
                }
                p { class: "mb-2",
                    "Get your connection URI from wallets like "
                    strong { class: "text-foreground", "Alby" }
                    ", "
                    strong { class: "text-foreground", "Mutiny" }
                    ", or other NWC-compatible wallets."
                }
            }
            div { class: "mb-4",
                label { class: "block text-sm font-medium text-foreground mb-2",
                    "Connection URI"
                }
                textarea {
                    class: "w-full px-3 py-2 border border-border rounded-lg bg-background text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-purple-500 font-mono text-sm",
                    rows: 4,
                    placeholder: "nostr+walletconnect://...",
                    value: "{nwc_uri}",
                    oninput: move |e| nwc_uri.set(e.value()),
                    disabled: is_connecting() || connection_success(),
                }
            }
            if let Some(error) = connection_error() {
                div { class: "mb-4 p-3 bg-destructive/10 border border-destructive/25 rounded-xl",
                    p { class: "text-sm text-destructive", "{error}" }
                }
            }
            if connection_success() {
                div { class: "mb-4 p-3 bg-emerald-500/10 border border-emerald-500/25 rounded-xl flex items-center gap-2",
                    CheckIcon { class: "w-5 h-5 text-emerald-600 dark:text-emerald-400 shrink-0".to_string() }
                    p { class: "text-sm text-emerald-700 dark:text-emerald-300",
                        "Wallet connected successfully!"
                    }
                }
            }
            div { class: "flex gap-3",
                button {
                    r#type: "button",
                    class: "flex-1 px-4 py-2 border border-border rounded-full text-foreground hover:bg-accent transition-colors cursor-pointer disabled:opacity-50",
                    onclick: move |_| on_close.call(()),
                    disabled: is_connecting(),
                    "Cancel"
                }
                button {
                    r#type: "button",
                    class: "flex-1 px-4 py-2 bg-purple-600 text-white rounded-full hover:bg-purple-700 disabled:opacity-50 disabled:cursor-not-allowed transition-colors font-semibold inline-flex items-center justify-center gap-1.5 cursor-pointer",
                    onclick: handle_connect,
                    disabled: is_connecting() || nwc_uri.read().trim().is_empty() || connection_success(),
                    if is_connecting() {
                        span { "Connecting..." }
                    } else if connection_success() {
                        CheckIcon { class: "w-4 h-4".to_string() }
                        span { "Connected" }
                    } else {
                        span { "Connect Wallet" }
                    }
                }
            }
            div { class: "mt-4 p-3 bg-blue-500/10 border border-blue-500/20 rounded-xl flex items-start gap-2",
                LockIcon { class: "w-4 h-4 text-blue-600 dark:text-blue-400 shrink-0 mt-0.5".to_string() }
                p { class: "text-xs text-blue-700 dark:text-blue-300",
                    "Your wallet connection is stored on this device for future sessions and is never sent to our servers. It will remain until you disconnect it or sign out."
                }
            }
        }
    }
}
