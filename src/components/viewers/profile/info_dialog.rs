use crate::components::icons::{CopyIcon, Link2Icon};
use crate::components::modal::{DialogDescription, DialogTitle, Modal, ModalSize};
use crate::components::QrCodeSvg;
use crate::platform::clipboard::copy_to_clipboard;
use crate::stores::dms;
use crate::stores::ui::settings_store::get_canonical_external_origin;
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions, Toasts};
use nostr::nips::nip19::ToBech32;

#[component]
pub(crate) fn ProfileInfoDialog(
    mut open: Signal<bool>,
    pubkey: String,
    profile_data: Signal<Option<nostr::nips::nip01::Metadata>>,
    is_own_profile: bool,
) -> Element {
    let toast = consume_toast();
    let payto_targets = crate::hooks::use_payto_targets(&pubkey);

    let npub = crate::utils::nips::nip19::parse_pubkey(&pubkey)
        .and_then(|pk| pk.to_bech32().ok())
        .unwrap_or_else(|| pubkey.clone());

    let route_id = crate::utils::nips::nip19_urls::profile_route_id(&pubkey);
    let profile_link = format!("{}/{}", get_canonical_external_origin(), route_id);

    // Encode a NIP-21 URI (nostr:nprofile1...) so phone cameras route
    // straight into Nostr apps; the relay hints embedded in the nprofile
    // improve fetch reliability when scanned. Fall back to the raw npub if
    // bech32 encoding failed (route_id doesn't start with 'n').

    rsx! {
        Modal {
            open,
            // Kept in the tree while closed, so it answers a request itself.
            on_close: Some(EventHandler::new(move |_| open.set(false))),
            class: "w-full max-w-md p-6",
            DialogTitle { class: "text-xl font-semibold mb-2", "Profile Information" }
            DialogDescription { class: "text-sm text-muted-foreground mb-4",
                "Scan the QR code or copy the public key, profile link, or lightning address"
            }
            div { class: "space-y-4",
                div { class: "flex justify-center",
                    // Drawn only while the dialog is open.
                    if *open.read() {
                        div {
                            class: "p-4 bg-black rounded-lg",
                            QrCodeSvg {
                                // A NIP-21 URI, so that a phone's camera opens it in a Nostr app.
                                value: if route_id.starts_with('n') {
                                    format!("nostr:{route_id}")
                                } else {
                                    npub.clone()
                                },
                                label: "A QR code with the profile's Nostr address".to_string(),
                                class: "block w-[200px] h-[200px]".to_string(),
                            }
                        }
                    } else {
                        div { class: "w-[200px] h-[200px] bg-muted rounded-lg flex items-center justify-center",
                            p { class: "text-sm text-muted-foreground", "QR generation failed" }
                        }
                    }
                }
                div {
                    label { class: "block text-sm font-medium mb-1", "Public Key (npub)" }
                    div { class: "flex items-center gap-2",
                        div { class: "flex-1 p-2 bg-muted rounded border border-border text-sm font-mono break-all",
                            "{npub}"
                        }
                        button {
                            class: "shrink-0 p-2 hover:bg-accent rounded-lg transition text-muted-foreground hover:text-foreground",
                            title: "Copy npub",
                            aria_label: "Copy npub to clipboard",
                            r#type: "button",
                            onclick: move |_| copy_with_toast(toast, npub.clone(), "npub"),
                            CopyIcon { class: "w-4 h-4" }
                        }
                        button {
                            class: "shrink-0 p-2 hover:bg-accent rounded-lg transition text-muted-foreground hover:text-foreground",
                            title: "Copy profile link",
                            aria_label: "Copy profile link to clipboard",
                            r#type: "button",
                            onclick: move |_| copy_with_toast(toast, profile_link.clone(), "profile link"),
                            Link2Icon { class: "w-4 h-4" }
                        }
                    }
                }
                if let Some(metadata) = profile_data.read().as_ref() {
                    if let Some(lud16) = &metadata.lud16 {
                        div {
                            label { class: "block text-sm font-medium mb-1", "Lightning Address" }
                            div { class: "flex items-center gap-2",
                                div { class: "flex-1 p-2 bg-muted rounded border border-border text-sm break-all",
                                    "{lud16}"
                                }
                                button {
                                    class: "shrink-0 p-2 hover:bg-accent rounded-lg transition text-muted-foreground hover:text-foreground",
                                    title: "Copy lightning address",
                                    aria_label: "Copy lightning address to clipboard",
                                    r#type: "button",
                                    onclick: {
                                        let lud16 = lud16.clone();
                                        move |_| copy_with_toast(toast, lud16.clone(), "lightning address")
                                    },
                                    CopyIcon { class: "w-4 h-4" }
                                }
                            }
                        }
                    }
                }
                {
                    let payto_now = payto_targets.read().clone();
                    if payto_now.is_empty() {
                        rsx! {}
                    } else {
                        rsx! {
                            div {
                                label { class: "block text-sm font-medium mb-1", "Payment Addresses" }
                                div { class: "space-y-2",
                                    for target in payto_now.iter() {
                                        {
                                            let target = target.clone();
                                            rsx! {
                                                div { class: "flex items-center gap-2",
                                                    div { class: "flex-1 p-2 bg-muted rounded border border-border text-sm break-all",
                                                        span { class: "text-muted-foreground mr-1",
                                                            "{crate::utils::nips::nipa3::label_for(&target)}:"
                                                        }
                                                        "{target.address}"
                                                    }
                                                    button {
                                                        class: "shrink-0 p-2 hover:bg-accent rounded-lg transition text-muted-foreground hover:text-foreground",
                                                        title: "Copy payment address",
                                                        aria_label: "Copy payment address to clipboard",
                                                        r#type: "button",
                                                        onclick: {
                                                            let target = target.clone();
                                                            move |_| copy_with_toast(toast, target.address.clone(), "payment address")
                                                        },
                                                        CopyIcon { class: "w-4 h-4" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                {
                    #[cfg(feature = "cashu")]
                    { render_cashu_p2pk_section(is_own_profile) }
                    #[cfg(not(feature = "cashu"))]
                    { rsx! {} }
                }
            }
            div { class: "flex justify-end mt-6",
                button {
                    class: "px-4 py-2 bg-accent rounded-lg hover:bg-accent/80 transition",
                    onclick: move |_| open.set(false),
                    "Close"
                }
            }
        }
    }
}

#[component]
pub(crate) fn ProfileDmDialog(
    mut open: Signal<bool>,
    pubkey: String,
    profile_data: Signal<Option<nostr::nips::nip01::Metadata>>,
) -> Element {
    let mut dm_message = use_signal(String::new);
    let mut dm_sending = use_signal(|| false);
    let mut dm_error = use_signal(|| None::<String>);

    rsx! {
        Modal {
            open,
            dismissible: !*dm_sending.read(),
            on_close: Some(EventHandler::new(move |_| {
                open.set(false);
                dm_message.set(String::new());
                dm_error.set(None);
            })),
            size: ModalSize::Md,
            class: "p-6".to_string(),
            DialogTitle { class: "text-xl font-semibold mb-2",
                if let Some(metadata) = profile_data.read().as_ref() {
                    "Send message to {metadata.name.as_deref().unwrap_or(\"user\")}"
                } else {
                    "Send message"
                }
            }
            DialogDescription { class: "text-sm text-muted-foreground mb-4",
                "This message will be encrypted and sent privately."
            }
            textarea {
                class: "w-full p-3 border border-border rounded-lg bg-background text-foreground resize-none focus:outline-hidden focus:ring-2 focus:ring-blue-500",
                rows: "4",
                placeholder: "Type your message...",
                value: "{dm_message.read()}",
                oninput: move |e| dm_message.set(e.value()),
                disabled: *dm_sending.read(),
            }
            if let Some(err) = dm_error.read().as_ref() {
                div { class: "mt-2 text-sm text-red-500", "{err}" }
            }
            div { class: "flex justify-end gap-2 mt-4",
                button {
                    class: "px-4 py-2 border border-border rounded-lg hover:bg-accent transition",
                    onclick: move |_| {
                        open.set(false);
                        dm_message.set(String::new());
                        dm_error.set(None);
                    },
                    disabled: *dm_sending.read(),
                    "Cancel"
                }
                button {
                    class: "px-4 py-2 bg-blue-500 text-white rounded-lg hover:bg-blue-600 transition disabled:opacity-50",
                    disabled: dm_message.read().trim().is_empty() || *dm_sending.read(),
                    onclick: move |_| {
                        let message = dm_message.read().clone();
                        let recipient = pubkey.clone();
                        dm_sending.set(true);
                        dm_error.set(None);
                        spawn(async move {
                            let hex_pubkey = match crate::utils::nips::nip19::parse_pubkey(&recipient) {
                                Some(pk) => pk.to_hex(),
                                None => {
                                    dm_error.set(Some("Invalid public key".to_string()));
                                    dm_sending.set(false);
                                    return;
                                }
                            };
                            match dms::send_dm(hex_pubkey, message).await {
                                Ok(_) => {
                                    open.set(false);
                                    dm_message.set(String::new());
                                    dm_error.set(None);
                                }
                                Err(e) => {
                                    dm_error.set(Some(format!("Failed to send message: {}", e)));
                                }
                            }
                            dm_sending.set(false);
                        });
                    },
                    if *dm_sending.read() {
                        "Sending..."
                    } else {
                        "Send"
                    }
                }
            }
        }
    }
}

fn copy_with_toast(toast: Toasts, text: String, label: &'static str) {
    spawn(async move {
        if copy_to_clipboard(&text).await.is_ok() {
            toast.success(
                format!("Copied {label} to clipboard"),
                ToastOptions::new(),
            );
        } else {
            toast.error("Failed to copy".to_string(), ToastOptions::new());
        }
    });
}

#[cfg(feature = "cashu")]
fn render_cashu_p2pk_section(is_own_profile: bool) -> Element {
    if !is_own_profile {
        return rsx! {};
    }
    let Ok(p2pk_pubkey) = crate::stores::cashu::get_wallet_pubkey() else {
        return rsx! {};
    };
    #[allow(unused_variables)]
    let pubkey_for_copy = p2pk_pubkey.clone();
    rsx! {
        div {
            label { class: "block text-sm font-medium mb-1", "Cashu P2PK Pubkey" }
            p { class: "text-xs text-muted-foreground mb-2",
                "Others can send you locked ecash tokens that only you can redeem"
            }
            div { class: "flex items-center gap-2",
                div { class: "flex-1 p-2 bg-muted rounded border border-border text-xs font-mono break-all",
                    "{p2pk_pubkey}"
                }
                crate::components::CopyButton {
                    value: pubkey_for_copy,
                    class: "px-3 py-2 bg-purple-500 text-white rounded hover:bg-purple-600 transition".to_string(),
                }
            }
        }
    }
}
