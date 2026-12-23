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

/// Clock-skew tolerance (seconds) between local `updated_at` and daemon relay
/// `created_at` so small NTP drift never blocks legitimate terminal reconciliation.
const RECONCILE_CLOCK_SKEW_SECS: i64 = 60;

/// Authenticate a public kind-38383 reconciliation event against the trade's
/// bound daemon pubkey and last-updated timestamp (with 60s clock-skew tolerance)
/// so spoofed or stale events cannot force an active trade into a terminal state.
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
    if event.verify().is_err() {
        return false;
    }
    let event_ts = event.created_at.as_secs() as i64;
    event_ts.saturating_add(RECONCILE_CLOCK_SKEW_SECS) >= trade.updated_at
}

/// Targeted `#d` relay reconciliation for active local trades (kind 38383) and
/// open disputes (kind 38386) on the active daemon's relays.
///
/// Called periodically from `MostroBackgroundUpkeep` (~every 5 minutes) to
/// self-heal trades whose terminal DM or dispute resolution arrived while offline.
pub async fn reconcile_active_trades_and_disputes_from_relays() {
    let Some(cfg) = super::node_config::try_get() else {
        return;
    };
    let Ok(daemon_pk) = super::helpers::parse_node_pubkey(&cfg.pubkey) else {
        return;
    };
    let Some(client) = crate::stores::nostr_client::get_client() else {
        return;
    };
    let active_order_ids: Vec<String> = trade_store::active_trades_for_daemon()
        .into_iter()
        .filter(|t| uuid::Uuid::parse_str(&t.order_id).is_ok())
        .map(|t| t.order_id)
        .take(25)
        .collect();
    let open_dispute_ids: Vec<String> = super::dispute_store::filter_for_daemon(&cfg.pubkey)
        .into_iter()
        .filter(|d| {
            matches!(
                d.status,
                super::dispute_store::DisputeStatus::Initiated
                    | super::dispute_store::DisputeStatus::InProgress
            )
        })
        .map(|d| d.dispute_id)
        .take(25)
        .collect();

    if active_order_ids.is_empty() && open_dispute_ids.is_empty() {
        return;
    }

    let mut filters = Vec::new();
    if !active_order_ids.is_empty() {
        filters.push(
            nostr::filter::Filter::new()
                .kind(nostr::event::Kind::Custom(nip69::KIND_P2P_ORDER))
                .author(daemon_pk)
                .identifiers(active_order_ids.clone())
                .limit(active_order_ids.len() * 2),
        );
    }
    if !open_dispute_ids.is_empty() {
        filters.push(
            nostr::filter::Filter::new()
                .kind(nostr::event::Kind::Custom(super::dispute_store::DISPUTE_EVENT_KIND))
                .author(daemon_pk)
                .identifiers(open_dispute_ids.clone())
                .limit(open_dispute_ids.len() * 2),
        );
    }

    let relay_urls = super::client::daemon_relay_urls();
    let target = if relay_urls.is_empty() {
        crate::stores::nostr_client::FetchTarget::Auto(filters)
    } else {
        let targets: Vec<_> = relay_urls
            .into_iter()
            .map(|u| (u, filters.clone()))
            .collect();
        crate::stores::nostr_client::FetchTarget::Targeted(targets)
    };

    if let Ok(events) = crate::stores::nostr_client::fetch_with_client(
        &client,
        target,
        crate::stores::nostr_client::FetchProfile::Slow,
    )
    .await
    {
        for event in events {
            match event.kind.as_u16() {
                nip69::KIND_P2P_ORDER => {
                    crate::stores::social::p2p_store::upsert_order_from_event(&event);
                    reconcile_order_event(&event);
                }
                super::dispute_store::DISPUTE_EVENT_KIND => {
                    if let Some(d) = super::dispute_store::parse_dispute_event(&event) {
                        super::dispute_store::upsert(d);
                    }
                }
                _ => {}
            }
        }
    }
}

fn extract_wire_status(event: &nostr::event::Event) -> Option<String> {
    event
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(|s| s.as_str()) == Some("s"))
        .and_then(|t| t.as_slice().get(1).map(|s| s.to_string()))
}

