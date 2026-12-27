//! Pure-Rust daemon-vs-Lightning contradiction engine for `Action::AdminOrderInfo`.
//!
//! Evaluates all 7 core database-vs-Lightning-node contradiction predicates on
//! [`mostro_core::order_info::OrderInfo`] plus action-contextual advisories for
//! dispute finalization (`AdminSettle` / `AdminCancel` + `BondResolution`), and
//! provides human-readable labels for every `OrderInfo` enum so UI views never
//! fall back to `{:?}` debug formatting.

use mostro_core::order::Status;
use mostro_core::order_info::{
    BondKind, BondRole, BondSlashReason, BondState, HoldInvoiceState, OrderInfo,
    PayoutFailureReason, PayoutState,
};
use mostro_core::prelude::BondResolution;
use std::str::FromStr;

/// Severity of an [`OrderInfoWarning`]. Variant order puts `Danger` first (`0 < 1 < 2`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum WarningLevel {
    Danger,
    Caution,
    Note,
}

/// Dispute finalization action chosen by the solver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FinalizationAction {
    Settle,
    Cancel,
}

/// One structured contradiction or operator advisory detected on an [`OrderInfo`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrderInfoWarning {
    pub level: WarningLevel,
    pub code: &'static str,
    pub headline: String,
    pub detail: String,
}

impl OrderInfoWarning {
    fn new(
        level: WarningLevel,
        code: &'static str,
        headline: impl Into<String>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            level,
            code,
            headline: headline.into(),
            detail: detail.into(),
        }
    }
}

/// Human-readable label for [`HoldInvoiceState`].
pub fn human_hold_invoice_state(state: HoldInvoiceState) -> &'static str {
    match state {
        HoldInvoiceState::Open => "open (unpaid)",
        HoldInvoiceState::Accepted => "locked (accepted)",
        HoldInvoiceState::Settled => "settled",
        HoldInvoiceState::Canceled => "canceled",
        HoldInvoiceState::NotFound => "not found",
        HoldInvoiceState::Unavailable => "unavailable",
        HoldInvoiceState::Unknown => "unknown",
    }
}

/// Human-readable label for [`PayoutState`].
pub fn human_payout_state(state: PayoutState) -> &'static str {
    match state {
        PayoutState::InFlight => "in flight",
        PayoutState::Succeeded => "succeeded",
        PayoutState::Failed => "failed",
        PayoutState::NotFound => "not found",
        PayoutState::Unavailable => "unavailable",
        PayoutState::Unknown => "unknown",
    }
}

/// Human-readable label for [`PayoutFailureReason`].
pub fn human_payout_failure_reason(reason: PayoutFailureReason) -> &'static str {
    match reason {
        PayoutFailureReason::Timeout => "timeout",
        PayoutFailureReason::NoRoute => "no route",
        PayoutFailureReason::Error => "node error",
        PayoutFailureReason::IncorrectPaymentDetails => "incorrect payment details",
        PayoutFailureReason::InsufficientBalance => "insufficient balance",
        PayoutFailureReason::Canceled => "canceled",
        PayoutFailureReason::Unknown => "unknown reason",
    }
}

/// Human-readable label for [`BondRole`].
pub fn human_bond_role(role: BondRole) -> &'static str {
    match role {
        BondRole::Maker => "Maker",
        BondRole::Taker => "Taker",
        BondRole::Unknown => "Unknown role",
    }
}

/// Human-readable label for [`BondKind`].
pub fn human_bond_kind(kind: BondKind) -> &'static str {
    match kind {
        BondKind::Bond => "Bond",
        BondKind::SliceSlash => "Slice slash",
        BondKind::MakerRefund => "Maker refund",
        BondKind::Unknown => "Unknown kind",
    }
}

/// Human-readable label for [`BondState`].
pub fn human_bond_state(state: BondState) -> &'static str {
    match state {
        BondState::Requested => "Requested",
        BondState::Locked => "Locked",
        BondState::Released => "Released",
        BondState::PendingSettle => "Pending settle",
        BondState::PendingPayout => "Pending payout",
        BondState::Slashed => "Slashed",
        BondState::Forfeited => "Forfeited",
        BondState::Failed => "Failed",
        BondState::Unknown => "Unknown",
    }
}

