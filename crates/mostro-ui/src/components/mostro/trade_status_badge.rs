use crate::components::{PillEnds, PillLook, PillTone, StatusPill};
use crate::stores::mostro::trade_store::TradeStatus;
use dioxus::prelude::*;

#[component]
pub fn TradeStatusBadge(status: TradeStatus) -> Element {
    let (tone, label) = match status {
        TradeStatus::Pending => (PillTone::Gray, "Pending"),
        TradeStatus::WaitingBuyerInvoice => (PillTone::Yellow, "Waiting Invoice"),
        TradeStatus::WaitingSellerToPay => (PillTone::Orange, "Awaiting Payment"),
        TradeStatus::WaitingBond => (PillTone::Amber, "Waiting Bond"),
        TradeStatus::WaitingTakerBond => (PillTone::Amber, "Bond Required"),
        TradeStatus::WaitingMakerBond => (PillTone::Amber, "Maker Bond"),
        TradeStatus::Active => (PillTone::Blue, "In Progress"),
        TradeStatus::FiatSent => (PillTone::Cyan, "Fiat Sent"),
        TradeStatus::Settled => (PillTone::Indigo, "Settling"),
        TradeStatus::Success => (PillTone::Green, "Completed"),
        TradeStatus::Canceled => (PillTone::Gray, "Canceled"),
        TradeStatus::CancelPending => (PillTone::Amber, "Cancel Pending"),
        TradeStatus::CooperativelyCanceled => (PillTone::Gray, "Mutual Cancel"),
        TradeStatus::CanceledByAdmin => (PillTone::Red, "Admin Canceled"),
        TradeStatus::Expired => (PillTone::Red, "Expired"),
        TradeStatus::Dispute => (PillTone::Red, "Dispute"),
        TradeStatus::PaymentFailed => (PillTone::Purple, "Payment Failed"),
    };
    // A dispute is a deeper red than the tint's.
    let class = matches!(status, TradeStatus::Dispute)
        .then(|| "bg-red-600/20 text-red-700 dark:text-red-400".to_string());
    rsx! {
        StatusPill {
            tone,
            label: label.to_string(),
            look: PillLook::Tint,
            ends: PillEnds::Round,
            class,
        }
    }
}
