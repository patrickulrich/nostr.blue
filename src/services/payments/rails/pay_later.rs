//! Pay Later / Request Invoice order rail (`pay_later`).

use crate::services::payments::coordinator::{AvailableRailOption, RailReadiness};
use nostrblue_protocol::wallet_keys::rail_ids;

pub fn build_option() -> AvailableRailOption {
    AvailableRailOption {
        rail_id: rail_ids::PAY_LATER.to_string(),
        label: "Pay Later / Request Invoice".to_string(),
        short_label: "Pay Later".to_string(),
        readiness: RailReadiness::Ready {
            balance: None,
            subtitle: "Place order now; seller sends an invoice in your order thread".to_string(),
        },
        selected_mint: None,
    }
}