/// Human-readable label for [`BondSlashReason`].
pub fn human_bond_slash_reason(reason: BondSlashReason) -> &'static str {
    match reason {
        BondSlashReason::LostDispute => "Lost dispute",
        BondSlashReason::Timeout => "Timeout",
        BondSlashReason::Unknown => "Unknown reason",
    }
}

/// Map `(order.kind, is_seller)` to the corresponding [`BondRole`].
/// On a `"sell"` order the maker sells BTC (Seller = Maker, Buyer = Taker).
/// On a `"buy"` order the maker buys BTC (Buyer = Maker, Seller = Taker).
pub fn bond_role_for_party(order_kind: &str, is_seller: bool) -> Option<BondRole> {
    if order_kind.eq_ignore_ascii_case("sell") {
        Some(if is_seller {
            BondRole::Maker
        } else {
            BondRole::Taker
        })
    } else if order_kind.eq_ignore_ascii_case("buy") {
        Some(if is_seller {
            BondRole::Taker
        } else {
            BondRole::Maker
        })
    } else {
        None
    }
}

/// Look up the primary bond stake `(amount_sats, state)` posted by the seller
/// (`is_seller = true`) or buyer (`is_seller = false`) in `info.bonds`.
pub fn bond_stake_for_party(info: &OrderInfo, is_seller: bool) -> Option<(i64, BondState)> {
    let target_role = bond_role_for_party(&info.kind, is_seller)?;
    info.bonds
        .iter()
        .find(|b| b.role == target_role && b.kind == BondKind::Bond)
        .or_else(|| info.bonds.iter().find(|b| b.role == target_role))
        .map(|b| (b.amount, b.state))
}

