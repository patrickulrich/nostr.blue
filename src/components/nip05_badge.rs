use crate::components::icons::{AlertTriangleIcon, CheckCircleIcon, XCircleIcon};
use crate::services::nip05::{self, Nip05Status};
use crate::utils::format::format_nip05_display;
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use std::time::Duration;

#[derive(Props, Clone, PartialEq)]
pub struct Nip05BadgeProps {
    pub pubkey: String,
    pub nip05: String,
    /// Render the formatted NIP-05 identifier (`_@domain` → `domain`) directly
    /// beside the verification status icon. Enabled by default for profile headers.
    #[props(default = true)]
    pub show_address: bool,
}

#[component]
pub fn Nip05Badge(props: Nip05BadgeProps) -> Element {
    let toast = consume_toast();
    use_effect(use_reactive(
        (&props.pubkey, &props.nip05),
        move |(pubkey, nip05)| {
            if matches!(nip05::get_nip05_status(&pubkey, &nip05), Nip05Status::Unknown) {
                nip05::verify_nip05(&pubkey, &nip05);
            }
        },
    ));

    let display = format_nip05_display(&props.nip05);
    let s = nip05::get_nip05_status_tracked(&props.pubkey, &props.nip05);
    let show_address = props.show_address;

    match s {
        Nip05Status::Verified => {
            let copy_value = display.clone();
            rsx! {
                button {
                    r#type: "button",
                    class: "inline-flex items-center gap-1 text-emerald-600 dark:text-emerald-400 hover:underline transition max-w-full cursor-pointer",
                    title: "Verified NIP-05 ({display}) — click to copy",
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        let val = copy_value.clone();
                        spawn(async move {
                            if crate::platform::clipboard::copy_to_clipboard(&val).await.is_ok() {
                                toast.success(
                                    format!("Copied {val}"),
                                    ToastOptions::new().duration(Duration::from_secs(2)),
                                );
                            }
                        });
                    },
                    CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                    if show_address {
                        span { class: "text-sm font-medium truncate", "{display}" }
                    }
                }
            }
        }
        Nip05Status::Impersonator => rsx! {
            span {
                class: "inline-flex items-center gap-1 text-destructive max-w-full",
                title: "NIP-05 verification failed: pubkey mismatch for {display}",
                XCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                if show_address {
                    span { class: "text-sm line-through truncate", "{display}" }
                }
            }
        },
        Nip05Status::Error => {
            let pk = props.pubkey.clone();
            let nip = props.nip05.clone();
            rsx! {
                button {
                    r#type: "button",
                    class: "inline-flex items-center gap-1 text-amber-600 dark:text-amber-400 hover:underline cursor-pointer max-w-full",
                    title: "NIP-05 verification failed for {display}. Click to retry.",
                    onclick: move |e: MouseEvent| {
                        e.stop_propagation();
                        nip05::retry_nip05(&pk, &nip);
                    },
                    AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                    if show_address {
                        span { class: "text-sm truncate", "{display}" }
                    }
                }
            }
        }
        Nip05Status::Verifying => rsx! {
            span {
                class: "inline-flex items-center gap-1.5 text-muted-foreground max-w-full",
                title: "Verifying {display}…",
                span { class: "inline-block w-3.5 h-3.5 border-2 border-current border-t-transparent rounded-full animate-spin shrink-0" }
                if show_address {
                    span { class: "text-sm truncate", "{display}" }
                }
            }
        },
        Nip05Status::Unknown => {
            if show_address {
                rsx! {
                    span { class: "inline-flex items-center gap-1 text-sm text-muted-foreground truncate max-w-full",
                        "{display}"
                    }
                }
            } else {
                rsx! {}
            }
        }
    }
}