/// Map public kind-38383 status tags to local `TradeStatus`.
///
/// Only **terminal** public statuses are applied here. The daemon publishes
/// `s = "in-progress"` as soon as an order is taken — while the trade is still
/// in `WaitingBuyerInvoice`, `WaitingSellerToPay`, or `WaitingTakerBond`
/// (monotonicity rank 1). Mapping `"in-progress"` straight to `Active` (rank 2)
/// caused incoming `PayInvoice` / `AddInvoice` DMs to be rejected as backward
/// regressions, hiding the hold invoice or payout invoice prompt permanently.
/// In-flight transitions remain authoritative via authenticated private DMs.
fn map_wire_status(wire: &Option<String>, trade: &Trade) -> TradeStatus {
    let Some(status) = wire else {
        return trade.status;
    };

    match status.as_str() {
        "success" | "completed-by-admin" => TradeStatus::Success,
        "canceled" => TradeStatus::Canceled,
        "cooperatively-canceled" => TradeStatus::CooperativelyCanceled,
        "canceled-by-admin" => TradeStatus::CanceledByAdmin,
        "expired" => TradeStatus::Expired,
        // Never mutate in-flight states from coarse public tags ("pending",
        // "in-progress", or unrecognized statuses).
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
    fn test_map_wire_pending_does_not_regress_waiting_or_active_trade() {
        let active = default_test_trade(TradeStatus::Active);
        assert_eq!(map_wire_status(&Some("pending".to_string()), &active), TradeStatus::Active);
        let fiat_sent = default_test_trade(TradeStatus::FiatSent);
        assert_eq!(map_wire_status(&Some("pending".to_string()), &fiat_sent), TradeStatus::FiatSent);
        let dispute = default_test_trade(TradeStatus::Dispute);
        assert_eq!(map_wire_status(&Some("pending".to_string()), &dispute), TradeStatus::Dispute);
        let waiting = default_test_trade(TradeStatus::WaitingBuyerInvoice);
        assert_eq!(
            map_wire_status(&Some("pending".to_string()), &waiting),
            TradeStatus::WaitingBuyerInvoice
        );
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

        // Well past the 60s clock-skew tolerance (1_900 + 60 < 2_000) must be rejected.
        let stale = EventBuilder::new(Kind::from(38383), "")
            .custom_created_at(Timestamp::from(1_900))
            .finalize(&daemon)
            .unwrap();
        assert!(!verify_reconciliation_event(
            &stale,
            &trade,
            Some(&trade.daemon_pubkey),
        ));

        // Within 60s clock-skew tolerance (1_960 + 60 >= 2_000) is accepted.
        let minor_skew = EventBuilder::new(Kind::from(38383), "")
            .custom_created_at(Timestamp::from(1_960))
            .finalize(&daemon)
            .unwrap();
        assert!(verify_reconciliation_event(
            &minor_skew,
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
    fn test_map_wire_in_progress_never_jumps_waiting_trades_to_active() {
        for status in [
            TradeStatus::Pending,
            TradeStatus::WaitingBuyerInvoice,
            TradeStatus::WaitingSellerToPay,
            TradeStatus::WaitingTakerBond,
            TradeStatus::WaitingMakerBond,
        ] {
            let trade = default_test_trade(status);
            assert_eq!(
                map_wire_status(&Some("in-progress".to_string()), &trade),
                status,
                "public in-progress must not advance {status:?} to Active"
            );
        }
    }

    #[test]
    fn test_map_wire_terminal_statuses() {
        let trade = default_test_trade(TradeStatus::Active);
        assert_eq!(
            map_wire_status(&Some("completed-by-admin".to_string()), &trade),
            TradeStatus::Success
        );
        assert_eq!(
            map_wire_status(&Some("cooperatively-canceled".to_string()), &trade),
            TradeStatus::CooperativelyCanceled
        );
        assert_eq!(
            map_wire_status(&Some("canceled-by-admin".to_string()), &trade),
            TradeStatus::CanceledByAdmin
        );
        assert_eq!(
            map_wire_status(&Some("expired".to_string()), &trade),
            TradeStatus::Expired
        );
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
