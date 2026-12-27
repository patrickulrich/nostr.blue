//! Mostro P2P trading components (NIP-69)
//!
//! This module contains components for Mostro peer-to-peer trading
//! including order cards, filters, depth charts, Mostro terms,
//! trade timeline and action panels. The chat itself is
//! `components::EncryptedChat`.
pub mod admin;
pub mod attachment_download;
pub mod background_upkeep;
pub mod cashu_escrow_panel;
pub mod daemon_discovery_modal;
pub mod daemon_health_badge;
pub mod depth_chart;
pub mod hold_invoice_panel;
pub mod notification_row;
pub mod order_card;
pub mod order_detail_body;
pub mod order_filters;
pub mod payer_verification_panel;
pub mod receive_invoice_picker;
pub mod reputation_card;
pub mod reputation_portability_card;
pub mod scruple_settlement_panel;
pub mod status_badge;
pub mod take_mostro_button;
pub mod trade_action_panel;
pub mod trade_card_compact;
pub mod trade_status_badge;
pub mod trade_timeline;
pub mod urgent_trade_banner;
#[allow(unused_imports)]
pub use attachment_download::{AttachmentDownloadButton, download_and_decrypt_attachment};
pub use background_upkeep::MostroBackgroundUpkeep;
pub use daemon_discovery_modal::DaemonDiscoveryModal;
pub use depth_chart::{P2PDepthChart, P2PDepthChartSkeleton};
#[allow(unused_imports)]
pub use order_card::{P2POrderCard, P2POrderCardSkeleton};
#[allow(unused_imports)]
pub use notification_row::NotificationRow;
pub use order_filters::P2POrderFilters;
pub use receive_invoice_picker::ReceiveInvoicePicker;
pub use status_badge::{P2PLayerBadge, P2PNetworkBadge, P2PStatusBadge, P2PTypeBadge};
pub use take_mostro_button::TakeMostroButton;
pub use urgent_trade_banner::MostroUrgentTradeBanner;

/// Register a Mostro modal or sheet overlay with mobile hardware back
/// navigation (`stores::ui::back_navigation::close_topmost_mobile_overlay`).
///
/// Tracks open count safely across conditional renders and unmounts, and
/// invokes `on_dismiss` whenever a hardware back gesture targets an open
/// Mostro overlay.
pub fn use_mostro_back_dismiss(is_open: bool, on_dismiss: dioxus::prelude::EventHandler<()>) {
    use dioxus::prelude::*;

    let mut registered = use_signal(|| false);
    let mut last_nonce = use_signal(|| *crate::stores::mostro::MOSTRO_OVERLAY_DISMISS_NONCE.peek());

    use_effect(use_reactive!(|is_open| {
        let was_reg = *registered.peek();
        if is_open && !was_reg {
            registered.set(true);
            let cur_nonce = *crate::stores::mostro::MOSTRO_OVERLAY_DISMISS_NONCE.peek();
            last_nonce.set(cur_nonce);
            let cur = *crate::stores::mostro::MOSTRO_OVERLAY_OPEN_COUNT.peek();
            *crate::stores::mostro::MOSTRO_OVERLAY_OPEN_COUNT.write() = cur.saturating_add(1);
        } else if !is_open && was_reg {
            registered.set(false);
            let cur = *crate::stores::mostro::MOSTRO_OVERLAY_OPEN_COUNT.peek();
            *crate::stores::mostro::MOSTRO_OVERLAY_OPEN_COUNT.write() = cur.saturating_sub(1);
        }
    }));

    use_effect(move || {
        let nonce = *crate::stores::mostro::MOSTRO_OVERLAY_DISMISS_NONCE.read();
        if *registered.peek() && nonce != *last_nonce.peek() {
            last_nonce.set(nonce);
            on_dismiss.call(());
        }
    });

    use_drop(move || {
        if *registered.peek() {
            let cur = *crate::stores::mostro::MOSTRO_OVERLAY_OPEN_COUNT.peek();
            *crate::stores::mostro::MOSTRO_OVERLAY_OPEN_COUNT.write() = cur.saturating_sub(1);
        }
    });
}
