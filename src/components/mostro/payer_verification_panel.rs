//! Anti-triangulation Payer Declaration & Seller Verification panel (`mostro` v0.20.5).
//!
//! - **Buyer**: commits to their fiat sender account by sending ONLY a hash
//!   (`Action::DeclarePayer`) to Mostro — `payment_hash` in Reputation mode or
//!   `order_bound_payment_hash` in Full Privacy mode — and optionally shares the
//!   plaintext off-band in E2E peer chat.
//! - **Seller**: views Mostro's `PaymentHistory` counters (explicitly rendering
//!   `BuyerMode::FullPrivacy` as "History unavailable", NEVER as "new account")
//!   and locally verifies the buyer's fiat sender details against the committed hash.

use crate::components::icons::{AlertTriangleIcon, CheckCircleIcon, ShieldIcon};
use crate::stores::mostro::trade_store::{Trade, TradeStatus};
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use mostro_core::payer::BuyerMode;
use nostrblue_mostro::payer::{
    canonicalize_payer_fields, canonicalize_raw_payer, compute_buyer_payment_hash,
    verify_seller_payment_hash,
};
use std::time::Duration;
use uuid::Uuid;

#[derive(Props, Clone, PartialEq)]
pub struct PayerVerificationPanelProps {
    pub trade: Trade,
    #[props(default)]
    pub on_share_in_chat: Option<EventHandler<String>>,
}