/// Run all 7 core database-vs-Lightning contradiction predicates on `info`.
///
/// Warnings are returned sorted most-serious first (`Danger`, then `Caution`, then `Note`).
pub fn audit_order_info(info: &OrderInfo) -> Vec<OrderInfoWarning> {
    use WarningLevel::{Caution, Danger, Note};

    let mut out = Vec::new();
    let status = Status::from_str(&info.status).ok();

    // Rule 1: Unknown DB status prevents verifying escrow against it.
    if status.is_none() {
        out.push(OrderInfoWarning::new(
            Caution,
            "unknown-status",
            "Unknown order status",
            format!(
                "Status '{}' is unknown to this build: the escrow was not checked against it.",
                info.status
            ),
        ));
    }

    // Rule 2: A running or disputed trade must always have a locked escrow.
    let running = matches!(
        status,
        Some(Status::Active | Status::FiatSent | Status::Dispute)
    );
    match (&info.hold_invoice, &info.cashu_escrow) {
        (None, None) if running => out.push(OrderInfoWarning::new(
            Danger,
            "missing-escrow",
            "No escrow attached to running order",
            format!(
                "Status is '{}' but the order has no hold invoice and no Cashu escrow.",
                info.status
            ),
        )),
        (None, Some(cashu)) if running && cashu.locked_at.is_none() => {
            out.push(OrderInfoWarning::new(
                Danger,
                "unlocked-cashu-escrow",
                "Cashu escrow is not locked",
                format!(
                    "Status is '{}' but the Cashu escrow on {} is not locked: there are no funds to release or refund.",
                    info.status, cashu.mint_url
                ),
            ));
        }
        _ => {}
    }

    // Rule 3: Hold invoice state vs DB status.
    if let Some(hold) = &info.hold_invoice {
        let state = hold.state;
        let label = human_hold_invoice_state(state);
        match state {
            HoldInvoiceState::Unavailable => out.push(OrderInfoWarning::new(
                Caution,
                "hold-invoice-unavailable",
                "Lightning node unreachable for hold invoice",
                "The Lightning node did not answer: the hold invoice state is unknown.",
            )),
            HoldInvoiceState::Unknown => out.push(OrderInfoWarning::new(
                Caution,
                "hold-invoice-unknown",
                "Unknown hold invoice state",
                "The hold invoice state is unknown to this build: verify escrow before acting.",
            )),
            _ => match status {
                Some(Status::Active | Status::FiatSent | Status::Dispute)
                    if state != HoldInvoiceState::Accepted =>
                {
                    out.push(OrderInfoWarning::new(
                        Danger,
                        "hold-invoice-not-locked",
                        "Hold invoice is not locked",
                        format!(
                            "Status is '{}' but the hold invoice is {label}: the escrow is not locked, so settling or canceling it will fail.",
                            info.status
                        ),
                    ));
                }
                Some(
                    Status::SettledHoldInvoice
                    | Status::Success
                    | Status::SettledByAdmin
                    | Status::CompletedByAdmin,
                ) if state != HoldInvoiceState::Settled => {
                    out.push(OrderInfoWarning::new(
                        Danger,
                        "hold-invoice-not-settled",
                        "Hold invoice not settled",
                        format!(
                            "Status is '{}' but the hold invoice is {label}, not settled.",
                            info.status
                        ),
                    ));
                }
                Some(
                    Status::Canceled
                    | Status::CanceledByAdmin
                    | Status::CooperativelyCanceled
                    | Status::Expired,
                ) => match state {
                    HoldInvoiceState::Accepted => out.push(OrderInfoWarning::new(
                        Danger,
                        "canceled-order-hold-still-locked",
                        "Seller funds still locked on canceled order",
                        format!(
                            "Status is '{}' but the seller's funds are still locked in the hold invoice.",
                            info.status
                        ),
                    )),
                    HoldInvoiceState::Settled => out.push(OrderInfoWarning::new(
                        Danger,
                        "canceled-order-hold-settled",
                        "Hold invoice settled on canceled order",
                        format!(
                            "Status is '{}' but the hold invoice was settled (funds claimed).",
                            info.status
                        ),
                    )),
                    _ => {}
                },
                _ => {}
            },
        }
    }

    // Rule 4: Standalone payout state alerts.
    let payout_state = info.payout.as_ref().map(|p| p.state);
    match payout_state {
        Some(PayoutState::Failed) => {
            let reason_suffix = info
                .payout
                .as_ref()
                .and_then(|p| p.failure_reason)
                .map(|r| format!(" ({})", human_payout_failure_reason(r)))
                .unwrap_or_default();
            out.push(OrderInfoWarning::new(
                Danger,
                "payout-failed",
                "Buyer payout failed",
                format!(
                    "The Lightning payout to the buyer failed{reason_suffix} (attempts: {}).",
                    info.payment_attempts
                ),
            ));
        }
        Some(PayoutState::Unavailable) => out.push(OrderInfoWarning::new(
            Caution,
            "payout-unavailable",
            "Lightning node unreachable for payout",
            "The Lightning node did not answer: the payment to the buyer is unknown.",
        )),
        Some(PayoutState::Unknown) => out.push(OrderInfoWarning::new(
            Caution,
            "payout-unknown",
            "Unknown payout state",
            "The payment to the buyer is in a state unknown to this build.",
        )),
        Some(PayoutState::NotFound) => out.push(OrderInfoWarning::new(
            Caution,
            "payout-not-found",
            "Payout not found on Lightning node",
            "The Lightning node has no record of the payment to the buyer.",
        )),
        _ => {}
    }

    // Rule 5: Payout InFlight / Succeeded vs DB status.
    if let (Some(state @ (PayoutState::InFlight | PayoutState::Succeeded)), Some(st)) =
        (payout_state, status)
    {
        let label = human_payout_state(state);
        match (st, state) {
            (Status::SettledHoldInvoice, PayoutState::InFlight)
            | (
                Status::Success | Status::SettledByAdmin | Status::CompletedByAdmin,
                PayoutState::Succeeded,
            ) => {}
            (Status::SettledHoldInvoice, _) => out.push(OrderInfoWarning::new(
                Caution,
                "payout-succeeded-status-lag",
                "Buyer paid before status updated",
                "The buyer was paid but the status is still 'settled-hold-invoice': Mostro has not recorded success yet.",
            )),
            (Status::Success | Status::SettledByAdmin | Status::CompletedByAdmin, _) => {
                out.push(OrderInfoWarning::new(
                    Danger,
                    "success-status-payout-in-flight",
                    "Order marked complete while payout in flight",
                    format!(
                        "Status is '{}' but the payment to the buyer is still in flight.",
                        info.status
                    ),
                ));
            }
            _ => out.push(OrderInfoWarning::new(
                Danger,
                "payout-released-unexpected-status",
                "Buyer payout already released",
                format!(
                    "Status is '{}' but the payment to the buyer is {label}: the escrow was already released.",
                    info.status
                ),
            )),
        }
    }

    // Rule 6: DB failed_payment flag stands on its own when LND didn't report Failed.
    if info.failed_payment && payout_state != Some(PayoutState::Failed) {
        out.push(OrderInfoWarning::new(
            Danger,
            "db-failed-payment",
            "Recorded payout failure",
            format!(
                "The last payment to the buyer failed according to the daemon database (attempts: {}).",
                info.payment_attempts
            ),
        ));
    }

    // Rule 7: Per-bond row state & unknown enum checks.
    for bond in &info.bonds {
        let who = human_bond_role(bond.role).to_ascii_lowercase();
        match bond.state {
            BondState::Failed => out.push(OrderInfoWarning::new(
                Danger,
                "bond-payout-failed",
                "Bond payout failed",
                format!(
                    "The {who} bond payout ({} sats) failed and needs operator attention.",
                    bond.amount
                ),
            )),
            BondState::PendingSettle => out.push(OrderInfoWarning::new(
                Caution,
                "bond-pending-settle",
                "Slashed bond hold invoice still settling",
                format!(
                    "The {who} bond ({} sats) was slashed, but its hold invoice has not settled yet: Mostro keeps retrying, and the bond releases if it expires first.",
                    bond.amount
                ),
            )),
            BondState::PendingPayout => out.push(OrderInfoWarning::new(
                Note,
                "bond-pending-payout",
                "Slashed bond payout pending",
                format!(
                    "The {who} bond ({} sats) was slashed; its payout is pending.",
                    bond.amount
                ),
            )),
            BondState::Unknown => out.push(OrderInfoWarning::new(
                Caution,
                "bond-state-unknown",
                "Unknown bond state",
                format!(
                    "The {who} bond ({} sats) is in a state unknown to this build.",
                    bond.amount
                ),
            )),
            _ => {}
        }
        if bond.role == BondRole::Unknown
            || bond.kind == BondKind::Unknown
            || bond.slash_reason == Some(BondSlashReason::Unknown)
        {
            out.push(OrderInfoWarning::new(
                Caution,
                "bond-metadata-unknown",
                "Unknown bond metadata",
                format!(
                    "A bond row ({} sats) has a role, kind, or slash reason unknown to this build: verify before releasing or slashing.",
                    bond.amount
                ),
            ));
        }
    }

    out.sort_by_key(|w| w.level);
    out
}

