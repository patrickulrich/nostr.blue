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
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Round-robin cursor so large multi-daemon active trade sets are reconciled
/// fairly across periodic ticks (5 trades per daemon per tick) without
/// starving orders beyond index 25.
static RECONCILE_CURSOR: AtomicUsize = AtomicUsize::new(0);
const RECONCILE_BATCH_PER_DAEMON: usize = 5;

/// NIP-01 parameterized replaceable tie-breaker: newest `created_at` wins;
/// on identical `created_at`, lexicographically smallest `event.id` wins.
pub(crate) fn is_newer_replaceable_event(
    candidate: &nostr::event::Event,
    existing: &nostr::event::Event,
) -> bool {
    candidate.created_at > existing.created_at
        || (candidate.created_at == existing.created_at && candidate.id < existing.id)
}

/// Deduplicate a batch of parameterized replaceable events by `(pubkey, d-tag)`
/// using the exact NIP-01 tie-breaker `(created_at DESC, event.id ASC)`.
pub(crate) fn dedup_replaceable_events(
    events: Vec<nostr::event::Event>,
) -> Vec<nostr::event::Event> {
    let mut best: HashMap<(String, String), nostr::event::Event> = HashMap::new();
    for event in events {
        let Some(d_tag) = event.tags.identifier() else {
            continue;
        };
        let key = (event.pubkey.to_hex(), d_tag.to_string());
        match best.get(&key) {
            Some(prev) if !is_newer_replaceable_event(&event, prev) => {}
            _ => {
                best.insert(key, event);
            }
        }
    }
    best.into_values().collect()
}

pub fn reconcile_order_event(event: &nostr::event::Event) -> bool {
    let order = match nip69::parse_p2p_order(event) {
        Ok(o) => o,
        Err(_) => return false,
    };

    let Some(mut trade) = trade_store::find_by_order_id(&order.order_id) else {
        return false;
    };

    if trade.status.is_terminal() {
        return false;
    }

    let expected_daemon = if !trade.daemon_pubkey.trim().is_empty() {
        Some(trade.daemon_pubkey.trim().to_string())
    } else {
        super::client::configured_daemon_pubkey().map(|pk| pk.to_hex())
    };
    if !verify_reconciliation_event(event, expected_daemon.as_deref()) {
        log::warn!(
            "Ignoring untrusted kind-38383 reconciliation event {} for trade {}",
            event.id,
            order.order_id
        );
        return false;
    }

    let wire_status = extract_wire_status(event);
    let new_status = map_wire_status(&wire_status, &trade);

    if new_status != trade.status {
        trade = trade_store::apply_status(&trade, new_status);
        if new_status == TradeStatus::CanceledByAdmin && trade.cancel_initiator.is_none() {
            trade.cancel_initiator = Some(trade_store::CancelInitiator::Admin);
        }
        trade_store::upsert(trade);
        log::info!(
            "Reconciled trade {} from public event: {:?} → {:?}",
            order.order_id,
            wire_status,
            new_status,
        );
        return true;
    }
    false
}

/// Authenticate a public kind-38383 reconciliation event strictly against the
/// trade's bound daemon pubkey and Schnorr signature.
///
/// Intentionally does NOT reject events whose `created_at` precedes local
/// `trade.updated_at`: local metadata updates (notes, UI view bumps, clock
/// skew) bump `trade.updated_at` and previously blocked legitimate terminal
/// reconciliation from daemon snapshots.
fn verify_reconciliation_event(
    event: &nostr::event::Event,
    expected_daemon_hex: Option<&str>,
) -> bool {
    let Some(expected) = expected_daemon_hex.filter(|s| !s.is_empty()) else {
        return false;
    };
    if !event.pubkey.to_hex().eq_ignore_ascii_case(expected) {
        return false;
    }
    event.verify().is_ok()
}