/// Strip an optional `"Payer account details ...:\n"` prefix line when a seller
/// pastes the full chat bubble into the verification box so round-trip verification
/// always matches the buyer's canonical hash.
fn extract_canonical_candidate(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some((_, rest)) = trimmed.split_once('\n') {
        let second = rest.trim();
        if !second.is_empty() && second.contains('|') {
            return second;
        }
    }
    trimmed
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PayerTrustTier {
    Established,
    Limited,
    New,
    Unavailable,
}

fn classify_payer_tier(hist: &mostro_core::payer::PaymentHistory) -> PayerTrustTier {
    match hist.buyer_mode {
        BuyerMode::FullPrivacy | BuyerMode::Unknown => PayerTrustTier::Unavailable,
        BuyerMode::Reputation => {
            if hist.experienced_counterparties >= 2 || hist.successful_trades >= 5 {
                PayerTrustTier::Established
            } else if hist.successful_trades >= 1 {
                PayerTrustTier::Limited
            } else {
                PayerTrustTier::New
            }
        }
    }
}

#[component]
pub fn PayerVerificationPanel(props: PayerVerificationPanelProps) -> Element {
    let t = &props.trade;
    let is_buyer = t.is_buyer();
    let can_buyer_declare = is_buyer
        && matches!(
            t.status,
            TradeStatus::WaitingSellerToPay
                | TradeStatus::WaitingBuyerInvoice
                | TradeStatus::Active
        );
    let can_buyer_share = is_buyer
        && matches!(
            t.status,
            TradeStatus::WaitingSellerToPay
                | TradeStatus::WaitingBuyerInvoice
                | TradeStatus::Active
                | TradeStatus::FiatSent
                | TradeStatus::Dispute
        );
    let has_seller_data = !is_buyer
        && (t.payer_declaration_hash.is_some()
            || t.payer_history.is_some()
            || matches!(t.status, TradeStatus::FiatSent | TradeStatus::Dispute));

    // ALL hooks MUST be called unconditionally before any early return (Rules of Hooks).
    let mut expanded = use_signal(|| has_seller_data);
    let mut country = use_signal(String::new);
    let mut method = use_signal(|| t.payment_methods.first().cloned().unwrap_or_default());
    let mut account_id = use_signal(String::new);
    let mut holder_name = use_signal(String::new);
    let mut raw_verify = use_signal(String::new);
    let mut declaring = use_signal(|| false);
    let mut querying_history = use_signal(|| false);
    let mut err_msg = use_signal(|| Option::<String>::None);
    // Reset local PII fields cleanly via use_effect whenever navigating to a different trade.
    {
        let oid = t.order_id.clone();
        let default_method = t.payment_methods.first().cloned().unwrap_or_default();
        let mut last_order_id = use_signal(|| t.order_id.clone());
        use_effect(use_reactive!(|(oid, default_method, has_seller_data)| {
            if *last_order_id.peek() != oid {
                last_order_id.set(oid);
                expanded.set(has_seller_data);
                country.set(String::new());
                method.set(default_method);
                account_id.set(String::new());
                holder_name.set(String::new());
                raw_verify.set(String::new());
                declaring.set(false);
                querying_history.set(false);
                err_msg.set(None);
            }
        }));
    }

    // Respect daemon's `payer_history_enabled == Some(false)` policy tag (if known)
    // and hide fiat bank-account anti-triangulation on XSL on-chain trades unless required.
    let node_cfg = crate::stores::mostro::try_get_node_config();
    let policy_disabled = node_cfg
        .as_ref()
        .and_then(|c| c.payer_history_enabled)
        == Some(false);
    let declaration_required = node_cfg
        .as_ref()
        .and_then(|c| c.payer_declaration_required)
        == Some(true);
    let is_xsl_trade = t.fiat_code.eq_ignore_ascii_case("XSL");

    if (policy_disabled || (is_xsl_trade && !declaration_required))
        && t.payer_declaration_hash.is_none()
        && t.payer_history.is_none()
    {
        return rsx! {};
    }

    if !can_buyer_declare && !has_seller_data && t.payer_declaration_hash.is_none() {
        return rsx! {};
    }

    let order_uuid = Uuid::parse_str(&t.order_id).ok();
    let canonical_preview = canonicalize_payer_fields(
        &country.read(),
        &method.read(),
        &account_id.read(),
        &holder_name.read(),
    );
    let hash_preview = match (&canonical_preview, order_uuid) {
        (Ok(canon), Some(uuid)) => Some(compute_buyer_payment_hash(uuid, canon, t.privacy_mode)),
        _ => None,
    };

    // Seller local verification result against committed hash
    let verify_result: Option<bool> = if !is_buyer {
        let expected = t.payer_declaration_hash.as_deref();
        let mode = t.payer_history.as_ref().map(|h| h.buyer_mode);
        let raw_val = raw_verify.read().clone();
        let candidate_canon = if !raw_val.trim().is_empty() {
            canonicalize_raw_payer(extract_canonical_candidate(&raw_val)).ok()
        } else {
            None
        };
        match (order_uuid, expected, candidate_canon) {
            (Some(uuid), Some(exp), Some(canon)) => {
                Some(verify_seller_payment_hash(uuid, &canon, exp, mode))
            }
            _ => None,
        }
    } else {
        None
    };

    let order_id_for_declare = t.order_id.clone();
    let order_id_for_query = t.order_id.clone();

    rsx! {
        div { class: "p-4 sm:p-5 bg-card border border-border rounded-2xl space-y-3",
            button {
                r#type: "button",
                class: "w-full flex items-center justify-between gap-2 text-left cursor-pointer",
                onclick: move |_| {
                    let cur = *expanded.read();
                    expanded.set(!cur);
                },
                div { class: "flex items-center gap-2 min-w-0 flex-wrap",
                    ShieldIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                    span { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                        "Payer Anti-Triangulation"
                    }
                    if t.payer_declaration_hash.is_some() {
                        span { class: "px-1.5 py-0.5 text-[10px] rounded bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 font-medium",
                            "Hash Declared"
                        }
                    } else if declaration_required && can_buyer_declare {
                        span { class: "px-1.5 py-0.5 text-[10px] rounded bg-amber-500/15 text-amber-700 dark:text-amber-300 font-medium",
                            "Required before Fiat Sent"
                        }
                    }
                }
                span { class: "text-xs text-muted-foreground",
                    if *expanded.read() { "Hide" } else { "Show" }
                }
            }

            if *expanded.read() {
                if let Some(ref committed) = t.payer_declaration_hash {
                    div { class: "p-2.5 rounded-lg bg-muted/40 border border-border text-xs space-y-1",
                        p { class: "text-[11px] text-muted-foreground", "Committed Payer Hash (SHA-256):" }
                        code { class: "block font-mono text-[11px] break-all text-foreground", "{committed}" }
                    }
                }

                // SELLER VIEW: 4-tier PaymentHistory trust badge + refresh button + local plaintext verification
                if !is_buyer {
                    if t.payer_declaration_hash.is_none()
                        && matches!(t.status, TradeStatus::FiatSent | TradeStatus::Dispute)
                    {
                        div { class: "p-2.5 rounded-xl bg-amber-500/10 border border-amber-500/30 text-xs text-amber-700 dark:text-amber-300 flex items-start gap-2",
                            AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                            span {
                                "Buyer marked fiat sent without declaring a payer account hash. Carefully verify the bank sender's name matches the buyer before releasing."
                            }
                        }
                    }

                    if let Some(ref hist) = t.payer_history {
                        {
                            let tier = classify_payer_tier(hist);
                            let (tier_label, tier_cls) = match tier {
                                PayerTrustTier::Established => (
                                    "Established",
                                    "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300",
                                ),
                                PayerTrustTier::Limited => (
                                    "Limited",
                                    "bg-blue-500/15 text-blue-700 dark:text-blue-300",
                                ),
                                PayerTrustTier::New => (
                                    "New",
                                    "bg-amber-500/15 text-amber-700 dark:text-amber-300",
                                ),
                                PayerTrustTier::Unavailable => (
                                    "Unavailable",
                                    "bg-muted text-muted-foreground",
                                ),
                            };
                            rsx! {
                                div { class: "p-3 rounded-lg border border-border bg-muted/20 text-xs space-y-1.5",
                                    div { class: "flex items-center justify-between gap-2",
                                        p { class: "font-semibold text-foreground",
                                            match hist.buyer_mode {
                                                BuyerMode::Reputation => "Fiat Account History (Reputation Mode)",
                                                BuyerMode::FullPrivacy | BuyerMode::Unknown => "History unavailable (Full Privacy buyer)",
                                            }
                                        }
                                        span { class: "px-2 py-0.5 rounded text-[10px] font-semibold {tier_cls}",
                                            "{tier_label}"
                                        }
                                    }
                                    match hist.buyer_mode {
                                        BuyerMode::Reputation => rsx! {
                                            div { class: "grid grid-cols-3 gap-2 pt-1",
                                                div { class: "p-2 rounded bg-background border border-border text-center",
                                                    p { class: "text-base font-bold tabular-nums", "{hist.successful_trades}" }
                                                    p { class: "text-[10px] text-muted-foreground", "Successful trades" }
                                                }
                                                div { class: "p-2 rounded bg-background border border-border text-center",
                                                    p { class: "text-base font-bold tabular-nums", "{hist.distinct_counterparties}" }
                                                    p { class: "text-[10px] text-muted-foreground", "Distinct sellers" }
                                                }
                                                div { class: "p-2 rounded bg-background border border-border text-center",
                                                    p { class: "text-base font-bold tabular-nums", "{hist.experienced_counterparties}" }
                                                    p { class: "text-[10px] text-muted-foreground", "Experienced" }
                                                }
                                            }
                                        },
                                        BuyerMode::FullPrivacy | BuyerMode::Unknown => rsx! {
                                            p { class: "text-muted-foreground",
                                                "This buyer trades in Full Privacy Mode — cross-trade history is unavailable (not a new-account penalty). Verify their order-bound hash below."
                                            }
                                        },
                                    }
                                }
                            }
                        }
                    }

                    if matches!(t.status, TradeStatus::Active | TradeStatus::FiatSent | TradeStatus::Dispute) {
                        div { class: "flex items-center justify-between gap-2",
                            button {
                                r#type: "button",
                                class: "px-2.5 py-1 border border-border rounded text-[11px] text-muted-foreground hover:text-foreground hover:bg-accent disabled:opacity-50 transition",
                                disabled: *querying_history.read(),
                                onclick: move |_| {
                                    let oid = order_id_for_query.clone();
                                    querying_history.set(true);
                                    err_msg.set(None);
                                    spawn(async move {
                                        if let Err(e) = crate::stores::mostro::trade_actions::query_payment_history_for_trade(&oid).await {
                                            err_msg.set(Some(e));
                                        }
                                        querying_history.set(false);
                                    });
                                },
                                if *querying_history.read() { "Querying…" } else { "Refresh Payer History" }
                            }
                        }
                    }

                    if t.payer_declaration_hash.is_some() {
                        div { class: "space-y-2 pt-1",
                            p { class: "text-xs font-medium", "Verify Buyer's Fiat Sender Details" }
                            p { class: "text-[11px] text-muted-foreground",
                                "Paste the canonical line the buyer shared in E2E chat (e.g. EU|SEPA|DE89...|ALICE SMITH) to verify it matches the committed hash before releasing."
                            }
                            input {
                                class: "w-full px-2.5 py-1.5 bg-background border border-border rounded text-xs font-mono",
                                placeholder: "Paste canonical string (e.g. EU|SEPA|IBAN|HOLDER NAME)...",
                                value: "{raw_verify}",
                                oninput: move |e| raw_verify.set(e.value()),
                            }
                            if let Some(matched) = verify_result {
                                if matched {
                                    div { class: "p-2.5 rounded-xl bg-emerald-500/15 border border-emerald-500/30 text-xs text-emerald-700 dark:text-emerald-300 font-medium inline-flex items-center gap-1.5 w-full",
                                        CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                        span { "Matches committed payer hash" }
                                    }
                                } else {
                                    div { class: "p-2.5 rounded-xl bg-destructive/15 border border-destructive/30 text-xs text-destructive font-medium inline-flex items-center gap-1.5 w-full",
                                        AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                        span { "Hash mismatch — check sender identity for potential triangulation risk!" }
                                    }
                                }
                            }
                        }
                    }
                }

                // BUYER VIEW: Declare payer account commitment & share in E2E chat
                if can_buyer_declare || (can_buyer_share && t.payer_declaration_hash.is_some()) {
                    div { class: "space-y-2.5",
                        p { class: "text-[11px] text-muted-foreground",
                            if t.privacy_mode {
                                "Full Privacy Mode: Mostro receives only an order-bound SHA-256 hash (unlinkable across trades). Plaintext never goes to Mostro."
                            } else {
                                "Reputation Mode: Mostro receives only a domain-separated SHA-256 hash to build verified fiat-account history. Plaintext never goes to Mostro."
                            }
                        }
                        div { class: "grid grid-cols-2 gap-2",
                            input {
                                class: "px-2.5 py-1.5 bg-background border border-border rounded text-xs",
                                placeholder: "Country (e.g. EU, AR, US)",
                                value: "{country}",
                                oninput: move |e| country.set(e.value()),
                                disabled: *declaring.read(),
                            }
                            input {
                                class: "px-2.5 py-1.5 bg-background border border-border rounded text-xs",
                                placeholder: "Method (e.g. SEPA, PIX, Zelle)",
                                value: "{method}",
                                oninput: move |e| method.set(e.value()),
                                disabled: *declaring.read(),
                            }
                        }
                        input {
                            class: "w-full px-2.5 py-1.5 bg-background border border-border rounded text-xs font-mono",
                            placeholder: "Account ID (IBAN, CVU, PIX key, email, phone)",
                            value: "{account_id}",
                            oninput: move |e| account_id.set(e.value()),
                            disabled: *declaring.read(),
                        }
                        input {
                            class: "w-full px-2.5 py-1.5 bg-background border border-border rounded text-xs",
                            placeholder: "Account holder full name",
                            value: "{holder_name}",
                            oninput: move |e| holder_name.set(e.value()),
                            disabled: *declaring.read(),
                        }
                        if let Some(ref h) = hash_preview {
                            p { class: "text-[10px] font-mono text-muted-foreground truncate",
                                "Hash preview: {h}"
                            }
                        }
                        if let Some(ref err) = *err_msg.read() {
                            p { class: "text-xs text-red-500", "{err}" }
                        }
                        div { class: "flex flex-wrap gap-2",
                            if can_buyer_declare {
                                button {
                                    class: "flex-1 px-3 py-2 bg-primary text-primary-foreground rounded-lg text-xs font-semibold disabled:opacity-50",
                                    disabled: *declaring.read() || canonical_preview.is_err(),
                                    onclick: {
                                        let canon_res = canonical_preview.clone();
                                        let oid = order_id_for_declare.clone();
                                        move |_| {
                                            let Ok(canon) = canon_res.clone() else { return };
                                            let oid = oid.clone();
                                            declaring.set(true);
                                            err_msg.set(None);
                                            spawn(async move {
                                                match crate::stores::mostro::trade_actions::declare_payer_for_trade(&oid, &canon).await {
                                                    Ok(_) => {
                                                        let toast = consume_toast();
                                                        toast.info(
                                                            "Payer commitment confirmed".to_string(),
                                                            ToastOptions::new()
                                                                .description("Only the SHA-256 hash was sent to Mostro.".to_string())
                                                                .duration(Duration::from_secs(4)),
                                                        );
                                                    }
                                                    Err(e) => err_msg.set(Some(e)),
                                                }
                                                declaring.set(false);
                                            });
                                        }
                                    },
                                    if *declaring.read() { "Declaring…" } else { "Declare Payer Hash" }
                                }
                            }
                            if let (Some(on_share), Ok(canon)) = (props.on_share_in_chat, canonical_preview.clone()) {
                                if t.counterparty_pubkey.is_some() {
                                    button {
                                        r#type: "button",
                                        class: "px-3 py-2 border border-border rounded-lg text-xs hover:bg-accent transition",
                                        onclick: move |_| {
                                            // Send the exact canonical string cleanly so copying and pasting
                                            // into the Seller's verification box matches the hash 100%.
                                            on_share.call(canon.clone());
                                        },
                                        "Share in E2E Chat"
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
