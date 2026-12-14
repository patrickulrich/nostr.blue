//! Trade reconciliation via kind 38383 public order events
//!
//! Subscribes to kind 38383 events for active trades' order IDs (d-tags)
//! to detect status changes visible on the public order board. This
//! supplements the GiftWrap message channel for cases where the daemon
//! updates the NIP-33 event before the GiftWrap arrives (or if the
//! GiftWrap is lost due to relay downtime).
//!
//! The reconciliation is intentionally coarse: kind 38383 maps daemon
//! statuses to 4 wire buckets (`pending`, `in-progress`, `success`,
//! `canceled`), so we can only detect bucket transitions, not granular
//! status changes within a bucket.

use crate::stores::mostro::trade_store::{self, Trade, TradeStatus};
use crate::utils::nip69;

pub fn reconcile_order_event(event: &nostr::event::Event) {
    let order = match nip69::parse_p2p_order(event) {
        Ok(o) => o,
        Err(_) => return,
    };

    let Some(mut trade) = trade_store::find_by_order_id(&order.order_id) else {
        return;
    };

    if trade.status.is_terminal() {
        return;
    }

    let expected_daemon = if !trade.daemon_pubkey.trim().is_empty() {
        Some(trade.daemon_pubkey.trim().to_string())
    } else {
        super::client::configured_daemon_pubkey().map(|pk| pk.to_hex())
    };
    if !verify_reconciliation_event(event, &trade, expected_daemon.as_deref()) {
        log::warn!(
            "Ignoring untrusted or stale kind-38383 reconciliation event {} for trade {}",
            event.id,
            order.order_id
        );
        return;
    }

    let wire_status = extract_wire_status(event);
    let new_status = map_wire_status(&wire_status, &trade);

    if new_status != trade.status {
        trade = trade_store::apply_status(&trade, new_status);
        trade_store::upsert(trade);
        log::info!(
            "Reconciled trade {} from public event: {:?} → {:?}",
            order.order_id,
            wire_status,
            new_status,
        );
    }
}

/// Authenticate a public kind-38383 reconciliation event against the trade's
/// bound daemon pubkey and last-updated timestamp so spoofed or stale events
/// cannot force an active trade into a terminal or regressed state.
fn verify_reconciliation_event(
    event: &nostr::event::Event,
    trade: &Trade,
    expected_daemon_hex: Option<&str>,
) -> bool {
    let Some(expected) = expected_daemon_hex.filter(|s| !s.is_empty()) else {
        return false;
    };
    if !event.pubkey.to_hex().eq_ignore_ascii_case(expected) {
        return false;
    }
    let event_ts = event.created_at.as_secs() as i64;
    if event_ts < trade.updated_at {
        return false;
    }
    true
}

fn extract_wire_status(event: &nostr::event::Event) -> Option<String> {
    event
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(|s| s.as_str()) == Some("s"))
        .and_then(|t| t.as_slice().get(1).map(|s| s.to_string()))
}

fn map_wire_status(wire: &Option<String>, trade: &Trade) -> TradeStatus {
    let Some(status) = wire else {
        return trade.status;
    };

    match status.as_str() {
        "pending" => {
            // Never regress an already active / fiat-sent / disputed trade back
            // to Pending on a lagging public order-book event.
            match trade.status {
                TradeStatus::Pending
                | TradeStatus::WaitingBond
                | TradeStatus::WaitingTakerBond
                | TradeStatus::WaitingMakerBond
                | TradeStatus::WaitingBuyerInvoice
                | TradeStatus::WaitingSellerToPay => TradeStatus::Pending,
                other => other,
            }
        }
        "in-progress" => {
            if trade.status == TradeStatus::Pending
                || trade.status == TradeStatus::WaitingBond
                || trade.status == TradeStatus::WaitingTakerBond
                || trade.status == TradeStatus::WaitingMakerBond
                || trade.status == TradeStatus::WaitingBuyerInvoice
                || trade.status == TradeStatus::WaitingSellerToPay
            {
                TradeStatus::Active
            } else {
                trade.status
            }
        }
        "success" => TradeStatus::Success,
        "canceled" => TradeStatus::Canceled,
        _ => trade.status,
    }
}

