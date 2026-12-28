use crate::stores::cashu;
use crate::stores::cashu::{PaymentRequestProgress, PAYMENT_CANCELLED_MSG};
use crate::stores::cashu_cdk_bridge::WALLET_BALANCES;
use dioxus::prelude::*;
use dioxus::core::use_drop;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::components::modal::DialogTitle;
use crate::components::Modal;
use crate::components::modal::ModalSize;
#[component]
pub fn CashuCreateRequestModal(on_close: EventHandler<()>) -> Element {
    let open = use_signal(|| true);
    let mut amount_input = use_signal(String::new);
    let mut description_input = use_signal(String::new);
    let mut use_nostr_transport = use_signal(|| true);
    let mut request_string = use_signal(|| Option::<String>::None);
    let mut current_request_id = use_signal(|| Option::<String>::None);
    let mut is_creating = use_signal(|| false);
    let mut error_message = use_signal(|| Option::<String>::None);
    #[allow(unused_mut)]
    let mut copied = use_signal(|| false);
    let mut copy_error = use_signal(|| Option::<String>::None);
    let copy_token = use_stale_guard();

    // Clear stale global payment request progress on modal mount.
    use_hook(|| {
        *cashu::PAYMENT_REQUEST_PROGRESS.write() = None;
    });
    // Cancel any active Nostr payment listener when the modal unmounts.
    use_drop(move || {
        if let Some(req_id) = current_request_id.peek().as_ref() {
            cashu::cancel_payment_request(req_id);
        }
    });

    // Memoize payment_received for reactivity
    let payment_received = use_memo(move || {
        matches!(
            &*cashu::PAYMENT_REQUEST_PROGRESS.read(),
            Some(PaymentRequestProgress::Received { .. })
        )
    });

    let received_amount = use_memo(move || {
        if let Some(PaymentRequestProgress::Received { amount }) =
            &*cashu::PAYMENT_REQUEST_PROGRESS.read()
        {
            Some(*amount)
        } else {
            None
        }
    });

    // Clone progress so no global signal borrow spans `rsx!`.
    let progress = cashu::PAYMENT_REQUEST_PROGRESS.read().clone();

    let handle_create = move |_| {
        if *is_creating.read() {
            return;
        }
        let amount_str = amount_input.read().clone();
        let description = description_input.read().clone();
        let use_nostr = *use_nostr_transport.read();
        let amount: Option<u64> = if amount_str.is_empty() {
            None
        } else {
            match amount_str.parse::<u64>() {
                Ok(a) if a > 0 => Some(a),
                Ok(_) => {
                    error_message.set(Some("Amount must be greater than 0".to_string()));
                    return;
                }
                Err(_) => {
                    error_message.set(Some("Invalid amount".to_string()));
                    return;
                }
            }
        };
        let desc = if description.is_empty() {
            None
        } else {
            Some(description)
        };
        error_message.set(None);
        is_creating.set(true);
        spawn(async move {
            match cashu::create_payment_request(amount, desc, use_nostr).await {
                Ok((request, nostr_info)) => {
                    request_string.set(Some(request.clone()));
                    if let Some(info) = nostr_info {
                        current_request_id.set(Some(info.request_id.clone()));
                        let request_id = info.request_id.clone();
                        spawn(async move {
                            match cashu::wait_for_nostr_payment(request_id.clone(), 300).await {
                                Ok(amount) => {
                                    log::info!("Received payment of {} sats", amount);
                                    // Only clear if this is still the active request
                                    if current_request_id.peek().as_ref() == Some(&request_id) {
                                        current_request_id.set(None);
                                    }
                                }
                                Err(e) => {
                                    // Only clear if this is still the active request
                                    if current_request_id.peek().as_ref() == Some(&request_id) {
                                        current_request_id.set(None);
                                    }
                                    if e != PAYMENT_CANCELLED_MSG {
                                        log::error!("Payment wait error: {}", e);
                                    }
                                }
                            }
                        });
                    }
                    is_creating.set(false);
                }
                Err(e) => {
                    error_message.set(Some(e));
                    is_creating.set(false);
                }
            }
        });
    };
    let handle_copy = move |_| {
        if let Some(req) = request_string.read().as_ref() {
            let req_clone = req.clone();
            let current_token = copy_token.bump();
            copy_error.set(None);
            spawn(async move {
                match crate::platform::clipboard::copy_to_clipboard(&req_clone).await {
                    Ok(_) => {
                        copied.set(true);
                        crate::platform::timer::sleep_ms(2000).await;
                        if copy_token.current() == current_token {
                            copied.set(false);
                        }
                    }
                    Err(e) => {
                        log::error!("Failed to copy to clipboard: {}", e);
                        copy_error.set(Some("Copy failed".to_string()));
                        crate::platform::timer::sleep_ms(3000).await;
                        if copy_token.current() == current_token {
                            copy_error.set(None);
                        }
                    }
                }
            });
        }
    };
    let handle_close = move |_| {
        if let Some(req_id) = current_request_id.read().as_ref() {
            cashu::cancel_payment_request(req_id);
        }
        on_close.call(());
    };
    rsx! {
        Modal {
            open: open,
            size: ModalSize::Md,
            class: "rounded-xl p-6 mx-4".to_string(),
            on_close: Some(EventHandler::new(move |_| {
                handle_close(());
            })),
            div { class: "flex items-center justify-between mb-6",
                DialogTitle { class: "text-xl font-bold", "Create Payment Request" }
                button {
                    class: "text-muted-foreground hover:text-foreground transition p-1",
                    onclick: move |_| handle_close(()),
                    crate::components::icons::XIcon { class: "w-5 h-5".to_string() }
                }
            }
            if payment_received() {
                div { class: "text-center py-8",
                    div { class: "w-14 h-14 rounded-full nb-orb-surface text-emerald-500 flex items-center justify-center mx-auto mb-4",
                        crate::components::icons::CheckCircleIcon { class: "w-7 h-7".to_string() }
                    }
                    h3 { class: "text-xl font-bold text-emerald-600 dark:text-emerald-400 mb-2", "Payment Received!" }
                    if let Some(amount) = received_amount() {
                        p { class: "text-lg", "{amount} sats received" }
                    }
                    button {
                        class: "mt-6 w-full py-3 bg-green-500 hover:bg-green-600 text-white rounded-lg font-semibold transition",
                        onclick: move |_| handle_close(()),
                        "Done"
                    }
                }
            } else if request_string.read().is_some() {
                div {
                    div { class: "mb-4",
                        label { class: "block text-sm font-medium mb-2", "Payment Request" }
                        div { class: "bg-background border border-border rounded-lg p-3 break-all text-xs font-mono",
                            {request_string.read().as_ref().unwrap_or(&String::new()).clone()}
                        }
                    }
                    button {
                        class: if copy_error.read().is_some() { "w-full py-3 bg-red-500/20 border border-red-500/50 text-red-500 rounded-lg font-semibold transition flex items-center justify-center gap-2 mb-4" } else { "w-full py-3 bg-accent hover:bg-accent/80 rounded-lg font-semibold transition flex items-center justify-center gap-2 mb-4" },
                        onclick: handle_copy,
                        if let Some(err) = copy_error.read().as_ref() {
                            span { "{err}" }
                        } else if *copied.read() {
                            span { "Copied!" }
                        } else {
                            span { "Copy to Clipboard" }
                        }
                    }
                    if *use_nostr_transport.read() {
                        div { class: "text-center text-sm text-muted-foreground",
                            match &progress {
                                Some(PaymentRequestProgress::WaitingForPayment) => rsx! {
                                    div { class: "flex items-center justify-center gap-2",
                                        div { class: "w-2 h-2 bg-yellow-500 rounded-full animate-pulse" }
                                        span { "Waiting for payment via Nostr..." }
                                    }
                                },
                                Some(PaymentRequestProgress::Error { message }) => rsx! {
                                    div { class: "text-red-500", "Error: {message}" }
                                },
                                _ => rsx! {
                                    span { "Share this request with the payer" }
                                },
                            }
                        }
                    }
                    button {
                        class: "w-full py-2 mt-4 text-sm text-muted-foreground hover:text-foreground transition",
                        onclick: move |_| {
                            if let Some(req_id) = current_request_id.read().as_ref() {
                                cashu::cancel_payment_request(req_id);
                            }
                            request_string.set(None);
                            current_request_id.set(None);
                            amount_input.set(String::new());
                            description_input.set(String::new());
                        },
                        "Create Another Request"
                    }
                }
            } else {
                div {
                    div { class: "mb-4",
                        label { class: "block text-sm font-medium mb-2", "Amount (optional)" }
                        div { class: "relative",
                            input {
                                class: "w-full px-4 py-3 bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-blue-500",
                                r#type: "number",
                                placeholder: "Any amount",
                                value: "{amount_input}",
                                oninput: move |e| amount_input.set(e.value()),
                            }
                            span { class: "absolute right-4 top-1/2 -translate-y-1/2 text-muted-foreground",
                                "sats"
                            }
                        }
                        p { class: "text-xs text-muted-foreground mt-1",
                            "Leave empty to accept any amount"
                        }
                    }
                    div { class: "mb-4",
                        label { class: "block text-sm font-medium mb-2", "Description (optional)" }
                        input {
                            class: "w-full px-4 py-3 bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-blue-500",
                            r#type: "text",
                            placeholder: "What's this payment for?",
                            value: "{description_input}",
                            oninput: move |e| description_input.set(e.value()),
                        }
                    }
                    div { class: "mb-6",
                        label { class: "block text-sm font-medium mb-2", "Receive via" }
                        div { class: "flex gap-2",
                            button {
                                class: if *use_nostr_transport.read() { "flex-1 py-2 px-4 rounded-lg font-medium transition bg-purple-500 text-white" } else { "flex-1 py-2 px-4 rounded-lg font-medium transition bg-background border border-border hover:bg-accent" },
                                onclick: move |_| use_nostr_transport.set(true),
                                "Nostr (auto-receive)"
                            }
                            button {
                                class: if !*use_nostr_transport.read() { "flex-1 py-2 px-4 rounded-lg font-medium transition bg-purple-500 text-white" } else { "flex-1 py-2 px-4 rounded-lg font-medium transition bg-background border border-border hover:bg-accent" },
                                onclick: move |_| use_nostr_transport.set(false),
                                "Manual"
                            }
                        }
                        p { class: "text-xs text-muted-foreground mt-2",
                            if *use_nostr_transport.read() {
                                "Payment will be automatically received via encrypted Nostr message"
                            } else {
                                "Payer must send you the ecash token separately"
                            }
                        }
                    }
                    if let Some(err) = error_message.read().as_ref() {
                        div { class: "mb-4 p-3 bg-destructive/10 border border-destructive/30 rounded-xl text-destructive text-sm",
                            "{err}"
                        }
                    }
                    button {
                        class: "w-full py-3 bg-blue-500 hover:bg-blue-600 disabled:bg-muted disabled:cursor-not-allowed text-white rounded-lg font-semibold transition",
                        disabled: *is_creating.read(),
                        onclick: handle_create,
                        if *is_creating.read() {
                            "Creating..."
                        } else {
                            "Create Request"
                        }
                    }
                    p { class: "text-xs text-muted-foreground mt-3 text-center",
                        "Current balance: {WALLET_BALANCES.read().available} sats"
                    }
                }
            }
        }
    }
}
