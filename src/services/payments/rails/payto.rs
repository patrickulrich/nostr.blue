//! Multi-asset NIP-A3 `payto` rail (`nip_a3_payto`).

use crate::services::payments::coordinator::{AvailableRailOption, PaymentTarget, RailReadiness};
use nostrblue_protocol::wallet_keys::PaymentRailSpec;

pub fn evaluate(spec: &PaymentRailSpec, target: &PaymentTarget) -> Option<AvailableRailOption> {
    if target.recipient_payto.is_empty() {
        return None;
    }
    let methods: Vec<String> = target
        .recipient_payto
        .iter()
        .take(3)
        .map(crate::utils::nips::nipa3::label_for)
        .collect();
    Some(AvailableRailOption {
        rail_id: spec.id.to_string(),
        label: spec.label.to_string(),
        short_label: spec.short_label.to_string(),
        readiness: RailReadiness::Ready {
            balance: None,
            subtitle: format!("Merchant targets: {}", methods.join(", ")),
        },
        selected_mint: None,
    })
}
