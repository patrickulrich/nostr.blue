use crate::components::icons::{CheckCircleIcon, StarFilledIcon, StarIcon};
use crate::components::mostro::receive_invoice_picker::ReceiveInvoicePicker;
use crate::components::ConfirmModal;
use crate::stores::mostro::i18n;
use crate::stores::mostro::trade_store::{CancelInitiator, Trade, TradeStatus};
use dioxus::prelude::*;

#[derive(Clone, Debug, PartialEq)]
pub enum TradeAction {
    AddInvoice(String),
    AddBondInvoice(String),
    FiatSent,
    Release,
    Cancel,
    AcceptCancel,
    Dispute,
    Rate(u8),
    Discard,
}

#[derive(Props, Clone, PartialEq)]
pub struct TradeActionPanelProps {
    pub trade: Trade,
    pub on_action: EventHandler<TradeAction>,
    #[props(default)]
    pub countdown_tick: u64,
    #[props(default)]
    pub busy: bool,
    /// Optional live Scruple (`XSL`) on-chain release warning surfaced inside
    /// Seller's Release confirmation modal (unverified / 0-conf / underpaid / DSProof).
    #[props(default)]
    pub scruple_release_warning: Option<String>,
}

/// Isolated 1-second leaf component for `PaymentFailed` retry countdown so
/// ticking never re-renders the entire trade workspace.
#[component]
fn PaymentRetryCountdown(updated_at: i64, interval: u32) -> Element {
    let mut now_secs = use_signal(|| crate::platform::timestamp::now_secs() as i64);
    use_future(move || async move {
        loop {
            crate::platform::timer::sleep(std::time::Duration::from_secs(1)).await;
            now_secs.set(crate::platform::timestamp::now_secs() as i64);
        }
    });
    if interval == 0 {
        return rsx! {};
    }
    let elapsed = (*now_secs.read() - updated_at).max(0);
    let rem = interval as i64 - (elapsed % interval as i64);
    let display = if rem == interval as i64 && elapsed > 0 {
        "Retrying now…".to_string()
    } else {
        format!("Next automatic retry in {rem}s")
    };
    rsx! {
        p { class: "text-xs text-amber-600 dark:text-amber-400 font-medium tabular-nums",
            "{display}"
        }
    }
}

/// Isolated 1-second leaf component for slashed-bond payout claim deadline.
#[component]
fn BondClaimDeadline(deadline: i64) -> Element {
    let mut now_secs = use_signal(|| crate::platform::timestamp::now_secs() as i64);
    use_future(move || async move {
        loop {
            crate::platform::timer::sleep(std::time::Duration::from_secs(30)).await;
            now_secs.set(crate::platform::timestamp::now_secs() as i64);
        }
    });
    let remaining = (deadline - *now_secs.read()).max(0);
    if remaining > 0 {
        rsx! {
            p { class: "text-xs text-amber-600 dark:text-amber-400 tabular-nums",
                "Claim deadline: {format_deadline_countdown(remaining)}"
            }
        }
    } else {
        rsx! {
            p { class: "text-xs text-red-500 font-medium",
                "Claim window has expired"
            }
        }
    }
}

