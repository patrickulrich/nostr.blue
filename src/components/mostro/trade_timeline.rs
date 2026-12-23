use crate::stores::mostro::trade_store::{Trade, TradeStatus};
use dioxus::prelude::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StepState {
    Done,
    Active,
    Pending,
}

struct Step {
    label: String,
    state: StepState,
}

/// Map ANY `TradeStatus` (including bond, dispute, cancel-pending, and
/// payment-failed states) to the furthest normal-track step index reached so
/// off-track states never erroneously reset the progress bar back to step 0.
fn progress_index(trade: &Trade) -> usize {
    match trade.status {
        TradeStatus::Pending => 0,
        TradeStatus::WaitingBond
        | TradeStatus::WaitingMakerBond
        | TradeStatus::WaitingTakerBond => 1,
        TradeStatus::WaitingBuyerInvoice => 2,
        TradeStatus::WaitingSellerToPay => 3,
        TradeStatus::Active => 4,
        TradeStatus::FiatSent => 5,
        TradeStatus::Settled | TradeStatus::PaymentFailed => 6,
        TradeStatus::Success => 7,
        TradeStatus::Dispute | TradeStatus::CancelPending => {
            if trade.fiat_was_sent {
                5
            } else if trade.counterparty_pubkey.is_some() {
                4
            } else {
                0
            }
        }
        TradeStatus::Canceled
        | TradeStatus::CooperativelyCanceled
        | TradeStatus::CanceledByAdmin
        | TradeStatus::Expired => {
            if trade.fiat_was_sent {
                5
            } else if trade.counterparty_pubkey.is_some() {
                4
            } else {
                0
            }
        }
    }
}

fn build_steps(trade: &Trade, is_cashu: bool) -> Vec<Step> {
    let show_bond_step = matches!(
        trade.status,
        TradeStatus::WaitingBond
            | TradeStatus::WaitingMakerBond
            | TradeStatus::WaitingTakerBond
    ) || trade.is_bond_invoice == Some(true);
    let is_xsl = nostrblue_mostro::scruple::is_scruple_currency(&trade.fiat_code);

    let mut all: Vec<(&str, usize)> = vec![("Order Created", 0)];
    if show_bond_step {
        all.push(("Anti-Abuse Bond", 1));
    }
    if trade.is_buyer() {
        if !is_cashu {
            all.push(("Submit Invoice", 2));
        }
        all.push((if is_cashu { "Seller Cashu Escrow" } else { "Seller Escrow" }, 3));
        all.push((if is_xsl { "Send XSL On-Chain" } else { "Send Fiat" }, 4));
        all.push((if is_xsl { "XSL Sent" } else { "Fiat Sent" }, 5));
        all.push((if is_cashu { "Sweep Cashu Ecash" } else { "Settling Payout" }, 6));
        all.push(("Completed", 7));
    } else {
        if !is_cashu {
            all.push(("Buyer Invoice", 2));
        }
        all.push((if is_cashu { "Lock 2-of-3 Cashu" } else { "Pay Escrow" }, 3));
        all.push((if is_xsl { "Await XSL On-Chain" } else { "Await Fiat" }, 4));
        all.push((if is_xsl { "XSL Verified" } else { "Fiat Received" }, 5));
        all.push((if is_cashu { "Sign Cashu Release" } else { "Release Sats" }, 6));
        all.push(("Completed", 7));
    }

    let current_idx = progress_index(trade);
    let paused_or_ended = is_off_track(trade.status);

    all.into_iter()
        .map(|(label, step_idx)| {
            let state = if trade.status == TradeStatus::Success || current_idx > step_idx {
                StepState::Done
            } else if current_idx == step_idx {
                if paused_or_ended && step_idx < 7 {
                    StepState::Done
                } else {
                    StepState::Active
                }
            } else {
                StepState::Pending
            };
            Step {
                label: label.to_string(),
                state,
            }
        })
        .collect()
}

fn is_off_track(status: TradeStatus) -> bool {
    matches!(
        status,
        TradeStatus::Canceled
            | TradeStatus::CooperativelyCanceled
            | TradeStatus::CanceledByAdmin
            | TradeStatus::Expired
            | TradeStatus::CancelPending
            | TradeStatus::Dispute
    )
}

fn is_truly_terminal(status: TradeStatus) -> bool {
    matches!(
        status,
        TradeStatus::Canceled
            | TradeStatus::CooperativelyCanceled
            | TradeStatus::CanceledByAdmin
            | TradeStatus::Expired
    )
}

