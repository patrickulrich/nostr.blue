//! Universal Bitcoin Cash QR Scanner & Smart Paste Router Modal.
//!
//! Recognizes BIP-21 `bitcoincash:` payment URIs, bare CashAddrs, raw Base58Check WIFs
//! (`5`/`K`/`L`), and printed CashStamp QR URLs (`?stamp=<WIF>` extracted strictly locally
//! with zero network requests).

use dioxus::prelude::*;
use nostrblue_protocol::bch_uri::{parse_bch_input, ParsedBchInput};
use nostrblue_ui::{Modal, ModalBody, ModalSize};
use zeroize::{Zeroize, Zeroizing};

use super::BchPrefillAction;
use crate::components::icons::{CameraIcon, QrCodeIcon};
use crate::components::qr_scanner::QrLiveScanner;

#[component]
pub fn BchQrScanModal(
    open: Signal<bool>,
    on_close: EventHandler<()>,
    on_routed: EventHandler<BchPrefillAction>,
) -> Element {
    let mut camera_active = use_signal(|| false);
    let mut manual_input = use_signal(String::new);
    let mut parse_error = use_signal(|| Option::<String>::None);

    // Zeroize any pasted WIF / CashStamp secret whenever the modal closes or unmounts.
    use_effect(move || {
        if !*open.read() {
            manual_input.write().zeroize();
            parse_error.set(None);
            camera_active.set(false);
        }
    });

    use_drop(move || {
        if let Ok(mut buf) = manual_input.try_write() {
            buf.zeroize();
        }
    });

    let mut handle_payload = move |raw: String| {
        let raw_secret = Zeroizing::new(raw);
        match parse_bch_input(&raw_secret) {
            Ok(ParsedBchInput::PaymentRequest {
                address,
                amount_sats,
                message,
                label,
            }) => {
                parse_error.set(None);
                manual_input.write().zeroize();
                camera_active.set(false);
                on_routed.call(BchPrefillAction::Send {
                    address: Some(address),
                    amount_sats,
                    memo: message.or(label),
                });
                on_close.call(());
            }
            Ok(ParsedBchInput::WifPrivateKey {
                wif,
                from_stamp_qr,
                ..
            }) => {
                parse_error.set(None);
                manual_input.write().zeroize();
                camera_active.set(false);
                on_routed.call(BchPrefillAction::SweepWif { wif, from_stamp_qr });
                on_close.call(());
            }
            Err(err) => {
                parse_error.set(Some(err));
            }
        }
    };

    rsx! {
        Modal {
            open,
            title: Some("Scan or Paste Bitcoin Cash Code".to_string()),
            size: ModalSize::Md,
            on_close: move |_| {
                camera_active.set(false);
                parse_error.set(None);
                manual_input.write().zeroize();
                on_close.call(());
            },
            ModalBody {
                div { class: "space-y-4",
                    p { class: "text-xs text-muted-foreground leading-relaxed",
                        "Recognizes CashAddr payment URIs (bitcoincash:q…), bare CashAddrs, paper wallet WIF keys (5/K/L…), and printed CashStamp QR codes (parsed strictly locally)."
                    }

                    button {
                        r#type: "button",
                        class: "w-full inline-flex items-center justify-center gap-2 py-3 px-4 rounded-xl bg-emerald-600 hover:bg-emerald-700 text-white text-sm font-semibold transition cursor-pointer",
                        onclick: move |_| {
                            parse_error.set(None);
                            camera_active.set(true);
                        },
                        CameraIcon { class: "w-4 h-4".to_string() }
                        "Open Camera / QR Image Scanner"
                    }

                    div { class: "space-y-2 pt-2 border-t border-border/60",
                        label { class: "text-xs font-medium text-foreground block",
                            "Or paste CashAddr, BIP-21 URI, WIF, or CashStamp QR payload"
                        }
                        textarea {
                            class: "w-full min-h-[84px] p-2.5 rounded-xl border border-border bg-background text-xs font-mono text-foreground focus:outline-hidden focus:ring-2 focus:ring-emerald-500/40",
                            placeholder: "bitcoincash:q…, q…, or WIF key to sweep…",
                            value: "{manual_input.read()}",
                            oninput: move |evt| {
                                manual_input.set(evt.value());
                                parse_error.set(None);
                            },
                        }
                        if let Some(ref err) = *parse_error.read() {
                            p { class: "text-xs text-destructive", "{err}" }
                        }
                        button {
                            r#type: "button",
                            disabled: manual_input.read().trim().is_empty(),
                            class: "w-full inline-flex items-center justify-center gap-1.5 py-2.5 rounded-xl bg-emerald-600 hover:bg-emerald-700 text-white text-xs font-semibold disabled:opacity-50 transition cursor-pointer",
                            onclick: move |_| {
                                let raw = manual_input.peek().clone();
                                handle_payload(raw);
                            },
                            QrCodeIcon { class: "w-3.5 h-3.5".to_string() }
                            "Continue"
                        }
                    }
                }
            }
        }

        if *camera_active.read() {
            QrLiveScanner {
                hint: "Point at a Bitcoin Cash address, BIP-21 payment QR, WIF, or CashStamp QR".to_string(),
                on_scan: move |decoded| {
                    camera_active.set(false);
                    handle_payload(decoded);
                },
                on_close: move |_| camera_active.set(false),
            }
        }
    }
}
