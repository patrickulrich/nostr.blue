//! Interactive NIP-90 DVM Job Runner Sheet (`DvmJobRunnerSheet`).
//!
//! Opens from `/dvm` cards so users can submit real NIP-90 jobs (`kind 5000..=5999`),
//! observe live `kind 7000` status updates (processing, payment-required with
//! Play-Store-safe `LightningInvoicePanel`, or error), and copy/inspect the
//! returned `kind 6xxx` result.

use crate::components::icons::{
    AlertTriangleIcon, CheckIcon, CpuIcon, SendIcon, SparklesIcon, XIcon, ZapIcon,
};
use crate::components::lightning_invoice_panel::LightningInvoicePanel;
use crate::components::{
    CopyButton, LoginModal, Sheet, SheetContent, SheetHeader, SheetSide, SheetTitle,
};
use crate::stores::dvm_store::{
    self, dvm_kind_label, DvmJobInput, DvmJobResult, DvmJobStatus, DvmLiveness, DvmProvider,
};
use crate::stores::nostr_client;
use crate::utils::is_valid_http_url;
use dioxus::prelude::*;
use std::time::Duration;

#[component]
pub fn DvmJobRunnerSheet(
    provider: DvmProvider,
    on_close: EventHandler<()>,
) -> Element {
    let default_kind = provider
        .supported_kinds
        .first()
        .copied()
        .unwrap_or(dvm_store::KIND_CONTENT_DISCOVERY);
    let mut selected_kind = use_signal(move || default_kind);
    let mut input_type = use_signal(|| "text".to_string());
    let mut input_value = use_signal(String::new);
    let mut extra_params_text = use_signal(String::new);
    let mut bid_sats_text = use_signal(String::new);
    let mut live_status = use_signal(DvmJobStatus::default);
    let mut payment_error = use_signal(|| None::<String>);
    let mut job_result = use_signal(|| None::<DvmJobResult>);
    let mut show_login = use_signal(|| false);

    let mut is_submitting = use_signal(|| false);

    let has_signer = *nostr_client::HAS_SIGNER.read();
    let is_running = *is_submitting.read();
    let cur_status = live_status.read().clone();
    let cur_kind = *selected_kind.read();
    let cur_input_type = input_type.read().clone();
    let result_opt = job_result.read().clone();

    let provider_pk = provider.pubkey;
    let mut handle_submit = move || {
        if *is_submitting.peek() {
            return;
        }
        if !*nostr_client::HAS_SIGNER.peek() {
            show_login.set(true);
            return;
        }
        let kind = *selected_kind.peek();
        let params: Vec<(String, String)> = extra_params_text
            .peek()
            .lines()
            .filter_map(|line| {
                let (k, v) = line.split_once('=')?;
                let k = k.trim();
                let v = v.trim();
                if k.is_empty() || v.is_empty() {
                    None
                } else {
                    Some((k.to_string(), v.to_string()))
                }
            })
            .collect();
        let bid_msats = bid_sats_text
            .peek()
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|&s| s > 0)
            .map(|s| s.saturating_mul(1000));
        let raw_value = input_value.peek().clone();
        let raw_input_type = input_type.peek().clone();
        if let Err(err) = dvm_store::build_dvm_input_tag(&raw_value, &raw_input_type) {
            live_status.set(DvmJobStatus::Error(err));
            return;
        }
        let job_input = DvmJobInput {
            value: raw_value,
            input_type: raw_input_type,
            params,
            bid_msats,
        };
        is_submitting.set(true);
        job_result.set(None);
        payment_error.set(None);
        live_status.set(DvmJobStatus::Submitting);
        spawn(async move {
            match dvm_store::run_dvm_job(
                provider_pk,
                kind,
                job_input,
                Duration::from_secs(45),
                move |status| {
                    if !matches!(status, DvmJobStatus::PaymentRequired { .. }) {
                        payment_error.set(None);
                    }
                    live_status.set(status);
                },
            )
            .await
            {
                Ok(res) => {
                    job_result.set(Some(res));
                }
                Err(err) => {
                    if !matches!(*live_status.peek(), DvmJobStatus::Error(_)) {
                        live_status.set(DvmJobStatus::Error(err));
                    }
                }
            }
            is_submitting.set(false);
        });
    };

    let liveness_dot = match provider.liveness {
        DvmLiveness::Online => "bg-emerald-500",
        DvmLiveness::Recent => "bg-sky-500",
        DvmLiveness::Unknown => "bg-muted-foreground/40",
    };

    rsx! {
        Sheet {
            open: true,
            on_open_change: move |open: bool| {
                if !open {
                    on_close.call(());
                }
            },
            SheetContent {
                side: SheetSide::Right,
                class: "w-full sm:max-w-lg flex flex-col p-0".to_string(),
                SheetHeader {
                    class: "px-5 py-4 border-b border-border/70 flex flex-row items-center justify-between gap-3".to_string(),
                    div { class: "flex items-center gap-3 min-w-0",
                        div { class: "w-10 h-10 rounded-xl bg-muted border border-border/60 overflow-hidden flex items-center justify-center shrink-0",
                            if let Some(pic) = provider.picture.as_deref().filter(|u| is_valid_http_url(u)) {
                                img {
                                    src: "{pic}",
                                    alt: "{provider.name}",
                                    class: "w-full h-full object-cover",
                                }
                            } else {
                                CpuIcon { class: "w-5 h-5 text-blue-500".to_string() }
                            }
                        }
                        div { class: "min-w-0",
                            SheetTitle { class: "text-base font-bold truncate".to_string(), "{provider.name}" }
                            div { class: "flex items-center gap-2 mt-0.5 text-xs text-muted-foreground",
                                span { class: "inline-flex items-center gap-1",
                                    span { class: "w-1.5 h-1.5 rounded-full {liveness_dot}" }
                                    "{provider.liveness.label()}"
                                }
                                span { "·" }
                                span { "{provider.price_label()}" }
                            }
                        }
                    }
                    button {
                        r#type: "button",
                        aria_label: "Close job runner",
                        class: "p-1.5 rounded-lg hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer shrink-0",
                        onclick: move |_| on_close.call(()),
                        XIcon { class: "w-4 h-4".to_string() }
                    }
                }

                div { class: "flex-1 overflow-y-auto scrollbar-styled px-5 py-4 space-y-4",
                    if let Some(about) = &provider.about {
                        p { class: "text-xs text-muted-foreground leading-relaxed", "{about}" }
                    }

                    // NIP-90 Job Kind selector (if multiple kinds supported)
                    div { class: "space-y-1.5",
                        label { class: "text-xs font-semibold text-foreground", "Job Kind" }
                        div { class: "flex flex-wrap gap-1.5",
                            for &k in provider.supported_kinds.iter() {
                                {
                                    let active = cur_kind == k;
                                    let label = dvm_kind_label(k);
                                    rsx! {
                                        button {
                                            key: "jk-{k}",
                                            r#type: "button",
                                            class: if active {
                                                "px-3 py-1.5 rounded-full text-xs font-semibold bg-blue-500 text-white shadow-2xs transition cursor-pointer"
                                            } else {
                                                "px-3 py-1.5 rounded-full text-xs font-medium bg-muted/70 text-muted-foreground hover:text-foreground transition cursor-pointer"
                                            },
                                            onclick: move |_| selected_kind.set(k),
                                            "{label}"
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Input type pills
                    div { class: "space-y-1.5",
                        div { class: "flex items-center justify-between",
                            label { class: "text-xs font-semibold text-foreground", "Job Input" }
                            div { class: "inline-flex items-center p-0.5 rounded-full bg-muted/70 border border-border/60",
                                for (val, lbl) in [("text", "Text"), ("url", "URL"), ("event", "Event ID")] {
                                    {
                                        let active = cur_input_type == val;
                                        rsx! {
                                            button {
                                                key: "it-{val}",
                                                r#type: "button",
                                                class: if active {
                                                    "px-2.5 py-0.5 rounded-full text-[11px] font-semibold bg-background text-foreground shadow-2xs transition cursor-pointer"
                                                } else {
                                                    "px-2.5 py-0.5 rounded-full text-[11px] font-medium text-muted-foreground hover:text-foreground transition cursor-pointer"
                                                },
                                                onclick: move |_| input_type.set(val.to_string()),
                                                "{lbl}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        textarea {
                            rows: "4",
                            placeholder: match cur_input_type.as_str() {
                                "url" => "https://...",
                                "event" => "Event hex ID, note1..., or nevent1...",
                                _ => if cur_kind == 5300 {
                                    "Optional topic or prompt (leave empty for default feed)..."
                                } else {
                                    "Enter prompt, text, or content for this DVM..."
                                },
                            },
                            class: "w-full px-3 py-2.5 rounded-xl bg-muted/40 border border-border text-sm text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/40 resize-y",
                            value: "{input_value}",
                            oninput: move |evt| input_value.set(evt.value()),
                        }
                    }

                    // Optional parameters & bid
                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                        div { class: "space-y-1",
                            label { class: "text-xs font-medium text-muted-foreground", "Parameters (key=value per line)" }
                            textarea {
                                rows: "2",
                                placeholder: "lang=en\nmodel=default",
                                class: "w-full px-3 py-2 rounded-xl bg-muted/40 border border-border text-xs font-mono text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                value: "{extra_params_text}",
                                oninput: move |evt| extra_params_text.set(evt.value()),
                            }
                        }
                        div { class: "space-y-1",
                            label { class: "text-xs font-medium text-muted-foreground", "Max Bid (optional, sats)" }
                            input {
                                r#type: "number",
                                min: "0",
                                placeholder: "e.g. 50",
                                class: "w-full px-3 py-2 rounded-xl bg-muted/40 border border-border text-sm text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                value: "{bid_sats_text}",
                                oninput: move |evt| bid_sats_text.set(evt.value()),
                            }
                        }
                    }

                    // Submit CTA
                    if !has_signer {
                        div { class: "p-3.5 rounded-xl bg-muted/50 border border-border/70 flex items-center justify-between gap-3",
                            p { class: "text-xs text-muted-foreground", "Sign in to submit signed NIP-90 job requests." }
                            button {
                                r#type: "button",
                                class: "px-3.5 py-1.5 rounded-full bg-blue-500 text-white text-xs font-semibold hover:bg-blue-600 transition cursor-pointer shrink-0",
                                onclick: move |_| show_login.set(true),
                                "Sign In"
                            }
                        }
                    } else {
                        button {
                            r#type: "button",
                            disabled: is_running,
                            class: "w-full py-2.5 px-4 rounded-xl bg-gradient-to-r from-blue-500 to-blue-600 text-white text-sm font-semibold shadow-sm shadow-blue-500/20 hover:opacity-95 transition flex items-center justify-center gap-2 cursor-pointer disabled:opacity-50",
                            onclick: move |_| handle_submit(),
                            if is_running {
                                span { class: "inline-block w-4 h-4 border-2 border-white border-t-transparent rounded-full animate-spin" }
                                "Running NIP-90 Job..."
                            } else {
                                SendIcon { class: "w-4 h-4".to_string() }
                                "Run Job (Kind {cur_kind})"
                            }
                        }
                    }

                    // Live NIP-90 kind 7000 status timeline
                    match cur_status {
                        DvmJobStatus::Idle => rsx! {},
                        DvmJobStatus::Submitting => rsx! {
                            div { class: "p-3.5 rounded-xl bg-muted/50 border border-border/70 flex items-center gap-2.5 text-xs text-muted-foreground",
                                span { class: "inline-block w-3.5 h-3.5 border-2 border-blue-500 border-t-transparent rounded-full animate-spin shrink-0" }
                                "Opening live listener and submitting request..."
                            }
                        },
                        DvmJobStatus::WaitingForResponse => rsx! {
                            div { class: "p-3.5 rounded-xl bg-muted/50 border border-border/70 flex items-center gap-2.5 text-xs text-muted-foreground",
                                span { class: "inline-block w-3.5 h-3.5 border-2 border-blue-500 border-t-transparent rounded-full animate-spin shrink-0" }
                                "Listening for DVM feedback (kind 7000) and result (kind {cur_kind + 1000})..."
                            }
                        },
                        DvmJobStatus::Processing { message } => rsx! {
                            div { class: "p-3.5 rounded-xl bg-blue-500/10 border border-blue-500/30 flex items-start gap-2.5 text-xs text-blue-600 dark:text-blue-400",
                                SparklesIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                                div {
                                    div { class: "font-semibold", "DVM Processing" }
                                    if let Some(msg) = message {
                                        p { class: "mt-0.5 opacity-90", "{msg}" }
                                    }
                                }
                            }
                        },
                        DvmJobStatus::PaymentRequired { amount_msats, bolt11, message } => {
                            let expected_sats = amount_msats
                                .filter(|&m| m > 0)
                                .map(|m| m.div_ceil(1000));
                            let amount_label = amount_msats
                                .filter(|&m| m > 0)
                                .map(dvm_store::format_msats_as_sats);
                            let pay_err = payment_error.read().clone();
                            rsx! {
                                div { class: "p-4 rounded-2xl bg-amber-500/10 border border-amber-500/30 space-y-3",
                                    div { class: "flex items-center gap-2 text-amber-600 dark:text-amber-400",
                                        ZapIcon { class: "w-4 h-4 shrink-0".to_string() }
                                        span { class: "text-sm font-semibold",
                                            if let Some(ref lbl) = amount_label {
                                                "Payment Required ({lbl})"
                                            } else {
                                                "Payment Required"
                                            }
                                        }
                                    }
                                    if let Some(msg) = message {
                                        p { class: "text-xs text-muted-foreground", "{msg}" }
                                    }
                                    if let Some(err) = pay_err {
                                        div { class: "p-3 rounded-xl bg-destructive/10 border border-destructive/30 flex items-start gap-2 text-xs text-destructive",
                                            AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                                            span { "Wallet payment failed: {err}. You can retry, pick another wallet, or scan the QR invoice below." }
                                        }
                                    }
                                    if let Some(invoice) = bolt11 {
                                        LightningInvoicePanel {
                                            invoice,
                                            expected_sats,
                                            on_paid: move |_| {
                                                payment_error.set(None);
                                            },
                                            on_failed: move |err: String| {
                                                // Keep `live_status` in `PaymentRequired` so
                                                // `LightningInvoicePanel` stays mounted for retry
                                                // or external QR payment.
                                                payment_error.set(Some(err));
                                            },
                                        }
                                    }
                                }
                            }
                        }
                        DvmJobStatus::Error(err) => rsx! {
                            div { class: "p-3.5 rounded-xl bg-destructive/10 border border-destructive/30 flex items-start gap-2.5 text-xs text-destructive",
                                AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                                span { "{err}" }
                            }
                        },
                        DvmJobStatus::Completed => rsx! {
                            div { class: "p-3 rounded-xl bg-emerald-500/10 border border-emerald-500/30 flex items-center gap-2 text-xs font-medium text-emerald-600 dark:text-emerald-400",
                                CheckIcon { class: "w-4 h-4 shrink-0".to_string() }
                                "Job completed"
                            }
                        },
                    }

                    // Result display
                    if let Some(res) = result_opt {
                        {
                            let trimmed = res.content.trim().to_string();
                            let looks_like_image = is_valid_http_url(&trimmed)
                                && (trimmed.ends_with(".png")
                                    || trimmed.ends_with(".jpg")
                                    || trimmed.ends_with(".jpeg")
                                    || trimmed.ends_with(".webp")
                                    || res.kind == 6100);
                            rsx! {
                                div { class: "rounded-2xl bg-card border border-border/70 p-4 space-y-3",
                                    div { class: "flex items-center justify-between gap-2",
                                        span { class: "text-xs font-semibold text-foreground", "Result (Kind {res.kind})" }
                                        CopyButton {
                                            value: trimmed.clone(),
                                            label: "Copy".to_string(),
                                            copied_label: "Copied".to_string(),
                                            class: "px-2.5 py-1 rounded-lg bg-muted hover:bg-accent text-xs font-medium transition".to_string(),
                                        }
                                    }
                                    if looks_like_image {
                                        img {
                                            src: "{trimmed}",
                                            alt: "DVM generated image",
                                            class: "w-full rounded-xl border border-border/60 object-contain max-h-80 bg-muted/40",
                                        }
                                    }
                                    pre { class: "text-xs font-mono whitespace-pre-wrap break-words bg-muted/40 rounded-xl p-3 max-h-72 overflow-y-auto scrollbar-styled text-foreground",
                                        "{trimmed}"
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if *show_login.read() {
            LoginModal {
                on_close: move |_| show_login.set(false),
            }
        }
    }
}
