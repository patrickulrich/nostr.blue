//! OrderStatusBadge component - displays order status with color
use crate::components::{PillTone, StatusPill};
use crate::utils::nip99::OrderStatus;
use dioxus::prelude::*;

#[derive(Props, Clone, PartialEq)]
pub struct OrderStatusBadgeProps {
    pub status: OrderStatus,
}

/// Badge showing order status
#[component]
pub fn OrderStatusBadge(props: OrderStatusBadgeProps) -> Element {
    let (tone, label) = match props.status {
        OrderStatus::Pending => (PillTone::Yellow, "Pending"),
        OrderStatus::Confirmed => (PillTone::Blue, "Confirmed"),
        OrderStatus::Processing => (PillTone::Purple, "Processing"),
        OrderStatus::Completed => (PillTone::Green, "Completed"),
        OrderStatus::Cancelled => (PillTone::Gray, "Cancelled"),
    };
    rsx! {
        StatusPill { tone, label: label.to_string() }
    }
}