// Note: `home.rs` reuses its order-book subscription (kind 38383) to
// drive reconciliation. There is no separate per-trade reconciliation
// filter — doing so would double events and waste relay bandwidth.
// (Plain comment, not a doc comment: this note documents the module's
// design, not the test module below.)

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stores::mostro::trade_store::tests::default_test_trade;
    use nostr::event::{EventBuilder, FinalizeEvent, Kind};
    use nostr::key::Keys;
    use nostr::types::Timestamp;

    #[test]
    fn test_map_wire_pending_does_not_regress_active_trade() {
        let active = default_test_trade(TradeStatus::Active);
        assert_eq!(map_wire_status(&Some("pending".to_string()), &active), TradeStatus::Active);
        let fiat_sent = default_test_trade(TradeStatus::FiatSent);
        assert_eq!(map_wire_status(&Some("pending".to_string()), &fiat_sent), TradeStatus::FiatSent);
        let dispute = default_test_trade(TradeStatus::Dispute);
        assert_eq!(map_wire_status(&Some("pending".to_string()), &dispute), TradeStatus::Dispute);
        let waiting = default_test_trade(TradeStatus::WaitingBuyerInvoice);
        assert_eq!(map_wire_status(&Some("pending".to_string()), &waiting), TradeStatus::Pending);
    }

    #[test]
    fn test_verify_reconciliation_rejects_wrong_pubkey_and_stale_timestamp() {
        let daemon = Keys::generate();
        let attacker = Keys::generate();
        let mut trade = default_test_trade(TradeStatus::Active);
        trade.daemon_pubkey = daemon.public_key().to_hex();
        trade.updated_at = 2_000;

        let forged = EventBuilder::new(Kind::from(38383), "")
            .custom_created_at(Timestamp::from(2_500))
            .finalize(&attacker)
            .unwrap();
        assert!(!verify_reconciliation_event(
            &forged,
            &trade,
            Some(&trade.daemon_pubkey),
        ));

        let stale = EventBuilder::new(Kind::from(38383), "")
            .custom_created_at(Timestamp::from(1_999))
            .finalize(&daemon)
            .unwrap();
        assert!(!verify_reconciliation_event(
            &stale,
            &trade,
            Some(&trade.daemon_pubkey),
        ));

        let valid = EventBuilder::new(Kind::from(38383), "")
            .custom_created_at(Timestamp::from(2_000))
            .finalize(&daemon)
            .unwrap();
        assert!(verify_reconciliation_event(
            &valid,
            &trade,
            Some(&trade.daemon_pubkey),
        ));

        // Fail closed when expected daemon pubkey is unknown
        assert!(!verify_reconciliation_event(&valid, &trade, None));
    }

    #[test]
    fn test_map_wire_in_progress_from_pending() {
        let trade = default_test_trade(TradeStatus::Pending);
        assert_eq!(map_wire_status(&Some("in-progress".to_string()), &trade), TradeStatus::Active);
    }

    #[test]
    fn test_map_wire_in_progress_preserves_fiat_sent() {
        let trade = default_test_trade(TradeStatus::FiatSent);
        assert_eq!(map_wire_status(&Some("in-progress".to_string()), &trade), TradeStatus::FiatSent);
    }

    #[test]
    fn test_map_wire_success() {
        let trade = default_test_trade(TradeStatus::FiatSent);
        assert_eq!(map_wire_status(&Some("success".to_string()), &trade), TradeStatus::Success);
    }

    #[test]
    fn test_map_wire_canceled() {
        let trade = default_test_trade(TradeStatus::Active);
        assert_eq!(map_wire_status(&Some("canceled".to_string()), &trade), TradeStatus::Canceled);
    }

    #[test]
    fn test_map_wire_unknown_preserves() {
        let trade = default_test_trade(TradeStatus::Dispute);
        assert_eq!(map_wire_status(&Some("weird".to_string()), &trade), TradeStatus::Dispute);
    }

    #[test]
    fn test_map_wire_none_preserves() {
        let trade = default_test_trade(TradeStatus::Settled);
        assert_eq!(map_wire_status(&None, &trade), TradeStatus::Settled);
    }
}
