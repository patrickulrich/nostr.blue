use crate::components::icons::{CheckCircleIcon, StarFilledIcon, StarIcon};
use crate::components::mostro::receive_invoice_picker::ReceiveInvoicePicker;
use crate::components::mostro::use_mostro_back_dismiss;
use crate::components::ConfirmModal;
use crate::stores::mostro::i18n;
use crate::stores::mostro::trade_store::{CancelInitiator, Trade, TradeStatus};
use crate::utils::format::format_sats_with_separator;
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
    pub busy: bool,
    /// Optional live Scruple (`XSL`) on-chain release warning surfaced inside
    /// Seller's Release confirmation modal (unverified / 0-conf / underpaid / DSProof).
    #[props(default)]
    pub scruple_release_warning: Option<String>,
    /// Optional inline action error surfaced directly inside the action card.
    #[props(default)]
    pub action_error: Option<String>,
    /// Whether this trade's daemon requires a payer hash declaration before `FiatSent`.
    #[props(default = false)]
    pub requires_payer_declaration: bool,
}

/// True when the counterparty's prior cooperative-cancel request is still armed
/// on the daemon after the buyer marked fiat sent (`mostrod` keeps
/// `order.cancel_initiator_pubkey` intact across `FiatSent`). Sending `Cancel`
/// as the buyer in this state would immediately execute cooperative cancel step
/// 2 and refund the seller's hold invoice after fiat was sent.
pub(crate) fn is_buyer_cancel_blocked_after_fiat_sent(trade: &Trade) -> bool {
    trade.is_buyer()
        && trade.fiat_was_sent
        && trade.cancel_initiator == Some(CancelInitiator::Peer)
}

fn should_show_release(trade: &Trade, is_cashu_trade: bool, cashu_experimental: bool) -> bool {
    (matches!(trade.status, TradeStatus::FiatSent)
        || (matches!(trade.status, TradeStatus::CancelPending) && trade.fiat_was_sent)
        || matches!(trade.status, TradeStatus::Dispute))
        && trade.is_seller()
        && !(is_cashu_trade && cashu_experimental)
}

fn should_show_dispute(trade: &Trade, is_cashu_trade: bool) -> bool {
    matches!(
        trade.status,
        TradeStatus::Active | TradeStatus::FiatSent | TradeStatus::CancelPending
    ) || (is_cashu_trade && matches!(trade.status, TradeStatus::Settled))
}

fn rating_word(r: u8) -> &'static str {
    match r {
        1 => "Poor",
        2 => "Fair",
        3 => "Good",
        4 => "Great",
        5 => "Excellent",
        _ => "",
    }
}

