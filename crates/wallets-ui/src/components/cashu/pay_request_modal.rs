use crate::components::cashu::unit_input::CashuUnitAmountInput;
use crate::components::modal::DialogTitle;
use crate::components::modal::ModalSize;
use crate::components::Modal;
use crate::platform::spawn::spawn_forever_catch_unwind;
use crate::stores::cashu;
use crate::stores::cashu_cdk_bridge::WALLET_BALANCES;
use dioxus::prelude::*;
use nostrblue_protocol::cashu_types::{
    format_cashu_amount, is_auth_unit, normalize_cashu_unit, nut10_request_to_spending_conditions,
    parse_cashu_amount_input,
};
use nostrblue_protocol::nips::cashu_req::{
    CashuPaymentRequest as PaymentRequest, CashuTransportType as TransportType,
};
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::time::Duration;

/// Validate NUT-10 spending conditions and NUT-18 required `u` (unit) rules for
/// `CashuPayRequestModal` (`P2-25`).
///
/// Returns `Ok(has_valid_p2pk_lock)` when the request is valid to pay, or
/// `Err(user_facing_reason)` when the Pay button must be disabled.
fn validate_pay_request_constraints(request: &PaymentRequest) -> Result<bool, String> {
    let unit = crate::stores::cashu::payment_request::resolve_payment_request_unit(request)?;
    if is_auth_unit(&unit) {
        return Err("NUT-22 auth payment requests are not spendable.".to_string());
    }
    match request.nut10.as_ref() {
        None => Ok(false),
        Some(cond) => {
            nut10_request_to_spending_conditions(cond)?;
            Ok(true)
        }
    }
}
#[derive(Clone)]
enum PayState {
    Input,
    Parsed { request: Box<PaymentRequest> },
    Paying,
    Success { amount: u64, unit: String },
    Error { message: String },
}
impl PartialEq for PayState {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (PayState::Input, PayState::Input) => true,
            (PayState::Parsed { request: a }, PayState::Parsed { request: b }) => {
                a.to_string() == b.to_string()
            }
            (PayState::Paying, PayState::Paying) => true,
            (
                PayState::Success {
                    amount: a,
                    unit: au,
                },
                PayState::Success {
                    amount: b,
                    unit: bu,
                },
            ) => a == b && au == bu,
            (PayState::Error { message: a }, PayState::Error { message: b }) => a == b,
            _ => false,
        }
    }
}
#[component]
pub fn CashuPayRequestModal(
    #[props(default)]
    initial_request: Option<String>,
    on_close: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    let mut request_input = use_signal(move || initial_request.unwrap_or_default());
    let mut custom_amount = use_signal(String::new);
    let mut pay_state = use_signal(|| PayState::Input);
    let balance = use_memo(move || WALLET_BALANCES.read().available);
    let toast = consume_toast();
    let handle_paste = move |_| {
        spawn(async move {
            match crate::platform::clipboard::read_text_from_clipboard().await {
                Ok(text) => {
                    request_input.set(text);
                    pay_state.set(PayState::Input);
                }
                Err(message) => {
                    pay_state.set(PayState::Error { message });
                }
            }
        });
    };
    let handle_parse = move |_| {
        let input = request_input.read().trim().to_string();
        if input.is_empty() {
            pay_state.set(PayState::Error {
                message: "Please enter a payment request".to_string(),
            });
            return;
        }
        match cashu::parse_payment_request(&input) {
            Ok(request) => {
                pay_state.set(PayState::Parsed {
                    request: Box::new(request),
                });
            }
            Err(e) => {
                pay_state.set(PayState::Error { message: e });
            }
        }
    };
    let handle_pay = move |_| {
        if matches!(*pay_state.read(), PayState::Paying) {
            return;
        }
        let request_str = request_input.read().trim().to_string();
        let req_unit = match &*pay_state.read() {
            PayState::Parsed { request } => {
                normalize_cashu_unit(request.unit.as_deref().unwrap_or("sat"))
            }
            _ => "sat".to_string(),
        };
        let custom_amt_str = custom_amount.read().clone();
        let custom_amt: Option<u64> = if custom_amt_str.trim().is_empty() {
            None
        } else {
            match parse_cashu_amount_input(&custom_amt_str, &req_unit) {
                Ok(a) if a > 0 => Some(a),
                Ok(_) => {
                    pay_state.set(PayState::Error {
                        message: "Invalid custom amount".to_string(),
                    });
                    return;
                }
                Err(message) => {
                    pay_state.set(PayState::Error { message });
                    return;
                }
            }
        };
        pay_state.set(PayState::Paying);
        let session_gen = crate::stores::auth_store::session_generation();
        let toast_api = toast;
        spawn_forever_catch_unwind("cashu_pay_payment_request", async move {
            let outcome = cashu::pay_payment_request(request_str, custom_amt).await;
            if !crate::stores::auth_store::session_current(session_gen) {
                return;
            }
            match outcome {
                Ok(amount) => {
                    let mounted = pay_state
                        .try_write()
                        .map(|mut w| {
                            *w = PayState::Success {
                                amount,
                                unit: req_unit.clone(),
                            }
                        })
                        .is_ok();
                    if !mounted {
                        toast_api.success(
                            format!(
                                "Payment request paid ({})",
                                format_cashu_amount(amount, &req_unit)
                            ),
                            ToastOptions::new().duration(Duration::from_secs(4)),
                        );
                    }
                }
                Err(e) => {
                    let mounted = pay_state
                        .try_write()
                        .map(|mut w| *w = PayState::Error { message: e.clone() })
                        .is_ok();
                    if !mounted {
                        toast_api.error(
                            format!("Payment request failed: {e}"),
                            ToastOptions::new().duration(Duration::from_secs(5)),
                        );
                    }
                }
            }
        });
    };
    let handle_back = move |_| {
        pay_state.set(PayState::Input);
        custom_amount.set(String::new());
    };
    rsx! {
        Modal {
            open: open,
            size: ModalSize::Md,
            class: "rounded-xl p-6 mx-4".to_string(),
            on_close: move |_| {
                if !matches!(*pay_state.read(), PayState::Paying) {
                on_close.call(());
                }
            },
            div { class: "flex items-center justify-between mb-6",
                DialogTitle { class: "text-xl font-bold", "Pay Request" }
                if !matches!(*pay_state.read(), PayState::Paying) {
                    button {
                        class: "text-muted-foreground hover:text-foreground transition p-1",
                        onclick: move |_| on_close.call(()),
                        "X"
                    }
                }
            }
            match &*pay_state.read() {
                PayState::Input => rsx! {
                    div {
                        div { class: "mb-4",
                            label { class: "block text-sm font-medium mb-2", "Payment Request" }
                            textarea {
                                class: "w-full px-4 py-3 bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-blue-500 resize-none font-mono text-sm",
                                rows: 4,
                                placeholder: "Paste creqA... payment request",
                                value: "{request_input}",
                                oninput: move |e| request_input.set(e.value()),
                            }
                        }
                        if cfg!(feature = "web") {
                            button {
                                class: "w-full py-2 mb-4 bg-accent hover:bg-accent/80 rounded-lg transition flex items-center justify-center gap-2",
                                onclick: handle_paste,
                                span { "Paste from Clipboard" }
                            }
                        }
                        button {
                            class: "w-full py-3 bg-blue-500 hover:bg-blue-600 disabled:bg-muted disabled:cursor-not-allowed text-white rounded-lg font-semibold transition",
                            disabled: request_input.read().is_empty(),
                            onclick: handle_parse,
                            "Continue"
                        }
                        p { class: "text-xs text-muted-foreground mt-3 text-center", "Your balance: {balance()} sats" }
                    }
                },
                PayState::Parsed { request } => {
                    let req_unit = normalize_cashu_unit(request.unit.as_deref().unwrap_or("sat"));
                    let amount_specified = request.amount.is_some();
                    let request_amount = request.amount.unwrap_or(0);
                    let has_description = request.description.is_some();
                    let description = request.description.clone().unwrap_or_default();
                    // Use map_or for count (nostr pattern)
                    let mint_count = request.mints.len();
                    // Use as_ref() to borrow, then iterate and collect strings
                    let request_mints: Vec<String> = request
                        .mints
                        .iter()
                        .map(|m| m.to_string())
                        .collect();
                    let has_nostr = request
                        .transports
                        .iter()
                        .any(|t| t._type == TransportType::Nostr);
                    let has_http = request
                        .transports
                        .iter()
                        .any(|t| t._type == TransportType::HttpPost);
                    let mints_preferred_only = request.mint_preferred == Some(true);
                    let supported_methods = request.supported_methods.clone();
                    rsx! {
                        div {
                            div { class: "bg-background border border-border rounded-lg p-4 mb-4",
                                div { class: "mb-3",
                                    div { class: "text-sm text-muted-foreground", "Amount" }
                                    div { class: "text-2xl font-bold font-mono tabular-nums",
                                        if amount_specified {
                                            "{format_cashu_amount(request_amount, &req_unit)}"
                                        } else {
                                            "Any amount ({req_unit.to_ascii_uppercase()})"
                                        }
                                    }
                                }
                                if has_description {
                                    div { class: "mb-3",
                                        div { class: "text-sm text-muted-foreground", "Description" }
                                        div { class: "text-foreground", "{description}" }
                                    }
                                }
                                if mint_count > 0 {
                                    div { class: "mb-3",
                                        div { class: "text-sm text-muted-foreground",
                                            if mints_preferred_only {
                                                "Preferred Mints (other mints accepted)"
                                            } else {
                                                "Accepted Mints"
                                            }
                                        }
                                        div { class: "text-sm",
                                            for mint in request_mints.iter() {
                                                div {
                                                    key: "{mint}",
                                                    class: "truncate text-muted-foreground",
                                                    "{mint}"
                                                }
                                            }
                                        }
                                    }
                                }
                                if !supported_methods.is_empty() {
                                    div { class: "mb-3",
                                        div { class: "text-sm text-muted-foreground", "Accepted Melt Methods" }
                                        div { class: "text-xs text-muted-foreground flex flex-wrap gap-1.5 mt-1",
                                            for sm in supported_methods.iter() {
                                                span {
                                                    key: "{sm.method}",
                                                    class: "px-2 py-0.5 rounded bg-accent font-mono",
                                                    if let Some(fee) = sm.fee.filter(|&f| f > 0) {
                                                        "{sm.method} (+{format_cashu_amount(fee, &req_unit)})"
                                                    } else {
                                                        "{sm.method}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                div {
                                    div { class: "text-sm text-muted-foreground", "Delivery" }
                                    div { class: "text-sm flex items-center gap-2",
                                        if has_nostr {
                                            span { class: "text-purple-500", "Via Nostr (encrypted)" }
                                        } else if has_http {
                                            span { class: "text-muted-foreground", "Via HTTP POST" }
                                        } else {
                                            span { class: "text-destructive", "No transport specified" }
                                        }
                                    }
                                }
                                if matches!(validate_pay_request_constraints(request), Ok(true)) {
                                    div { class: "mt-3 pt-3 border-t border-border/60 flex items-center justify-between gap-2",
                                        span { class: "text-sm text-muted-foreground", "Locking Condition" }
                                        span { class: "px-2 py-0.5 rounded bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 text-xs font-medium",
                                            "NUT-10 P2PK"
                                        }
                                    }
                                }
                            }
                            if !amount_specified {
                                div { class: "mb-4",
                                    CashuUnitAmountInput {
                                        unit: req_unit.clone(),
                                        amount: custom_amount,
                                        label: Some("Amount to Send".to_string()),
                                        placeholder: Some("Enter amount".to_string()),
                                    }
                                }
                            }
                            {
                                let constraint_error = validate_pay_request_constraints(request).err();
                                let no_transport = !has_nostr && !has_http;
                                let pay_amount = if amount_specified {
                                    request_amount
                                } else {
                                    parse_cashu_amount_input(&custom_amount.read(), &req_unit)
                                        .unwrap_or(0)
                                };
                                let our_mints = cashu::get_mints();
                                let strict_mints =
                                    !request_mints.is_empty() && !mints_preferred_only;
                                let compatible_mints: Vec<String> = if strict_mints {
                                    our_mints
                                        .into_iter()
                                        .filter(|m| {
                                            request_mints
                                                .iter()
                                                .any(|am| cashu::mint_matches(m, am))
                                        })
                                        .collect()
                                } else {
                                    our_mints
                                };
                                let no_compatible_mint = compatible_mints.is_empty();
                                let listed_balance: u64 = compatible_mints
                                    .iter()
                                    .filter(|m| {
                                        !request_mints.is_empty()
                                            && request_mints
                                                .iter()
                                                .any(|am| cashu::mint_matches(m, am))
                                    })
                                    .map(|m| cashu::get_mint_unit_spendable_balance(m, &req_unit))
                                    .max()
                                    .unwrap_or(0);
                                let min_method_fee: u64 = if supported_methods.is_empty() {
                                    0
                                } else {
                                    supported_methods
                                        .iter()
                                        .map(|sm| sm.fee.unwrap_or(0))
                                        .min()
                                        .unwrap_or(0)
                                };
                                let uses_listed_mint = !request_mints.is_empty()
                                    && listed_balance >= pay_amount
                                    && pay_amount > 0;
                                let estimated_method_fee =
                                    if uses_listed_mint { 0 } else { min_method_fee };
                                let required_amount =
                                    pay_amount.saturating_add(estimated_method_fee);
                                let compatible_balance: u64 = compatible_mints
                                    .iter()
                                    .map(|m| cashu::get_mint_unit_spendable_balance(m, &req_unit))
                                    .max()
                                    .unwrap_or(0);
                                let insufficient_balance = !no_compatible_mint
                                    && pay_amount > 0
                                    && required_amount > compatible_balance;
                                let pay_disabled = constraint_error.is_some()
                                    || no_transport
                                    || no_compatible_mint
                                    || pay_amount == 0
                                    || insufficient_balance;
                                rsx! {
                                    if let Some(ref reason) = constraint_error {
                                        div { class: "mb-4 p-3 bg-destructive/10 border border-destructive/30 rounded-lg text-destructive text-sm",
                                            "{reason}"
                                        }
                                    } else if no_transport {
                                        div { class: "mb-4 p-3 bg-destructive/10 border border-destructive/30 rounded-lg text-destructive text-sm",
                                            "This payment request does not include a supported delivery transport."
                                        }
                                    } else if no_compatible_mint {
                                        div { class: "mb-4 p-3 bg-yellow-500/10 border border-yellow-500/30 rounded-lg text-yellow-600 dark:text-yellow-400 text-sm",
                                            "None of your wallet mints match this payment request's accepted mints."
                                        }
                                    } else if insufficient_balance {
                                        div { class: "mb-4 p-3 bg-yellow-500/10 border border-yellow-500/30 rounded-lg text-yellow-600 dark:text-yellow-400 text-sm",
                                            if estimated_method_fee > 0 {
                                                "Insufficient spendable balance on a compatible mint. You need {format_cashu_amount(required_amount, &req_unit)} ({format_cashu_amount(pay_amount, &req_unit)} + {format_cashu_amount(estimated_method_fee, &req_unit)} method fee), highest compatible mint has {format_cashu_amount(compatible_balance, &req_unit)}."
                                            } else {
                                                "Insufficient spendable balance on a compatible mint. You need {format_cashu_amount(pay_amount, &req_unit)}, highest compatible mint has {format_cashu_amount(compatible_balance, &req_unit)}."
                                            }
                                        }
                                    } else if estimated_method_fee > 0 && pay_amount > 0 {
                                        div { class: "mb-4 p-3 bg-accent/50 border border-border rounded-lg text-xs text-muted-foreground",
                                            "Paying from a non-preferred mint adds at least {format_cashu_amount(estimated_method_fee, &req_unit)} method fee (estimated total: {format_cashu_amount(required_amount, &req_unit)})."
                                        }
                                    }
                                    div { class: "flex gap-3",
                                        button {
                                            class: "flex-1 py-3 bg-accent hover:bg-accent/80 rounded-lg font-semibold transition",
                                            onclick: handle_back,
                                            "Back"
                                        }
                                        button {
                                            class: "flex-1 py-3 bg-green-500 hover:bg-green-600 disabled:bg-muted disabled:cursor-not-allowed text-white rounded-lg font-semibold transition",
                                            disabled: pay_disabled,
                                            onclick: handle_pay,
                                            "Pay"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                PayState::Paying => rsx! {
                    div { class: "text-center py-8",
                        p { class: "text-muted-foreground", "Sending payment..." }
                    }
                },
                PayState::Success { amount, unit } => rsx! {
                    div { class: "text-center py-8",
                        div { class: "w-14 h-14 rounded-full nb-orb-surface text-emerald-500 flex items-center justify-center mx-auto mb-4",
                            crate::components::icons::CheckCircleIcon { class: "w-7 h-7".to_string() }
                        }
                        h3 { class: "text-xl font-bold text-emerald-600 dark:text-emerald-400 mb-2", "Payment Sent!" }
                        p { class: "text-lg font-mono tabular-nums", "{format_cashu_amount(*amount, unit)}" }
                        button {
                            class: "mt-6 w-full py-3 bg-emerald-600 hover:bg-emerald-700 text-white rounded-xl font-semibold transition cursor-pointer",
                            onclick: move |_| on_close.call(()),
                            "Done"
                        }
                    }
                },
                PayState::Error { message } => rsx! {
                    div { class: "text-center py-8",
                        div { class: "w-14 h-14 rounded-full nb-orb-surface text-destructive flex items-center justify-center mx-auto mb-4",
                            crate::components::icons::XCircleIcon { class: "w-7 h-7".to_string() }
                        }
                        h3 { class: "text-xl font-bold text-destructive mb-2", "Error" }
                        p { class: "text-muted-foreground mb-6", "{message}" }
                        button {
                            class: "w-full py-3 bg-accent hover:bg-accent/80 rounded-lg font-semibold transition",
                            onclick: handle_back,
                            "Try Again"
                        }
                    }
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::validate_pay_request_constraints;
    use nostrblue_protocol::cashu_types::derive_cashu_compressed_pubkey_hex;
    use nostrblue_protocol::nips::cashu_req::{CashuNut10SecretRequest, CashuPaymentRequest};

    #[test]
    fn pay_request_modal_allows_valid_p2pk_and_rejects_htlc_invalid_pubkey_and_missing_unit() {
        let pk = derive_cashu_compressed_pubkey_hex(&"11".repeat(32)).unwrap();

        let valid_p2pk = CashuPaymentRequest {
            amount: Some(50),
            unit: Some("sat".into()),
            nut10: Some(CashuNut10SecretRequest {
                kind: "P2PK".into(),
                data: pk.clone(),
                tags: None,
            }),
            ..Default::default()
        };
        assert_eq!(validate_pay_request_constraints(&valid_p2pk), Ok(true));

        let unsupported_htlc = CashuPaymentRequest {
            amount: Some(50),
            unit: Some("sat".into()),
            nut10: Some(CashuNut10SecretRequest {
                kind: "HTLC".into(),
                data: "aa".repeat(32),
                tags: None,
            }),
            ..Default::default()
        };
        assert!(validate_pay_request_constraints(&unsupported_htlc).is_err());

        let invalid_pk = CashuPaymentRequest {
            amount: Some(50),
            unit: Some("sat".into()),
            nut10: Some(CashuNut10SecretRequest {
                kind: "P2PK".into(),
                data: "not-a-pubkey".into(),
                tags: None,
            }),
            ..Default::default()
        };
        assert!(validate_pay_request_constraints(&invalid_pk).is_err());

        let missing_unit = CashuPaymentRequest {
            amount: Some(50),
            unit: None,
            ..Default::default()
        };
        assert!(validate_pay_request_constraints(&missing_unit).is_err());
    }
}
