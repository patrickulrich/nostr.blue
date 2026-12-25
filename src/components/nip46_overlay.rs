//! Global NIP-46 remote-signer overlay:
//! 1. Displays an explicit clickable authorization modal whenever a bunker
//!    emits an `auth_url` challenge (validating `http`/`https` scheme).
//! 2. Displays a non-destructive "Reconnect Remote Signer" recovery banner when
//!    session restore cannot reach the user's bunker on startup.

use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::Modal;
use crate::stores::auth_store;
use dioxus::prelude::*;

#[component]
fn Nip46AuthModal(url: String) -> Element {
    let open = use_signal(|| true);
    rsx! {
        Modal {
            open,
            size: Some(ModalSize::Md),
            class: Some("rounded-xl p-6 space-y-4".to_string()),
            on_close: move |_| auth_store::clear_nip46_auth_url(),
            DialogTitle { class: "text-lg font-bold text-foreground",
                "Remote Signer Authorization Required"
            }
            p { class: "text-sm text-muted-foreground",
                "Your NIP-46 remote signer requires you to confirm this request in your browser."
            }
            div { class: "p-2.5 rounded-lg bg-muted text-xs font-mono break-all text-foreground",
                "{url}"
            }
            div { class: "flex items-center justify-end gap-2 pt-2",
                button {
                    r#type: "button",
                    class: "px-3 py-2 text-sm rounded-lg border border-border hover:bg-accent transition",
                    onclick: move |_| auth_store::clear_nip46_auth_url(),
                    "Dismiss"
                }
                a {
                    href: "{url}",
                    target: "_blank",
                    rel: "noopener noreferrer",
                    class: "px-4 py-2 text-sm font-medium rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 transition",
                    onclick: move |_| auth_store::clear_nip46_auth_url(),
                    "Open Authorization Page"
                }
            }
        }
    }
}

#[component]
pub fn Nip46Overlay() -> Element {
    let mut auth_url = use_signal(|| None::<String>);
    let mut reconnect_err = use_signal(|| None::<String>);
    let mut reconnecting = use_signal(|| false);

    use_effect(move || {
        spawn(async move {
            let mut rx = auth_store::subscribe_nip46_auth_url();
            auth_url.set(rx.borrow().clone());
            while rx.changed().await.is_ok() {
                auth_url.set(rx.borrow().clone());
            }
        });
        spawn(async move {
            let mut rx = auth_store::subscribe_bunker_reconnect_error();
            reconnect_err.set(rx.borrow().clone());
            while rx.changed().await.is_ok() {
                reconnect_err.set(rx.borrow().clone());
            }
        });
    });

    let current_auth_url = auth_url.read().clone();
    let current_reconnect_err = reconnect_err.read().clone();

    rsx! {
        if let Some(url) = current_auth_url {
            Nip46AuthModal { url }
        }
        if let Some(err) = current_reconnect_err {
            div {
                class: "fixed bottom-4 left-1/2 -translate-x-1/2 z-40 max-w-lg w-[calc(100%-2rem)] bg-card border border-amber-500/50 rounded-xl shadow-lg px-4 py-3 flex items-center gap-3",
                role: "alert",
                div { class: "flex-1 min-w-0",
                    p { class: "text-sm font-semibold text-foreground", "Remote signer disconnected" }
                    p { class: "text-xs text-muted-foreground truncate", "{err}" }
                }
                button {
                    r#type: "button",
                    class: "px-3 py-1.5 text-xs font-medium rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 transition shrink-0",
                    disabled: *reconnecting.read(),
                    onclick: move |_| {
                        reconnecting.set(true);
                        spawn(async move {
                            let _ = auth_store::retry_bunker_reconnect().await;
                            reconnecting.set(false);
                        });
                    },
                    if *reconnecting.read() { "Reconnecting..." } else { "Reconnect Bunker" }
                }
                button {
                    r#type: "button",
                    aria_label: "Dismiss",
                    class: "p-1 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                    title: "Dismiss",
                    onclick: move |_| auth_store::set_bunker_reconnect_error(None),
                    crate::components::icons::XIcon { class: "w-4 h-4".to_string() }
                }
            }
        }
    }
}
