//! Universal Spark / Lightning / Bitcoin QR Scanner & Smart Paste Router Modal.

use dioxus::prelude::*;
use nostrblue_protocol::spark_uri::{classify_spark_input, ParsedSparkInput};
use nostrblue_ui::{Modal, ModalBody, ModalSize};

use super::SparkPrefillAction;
use crate::components::icons::{CameraIcon, QrCodeIcon};
use crate::components::qr_scanner::QrLiveScanner;

#[component]
pub fn SparkQrScanModal(
    open: Signal<bool>,
    on_close: EventHandler<()>,
    on_routed: EventHandler<SparkPrefillAction>,
) -> Element {
    let mut camera_active = use_signal(|| false);
    let mut manual_input = use_signal(String::new);
    let mut parse_error = use_signal(|| Option::<String>::None);

    let mut handle_payload = move |raw: String| match classify_spark_input(&raw) {
        Ok(parsed) => {
            let cleaned = match parsed {
                ParsedSparkInput::SparkBech32m { raw, .. } => raw,
                ParsedSparkInput::Bolt11Invoice { invoice } => invoice,
                ParsedSparkInput::LightningAddress { address } => address,
                ParsedSparkInput::Lnurl { lnurl } => lnurl,
                ParsedSparkInput::BitcoinOnchain { raw } => raw,
            };
            parse_error.set(None);
            manual_input.set(String::new());
            camera_active.set(false);
            on_routed.call(SparkPrefillAction::SendTo(Some(cleaned)));
            on_close.call(());
        }
        Err(err) => {
            parse_error.set(Some(err));
        }
    };

    rsx! {
        Modal {
            open,
            title: Some("Scan or Paste Lightning / Spark / Bitcoin Code".to_string()),
            size: ModalSize::Md,
            on_close: move |_| {
                camera_active.set(false);
                parse_error.set(None);
                manual_input.set(String::new());
                on_close.call(());
            },
            ModalBody {
                div { class: "space-y-4",
                    p { class: "text-xs text-muted-foreground leading-relaxed",
                        "Recognizes BOLT11 Lightning invoices (lnbc…), Lightning Addresses (user@domain), LNURL-pay/withdraw, Spark addresses & invoices (spark1…), and Bitcoin on-chain addresses (bc1…)."
                    }

                    button {
                        r#type: "button",
                        class: "w-full inline-flex items-center justify-center gap-2 py-3 px-4 rounded-xl bg-orange-600 hover:bg-orange-700 text-white text-sm font-semibold transition cursor-pointer",
                        onclick: move |_| {
                            parse_error.set(None);
                            camera_active.set(true);
                        },
                        CameraIcon { class: "w-4 h-4".to_string() }
                        "Open Camera / QR Image Scanner"
                    }

                    div { class: "space-y-2 pt-2 border-t border-border/60",
                        label { class: "text-xs font-medium text-foreground block",
                            "Or paste invoice, Lightning Address, LNURL, Spark, or BTC address"
                        }
                        textarea {
                            class: "w-full min-h-[84px] p-2.5 rounded-xl border border-border bg-background text-xs font-mono text-foreground focus:outline-hidden focus:ring-2 focus:ring-orange-500/40",
                            placeholder: "lnbc…, alice@breez.tips, spark1…, or bc1…",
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
                            class: "w-full inline-flex items-center justify-center gap-1.5 py-2.5 rounded-xl bg-orange-600 hover:bg-orange-700 text-white text-xs font-semibold disabled:opacity-50 transition cursor-pointer",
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
                hint: "Point at a Lightning invoice, Lightning Address, LNURL, Spark, or Bitcoin QR".to_string(),
                on_scan: move |decoded| {
                    camera_active.set(false);
                    handle_payload(decoded);
                },
                on_close: move |_| camera_active.set(false),
            }
        }
    }
}