/// Targeted `#d` relay reconciliation for active local trades (kind 38383) across
/// ALL monitored daemons (round-robin 5 trades/daemon/tick) and open disputes
/// (kind 38386) on the active daemon's relays.
///
/// Called periodically from `MostroBackgroundUpkeep` (~every 5 minutes) to
/// self-heal trades whose terminal DM or dispute resolution arrived while offline.
pub async fn reconcile_active_trades_and_disputes_from_relays() {
    let session = crate::stores::auth_store::session_generation();
    let tick = RECONCILE_CURSOR.fetch_add(1, Ordering::Relaxed);

    // Group active UUID trades by hosting daemon so multi-daemon sessions
    // reconcile against each trade's actual daemon relays.
    let mut by_daemon: HashMap<String, (nostr::key::PublicKey, Vec<String>, Vec<String>)> =
        HashMap::new();
    for trade in trade_store::active_trades() {
        if uuid::Uuid::parse_str(&trade.order_id).is_err() {
            continue;
        }
        let Ok(resolved) = super::node_config::resolve_daemon_for_trade(&trade) else {
            continue;
        };
        let entry = by_daemon
            .entry(resolved.pubkey_hex.clone())
            .or_insert_with(|| (resolved.pubkey, resolved.config.relays.clone(), Vec::new()));
        entry.2.push(trade.order_id);
    }

    let active_cfg = super::node_config::try_get();
    let active_daemon_pk = active_cfg
        .as_ref()
        .and_then(|c| super::helpers::parse_node_pubkey(&c.pubkey).ok());
    let active_daemon_hex = active_daemon_pk.map(|pk| pk.to_hex());
    let open_dispute_ids: Vec<String> = active_daemon_hex
        .as_deref()
        .map(|pk_hex| {
            super::dispute_store::filter_for_daemon(pk_hex)
                .into_iter()
                .filter(|d| !d.status.is_terminal())
                .map(|d| d.dispute_id)
                .take(25)
                .collect()
        })
        .unwrap_or_default();

    if let (Some(dpk), Some(dhex), Some(cfg)) =
        (active_daemon_pk, active_daemon_hex.as_ref(), active_cfg.as_ref())
        && !open_dispute_ids.is_empty()
    {
        by_daemon
            .entry(dhex.clone())
            .or_insert_with(|| (dpk, cfg.relays.clone(), Vec::new()));
    }

    if by_daemon.is_empty() {
        return;
    }

    let mut reconciled_any_trade = false;
    for (daemon_hex, (daemon_pk, relays, mut order_ids)) in by_daemon {
        if !crate::stores::auth_store::session_current(session) {
            return;
        }
        order_ids.sort();
        order_ids.dedup();
        let batch_order_ids: Vec<String> = if order_ids.len() <= RECONCILE_BATCH_PER_DAEMON {
            order_ids
        } else {
            let start = (tick.saturating_mul(RECONCILE_BATCH_PER_DAEMON)) % order_ids.len();
            order_ids
                .iter()
                .cycle()
                .skip(start)
                .take(RECONCILE_BATCH_PER_DAEMON)
                .cloned()
                .collect()
        };

        let mut filters = Vec::new();
        if !batch_order_ids.is_empty() {
            filters.push(
                nostr::filter::Filter::new()
                    .kind(nostr::event::Kind::Custom(nip69::KIND_P2P_ORDER))
                    .author(daemon_pk)
                    .identifiers(batch_order_ids.clone())
                    .limit(batch_order_ids.len() * 3),
            );
        }
        if active_daemon_hex.as_deref() == Some(daemon_hex.as_str()) && !open_dispute_ids.is_empty()
        {
            filters.push(
                nostr::filter::Filter::new()
                    .kind(nostr::event::Kind::Custom(
                        super::dispute_store::DISPUTE_EVENT_KIND,
                    ))
                    .author(daemon_pk)
                    .identifiers(open_dispute_ids.clone())
                    .limit(open_dispute_ids.len() * 3),
            );
        }
        if filters.is_empty() {
            continue;
        }

        if let Ok(events) = super::client::fetch_from_daemon_relays(
            &relays,
            filters,
            crate::stores::nostr_client::FetchProfile::Slow,
        )
        .await
        {
            if !crate::stores::auth_store::session_current(session) {
                return;
            }
            for event in dedup_replaceable_events(events) {
                match event.kind.as_u16() {
                    nip69::KIND_P2P_ORDER => {
                        crate::stores::social::p2p_store::upsert_order_from_event(&event);
                        if reconcile_order_event(&event) {
                            reconciled_any_trade = true;
                        }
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

    if reconciled_any_trade && crate::stores::auth_store::session_current(session) {
        let _ = trade_store::publish().await;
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
    fn test_verify_reconciliation_authenticates_daemon_and_allows_older_local_updated_at() {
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
            Some(&trade.daemon_pubkey),
        ));

        // Legitimate daemon snapshot whose created_at predates a local metadata
        // `updated_at` bump must still be accepted for terminal reconciliation.
        let earlier_snapshot = EventBuilder::new(Kind::from(38383), "")
            .custom_created_at(Timestamp::from(1_500))
            .finalize(&daemon)
            .unwrap();
        assert!(verify_reconciliation_event(
            &earlier_snapshot,
            Some(&trade.daemon_pubkey),
        ));

        // Fail closed when expected daemon pubkey is unknown.
        assert!(!verify_reconciliation_event(&earlier_snapshot, None));
    }

    #[test]
    fn test_dedup_replaceable_events_applies_nip01_tiebreaker() {
        use nostr::event::Tag;
        let daemon = Keys::generate();
        let ev_a = EventBuilder::new(Kind::from(38383), "")
            .custom_created_at(Timestamp::from(2_000))
            .tag(Tag::parse(["d", "ord-tie"]).unwrap())
            .tag(Tag::parse(["s", "pending"]).unwrap())
            .finalize(&daemon)
            .unwrap();
        let ev_b = EventBuilder::new(Kind::from(38383), "")
            .custom_created_at(Timestamp::from(2_000))
            .tag(Tag::parse(["d", "ord-tie"]).unwrap())
            .tag(Tag::parse(["s", "canceled"]).unwrap())
            .finalize(&daemon)
            .unwrap();
        let expected_winner = if ev_a.id < ev_b.id { ev_a.id } else { ev_b.id };
        let deduped = dedup_replaceable_events(vec![ev_a.clone(), ev_b.clone()]);
        assert_eq!(deduped.len(), 1);
        assert_eq!(deduped[0].id, expected_winner);

        // Newer created_at always beats older regardless of ID.
        let ev_newer = EventBuilder::new(Kind::from(38383), "")
            .custom_created_at(Timestamp::from(2_001))
            .tag(Tag::parse(["d", "ord-tie"]).unwrap())
            .tag(Tag::parse(["s", "success"]).unwrap())
            .finalize(&daemon)
            .unwrap();
        let deduped2 = dedup_replaceable_events(vec![ev_a, ev_b, ev_newer.clone()]);
        assert_eq!(deduped2.len(), 1);
        assert_eq!(deduped2[0].id, ev_newer.id);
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