/// Isolated 1-second leaf component for `PaymentFailed` retry countdown so
/// ticking never re-renders the entire trade workspace.
#[component]
fn PaymentRetryCountdown(updated_at: i64, interval: u32, max_attempts: u32) -> Element {
    let mut now_secs = use_signal(|| crate::platform::timestamp::now_secs() as i64);
    let end_secs = if max_attempts > 0 && interval > 0 {
        Some(updated_at.saturating_add((interval as i64).saturating_mul(max_attempts as i64)))
    } else {
        None
    };
    use_future(move || async move {
        if interval == 0 {
            return;
        }
        // Bounded to at most 1 hour of ticking if daemon doesn't report attempts.
        for _ in 0..3600u32 {
            if let Some(end) = end_secs
                && *now_secs.peek() >= end
            {
                break;
            }
            crate::platform::timer::sleep(std::time::Duration::from_secs(1)).await;
            let now = crate::platform::timestamp::now_secs() as i64;
            now_secs.set(now);
            if let Some(end) = end_secs
                && now >= end
            {
                break;
            }
        }
    });
    if interval == 0 {
        return rsx! {};
    }
    let now = *now_secs.read();
    if let Some(end) = end_secs
        && now >= end
    {
        return rsx! {
            p { class: "text-xs text-muted-foreground font-medium",
                "Automatic retry window finished — submit a fresh invoice below to trigger payout."
            }
        };
    }
    let elapsed = (now - updated_at).max(0);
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

/// Isolated countdown leaf for slashed-bond payout claim deadline; notifies parent
/// reactively if the claim window expires while the page is open.
#[component]
fn BondClaimDeadline(deadline: i64, on_expired: EventHandler<()>) -> Element {
    let mut now_secs = use_signal(|| crate::platform::timestamp::now_secs() as i64);
    use_future(move || async move {
        loop {
            if *now_secs.peek() >= deadline {
                on_expired.call(());
                break;
            }
            let remaining = (deadline - *now_secs.peek()).max(1);
            let wait_s = if remaining <= 60 { 1 } else { 30 };
            crate::platform::timer::sleep(std::time::Duration::from_secs(wait_s)).await;
            let now = crate::platform::timestamp::now_secs() as i64;
            now_secs.set(now);
            if now >= deadline {
                on_expired.call(());
                break;
            }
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
            p { class: "text-xs text-destructive font-medium",
                "Claim window has expired"
            }
        }
    }
}

#[component]
pub fn TradeActionPanel(props: TradeActionPanelProps) -> Element {
    let t = &props.trade;
    let mut payout_invoice_input = use_signal(String::new);
    let mut bond_invoice_input = use_signal(String::new);
    let mut rating = use_signal(|| 0u8);
    let mut bond_expired_live = use_signal(|| {
        t.bond_payout_deadline
            .is_some_and(|dl| crate::platform::timestamp::now_secs() as i64 >= dl)
    });
    let mut dispute_confirm_open = use_signal(|| false);
    let mut cancel_confirm_open = use_signal(|| false);
    let mut accept_cancel_confirm_open = use_signal(|| false);
    let mut fiat_sent_confirm_open = use_signal(|| false);
    let mut release_confirm_open = use_signal(|| false);
    let mut settled_replace_open = use_signal(|| false);

    // Register all confirmation dialogs with mobile hardware back navigation.
    let any_confirm_open = *dispute_confirm_open.read()
        || *cancel_confirm_open.read()
        || *accept_cancel_confirm_open.read()
        || *fiat_sent_confirm_open.read()
        || *release_confirm_open.read();
    use_mostro_back_dismiss(
        any_confirm_open,
        use_callback(move |()| {
            dispute_confirm_open.set(false);
            cancel_confirm_open.set(false);
            accept_cancel_confirm_open.set(false);
            fiat_sent_confirm_open.set(false);
            release_confirm_open.set(false);
        }),
    );

    {
        let oid = t.order_id.clone();
        let dl_expired = t
            .bond_payout_deadline
            .is_some_and(|dl| crate::platform::timestamp::now_secs() as i64 >= dl);
        let mut last_order_id = use_signal(|| t.order_id.clone());
        use_effect(use_reactive!(|(oid, dl_expired)| {
            if *last_order_id.peek() != oid {
                last_order_id.set(oid);
                payout_invoice_input.set(String::new());
                bond_invoice_input.set(String::new());
                rating.set(0);
                bond_expired_live.set(dl_expired);
                dispute_confirm_open.set(false);
                cancel_confirm_open.set(false);
                accept_cancel_confirm_open.set(false);
                fiat_sent_confirm_open.set(false);
                release_confirm_open.set(false);
                settled_replace_open.set(false);
            } else if dl_expired && !*bond_expired_live.peek() {
                bond_expired_live.set(true);
            }
        }));
    }

    let node_cfg = crate::stores::mostro::resolve_daemon_for_trade(t)
        .ok()
        .map(|r| r.config)
        .or_else(crate::stores::mostro::node_config::try_get);
    let is_cashu_trade = crate::stores::mostro::cashu_escrow::is_cashu_trade(t, node_cfg.as_ref());
    let cashu_experimental = node_cfg
        .as_ref()
        .is_some_and(crate::stores::mostro::node_config::MostroNodeConfig::is_cashu_experimental);
    let is_xsl = nostrblue_mostro::scruple::is_scruple_currency(&t.fiat_code);
    let show_settled_payout_banner =
        matches!(t.status, TradeStatus::Settled) && t.is_buyer() && !is_cashu_trade;
    let show_invoice_input = (matches!(t.status, TradeStatus::WaitingBuyerInvoice)
        || matches!(t.status, TradeStatus::PaymentFailed)
        || (show_settled_payout_banner && *settled_replace_open.read()))
        && t.is_buyer()
        && !is_cashu_trade;
    let show_payment_failed_info = matches!(t.status, TradeStatus::PaymentFailed)
        && (t.payment_failed_attempts.is_some() || t.payment_failed_reason.is_some());
    let bond_claim_expired = *bond_expired_live.read();
    let show_bond_payout = t.needs_bond_payout && !t.bond_payout_accepted;
    // Deduplicate: ScrupleSettlementPanel already renders "Share TXID in E2E Chat & Mark XSL Sent"
    // on Active XSL trades, so hide the bare "I Sent Fiat" button on Active XSL trades.
    let show_fiat_sent = matches!(t.status, TradeStatus::Active) && t.is_buyer() && !is_xsl;
    // Hide `Action::Release` on Cashu ONLY for experimental daemons (`mostrod < 0.21.0`).
    // Daemons `>= 0.21.0` require `Action::Release` alongside the P2P release signature
    // so the daemon's NUT-07 release watcher advances `SettledHoldInvoice -> Success`.
    let show_release = should_show_release(t, is_cashu_trade, cashu_experimental);

    // Per `mostro/src/app/dispute.rs:90`, `Active`, `FiatSent` (and `CancelPending`)
    // can open a dispute — never `CooperativelyCanceled`. On Cashu 2-of-3 escrow
    // trades (Track B/D), `Settled` also stays disputable if the seller releases
    // without delivering a valid P2P signature.
    let show_dispute = should_show_dispute(t, is_cashu_trade);

    let peer_cancel_armed_after_fiat_sent = is_buyer_cancel_blocked_after_fiat_sent(t)
        && matches!(t.status, TradeStatus::FiatSent | TradeStatus::Dispute);

    // Cancel is NOT offered on `Settled` (hold invoice already settled; daemon
    // rejects with `CantDo(NotAllowedByStatus)`) and is blocked for buyers when
    // a peer's prior cancel request remains armed after `FiatSent`.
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
    ) && !peer_cancel_armed_after_fiat_sent;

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

    let any_action_visible = show_settled_payout_banner
        || show_invoice_input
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
        || show_cancel
        || peer_cancel_armed_after_fiat_sent
        || props.action_error.is_some();

    if !any_action_visible {
        return rsx! {};
    }

    let node_fee = node_cfg.as_ref().and_then(|n| n.fee);
    let sats_for_gen = t.effective_buyer_payout_sats(node_fee).unwrap_or(0);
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
                        div { class: "p-3 bg-amber-500/10 border border-amber-500/30 rounded-xl space-y-1",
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
                                for _ in std::iter::once(()) {
                                    PaymentRetryCountdown {
                                        key: "{t.updated_at}-{interval}-{attempts}",
                                        updated_at: t.updated_at,
                                        interval,
                                        max_attempts: attempts,
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if show_settled_payout_banner {
                div { class: "p-3 bg-emerald-500/10 border border-emerald-500/30 rounded-xl space-y-2",
                    p { class: "text-xs font-semibold text-emerald-700 dark:text-emerald-300",
                        "Payout in progress…"
                    }
                    p { class: "text-xs text-muted-foreground",
                        "The seller's hold invoice has settled and Mostro is routing sats to your Lightning invoice. No action is required unless payout fails."
                    }
                    button {
                        r#type: "button",
                        class: "text-[11px] font-medium text-primary hover:underline cursor-pointer",
                        onclick: move |_| {
                            let next = !*settled_replace_open.peek();
                            settled_replace_open.set(next);
                        },
                        if *settled_replace_open.read() {
                            "Hide replacement invoice form"
                        } else {
                            "Payout stuck? Submit a replacement invoice"
                        }
                    }
                }
            }

            if show_invoice_input {
                div { class: "space-y-3",
                    if let Some(ref drift_warn) = t.add_invoice_drift_warning {
                        div {
                            role: "alert",
                            class: "p-3 bg-amber-500/10 border border-amber-500/35 rounded-xl text-xs text-amber-800 dark:text-amber-300",
                            "{drift_warn}"
                        }
                    }
                    ReceiveInvoicePicker {
                        value: payout_invoice_input,
                        expected_sats: (sats_for_gen > 0).then_some(sats_for_gen),
                        is_fixed_sats: sats_for_gen > 0,
                        daemon_config: node_cfg.clone(),
                        enforce_min_order: true,
                        label: i18n::tr("mostro.payout_invoice").to_string(),
                        disabled: props.busy,
                    }
                    button {
                        r#type: "button",
                        class: "w-full px-4 py-2.5 bg-primary text-primary-foreground hover:bg-primary/90 rounded-xl text-sm font-semibold transition cursor-pointer disabled:opacity-50",
                        disabled: props.busy || payout_invoice_input.read().trim().is_empty(),
                        onclick: {
                            let val = payout_invoice_input.read().clone();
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
                            {i18n::tr("mostro.claim_bond")}
                        }
                        if bond_payout_sats > 0 {
                            span { class: "text-xs font-mono font-semibold text-amber-700 dark:text-amber-300 tabular-nums",
                                "{format_sats_with_separator(bond_payout_sats)} sats"
                            }
                        }
                    }
                    p { class: "text-xs text-muted-foreground",
                        "Counterparty's bond was slashed. Submit a Lightning invoice or address to claim your share."
                    }
                    if let Some(deadline) = t.bond_payout_deadline {
                        for _ in std::iter::once(()) {
                            BondClaimDeadline {
                                key: "{deadline}",
                                deadline,
                                on_expired: move |_| bond_expired_live.set(true),
                            }
                        }
                    }
                    ReceiveInvoicePicker {
                        value: bond_invoice_input,
                        expected_sats: (bond_payout_sats > 0).then_some(bond_payout_sats),
                        is_fixed_sats: bond_payout_sats > 0,
                        daemon_config: node_cfg.clone(),
                        enforce_min_order: false,
                        label: "Bond Payout Invoice or Lightning Address".to_string(),
                        disabled: props.busy || bond_claim_expired,
                    }
                    button {
                        r#type: "button",
                        class: "w-full px-4 py-2.5 bg-amber-600 hover:bg-amber-700 text-white rounded-xl text-sm font-semibold transition cursor-pointer disabled:opacity-50",
                        disabled: props.busy || bond_claim_expired || bond_invoice_input.read().trim().is_empty(),
                        onclick: {
                            let val = bond_invoice_input.read().clone();
                            move |_| {
                                let v = val.trim().to_string();
                                if !v.is_empty() && !bond_claim_expired {
                                    (props.on_action)(TradeAction::AddBondInvoice(v));
                                }
                            }
                        },
                        if bond_claim_expired {
                            "Claim Window Expired"
                        } else {
                            {i18n::tr("mostro.submit_invoice")}
                        }
                    }
                }
            }

            if show_fiat_sent || show_fiat_sent_during_cancel {
                if show_fiat_sent_during_cancel {
                    div { class: "p-3 bg-amber-500/10 border border-amber-500/30 rounded-xl",
                        p { class: "text-xs text-amber-600 dark:text-amber-400",
                            "Counterparty wants to cancel, but payment hasn't been marked sent yet. You can still complete this trade."
                        }
                    }
                }
                button {
                    r#type: "button",
                    class: "w-full px-4 py-2.5 bg-primary hover:bg-primary/90 text-primary-foreground rounded-xl text-sm font-semibold disabled:opacity-50 transition cursor-pointer",
                    disabled: props.busy,
                    onclick: move |_| fiat_sent_confirm_open.set(true),
                    if is_xsl { "I Sent XSL" } else { {i18n::tr("mostro.fiat_sent")} }
                }
            }

            if show_release {
                button {
                    r#type: "button",
                    class: "w-full px-4 py-2.5 bg-emerald-600 hover:bg-emerald-700 text-white rounded-xl text-sm font-semibold disabled:opacity-50 transition cursor-pointer",
                    disabled: props.busy,
                    onclick: move |_| release_confirm_open.set(true),
                    {i18n::tr("mostro.release_sats")}
                }
            }

            if user_initiated_cancel {
                div { class: "p-3 bg-muted/60 border border-border rounded-xl",
                    p { class: "text-xs text-muted-foreground",
                        "Cancel requested — waiting for counterparty to accept cooperative cancellation."
                    }
                }
            }

            if show_accept_cancel {
                div { class: "space-y-2",
                    if t.fiat_was_sent {
                        div { class: "p-3 bg-destructive/10 border border-destructive/30 rounded-xl",
                            p { class: "text-xs text-destructive",
                                if is_xsl {
                                    "Warning: XSL was already marked sent. Accepting cancel will NOT reverse an on-chain Scruple transfer."
                                } else {
                                    "Warning: Fiat was already sent. Accepting cancel will NOT reverse the fiat transfer."
                                }
                            }
                        }
                    } else {
                        div { class: "p-3 bg-amber-500/10 border border-amber-500/30 rounded-xl",
                            p { class: "text-xs text-amber-600 dark:text-amber-400",
                                "Counterparty wants to cooperatively cancel the trade."
                            }
                        }
                    }
                    button {
                        r#type: "button",
                        class: "w-full px-4 py-2 bg-amber-600 hover:bg-amber-700 text-white rounded-xl text-sm font-medium disabled:opacity-50 cursor-pointer",
                        disabled: props.busy,
                        onclick: move |_| accept_cancel_confirm_open.set(true),
                        {i18n::tr("mostro.accept_cancel")}
                    }
                }
            }

            if show_rating {
                div { class: "space-y-2.5 pt-1",
                    div { class: "flex items-center justify-between gap-2",
                        p { class: "text-xs font-medium text-muted-foreground", {i18n::tr("mostro.rate_counterpart")} }
                        if *rating.read() > 0 {
                            span { class: "text-xs font-semibold text-amber-600 dark:text-amber-400",
                                "{rating()} / 5 · {rating_word(*rating.read())}"
                            }
                        }
                    }
                    if t.privacy_mode {
                        p { class: "text-[11px] text-muted-foreground",
                            "Full Privacy Mode: ratings do not link to a persistent pubkey, so rating this trade is optional."
                        }
                    }
                    div { class: "flex items-center gap-1.5",
                        for star in 1..=5u8 {
                            {
                                let filled = *rating.read() >= star;
                                let word = rating_word(star);
                                rsx! {
                                    button {
                                        key: "{star}",
                                        r#type: "button",
                                        class: "p-1.5 rounded-xl hover:bg-accent transition cursor-pointer",
                                        title: "{star} / 5 ({word})",
                                        "aria-label": "Rate {star} out of 5 ({word})",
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
                                let r = *rating.peek();
                                (props.on_action)(TradeAction::Rate(r));
                            },
                            {format!("{} ({} / 5 · {})", i18n::tr("mostro.submit_rating"), rating(), rating_word(*rating.read()))}
                        }
                    }
                }
            }

            if show_rated_receipt {
                div { class: "p-3 rounded-xl bg-emerald-500/10 border border-emerald-500/30 text-xs text-emerald-700 dark:text-emerald-300 font-medium inline-flex items-center gap-1.5 w-full",
                    CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                    if let Some(r) = t.my_rating {
                        span { "You rated {r}/5 ({rating_word(r)})" }
                    } else {
                        span { "Counterparty rated" }
                    }
                }
            }

            if peer_cancel_armed_after_fiat_sent {
                div {
                    role: "alert",
                    class: "p-3 rounded-xl bg-destructive/10 border border-destructive/30 text-xs text-destructive space-y-1",
                    p { class: "font-semibold",
                        "Cancel blocked — counterparty cancel request still armed"
                    }
                    p {
                        if is_xsl {
                            "The counterparty requested cancellation before you marked XSL sent. Sending Cancel now would immediately refund the seller's escrow without reversing your XSL transfer. Open a Dispute instead if there is an issue."
                        } else {
                            "The counterparty requested cancellation before you marked fiat sent. Sending Cancel now would immediately refund the seller's escrow without reversing your fiat transfer. Open a Dispute instead if there is an issue."
                        }
                    }
                }
            }

            if let Some(ref err) = props.action_error {
                div { class: "p-3 rounded-xl bg-destructive/10 border border-destructive/30 text-xs text-destructive",
                    "{err}"
                }
            }

            // Secondary escape hatches (Dispute / Cancel)
            if show_dispute || (show_cancel && !show_accept_cancel && !user_initiated_cancel) {
                div { class: "pt-2 border-t border-border/60 flex gap-2",
                    if show_dispute {
                        button {
                            r#type: "button",
                            class: "flex-1 px-3 py-2 border border-destructive/40 text-destructive rounded-xl text-xs font-medium hover:bg-destructive/10 disabled:opacity-50 transition cursor-pointer",
                            disabled: props.busy,
                            onclick: move |_| dispute_confirm_open.set(true),
                            {i18n::tr("mostro.open_dispute")}
                        }
                    }
                    if show_cancel && !show_accept_cancel && !user_initiated_cancel {
                        button {
                            r#type: "button",
                            class: "flex-1 px-3 py-2 border border-border rounded-xl text-xs text-muted-foreground hover:text-foreground hover:bg-accent disabled:opacity-50 transition cursor-pointer",
                            disabled: props.busy,
                            onclick: move |_| cancel_confirm_open.set(true),
                            {i18n::tr("mostro.cancel_trade")}
                        }
                    }
                }
            }
        }

        if *fiat_sent_confirm_open.read() {
            {
                let missing_payer_decl =
                    props.requires_payer_declaration && t.payer_declaration_hash.is_none();
                let asset_word = if is_xsl { "XSL" } else { "fiat" };
                let msg = if missing_payer_decl {
                    format!(
                        "WARNING: This daemon requires a payer account commitment before marking {asset_word} sent, and you haven't declared one yet in the Payer Anti-Triangulation card below. Sending without declaring may be rejected by the daemon.\n\nOnly confirm after you have actually sent the {asset_word} payment to your counterparty."
                    )
                } else if is_xsl {
                    "Only confirm after you have broadcast the exact Scruple (XSL) on-chain payment to the seller's address. False confirmations can trigger a dispute and slash your anti-abuse bond.".to_string()
                } else {
                    "Only confirm after you have actually sent the fiat payment to your counterparty. False confirmations can trigger a dispute and slash your anti-abuse bond.".to_string()
                };
                rsx! {
                    ConfirmModal {
                        title: if is_xsl {
                            "Confirm XSL Sent".to_string()
                        } else {
                            "Confirm Fiat Sent".to_string()
                        },
                        message: msg,
                        confirm_text: Some(if missing_payer_decl {
                            "Send Anyway".to_string()
                        } else if is_xsl {
                            "Yes, I Sent XSL".to_string()
                        } else {
                            "Yes, I Sent Fiat".to_string()
                        }),
                        cancel_text: Some("Not Yet".to_string()),
                        destructive: missing_payer_decl,
                        on_confirm: move |_| {
                            fiat_sent_confirm_open.set(false);
                            (props.on_action)(TradeAction::FiatSent);
                        },
                        on_cancel: move |_| fiat_sent_confirm_open.set(false),
                    }
                }
            }
        }

        if *dispute_confirm_open.read() {
            ConfirmModal {
                title: i18n::tr("mostro.open_dispute"),
                message: "Are you sure you want to open a dispute? A Mostro solver will be assigned to review evidence and resolve the trade.".to_string(),
                confirm_text: Some(i18n::tr("mostro.open_dispute")),
                cancel_text: Some(i18n::tr("common.cancel")),
                destructive: true,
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
                    i18n::tr("mostro.accept_cancel")
                }),
                cancel_text: Some("Keep Trade Open".to_string()),
                destructive: t.fiat_was_sent,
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
                message: i18n::tr("mostro.confirm_cancel_body"),
                confirm_text: Some(i18n::tr("mostro.yes_cancel")),
                cancel_text: Some(i18n::tr("mostro.keep_trade")),
                on_confirm: move |_| {
                    cancel_confirm_open.set(false);
                    (props.on_action)(TradeAction::Cancel);
                },
                on_cancel: move |_| cancel_confirm_open.set(false),
            }
        }

        if *release_confirm_open.read() {
            {
                let base_msg = if is_cashu_trade {
                    "Notifies the Mostro daemon to enter Track B release (NUT-07 spend watch and ratings). Remember to also send your 2-of-3 P2P release signature in the Cashu Escrow panel after confirming receipt of payment.".to_string()
                } else if is_xsl {
                    "Releasing settles the BTC escrow and pays out the buyer. This action is irreversible — only release after verifying the Scruple (XSL) on-chain payment.".to_string()
                } else {
                    i18n::tr("mostro.confirm_release_body")
                };
                let full_msg = match &props.scruple_release_warning {
                    Some(warn) => format!("{warn}\n\n{base_msg}"),
                    None => base_msg,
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
                            i18n::tr("mostro.release")
                        }),
                        cancel_text: Some(i18n::tr("mostro.dont_release")),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stores::mostro::trade_store::{tests::default_test_trade, TradeRole};

    #[test]
    fn buyer_cancel_blocked_when_peer_cancel_armed_after_fiat_sent() {
        let mut buyer_trade = default_test_trade(TradeStatus::FiatSent);
        buyer_trade.kind = "sell".to_string();
        buyer_trade.role = TradeRole::Taker; // buyer
        buyer_trade.fiat_was_sent = true;
        buyer_trade.cancel_initiator = Some(CancelInitiator::Peer);
        assert!(is_buyer_cancel_blocked_after_fiat_sent(&buyer_trade));

        // Seller is not blocked by the buyer-specific guard.
        let mut seller_trade = buyer_trade.clone();
        seller_trade.role = TradeRole::Maker; // seller
        assert!(!is_buyer_cancel_blocked_after_fiat_sent(&seller_trade));

        // Not blocked if cancel_initiator is None or User, or fiat was not sent.
        let mut no_peer = buyer_trade.clone();
        no_peer.cancel_initiator = None;
        assert!(!is_buyer_cancel_blocked_after_fiat_sent(&no_peer));
        let mut no_fiat = buyer_trade.clone();
        no_fiat.fiat_was_sent = false;
        assert!(!is_buyer_cancel_blocked_after_fiat_sent(&no_fiat));
    }

    #[test]
    fn dispute_and_release_gating_match_cashu_tracks_and_version() {
        let settled = default_test_trade(TradeStatus::Settled);
        assert!(should_show_dispute(&settled, true));
        assert!(!should_show_dispute(&settled, false));
        let coop_canceled = default_test_trade(TradeStatus::CooperativelyCanceled);
        assert!(!should_show_dispute(&coop_canceled, true));
        assert!(!should_show_dispute(&coop_canceled, false));

        let mut seller_fiat_sent = default_test_trade(TradeStatus::FiatSent);
        seller_fiat_sent.kind = "sell".to_string();
        seller_fiat_sent.role = TradeRole::Maker; // seller
        assert!(should_show_release(&seller_fiat_sent, false, false));
        // Cashu >= 0.21.0 (not experimental) MUST show Action::Release for Track B.
        assert!(should_show_release(&seller_fiat_sent, true, false));
        // Experimental Cashu (< 0.21.0) hides Action::Release.
        assert!(!should_show_release(&seller_fiat_sent, true, true));
    }
}