/// Evaluate all core contradiction predicates PLUS action-contextual advisories
/// right before sending `AdminSettle` or `AdminCancel` with an optional
/// [`BondResolution`].
pub fn audit_for_finalization(
    info: &OrderInfo,
    action: FinalizationAction,
    chosen_bond_resolution: Option<&BondResolution>,
) -> Vec<OrderInfoWarning> {
    use WarningLevel::{Caution, Danger};

    let mut out = audit_order_info(info);
    let status = Status::from_str(&info.status).ok();
    let hold_state = info.hold_invoice.as_ref().map(|h| h.state);
    let payout_state = info.payout.as_ref().map(|p| p.state);

    match action {
        FinalizationAction::Settle => {
            if status != Some(Status::Dispute) {
                out.push(OrderInfoWarning::new(
                    Caution,
                    "settle-non-dispute-status",
                    "Order is not in dispute status",
                    format!(
                        "Live order status is '{}', not 'dispute'. Confirm this order still needs admin settlement.",
                        info.status
                    ),
                ));
            }
            if hold_state == Some(HoldInvoiceState::Settled) {
                out.push(OrderInfoWarning::new(
                    Danger,
                    "settle-hold-already-settled",
                    "Hold invoice already settled",
                    "The seller's hold invoice is already settled on the Lightning node. Settling again may be rejected or redundant.",
                ));
            }
            if payout_state == Some(PayoutState::Succeeded) {
                out.push(OrderInfoWarning::new(
                    Danger,
                    "settle-payout-already-succeeded",
                    "Buyer payout already succeeded",
                    "The Lightning node reports the buyer payout has already succeeded.",
                ));
            }
        }
        FinalizationAction::Cancel => {
            if status == Some(Status::CooperativelyCanceled) {
                out.push(OrderInfoWarning::new(
                    Caution,
                    "cancel-already-cooperatively-canceled",
                    "Order already cooperatively canceled",
                    "The parties already cooperatively canceled this order.",
                ));
            }
            if matches!(
                hold_state,
                Some(HoldInvoiceState::Canceled | HoldInvoiceState::Settled)
            ) {
                let lbl = hold_state.map(human_hold_invoice_state).unwrap_or("");
                out.push(OrderInfoWarning::new(
                    Danger,
                    "cancel-hold-already-final",
                    "Hold invoice already finalized",
                    format!(
                        "The hold invoice is already {lbl} on the Lightning node — refunding the escrow may fail or have already happened."
                    ),
                ));
            }
        }
    }

    if let Some(res) = chosen_bond_resolution {
        for (selected, is_seller, party_label) in [
            (res.slash_seller, true, "seller"),
            (res.slash_buyer, false, "buyer"),
        ] {
            if !selected {
                continue;
            }
            match bond_stake_for_party(info, is_seller) {
                Some((amount, BondState::Locked)) => {
                    let _ = amount;
                }
                Some((amount, state)) => {
                    out.push(OrderInfoWarning::new(
                        Caution,
                        if is_seller {
                            "slash-seller-bond-not-locked"
                        } else {
                            "slash-buyer-bond-not-locked"
                        },
                        format!("Selected {party_label} bond is not locked"),
                        format!(
                            "The {party_label}'s bond ({amount} sats) is currently {}, not Locked.",
                            human_bond_state(state)
                        ),
                    ));
                }
                None => {
                    out.push(OrderInfoWarning::new(
                        Caution,
                        if is_seller {
                            "slash-seller-bond-missing"
                        } else {
                            "slash-buyer-bond-missing"
                        },
                        format!("No {party_label} bond recorded"),
                        format!(
                            "No bond row is attached for the {party_label} on this order — slashing may have no effect."
                        ),
                    ));
                }
            }
        }
    }

    out.sort_by_key(|w| w.level);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use mostro_core::order_info::{BondInfo, CashuEscrowInfo, HoldInvoiceInfo, PayoutInfo};
    use uuid::Uuid;

    fn clean_dispute_order() -> OrderInfo {
        OrderInfo {
            id: Uuid::new_v4(),
            kind: "sell".to_string(),
            status: "dispute".to_string(),
            amount: 100_000,
            fee: 600,
            routing_fee: 0,
            fiat_code: "USD".to_string(),
            fiat_amount: 100,
            payment_method: "Zelle".to_string(),
            hold_invoice: Some(HoldInvoiceInfo {
                state: HoldInvoiceState::Accepted,
                held_at: Some(1_700_000_100),
            }),
            bonds: vec![
                BondInfo {
                    role: BondRole::Maker,
                    amount: 5_000,
                    state: BondState::Locked,
                    slash_reason: None,
                    kind: BondKind::Bond,
                    root_order_id: None,
                },
                BondInfo {
                    role: BondRole::Taker,
                    amount: 5_000,
                    state: BondState::Locked,
                    slash_reason: None,
                    kind: BondKind::Bond,
                    root_order_id: None,
                },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn clean_dispute_with_locked_hold_and_bonds_has_zero_warnings() {
        let info = clean_dispute_order();
        assert!(audit_order_info(&info).is_empty());
        let settle_res = BondResolution {
            slash_seller: true,
            slash_buyer: false,
        };
        assert!(
            audit_for_finalization(&info, FinalizationAction::Settle, Some(&settle_res)).is_empty()
        );
    }

    #[test]
    fn rule_1_unknown_status_warns_caution() {
        let mut info = clean_dispute_order();
        info.status = "future-status".to_string();
        let w = audit_order_info(&info);
        assert!(w.iter().any(|x| x.code == "unknown-status" && x.level == WarningLevel::Caution));
    }

    #[test]
    fn rule_2_running_order_without_locked_escrow_warns_danger() {
        let mut info = clean_dispute_order();
        info.hold_invoice = None;
        info.cashu_escrow = None;
        let w = audit_order_info(&info);
        assert!(w.iter().any(|x| x.code == "missing-escrow" && x.level == WarningLevel::Danger));

        info.cashu_escrow = Some(CashuEscrowInfo {
            mint_url: "https://mint.example".to_string(),
            locked_at: None,
        });
        let w2 = audit_order_info(&info);
        assert!(
            w2.iter()
                .any(|x| x.code == "unlocked-cashu-escrow" && x.level == WarningLevel::Danger)
        );
    }

    #[test]
    fn rule_3_hold_invoice_contradictions_and_silent_cases() {
        // Silent on WaitingPayment + Accepted and Expired + Open
        let mut waiting = clean_dispute_order();
        waiting.status = "waiting-payment".to_string();
        assert!(audit_order_info(&waiting).is_empty());

        let mut expired = clean_dispute_order();
        expired.status = "expired".to_string();
        expired.hold_invoice.as_mut().unwrap().state = HoldInvoiceState::Open;
        assert!(audit_order_info(&expired).is_empty());

        // Danger on Dispute + Canceled hold invoice
        let mut bad = clean_dispute_order();
        bad.hold_invoice.as_mut().unwrap().state = HoldInvoiceState::Canceled;
        let w = audit_order_info(&bad);
        assert!(
            w.iter()
                .any(|x| x.code == "hold-invoice-not-locked" && x.level == WarningLevel::Danger)
        );

        // Danger on Canceled + Accepted hold invoice
        let mut stuck = clean_dispute_order();
        stuck.status = "canceled".to_string();
        let w2 = audit_order_info(&stuck);
        assert!(w2.iter().any(
            |x| x.code == "canceled-order-hold-still-locked" && x.level == WarningLevel::Danger
        ));
    }

    #[test]
    fn rules_4_5_6_payout_states_and_db_failed_payment_dedup() {
        // Rule 4 + Rule 6 dedup: when payout is Failed AND failed_payment=true, only Rule 4 fires.
        let mut info = clean_dispute_order();
        info.status = "settled-hold-invoice".to_string();
        info.hold_invoice.as_mut().unwrap().state = HoldInvoiceState::Settled;
        info.failed_payment = true;
        info.payment_attempts = 3;
        info.payout = Some(PayoutInfo {
            state: PayoutState::Failed,
            failure_reason: Some(PayoutFailureReason::NoRoute),
            resolved_at: None,
        });
        let w = audit_order_info(&info);
        assert!(w.iter().any(|x| x.code == "payout-failed"));
        assert!(!w.iter().any(|x| x.code == "db-failed-payment"));

        // Rule 6 fires when LND payout is Unavailable/None and DB failed_payment=true.
        info.payout = Some(PayoutInfo {
            state: PayoutState::Unavailable,
            failure_reason: None,
            resolved_at: None,
        });
        let w2 = audit_order_info(&info);
        assert!(w2.iter().any(|x| x.code == "payout-unavailable"));
        assert!(w2.iter().any(|x| x.code == "db-failed-payment"));

        // Rule 5: SettledHoldInvoice + Succeeded -> Caution lag; Success + InFlight -> Danger
        let mut lag = clean_dispute_order();
        lag.status = "settled-hold-invoice".to_string();
        lag.hold_invoice.as_mut().unwrap().state = HoldInvoiceState::Settled;
        lag.payout = Some(PayoutInfo {
            state: PayoutState::Succeeded,
            failure_reason: None,
            resolved_at: Some(1_700_000_500),
        });
        let w3 = audit_order_info(&lag);
        assert!(
            w3.iter()
                .any(|x| x.code == "payout-succeeded-status-lag" && x.level == WarningLevel::Caution)
        );
    }

    #[test]
    fn rule_7_bonds_and_finalization_advisories_sort_danger_first() {
        let mut info = clean_dispute_order();
        info.bonds = vec![
            BondInfo {
                role: BondRole::Maker,
                amount: 4_000,
                state: BondState::PendingPayout,
                slash_reason: Some(BondSlashReason::Unknown),
                kind: BondKind::Bond,
                root_order_id: None,
            },
            BondInfo {
                role: BondRole::Taker,
                amount: 3_000,
                state: BondState::Failed,
                slash_reason: Some(BondSlashReason::LostDispute),
                kind: BondKind::Bond,
                root_order_id: None,
            },
        ];
        let res = BondResolution {
            slash_seller: true,
            slash_buyer: false,
        };
        let w = audit_for_finalization(&info, FinalizationAction::Cancel, Some(&res));
        assert!(w.iter().any(|x| x.code == "bond-payout-failed"));
        assert!(w.iter().any(|x| x.code == "bond-metadata-unknown"));
        assert!(w.iter().any(|x| x.code == "bond-pending-payout"));
        assert!(w.iter().any(|x| x.code == "slash-seller-bond-not-locked"));
        // Verify strict Danger <= Caution <= Note ordering.
        for pair in w.windows(2) {
            assert!(pair[0].level <= pair[1].level);
        }
    }
}
