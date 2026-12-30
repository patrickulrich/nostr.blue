//! Universal Scruple QR Scanner & Smart Paste Router Modal.
//!
//! Uses `QrLiveScanner` (camera on Web/Android, image picker on Desktop) plus a direct
//! paste fallback, routing `scashA...`, `scruple-ecash:...`, `scruple:...`, bare `xsl1...`,
//! and federation `https://...` URLs cleanly into the matching `/scruplewallet` tab.

use dioxus::prelude::*;
use nostrblue_protocol::scruple_uri::{
    parse_scruple_qr_input, ParsedScrupleInput, ParsedScrupleQrInput,
};
use nostrblue_ui::{Modal, ModalBody, ModalSize};

use super::ScruplePrefillAction;
use crate::components::icons::{CameraIcon, QrCodeIcon};
use crate::components::qr_scanner::QrLiveScanner;

#[component]
pub fn ScrupleQrScanModal(
    open: Signal<bool>,
    on_close: EventHandler<()>,
    on_routed: EventHandler<ScruplePrefillAction>,
) -> Element {
    let mut camera_active = use_signal(|| false);
    let mut manual_input = use_signal(String::new);
    let mut parse_error = use_signal(|| Option::<String>::None);

    let mut handle_payload = move |raw: String| match parse_scruple_qr_input(&raw) {
        Ok(ParsedScrupleQrInput::Payment(ParsedScrupleInput::EcashToken { raw_token })) => {
            parse_error.set(None);
            manual_input.set(String::new());
            camera_active.set(false);
            on_routed.call(ScruplePrefillAction::ReceiveEcashToken(raw_token));
            on_close.call(());
        }
        Ok(ParsedScrupleQrInput::Payment(ParsedScrupleInput::EcashPaymentRequest {
            fed_id,
            amount_grains,
            mint_url,
            memo,
        })) => {
            parse_error.set(None);
            manual_input.set(String::new());
            camera_active.set(false);
            on_routed.call(ScruplePrefillAction::PayEcashRequest {
                fed_id,
                amount_grains,
                mint_url,
                memo,
            });
            on_close.call(());
        }
        Ok(ParsedScrupleQrInput::Payment(ParsedScrupleInput::L1PaymentRequest {
            address,
            amount_grains,
            memo,
        })) => {
            parse_error.set(None);
            manual_input.set(String::new());
            camera_active.set(false);
            on_routed.call(ScruplePrefillAction::PayL1Request {
                address,
                amount_grains,
                memo,
            });
            on_close.call(());
        }
        Ok(ParsedScrupleQrInput::Payment(ParsedScrupleInput::ScruplePayCheckoutUrl {
            origin,
            invoice_id,
            raw_url,
        })) => {
            parse_error.set(None);
            manual_input.set(String::new());
            camera_active.set(false);
            on_routed.call(ScruplePrefillAction::OpenScruplePayCheckout {
                origin,
                invoice_id,
                raw_url,
            });
            on_close.call(());
        }
        Ok(ParsedScrupleQrInput::Payment(ParsedScrupleInput::MintGatewayUrl { url })) => {
            parse_error.set(None);
            manual_input.set(String::new());
            camera_active.set(false);
            on_routed.call(ScruplePrefillAction::JoinMintUrl(url));
            on_close.call(());
        }
        Ok(ParsedScrupleQrInput::MultisigQr { raw_payload, kind }) => {
            parse_error.set(None);
            manual_input.set(String::new());
            camera_active.set(false);
            on_routed.call(ScruplePrefillAction::HandleMultisigQr { raw_payload, kind });
            on_close.call(());
        }
        Ok(ParsedScrupleQrInput::SubSeedToken { raw_token, .. }) => {
            parse_error.set(None);
            manual_input.set(String::new());
            camera_active.set(false);
            on_routed.call(ScruplePrefillAction::ImportSubSeedToken { raw_token });
            on_close.call(());
        }
        Err(err) => {
            parse_error.set(Some(err));
        }
    };

    rsx! {
        Modal {
            open,
            title: Some("Scan or Paste Scruple Code".to_string()),
            size: ModalSize::Md,
            on_close: move |_| {
                camera_active.set(false);
                parse_error.set(None);
                on_close.call(());
            },
            ModalBody {
                div { class: "space-y-4",
                    p { class: "text-xs text-muted-foreground leading-relaxed",
                        "Recognizes eCash tokens (scashA…), multisig QR codes (xslms1:…), SIP-0003 sub-seeds (xslsubA…), ScruplePay checkout links, L1 addresses (xsl1…), and mint URLs."
                    }

                    button {
                        r#type: "button",
                        class: "w-full inline-flex items-center justify-center gap-2 py-3 px-4 rounded-xl bg-teal-600 hover:bg-teal-700 text-white text-sm font-semibold transition cursor-pointer",
                        onclick: move |_| {
                            parse_error.set(None);
                            camera_active.set(true);
                        },
                        CameraIcon { class: "w-4 h-4".to_string() }
                        "Open Camera / QR Image Scanner"
                    }

                    div { class: "space-y-2 pt-2 border-t border-border/60",
                        label { class: "text-xs font-medium text-foreground block",
                            "Or paste token, URI, address, or mint URL"
                        }
                        textarea {
                            class: "w-full min-h-[84px] p-2.5 rounded-xl border border-border bg-background text-xs font-mono text-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                            placeholder: "scashA…, xslms1:…, xslsubA…, scruple:xsl1…, xsl1p…, or https://…",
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
                            class: "w-full inline-flex items-center justify-center gap-1.5 py-2.5 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer",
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
                hint: "Point at any Scruple token, xslms1: multisig QR, xslsubA… sub-seed, or L1 address".to_string(),
                on_scan: move |decoded| {
                    camera_active.set(false);
                    handle_payload(decoded);
                },
                on_close: move |_| camera_active.set(false),
            }
        }
    }
}
