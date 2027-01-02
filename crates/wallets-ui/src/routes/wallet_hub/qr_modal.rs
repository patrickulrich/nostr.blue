//! Universal multi-currency QR scanner & clipboard paste router for `/wallet`.
//!
//! Wraps [`nostrblue_shared_ui::QrScanner`] (which already decodes static QR
//! codes and animated Cashu `ur:bytes/` codes) inside `Modal`, classifies the
//! payload via [`nostrblue_protocol::wallet_uri::classify_universal_input`],
//! and scrubs any scanned WIF private key memory on drop via `zeroize`.

use dioxus::prelude::*;
use nostrblue_protocol::wallet_uri::{classify_universal_input, UniversalWalletInput};
use zeroize::{Zeroize, Zeroizing};

use crate::components::icons::{QrCodeIcon, ShieldIcon};
use crate::components::modal::ModalSize;
use crate::components::{Modal, QrScanner};

#[component]
pub fn UniversalWalletQrModal(
    mut open: Signal<bool>,
    on_close: EventHandler<()>,
    on_routed: EventHandler<UniversalWalletInput>,
) -> Element {
    let mut manual_input = use_signal(String::new);
    let mut error_msg = use_signal(|| Option::<String>::None);

    // Zeroize any pasted/scanned secret (e.g. BCH WIF or NWC URI) whenever the
    // modal closes — `UniversalWalletQrModal` stays mounted inside `WalletHub`,
    // so `use_drop` alone does not run on dismissal.
    use_effect(move || {
        if !*open.read() {
            manual_input.write().zeroize();
            error_msg.set(None);
        }
    });

    // Zeroize any pasted/scanned raw WIF string when this modal unmounts.
    dioxus::core::use_drop(move || {
        if let Ok(mut guard) = manual_input.try_write() {
            guard.zeroize();
        }
    });

    let on_modal_close = use_callback(move |()| {
        manual_input.write().zeroize();
        error_msg.set(None);
        on_close.call(());
    });

    let mut handle_raw = move |raw: String| {
        let raw_secret = Zeroizing::new(raw);
        let trimmed = Zeroizing::new(raw_secret.trim().to_string());
        if trimmed.is_empty() {
            error_msg.set(Some("Enter or scan a payment code first.".to_string()));
            return;
        }
        match classify_universal_input(&trimmed) {
            Err(_) => {
                error_msg.set(Some(
                    "Unrecognized payment code. Supports BOLT11, LNURL, Lightning Address, CLINK (noffer1…/ndebit1…), NWC, Cashu, BIP-321, Spark, Bitcoin Cash, and Scruple."
                        .to_string(),
                ));
            }
            Ok(classified) => {
                manual_input.write().zeroize();
                error_msg.set(None);
                open.set(false);
                on_routed.call(classified);
            }
        }
    };

    rsx! {
        Modal {
            open,
            title: Some("Universal Wallet Scanner".to_string()),
            size: Some(ModalSize::Md),
            on_close: Some(on_modal_close),
            div { class: "p-4 sm:p-5 space-y-4",
                p { class: "text-xs text-muted-foreground leading-relaxed",
                    "Scan a QR code (including animated Cashu UR) or paste any Lightning, CLINK, NWC, Cashu, Bitcoin, Bitcoin Cash, or Scruple payment string."
                }

                div { class: "rounded-xl border border-border bg-muted/30 p-4 flex flex-col items-center gap-3",
                    div { class: "w-10 h-10 rounded-full bg-primary/12 text-primary flex items-center justify-center",
                        QrCodeIcon { class: "w-5 h-5".to_string() }
                    }
                    div { class: "flex flex-wrap items-center justify-center gap-2",
                        QrScanner {
                            label: "Scan QR / Upload Image".to_string(),
                            on_scan: move |decoded: String| handle_raw(decoded),
                            on_error: move |err: String| {
                                error_msg.set(Some(err));
                            },
                        }
                        button {
                            r#type: "button",
                            class: "px-3.5 py-2 rounded-xl border border-border bg-card hover:bg-accent text-xs font-semibold text-foreground transition cursor-pointer",
                            onclick: move |_| {
                                spawn(async move {
                                    match crate::platform::clipboard::read_text_from_clipboard().await {
                                        Ok(text) => handle_raw(text),
                                        Err(e) => error_msg.set(Some(format!("Clipboard read failed: {e}"))),
                                    }
                                });
                            },
                            "Paste from Clipboard"
                        }
                    }
                }

                div { class: "space-y-2",
                    label { class: "text-xs font-medium text-muted-foreground", "Or paste manually" }
                    textarea {
                        rows: "3",
                        aria_label: "Universal wallet payment payload",
                        placeholder: "lnbc…, noffer1…, ndebit1…, nostr+walletconnect://…, cashuB…, bitcoincash:…, scashA…",
                        value: "{manual_input}",
                        class: "w-full rounded-xl border border-border bg-background p-3 text-xs font-mono text-foreground placeholder:text-muted-foreground/60 focus:outline-none focus:ring-2 focus:ring-primary/40",
                        oninput: move |evt| {
                            manual_input.set(evt.value());
                            error_msg.set(None);
                        },
                    }
                }

                if let Some(ref err) = *error_msg.read() {
                    div { class: "rounded-xl border border-destructive/35 bg-destructive/10 p-3 text-xs text-destructive",
                        "{err}"
                    }
                }

                div { class: "flex items-center justify-between gap-2 pt-1",
                    div { class: "inline-flex items-center gap-1.5 text-[11px] text-muted-foreground",
                        ShieldIcon { class: "w-3.5 h-3.5".to_string() }
                        "Auto-routes to the matching currency"
                    }
                    button {
                        r#type: "button",
                        disabled: manual_input.read().trim().is_empty(),
                        class: "px-4 py-2 rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 text-xs font-semibold cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            let val = manual_input.peek().clone();
                            handle_raw(val);
                        },
                        "Open in Wallet"
                    }
                }
            }
        }
    }
}
