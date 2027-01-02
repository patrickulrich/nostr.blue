use crate::components::{PillEnds, PillLook, PillTone, StatusPill};
use crate::stores::mostro::i18n;
use crate::stores::mostro::trade_store::TradeStatus;
use dioxus::prelude::*;

#[component]
pub fn TradeStatusBadge(status: TradeStatus) -> Element {
    let (tone, label) = match status {
        TradeStatus::Pending => (PillTone::Gray, "Pending".to_string()),
        TradeStatus::WaitingBuyerInvoice => (PillTone::Yellow, "Waiting Invoice".to_string()),
        TradeStatus::WaitingSellerToPay => (PillTone::Orange, "Awaiting Payment".to_string()),
        TradeStatus::WaitingBond => (PillTone::Amber, "Waiting Bond".to_string()),
        TradeStatus::WaitingTakerBond => (PillTone::Amber, "Bond Required".to_string()),
        TradeStatus::WaitingMakerBond => (PillTone::Amber, "Maker Bond".to_string()),
        TradeStatus::Active => (PillTone::Blue, "In Progress".to_string()),
        TradeStatus::FiatSent => (PillTone::Cyan, "Fiat Sent".to_string()),
        TradeStatus::Settled => (PillTone::Indigo, "Settling".to_string()),
        TradeStatus::Success => (PillTone::Green, "Completed".to_string()),
        TradeStatus::Canceled => (PillTone::Gray, i18n::tr("mostro.canceled")),
        TradeStatus::CancelPending => (PillTone::Amber, i18n::tr("mostro.cancel_pending")),
        TradeStatus::CooperativelyCanceled => (PillTone::Gray, i18n::tr("mostro.mutual_cancel")),
        TradeStatus::CanceledByAdmin => (PillTone::Red, i18n::tr("mostro.admin_canceled")),
        TradeStatus::Expired => (PillTone::Red, i18n::tr("mostro.expired")),
        TradeStatus::Dispute => (PillTone::Red, i18n::tr("mostro.in_dispute")),
        TradeStatus::PaymentFailed => (PillTone::Purple, "Payment Failed".to_string()),
    };
    // A dispute is a deeper red than the tint's.
    let class = matches!(status, TradeStatus::Dispute)
        .then(|| "bg-red-600/20 text-red-700 dark:text-red-400".to_string());
    rsx! {
        StatusPill {
            tone,
            label,
            look: PillLook::Tint,
            ends: PillEnds::Round,
            class,
        }
    }
}