#[component]
pub fn TradeActionPanel(props: TradeActionPanelProps) -> Element {
    let t = &props.trade;
    let mut invoice_input = use_signal(String::new);
    let mut rating = use_signal(|| 0u8);
    let mut dispute_confirm_open = use_signal(|| false);
    let mut cancel_confirm_open = use_signal(|| false);
    let mut accept_cancel_confirm_open = use_signal(|| false);
    let mut fiat_sent_confirm_open = use_signal(|| false);
    let mut release_confirm_open = use_signal(|| false);
    {
        let oid = t.order_id.clone();
        let mut last_order_id = use_signal(|| t.order_id.clone());
        use_effect(use_reactive!(|oid| {
            if *last_order_id.peek() != oid {
                last_order_id.set(oid);
                invoice_input.set(String::new());
                rating.set(0);
                dispute_confirm_open.set(false);
                cancel_confirm_open.set(false);
                accept_cancel_confirm_open.set(false);
                fiat_sent_confirm_open.set(false);
                release_confirm_open.set(false);
            }
        }));
    }

    let show_invoice_input = (matches!(t.status, TradeStatus::WaitingBuyerInvoice)
        || matches!(t.status, TradeStatus::PaymentFailed)
        || matches!(t.status, TradeStatus::Settled))
        && t.is_buyer();
    let show_payment_failed_info = matches!(t.status, TradeStatus::PaymentFailed)
        && (t.payment_failed_attempts.is_some() || t.payment_failed_reason.is_some());
    let bond_claim_expired = t
        .bond_payout_deadline
        .is_some_and(|dl| crate::platform::timestamp::now_secs() as i64 >= dl);
    let show_bond_payout = t.needs_bond_payout && !t.bond_payout_accepted;
    let show_fiat_sent = matches!(t.status, TradeStatus::Active) && t.is_buyer();
    let show_release = (matches!(t.status, TradeStatus::FiatSent)
        || (matches!(t.status, TradeStatus::CancelPending) && t.fiat_was_sent)
        || matches!(t.status, TradeStatus::Dispute))
        && t.is_seller();

    // Per `mostro/src/app/dispute.rs:90`, ONLY `Active` and `FiatSent` (plus active
    // `CancelPending`) can open a dispute — never `CooperativelyCanceled`.
    let show_dispute = matches!(
        t.status,
        TradeStatus::Active | TradeStatus::FiatSent | TradeStatus::CancelPending
    );

    // Cancel is NOT offered on `Settled` (hold invoice already settled; daemon
    // rejects with `CantDo(NotAllowedByStatus)`).
    let show_cancel = matches!(
        t.status,
        TradeStatus::Pending
            | TradeStatus::WaitingBond
            | TradeStatus::WaitingTakerBond
            | TradeStatus::WaitingMakerBond
            | TradeStatus::WaitingBuyerInvoice
            | TradeStatus::WaitingSellerToPay
            | TradeStatus::Active
            | TradeStatus::FiatSent
            | TradeStatus::Dispute
    );

    let user_initiated_cancel = matches!(t.status, TradeStatus::CancelPending)
        && t.cancel_initiator == Some(CancelInitiator::User);
    let show_accept_cancel =
        matches!(t.status, TradeStatus::CancelPending) && !user_initiated_cancel;
    let show_fiat_sent_during_cancel = matches!(t.status, TradeStatus::CancelPending)
        && !t.fiat_was_sent
        && t.is_buyer();

    // Sellers may rate during `Settled` as well as `Success` (matching
    // `mostro/src/app/rate_user.rs:92-93`).
    let can_rate_status =
        matches!(t.status, TradeStatus::Success) || (matches!(t.status, TradeStatus::Settled) && t.is_seller());
    let show_rating = can_rate_status && !t.rated;
    let show_rated_receipt = can_rate_status && t.rated;

    let any_action_visible = show_invoice_input
        || show_payment_failed_info
        || show_bond_payout
        || show_fiat_sent
        || show_fiat_sent_during_cancel
        || show_release
        || show_accept_cancel
        || user_initiated_cancel
        || show_rating
        || show_rated_receipt
        || show_dispute
        || show_cancel;

    if !any_action_visible {
        return rsx! {};
    }

    let node_cfg = crate::stores::mostro::node_config::try_get();
    let node_fee = node_cfg.as_ref().and_then(|n| n.fee);
    let book_sats = t.sats_amount.unwrap_or(0).max(0) as u64;
    let sats_for_gen = crate::stores::mostro::flow::expected_buyer_net_sats(book_sats, node_fee);
    let bond_payout_sats = t.bond_payout_amount_sats.unwrap_or(0).max(0) as u64;

    rsx! {
        div { class: "p-4 sm:p-5 bg-card border border-border rounded-2xl space-y-3.5",
            h3 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                {i18n::tr("mostro.actions")}
            }

            if show_payment_failed_info {
                {
                    let attempts = t.payment_failed_attempts.unwrap_or(0);
                    let interval = t.payment_failed_retries_interval.unwrap_or(0);
                    let reason_guidance = t
                        .payment_failed_reason
                        .as_deref()
                        .and_then(crate::stores::mostro::client::payment_failed_code_guidance);
                    rsx! {
                        div { class: "p-3 bg-amber-500/10 border border-amber-500/30 rounded-lg space-y-1",
                            p { class: "text-xs font-semibold text-amber-600 dark:text-amber-400",
                                "Payout Failed"
                            }
                            if let Some(guidance) = reason_guidance {
                                p { class: "text-xs text-foreground", "{guidance}" }
                            }
                            if attempts > 0 {
                                p { class: "text-xs text-muted-foreground tabular-nums",
                                    "Daemon retry budget: up to {attempts} attempt(s), every {interval}s. Submit a new invoice below to retry immediately."
                                }
                            }
                            if interval > 0 {
                                PaymentRetryCountdown {
                                    updated_at: t.updated_at,
                                    interval,
                                }
                            }
                        }
                    }
                }
            }

            if show_invoice_input {
                div { class: "space-y-3",
                    ReceiveInvoicePicker {
                        value: invoice_input,
                        expected_sats: (sats_for_gen > 0).then_some(sats_for_gen),
                        is_fixed_sats: sats_for_gen > 0,
                        label: i18n::tr("mostro.payout_invoice").to_string(),
                        disabled: props.busy,
                    }
                    button {
                        r#type: "button",
                        class: "w-full px-4 py-2.5 bg-primary text-primary-foreground hover:bg-primary/90 rounded-xl text-sm font-semibold transition cursor-pointer disabled:opacity-50",
                        disabled: props.busy || invoice_input.read().trim().is_empty(),
                        onclick: {
                            let val = invoice_input.read().clone();
                            move |_| {
                                let v = val.trim().to_string();
                                if !v.is_empty() {
                                    (props.on_action)(TradeAction::AddInvoice(v));
                                }
                            }
                        },
                        {i18n::tr("mostro.submit_invoice")}
                    }
                }
            }

            if show_bond_payout {
                div { class: "p-4 bg-amber-500/10 border border-amber-500/30 rounded-xl space-y-3",
                    div { class: "flex items-center justify-between gap-2",
                        p { class: "text-xs font-semibold text-amber-700 dark:text-amber-300",
                            "Claim Slashed Bond"
                        }
                        if bond_payout_sats > 0 {
                            span { class: "text-xs font-mono font-semibold text-amber-700 dark:text-amber-300 tabular-nums",
                                "{bond_payout_sats} sats"
                            }
                        }
                    }
                    p { class: "text-xs text-muted-foreground",
                        "Counterparty's bond was slashed. Submit a Lightning invoice or address to claim your share."
                    }
                    if let Some(deadline) = t.bond_payout_deadline {
                        BondClaimDeadline { deadline }
                    }
                    ReceiveInvoicePicker {
                        value: invoice_input,
                        expected_sats: (bond_payout_sats > 0).then_some(bond_payout_sats),
                        is_fixed_sats: bond_payout_sats > 0,
                        label: "Bond Payout Invoice or Lightning Address".to_string(),
                        disabled: props.busy || bond_claim_expired,
                    }
                    button {
                        r#type: "button",
                        class: "w-full px-4 py-2.5 bg-amber-600 hover:bg-amber-700 text-white rounded-xl text-sm font-semibold transition cursor-pointer disabled:opacity-50",
                        disabled: props.busy || bond_claim_expired || invoice_input.read().trim().is_empty(),
                        onclick: {
                            let val = invoice_input.read().clone();
                            move |_| {
                                let v = val.trim().to_string();
                                if !v.is_empty() && !bond_claim_expired {
                                    (props.on_action)(TradeAction::AddBondInvoice(v));
                                }
                            }
                        },
                        if bond_claim_expired { "Claim Window Expired" } else { "Submit Payout Invoice" }
                    }
                }
            }

            if show_fiat_sent || show_fiat_sent_during_cancel {
                if show_fiat_sent_during_cancel {
                    div { class: "p-3 bg-amber-500/10 border border-amber-500/30 rounded-lg",
                        p { class: "text-xs text-amber-600 dark:text-amber-400",
                            "Counterparty wants to cancel, but fiat hasn't been sent yet. You can still complete this trade."
                        }
                    }
                }
                button {
                    class: "w-full px-4 py-2.5 bg-blue-600 hover:bg-blue-700 text-white rounded-lg text-sm font-semibold disabled:opacity-50 transition",
                    disabled: props.busy,
                    onclick: move |_| fiat_sent_confirm_open.set(true),
                    "I Sent Fiat"
                }
            }

            if show_release {
                button {
                    class: "w-full px-4 py-2.5 bg-emerald-600 hover:bg-emerald-700 text-white rounded-lg text-sm font-semibold disabled:opacity-50 transition",
                    disabled: props.busy,
                    onclick: move |_| release_confirm_open.set(true),
                    {i18n::tr("mostro.release_sats")}
                }
            }

            if user_initiated_cancel {
                div { class: "p-3 bg-muted/60 border border-border rounded-lg",
                    p { class: "text-xs text-muted-foreground",
                        "Cancel requested — waiting for counterparty to accept cooperative cancellation."
                    }
                }
            }

            if show_accept_cancel {
                div { class: "space-y-2",
                    if t.fiat_was_sent {
                        div { class: "p-3 bg-red-500/10 border border-red-500/30 rounded-lg",
                            p { class: "text-xs text-red-500",
                                "Warning: Fiat was already sent. Accepting cancel will NOT reverse the fiat transfer."
                            }
                        }
                    } else {
                        div { class: "p-3 bg-amber-500/10 border border-amber-500/30 rounded-lg",
                            p { class: "text-xs text-amber-600 dark:text-amber-400",
                                "Counterparty wants to cooperatively cancel the trade."
                            }
                        }
                    }
                    button {
                        class: "w-full px-4 py-2 bg-amber-600 hover:bg-amber-700 text-white rounded-lg text-sm font-medium disabled:opacity-50",
                        disabled: props.busy,
                        onclick: move |_| accept_cancel_confirm_open.set(true),
                        "Accept Cancel"
                    }
                }
            }

            if show_rating {
                div { class: "space-y-2.5 pt-1",
                    p { class: "text-xs font-medium text-muted-foreground", "Rate your counterparty" }
                    div { class: "flex gap-1.5",
                        for star in 1..=5u8 {
                            {
                                let filled = *rating.read() >= star;
                                rsx! {
                                    button {
                                        key: "{star}",
                                        r#type: "button",
                                        class: "p-1 rounded-lg hover:bg-accent transition cursor-pointer",
                                        "aria-label": "Rate {star} out of 5",
                                        onclick: move |_| rating.set(star),
                                        if filled {
                                            StarFilledIcon { class: "w-6 h-6 text-amber-400".to_string() }
                                        } else {
                                            StarIcon { class: "w-6 h-6 text-muted-foreground hover:text-amber-300".to_string() }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if *rating.read() > 0 {
                        button {
                            r#type: "button",
                            class: "w-full px-4 py-2.5 bg-amber-500 hover:bg-amber-600 text-white rounded-xl text-sm font-semibold transition cursor-pointer disabled:opacity-50",
                            disabled: props.busy,
                            onclick: move |_| {
                                let r = *rating.read();
                                (props.on_action)(TradeAction::Rate(r));
                            },
                            "Submit {rating()} / 5 Rating"
                        }
                    }
                }
            }

            if show_rated_receipt {
                div { class: "p-3 rounded-xl bg-emerald-500/10 border border-emerald-500/30 text-xs text-emerald-700 dark:text-emerald-300 font-medium inline-flex items-center gap-1.5 w-full",
                    CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                    span { "Counterparty rated" }
                }
            }

            // Secondary escape hatches (Dispute / Cancel)
            if show_dispute || (show_cancel && !show_accept_cancel && !user_initiated_cancel) {
                div { class: "pt-2 border-t border-border/60 flex gap-2",
                    if show_dispute {
                        button {
                            class: "flex-1 px-3 py-2 border border-red-500/40 text-red-600 dark:text-red-400 rounded-lg text-xs font-medium hover:bg-red-500/10 disabled:opacity-50 transition",
                            disabled: props.busy,
                            onclick: move |_| dispute_confirm_open.set(true),
                            "Open Dispute"
                        }
                    }
                    if show_cancel && !show_accept_cancel && !user_initiated_cancel {
                        button {
                            class: "flex-1 px-3 py-2 border border-border rounded-lg text-xs text-muted-foreground hover:text-foreground hover:bg-accent disabled:opacity-50 transition",
                            disabled: props.busy,
                            onclick: move |_| cancel_confirm_open.set(true),
                            "Cancel Trade"
                        }
                    }
                }
            }
        }

        if *fiat_sent_confirm_open.read() {
            ConfirmModal {
                title: "Confirm Fiat Sent".to_string(),
                message: "Only confirm after you have actually sent the fiat payment to your counterparty. \
                    False confirmations can trigger a dispute and slash your anti-abuse bond."
                    .to_string(),
                confirm_text: Some("Yes, I Sent Fiat".to_string()),
                cancel_text: Some("Not Yet".to_string()),
                on_confirm: move |_| {
                    fiat_sent_confirm_open.set(false);
                    (props.on_action)(TradeAction::FiatSent);
                },
                on_cancel: move |_| fiat_sent_confirm_open.set(false),
            }
        }

        if *dispute_confirm_open.read() {
            ConfirmModal {
                title: "Open Dispute".to_string(),
                message: "Are you sure you want to open a dispute? A Mostro solver will be assigned to review evidence and resolve the trade.".to_string(),
                confirm_text: Some("Open Dispute".to_string()),
                cancel_text: Some("Cancel".to_string()),
                on_confirm: move |_| {
                    dispute_confirm_open.set(false);
                    (props.on_action)(TradeAction::Dispute);
                },
                on_cancel: move |_| dispute_confirm_open.set(false),
            }
        }

        if *accept_cancel_confirm_open.read() {
            ConfirmModal {
                title: if t.fiat_was_sent {
                    "WARNING: Accept Cancel After Fiat Sent?".to_string()
                } else {
                    "Accept Cooperative Cancel".to_string()
                },
                message: if t.fiat_was_sent {
                    "DANGER: Fiat has already been marked as sent! Accepting cancellation returns the BTC escrow to the seller and CANNOT reverse your fiat transfer. Only proceed if you received a full fiat refund or never actually sent fiat."
                        .to_string()
                } else {
                    "Both parties will agree to cancel this trade and release any escrowed funds back to the seller. This cannot be undone."
                        .to_string()
                },
                confirm_text: Some(if t.fiat_was_sent {
                    "I Understand — Accept Cancel".to_string()
                } else {
                    "Accept Cancel".to_string()
                }),
                cancel_text: Some("Keep Trade Open".to_string()),
                on_confirm: move |_| {
                    accept_cancel_confirm_open.set(false);
                    (props.on_action)(TradeAction::AcceptCancel);
                },
                on_cancel: move |_| accept_cancel_confirm_open.set(false),
            }
        }

        if *cancel_confirm_open.read() {
            ConfirmModal {
                title: i18n::tr("mostro.confirm_cancel_title"),
                message: "Are you sure you want to cancel this trade? The counterparty will be notified.".to_string(),
                confirm_text: Some("Yes, Cancel".to_string()),
                cancel_text: Some("Keep Trade".to_string()),
                on_confirm: move |_| {
                    cancel_confirm_open.set(false);
                    (props.on_action)(TradeAction::Cancel);
                },
                on_cancel: move |_| cancel_confirm_open.set(false),
            }
        }

        if *release_confirm_open.read() {
            {
                let base_msg = if nostrblue_mostro::scruple::is_scruple_currency(&t.fiat_code) {
                    "Releasing settles the BTC escrow and pays out the buyer. This action is irreversible — only release after verifying the Scruple (XSL) on-chain payment."
                } else {
                    "Releasing settles the Lightning escrow and pays out the buyer. This action is irreversible — only release after you have confirmed receipt of the fiat payment."
                };
                let full_msg = match &props.scruple_release_warning {
                    Some(warn) => format!("{warn}\n\n{base_msg}"),
                    None => base_msg.to_string(),
                };
                let is_danger = props
                    .scruple_release_warning
                    .as_deref()
                    .is_some_and(|w| w.contains("DOUBLE-SPEND"));
                rsx! {
                    ConfirmModal {
                        title: if is_danger {
                            "DANGER: Double-Spend Flagged on XSL Payment!".to_string()
                        } else {
                            i18n::tr("mostro.confirm_release_title")
                        },
                        message: full_msg,
                        confirm_text: Some(if props.scruple_release_warning.is_some() {
                            "Release Anyway".to_string()
                        } else {
                            "Release".to_string()
                        }),
                        cancel_text: Some("Don't Release".to_string()),
                        destructive: props.scruple_release_warning.is_some(),
                        on_confirm: move |_| {
                            release_confirm_open.set(false);
                            (props.on_action)(TradeAction::Release);
                        },
                        on_cancel: move |_| release_confirm_open.set(false),
                    }
                }
            }
        }
    }
}

fn format_deadline_countdown(secs: i64) -> String {
    if secs <= 0 {
        return "expired".to_string();
    }
    let days = secs / 86400;
    let hours = (secs % 86400) / 3600;
    if days > 0 {
        format!("{days}d {hours}h")
    } else {
        let minutes = (secs % 3600) / 60;
        format!("{hours}h {minutes}m")
    }
}