#[component]
pub fn TradeTimeline(trade: Trade) -> Element {
    let node_cfg = crate::stores::mostro::MOSTRO_NODE_CONFIG.read().clone();
    let is_cashu = crate::stores::mostro::cashu_escrow::is_cashu_trade(&trade, node_cfg.as_ref());
    let steps = build_steps(&trade, is_cashu);
    let off_track = is_off_track(trade.status);

    rsx! {
        div { class: "p-4 sm:p-5 bg-card border border-border rounded-2xl space-y-3",
            h3 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                "Progress"
            }
            div { class: "space-y-0",
                for (i, step) in steps.iter().enumerate() {
                    {render_step(step, i, steps.len(), off_track)}
                }
                if off_track {
                    {render_off_track_badge(&trade.status)}
                }
            }
            // Dedicated high-contrast alert banner for abnormal / paused states
            match trade.status {
                TradeStatus::PaymentFailed => {
                    let guidance = trade
                        .payment_failed_reason
                        .as_deref()
                        .and_then(crate::stores::mostro::client::payment_failed_code_guidance)
                        .unwrap_or("Submit a fresh invoice or wait for the daemon's automatic retry.");
                    rsx! {
                        div { class: "p-3 rounded-lg border border-amber-500/40 bg-amber-500/10 text-xs text-amber-700 dark:text-amber-300",
                            p { class: "font-semibold mb-0.5", "Payout Failed — Action Needed" }
                            p { "{guidance}" }
                        }
                    }
                }
                TradeStatus::Dispute => rsx! {
                    div { class: "p-3 rounded-lg border border-red-500/40 bg-red-500/10 text-xs text-red-700 dark:text-red-300",
                        p { class: "font-semibold mb-0.5", "Dispute Active" }
                        p { "A Mostro solver will review evidence in Dispute Chat and resolve escrow." }
                    }
                },
                TradeStatus::CancelPending => rsx! {
                    div { class: "p-3 rounded-lg border border-amber-500/40 bg-amber-500/10 text-xs text-amber-700 dark:text-amber-300",
                        p { class: "font-semibold mb-0.5", "Mutual Cancel Requested" }
                        p {
                            if trade.fiat_was_sent {
                                "Fiat was already marked sent — only accept cancel if funds were returned."
                            } else {
                                "Waiting for both sides to confirm cooperative cancellation."
                            }
                        }
                    }
                },
                _ => rsx! {},
            }
        }
    }
}

fn render_step(step: &Step, index: usize, total: usize, has_off_track: bool) -> Element {
    let is_last = index == total - 1 && !has_off_track;
    let (dot_class, text_class) = match step.state {
        StepState::Done => (
            "w-2.5 h-2.5 rounded-full bg-emerald-500 shrink-0",
            "text-xs text-foreground",
        ),
        StepState::Active => (
            "w-2.5 h-2.5 rounded-full bg-primary ring-2 ring-primary/30 shrink-0",
            "text-xs text-foreground font-semibold",
        ),
        StepState::Pending => (
            "w-2.5 h-2.5 rounded-full bg-muted-foreground/30 shrink-0",
            "text-xs text-muted-foreground",
        ),
    };

    rsx! {
        div { class: "flex items-start gap-3",
            div { class: "flex flex-col items-center pt-0.5",
                div { class: "{dot_class}" }
                if !is_last {
                    div { class: "w-px h-5 bg-border" }
                }
            }
            span { class: "{text_class}", "{step.label}" }
        }
    }
}

fn render_off_track_badge(status: &TradeStatus) -> Element {
    let (label, color, dot_class) = if is_truly_terminal(*status) {
        match status {
            TradeStatus::Canceled => (
                "Canceled".to_string(),
                "text-muted-foreground",
                "w-2.5 h-2.5 rounded-full bg-red-500 shrink-0",
            ),
            TradeStatus::CooperativelyCanceled => (
                "Mutual Cancel".to_string(),
                "text-muted-foreground",
                "w-2.5 h-2.5 rounded-full bg-red-500 shrink-0",
            ),
            TradeStatus::CanceledByAdmin => (
                "Admin Canceled".to_string(),
                "text-red-500",
                "w-2.5 h-2.5 rounded-full bg-red-500 shrink-0",
            ),
            TradeStatus::Expired => (
                "Expired".to_string(),
                "text-red-500",
                "w-2.5 h-2.5 rounded-full bg-red-500 shrink-0",
            ),
            _ => (String::new(), "", ""),
        }
    } else {
        match status {
            TradeStatus::CancelPending => (
                "Cancel Pending".to_string(),
                "text-amber-600 dark:text-amber-400",
                "w-2.5 h-2.5 rounded-full bg-amber-500 shrink-0",
            ),
            TradeStatus::Dispute => (
                "In Dispute".to_string(),
                "text-red-600 dark:text-red-400",
                "w-2.5 h-2.5 rounded-full bg-amber-500 shrink-0",
            ),
            _ => (String::new(), "", ""),
        }
    };
    if label.is_empty() {
        return rsx! {};
    }
    rsx! {
        div { class: "flex items-start gap-3",
            div { class: "flex flex-col items-center pt-0.5",
                div { class: "{dot_class}" }
            }
            span { class: "text-xs font-semibold {color}", "{label}" }
        }
    }
}
