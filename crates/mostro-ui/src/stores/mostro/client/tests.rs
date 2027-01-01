use super::*;
use crate::stores::mostro::trade_store::tests::default_test_trade;
use crate::stores::mostro::trade_store::TradeStatus;
use mostro_core::prelude::{Action as A, Payload as P, *};
use nostr::prelude::*;
use nostr_sdk::prelude::Kind as NostrKind;

const TEST_PK_HEX: &str = "82fa8cb978b43c79b2156585bac2c011176a21d2aead6d9f7c575c005be88390";

fn test_sender() -> PublicKey {
    PublicKey::from_hex(TEST_PK_HEX).unwrap()
}

#[test]
fn test_node_info_filter_shape() {
    let f = node_info_filter();
    assert!(f.kinds.is_some());
}

#[test]
fn test_order_live_filter_shape() {
    let pk = PublicKey::from_hex(TEST_PK_HEX).unwrap();
    let f = order_live_filter(pk, "test-d-tag");
    assert!(f.kinds.is_some());
}

/// Phase 1.6 (M5): `backfill_filter` must include a `since` cursor
/// (unlike `active_trade_filter` which intentionally omits it — gift
/// wrap subscriptions need `.limit(0)` instead because of NIP-59's
/// `created_at` randomization).
///
/// Phase 2d: exercises the pure `dm_backfill_filter` builder directly
/// (the public `backfill_filter` wrapper reads the GlobalSignal, which
/// isn't available in a plain `#[test]`).
#[test]
fn test_backfill_filter_has_since_cursor() {
    let pk = PublicKey::from_hex(TEST_PK_HEX).unwrap();
    let daemon = PublicKey::from_hex(
        "1111111111111111111111111111111111111111111111111111111111111111",
    )
    .unwrap();
    let last_sync = 1_700_000_000_i64; // arbitrary non-zero timestamp
    let f = dm_backfill_filter(Transport::Nip44Direct, Some(daemon), &[pk], last_sync)
        .expect("backfill filter with daemon pubkey must be Some");
    assert!(f.since.is_some(), "backfill_filter must set a since cursor");
    let since = f.since.unwrap().as_secs();
    let expected_min = (last_sync.saturating_sub(BACKFILL_SLACK_SECS)).max(0) as u64;
    assert!(
        since <= expected_min,
        "since ({since}) must be at most last_sync - BACKFILL_SLACK_SECS ({expected_min})"
    );
    assert!(
        dm_backfill_filter(Transport::Nip44Direct, None, &[pk], last_sync).is_none(),
        "v2 backfill filter must fail closed (None) without daemon pubkey"
    );
}

/// Live v2 DM filters use `.since(now - skew)` without `.limit(0)` so
/// `nostr-sdk 0.45`'s `verify_subscriptions(true)` never drops pre-EOSE events.
#[test]
fn test_dm_live_filter_v2_pins_daemon_author_and_avoids_limit_zero() {
    let trade = PublicKey::from_hex(TEST_PK_HEX).unwrap();
    let daemon = PublicKey::from_hex(
        "1111111111111111111111111111111111111111111111111111111111111111",
    )
    .unwrap();
    let f = dm_live_filter(Transport::Nip44Direct, Some(daemon), &[trade])
        .expect("v2 filter with daemon pubkey must be Some");
    let kinds = f.kinds.as_ref().expect("v2 filter must set kinds");
    assert!(
        kinds.iter().any(|k| *k == NostrKind::PrivateDirectMessage),
        "v2 filter must subscribe to kind 14"
    );
    let authors = f.authors.as_ref().expect("v2 filter must pin daemon author");
    assert!(
        authors.iter().any(|a| *a == daemon),
        "v2 filter must authors-pin the daemon pubkey (NIP-17 disambiguation)"
    );
    assert!(f.since.is_some(), "v2 live filter must set a recent since cursor");
    assert!(
        f.limit.is_none(),
        "v2 live filter must not set limit(0) under nostr-sdk 0.45 verify_subscriptions"
    );
}

/// Without a daemon pubkey, v2 live filter returns `None` (no removed NIP-59
/// GiftWrap fallback and no un-pinned kind-14 collision with NIP-17 chat).
#[test]
fn test_dm_live_filter_v2_without_daemon_returns_none() {
    let trade = PublicKey::from_hex(TEST_PK_HEX).unwrap();
    assert!(dm_live_filter(Transport::Nip44Direct, None, &[trade]).is_none());
}

/// Fix 2 regression test: `AdminSettled` must map to `Settled` (not
/// `Success`), so that a subsequent `PaymentFailed` from the daemon's
/// `do_payment` step can still transition the trade correctly. If we
/// jumped straight to terminal `Success`, the `PaymentFailed` would be
/// silently dropped by the terminal-status guard.
#[test]
fn test_admin_settled_maps_to_settled_not_success() {
    let mut trade = default_test_trade(TradeStatus::Dispute);
    let my_pk = "deadbeef".to_string();

    let (status, _) =
        apply_mostro_action_from(
            &mut trade,
            A::AdminSettled,
            &None,
            test_sender(),
            &test_sender(),
            &my_pk,
        );
    assert_eq!(status, Some(TradeStatus::Settled));
    assert!(!trade.status.is_terminal(), "Settled must not be terminal");

    // Now feed a PaymentFailed payload — it must still be applied.
    let pf_info = mostro_core::prelude::PaymentFailedInfo::new(2, 60);
    let (status2, _) = apply_mostro_action_from(
        &mut trade,
        A::PaymentFailed,
        &Some(P::PaymentFailed(pf_info)),
        test_sender(),
        &test_sender(),
        &my_pk,
    );
    assert_eq!(status2, Some(TradeStatus::PaymentFailed));
}

/// Regression test: the daemon sends `Rate` to the seller after
/// `HoldInvoicePaymentSettled` but never sends `PurchaseCompleted`
/// to the seller. `Rate` arriving while `Settled` must infer
/// `Success` so the seller's trade doesn't get stuck.
#[test]
fn test_rate_advances_settled_to_success() {
    let mut trade = default_test_trade(TradeStatus::Settled);
    let my_pk = "deadbeef".to_string();

    let (status, _) =
        apply_mostro_action_from(
            &mut trade,
            A::Rate,
            &None,
            test_sender(),
            &test_sender(),
            &my_pk,
        );
    assert_eq!(status, Some(TradeStatus::Success));
}

/// Regression test: `Rate` arriving while already at `Success`
/// (buyer path via `PurchaseCompleted`) must be a status no-op.
#[test]
fn test_rate_does_not_regress_from_success() {
    let mut trade = default_test_trade(TradeStatus::Success);
    let my_pk = "deadbeef".to_string();

    let (status, _) =
        apply_mostro_action_from(
            &mut trade,
            A::Rate,
            &None,
            test_sender(),
            &test_sender(),
            &my_pk,
        );
    assert_eq!(status, None);
}

/// Fix 3 regression test: `BuyerInvoiceAccepted` is a pure ack and
/// must not change status or stash a hold invoice, even if a stray
/// `PaymentRequest` payload arrives with it.
#[test]
fn test_buyer_invoice_accepted_is_no_op() {
    let mut trade = default_test_trade(TradeStatus::Active);
    let my_pk = "deadbeef".to_string();
    let payload = Some(P::PaymentRequest(None, "lnbc1stub".to_string(), None));

    let original_status = trade.status;
    let (status, _) = apply_mostro_action_from(
        &mut trade,
        A::BuyerInvoiceAccepted,
        &payload,
        test_sender(),
        &test_sender(),
        &my_pk,
    );
    assert!(status.is_none(), "BuyerInvoiceAccepted must not change status");
    assert_eq!(trade.status, original_status);
    assert!(
        trade.pending_hold_invoice.is_none(),
        "BuyerInvoiceAccepted must not stash a hold invoice"
    );
}

#[test]
fn test_post_retry_add_invoice_recovers_from_settled_or_success_and_pay_bond_migrates_uuid() {
    let mut trade = default_test_trade(TradeStatus::Success);
    let my_pk = "deadbeef".to_string();
    let (status, _) = apply_mostro_action_from(
        &mut trade,
        A::AddInvoice,
        &None,
        test_sender(),
        &test_sender(),
        &my_pk,
    );
    assert_eq!(
        status,
        Some(TradeStatus::PaymentFailed),
        "DM Action::AddInvoice after Success must recover into PaymentFailed"
    );

    // PayBondInvoice carrying an order UUID must migrate placeholder maker-{N} -> UUID.
    let mut placeholder = default_test_trade(TradeStatus::Pending);
    placeholder.role = super::super::trade_store::TradeRole::Maker;
    placeholder.order_id = "maker-7".to_string();
    placeholder.d_tag = String::new();
    let real_uuid = uuid::Uuid::new_v4();
    let so = mostro_core::order::SmallOrder {
        id: Some(real_uuid),
        ..Default::default()
    };
    let payload = Some(P::PaymentRequest(
        Some(so),
        "lnbc1bondstub".to_string(),
        None,
    ));
    let (bond_status, _) = apply_mostro_action_from(
        &mut placeholder,
        A::PayBondInvoice,
        &payload,
        test_sender(),
        &test_sender(),
        &my_pk,
    );
    assert_eq!(bond_status, Some(TradeStatus::WaitingMakerBond));
    assert_eq!(placeholder.order_id, real_uuid.to_string());
    assert_eq!(placeholder.d_tag, real_uuid.to_string());
}

/// `AddInvoice` (server-push carrying `Payload::Order`) should transition to
/// `WaitingBuyerInvoice` without clobbering `pending_hold_invoice` (which is
/// reserved for seller hold/bond invoices).
#[test]
fn test_add_invoice_still_transitions() {
    let mut trade = default_test_trade(TradeStatus::Pending);
    let my_pk = "deadbeef".to_string();
    let payload = Some(P::Order(mostro_core::order::SmallOrder::default()));

    let (status, _) =
        apply_mostro_action_from(
            &mut trade,
            A::AddInvoice,
            &payload,
            test_sender(),
            &test_sender(),
            &my_pk,
        );
    assert_eq!(status, Some(TradeStatus::WaitingBuyerInvoice));
    assert!(
        trade.pending_hold_invoice.is_none(),
        "AddInvoice must not overwrite seller pending_hold_invoice"
    );
}

/// Phase 1.1 (C1) regression: `AdminTookDispute` must source the solver
/// pubkey from `Payload::Peer.pubkey`, NOT from the gift-wrap `sender`
/// (which is the daemon). Using the daemon's pubkey would derive the
/// admin-shared-key against the wrong pubkey and the dispute chat would
/// never decrypt.
#[test]
fn test_admin_took_dispute_extracts_solver_from_peer_payload() {
    let mut trade = default_test_trade(TradeStatus::Dispute);
    let my_pk = "deadbeef".to_string();

    // Daemon sender pubkey (what was previously used incorrectly).
    let daemon_sender = test_sender();

    // Solver pubkey is DIFFERENT from the daemon sender.
    let solver_hex = "1111111111111111111111111111111111111111111111111111111111111111";
    let solver_pk = PublicKey::from_hex(solver_hex).unwrap();
    let peer_payload = Some(P::Peer(mostro_core::prelude::Peer::new(
        solver_hex.to_string(),
        None,
    )));

    let (status, _) = apply_mostro_action_from(
        &mut trade,
        A::AdminTookDispute,
        &peer_payload,
        daemon_sender,
        &daemon_sender,
        &my_pk,
    );

    assert_eq!(status, Some(TradeStatus::Dispute));
    assert_eq!(
        trade.solver_pubkey.as_deref(),
        Some(solver_pk.to_hex().as_str()),
        "solver_pubkey must come from Payload::Peer, not from gift-wrap sender"
    );
    assert_ne!(
        trade.solver_pubkey.as_deref(),
        Some(daemon_sender.to_hex().as_str()),
        "solver_pubkey must NOT equal the daemon gift-wrap sender"
    );
}

/// Phase 1.1 (C1) regression: when the `Payload::Peer` is absent (e.g.
/// older daemon or malformed event), `solver_pubkey` should be left
/// untouched rather than filled with the daemon's pubkey.
#[test]
fn test_admin_took_dispute_without_peer_payload_leaves_solver_unset() {
    let mut trade = default_test_trade(TradeStatus::Dispute);
    // Pre-set solver to verify it isn't overwritten with daemon's pubkey.
    let pre_existing = "2222222222222222222222222222222222222222222222222222222222222222";
    trade.solver_pubkey = Some(pre_existing.to_string());
    let my_pk = "deadbeef".to_string();

    let (status, _) =
        apply_mostro_action_from(
            &mut trade,
            A::AdminTookDispute,
            &None,
            test_sender(),
            &test_sender(),
            &my_pk,
        );

    assert_eq!(status, Some(TradeStatus::Dispute));
    assert_eq!(
        trade.solver_pubkey.as_deref(),
        Some(pre_existing),
        "solver_pubkey must be preserved (not overwritten with daemon sender)"
    );
}

/// Phase 2.1 (C2) regression: cross-rank transitions that ARE on the
/// exception list (Dispute, CancelPending, PaymentFailed,
/// CooperativelyCanceled, CanceledByAdmin) must NOT be silently
/// dropped when arriving from a higher-rank state.
///
/// The previous local guard in `apply_mostro_action` lacked the
/// exception list and blocked e.g. `FiatSent` (rank 3) → `Dispute`
/// (rank 2), leaving the user stuck in `FiatSent` after they opened a
/// dispute.
#[test]
fn test_dispute_from_fiat_sent_is_allowed() {
    let mut trade = default_test_trade(TradeStatus::FiatSent);
    let my_pk = "deadbeef".to_string();

    // Daemon sends `DisputeInitiatedByPeer` while we're in FiatSent.
    let (status, _) = apply_mostro_action_from(
        &mut trade,
        A::DisputeInitiatedByPeer,
        &None,
        test_sender(),
        &test_sender(),
        &my_pk,
    );
    assert_eq!(
        status,
        Some(TradeStatus::Dispute),
        "Dispute must be reachable from FiatSent (exception list)"
    );
}

/// Phase 2.1 (C2) regression: `CooperativeCancelInitiatedByPeer`
/// arriving while the trade is `FiatSent` must transition to
/// `CancelPending`. Previously the local guard blocked this because
/// rank 3 (FiatSent) → rank 2 (CancelPending) was treated as a
/// regression.
#[test]
fn test_cooperative_cancel_from_fiat_sent_is_allowed() {
    let mut trade = default_test_trade(TradeStatus::FiatSent);
    let my_pk = "deadbeef".to_string();

    let (status, _) = apply_mostro_action_from(
        &mut trade,
        A::CooperativeCancelInitiatedByPeer,
        &None,
        test_sender(),
        &test_sender(),
        &my_pk,
    );
    assert_eq!(
        status,
        Some(TradeStatus::CancelPending),
        "CancelPending must be reachable from FiatSent (exception list)"
    );
}

/// Phase 2.1 (C2) regression: transitions NOT on the exception list
/// still get blocked. E.g., a stale relay replay of `Pending` (rank 0)
/// after the trade is already `Active` (rank 2) should be dropped.
#[test]
fn test_backward_regression_still_blocked() {
    // Pending is NOT on the exception list and rank 0 < Active rank 2.
    // We don't have a direct Action that maps to Pending in
    // apply_mostro_action, but we can verify the predicate directly.
    use super::super::trade_store::is_status_transition_allowed;
    assert!(
        !is_status_transition_allowed(&TradeStatus::Active, &TradeStatus::Pending),
        "non-exception regression must still be blocked"
    );
    // Sanity: same transition with CancelPending target IS allowed.
    assert!(
        is_status_transition_allowed(&TradeStatus::Active, &TradeStatus::CancelPending),
        "CancelPending is on the exception list and must be allowed"
    );
}

/// M3/H11 regression: `InvoiceUpdated` confirms the buyer's replacement payout
/// invoice (`my_payout_invoice`), NEVER mutates seller `pending_hold_invoice`,
/// clears stale `payment_failed_reason`, and recovers `PaymentFailed → Settled`.
#[test]
fn test_invoice_updated_mutates_without_status_change() {
    let mut trade = default_test_trade(TradeStatus::WaitingBuyerInvoice);
    trade.pending_hold_invoice = Some("lnbc1hold_untouched".to_string());
    let original = trade.clone();
    let payload = Some(P::PaymentRequest(None, "lnbc1new".to_string(), None));
    let (status, toast) = apply_mostro_action_from(
        &mut trade,
        A::InvoiceUpdated,
        &payload,
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert!(status.is_none());
    assert!(!toast.is_empty(), "InvoiceUpdated produces a toast");
    assert_ne!(trade, original, "trade must differ after mutation");
    assert_eq!(
        trade.pending_hold_invoice.as_deref(),
        Some("lnbc1hold_untouched"),
        "InvoiceUpdated must NEVER overwrite seller pending_hold_invoice"
    );
    assert_eq!(trade.my_payout_invoice.as_deref(), Some("lnbc1new"));

    // On PaymentFailed, InvoiceUpdated promotes staged pending_payout_invoice,
    // clears payment_failed_* diagnostics, and transitions back to Settled.
    let mut failed = default_test_trade(TradeStatus::PaymentFailed);
    failed.my_payout_invoice = Some("lnbc1old_failed".to_string());
    failed.pending_payout_invoice = Some("lnbc1fresh_replacement".to_string());
    failed.payment_failed_reason = Some("no-route".to_string());
    failed.payment_failed_attempts = Some(3);
    let (rec_status, _) = apply_mostro_action_from(
        &mut failed,
        A::InvoiceUpdated,
        &None,
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert_eq!(rec_status, Some(TradeStatus::Settled));
    assert_eq!(
        failed.my_payout_invoice.as_deref(),
        Some("lnbc1fresh_replacement")
    );
    assert!(failed.pending_payout_invoice.is_none());
    assert!(failed.payment_failed_reason.is_none());
    assert!(failed.payment_failed_attempts.is_none());
}

/// Fix 3 regression: AddBondInvoice WITHOUT BondPayoutRequest returns
/// role-specific bond status. A taker gets WaitingTakerBond.
#[test]
fn test_add_bond_invoice_regular_returns_waiting_bond() {
    let mut trade = default_test_trade(TradeStatus::Pending);
    let (status, _) =
        apply_mostro_action_from(
            &mut trade,
            A::AddBondInvoice,
            &None,
            test_sender(),
            &test_sender(),
            "deadbeef",
        );
    // default_test_trade uses TradeRole::Taker, so we expect WaitingTakerBond.
    assert_eq!(status, Some(TradeStatus::WaitingTakerBond));
    assert!(trade.needs_bond_invoice);
    assert!(
        !trade.needs_bond_payout,
        "regular bond must not set payout flag"
    );
}

/// Fix 3 regression: BondPayoutCompleted clears both flags.
#[test]
fn test_bond_payout_completed_clears_flags() {
    let mut trade = default_test_trade(TradeStatus::CanceledByAdmin);
    trade.needs_bond_payout = true;
    trade.needs_bond_invoice = true;
    let (status, _) = apply_mostro_action_from(
        &mut trade,
        A::BondPayoutCompleted,
        &None,
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert!(status.is_none());
    assert!(!trade.needs_bond_payout);
    assert!(!trade.needs_bond_invoice);
}

// Fix 3: BondSlashed and AddBondInvoice(BondPayoutRequest) set
// needs_bond_payout + needs_bond_invoice. These code paths call
// `platform::timestamp::now_secs()` and `node_config::try_get()`,
// which require a Dioxus/WASM runtime and cannot be unit-tested on
// the host target. The logic is verified by the inverse test
// (BondPayoutCompleted clears the flags) and by the integration with
// Fix 1's `trade != trade_before` persistence check.

// ── Mutation leak regression tests ──────────────────────────────
// These verify that rejected transitions (where the monotonicity
// guard returns false) roll back ALL side-effect mutations via the
// snapshot/restore mechanism, not just the status change.

/// Regression: `AddInvoice` arriving on a terminal (`Success`)
/// trade must NOT stash `pending_hold_invoice`. Before the fix,
/// the mutation leaked even though the status transition was
/// rejected by the guard.
#[test]
fn rejected_addinvoice_on_terminal_restores_pending_hold_invoice() {
    let mut trade = default_test_trade(TradeStatus::Success);
    assert!(trade.pending_hold_invoice.is_none());

    let payload = Some(P::PaymentRequest(None, "lnbc1stale".to_string(), None));
    let (status, _) =
        apply_mostro_action_from(
            &mut trade,
            A::AddInvoice,
            &payload,
            test_sender(),
            &test_sender(),
            "deadbeef",
        );

    assert!(status.is_none(), "status must be None (rejected by guard)");
    assert_eq!(
        trade.status,
        TradeStatus::Success,
        "terminal status must be unchanged"
    );
    assert!(
        trade.pending_hold_invoice.is_none(),
        "pending_hold_invoice must be rolled back, not leaked"
    );
}

/// Regression (`H2` + `P2-28`): valid `AddInvoice(Order)` must NEVER clobber
/// `pending_hold_invoice`, and hostile/forked daemon `AddInvoice(PaymentRequest)`
/// must fail closed without mutating `buyer_net_sats`, `status`, or `pending_hold_invoice`.
#[test]
fn accepted_addinvoice_order_preserves_hold_invoice_and_payment_request_is_rejected() {
    let mut trade = default_test_trade(TradeStatus::Pending);
    trade.pending_hold_invoice = Some("lnbc1existing_hold".to_string());
    trade.fixed_price_sats = Some(100_000);
    trade.sats_amount = Some(100_000);
    trade.daemon_fee_rate = Some(0.006);

    // Hostile/forked daemon smuggling a lowball quote inside `Payload::PaymentRequest`
    // MUST fail closed and leave trade state completely untouched (`P2-28`).
    let forged_order = mostro_core::order::SmallOrder {
        id: uuid::Uuid::parse_str(&trade.order_id).ok(),
        amount: 10_000,
        ..Default::default()
    };
    let smuggled = Some(P::PaymentRequest(
        Some(forged_order),
        "lnbc1buyer_req".to_string(),
        None,
    ));
    let (rejected_status, rejected_toasts) = apply_mostro_action_from(
        &mut trade,
        A::AddInvoice,
        &smuggled,
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert_eq!(rejected_status, None, "AddInvoice(PaymentRequest) must be rejected");
    assert_eq!(trade.status, TradeStatus::Pending);
    assert_eq!(trade.buyer_net_sats, None, "smuggled quote must not set buyer_net_sats");
    assert_eq!(trade.pending_hold_invoice.as_deref(), Some("lnbc1existing_hold"));
    assert!(!rejected_toasts.is_empty());

    // Legitimate daemon `AddInvoice(Payload::Order)` with valid net sats transitions
    // cleanly without touching `pending_hold_invoice`.
    let valid_order = mostro_core::order::SmallOrder {
        id: uuid::Uuid::parse_str(&trade.order_id).ok(),
        amount: 99_700,
        ..Default::default()
    };
    let (status, _) = apply_mostro_action_from(
        &mut trade,
        A::AddInvoice,
        &Some(P::Order(valid_order)),
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert_eq!(status, Some(TradeStatus::WaitingBuyerInvoice));
    assert_eq!(trade.buyer_net_sats, Some(99_700));
    assert_eq!(
        trade.pending_hold_invoice.as_deref(),
        Some("lnbc1existing_hold"),
        "AddInvoice must never clobber pending_hold_invoice"
    );
}

/// Regression: `PayInvoice` arriving on a terminal trade must NOT
/// stash `pending_hold_invoice`.
#[test]
fn rejected_payinvoice_on_terminal_restores_pending_hold_invoice() {
    let mut trade = default_test_trade(TradeStatus::Success);
    let payload = Some(P::PaymentRequest(None, "lnbc1stale".to_string(), None));

    let (status, _) =
        apply_mostro_action_from(
            &mut trade,
            A::PayInvoice,
            &payload,
            test_sender(),
            &test_sender(),
            "deadbeef",
        );

    assert!(status.is_none());
    assert!(
        trade.pending_hold_invoice.is_none(),
        "pending_hold_invoice must be rolled back"
    );
}

/// Accepted transitions (where the guard allows the new status)
/// must still apply side-effect mutations. This is the positive
/// counterpart to the rollback tests — ensuring the snapshot
/// mechanism doesn't suppress valid mutations.
#[test]
fn accepted_payinvoice_preserves_pending_hold_invoice() {
    let mut trade = default_test_trade(TradeStatus::Pending);
    let payload = Some(P::PaymentRequest(None, "lnbc1valid".to_string(), None));

    let (status, _) =
        apply_mostro_action_from(
            &mut trade,
            A::PayInvoice,
            &payload,
            test_sender(),
            &test_sender(),
            "deadbeef",
        );

    assert_eq!(status, Some(TradeStatus::WaitingSellerToPay));
    assert_eq!(
        trade.pending_hold_invoice.as_deref(),
        Some("lnbc1valid"),
        "accepted PayInvoice transition must preserve pending_hold_invoice"
    );
}

#[test]
fn test_seller_rate_advances_fiat_sent_to_success_and_settled_blocks_dispute_regression() {
    // Seller whose `HoldInvoicePaymentSettled` was reordered behind `Rate`.
    let mut seller = default_test_trade(TradeStatus::FiatSent);
    seller.kind = "sell".to_string();
    seller.role = super::super::trade_store::TradeRole::Maker;
    assert!(seller.is_seller());
    let (st, _) = apply_mostro_action_from(
        &mut seller,
        A::Rate,
        &None,
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert_eq!(st, Some(TradeStatus::Success));

    // Buyer in FiatSent should NOT jump straight to Success on Rate alone.
    let mut buyer = default_test_trade(TradeStatus::FiatSent);
    buyer.kind = "sell".to_string();
    buyer.role = super::super::trade_store::TradeRole::Taker;
    assert!(!buyer.is_seller());
    let (bst, _) = apply_mostro_action_from(
        &mut buyer,
        A::Rate,
        &None,
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert_eq!(bst, None);

    // Settled and PaymentFailed must not regress to Dispute or CancelPending.
    use super::super::trade_store::is_status_transition_allowed;
    assert!(!is_status_transition_allowed(&TradeStatus::Settled, &TradeStatus::Dispute));
    assert!(!is_status_transition_allowed(&TradeStatus::Settled, &TradeStatus::CancelPending));
    assert!(!is_status_transition_allowed(&TradeStatus::PaymentFailed, &TradeStatus::Dispute));
    assert!(!is_status_transition_allowed(&TradeStatus::PaymentFailed, &TradeStatus::CancelPending));
}

/// Regression: `FiatSentOk` arriving on a terminal trade must NOT
/// set `counterparty_pubkey` or `fiat_was_sent`.
#[test]
fn rejected_fiatsentok_on_terminal_restores_counterparty() {
    let mut trade = default_test_trade(TradeStatus::Canceled);
    assert!(trade.counterparty_pubkey.is_none());
    assert!(!trade.fiat_was_sent);

    let peer = mostro_core::prelude::Peer::new("abc123".to_string(), None);
    let payload = Some(P::Peer(peer));

    let (status, _) =
        apply_mostro_action_from(
            &mut trade,
            A::FiatSentOk,
            &payload,
            test_sender(),
            &test_sender(),
            "deadbeef",
        );

    assert!(status.is_none(), "Canceled is terminal — must reject");
    assert!(
        trade.counterparty_pubkey.is_none(),
        "counterparty_pubkey must be rolled back"
    );
    assert!(
        !trade.fiat_was_sent,
        "fiat_was_sent must be rolled back"
    );
}

/// Regression for Bug #1: `AddBondInvoice` (non-payout) must return
/// a role-specific bond status — `WaitingMakerBond` for makers and
/// `WaitingTakerBond` for takers — NOT the generic `WaitingBond`.
/// Previously the inline `trade_detail.rs` handler returned
/// `WaitingBond`, causing the displayed status to differ depending
/// on which subscription (page vs background monitor) delivered
/// the event first.
#[test]
fn test_add_bond_invoice_regular_returns_role_specific_bond_status() {
    use crate::stores::mostro::trade_store::TradeRole;

    // Taker role: expect WaitingTakerBond.
    let mut trade_taker = default_test_trade(TradeStatus::Pending);
    trade_taker.role = TradeRole::Taker;
    let (status_taker, _) = apply_mostro_action_from(
        &mut trade_taker,
        A::AddBondInvoice,
        &None,
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert_eq!(
        status_taker,
        Some(TradeStatus::WaitingTakerBond),
        "taker must get WaitingTakerBond, not generic WaitingBond"
    );

    // Maker role: expect WaitingMakerBond.
    let mut trade_maker = default_test_trade(TradeStatus::Pending);
    trade_maker.role = TradeRole::Maker;
    let (status_maker, _) = apply_mostro_action_from(
        &mut trade_maker,
        A::AddBondInvoice,
        &None,
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert_eq!(
        status_maker,
        Some(TradeStatus::WaitingMakerBond),
        "maker must get WaitingMakerBond, not generic WaitingBond"
    );
}

/// Regression for Bug #3: `AdminSettled` must map to non-terminal
/// `Settled` (NOT `Success`), so that a subsequent `PaymentFailed`
/// from the daemon's `do_payment` step can still transition the
/// trade correctly. If we jumped straight to terminal `Success`,
/// the `PaymentFailed` would be silently dropped by the
/// terminal-status guard.
#[test]
fn test_payment_failed_after_admin_settled_keeps_non_terminal() {
    let mut trade = default_test_trade(TradeStatus::Dispute);
    let my_pk = "deadbeef".to_string();

    let (status, _) = apply_mostro_action_from(
        &mut trade,
        A::AdminSettled,
        &None,
        test_sender(),
        &test_sender(),
        &my_pk,
    );
    assert_eq!(status, Some(TradeStatus::Settled));
    assert!(!trade.status.is_terminal(), "Settled must not be terminal");

    // Now feed a PaymentFailed payload — it must still be applied.
    let pf_info = mostro_core::prelude::PaymentFailedInfo::new(2, 60);
    let (status2, _) = apply_mostro_action_from(
        &mut trade,
        A::PaymentFailed,
        &Some(P::PaymentFailed(pf_info)),
        test_sender(),
        &test_sender(),
        &my_pk,
    );
    assert_eq!(status2, Some(TradeStatus::PaymentFailed));
}

/// Conformance: every inbound `Action` that `apply_mostro_action`
/// handles must produce a deterministic `Option<TradeStatus>` for a
/// given starting status. This locks down the migration from the
/// duplicated inline match in `trade_detail.rs`; future drift
/// fails this test.
#[test]
fn test_conformance_every_action_status_matches_golden_table() {
    // We exercise each action from a `Pending` starting status and
    // assert the resulting status. Actions that return `None` from
    // `apply_mostro_action` (pure side-effects, no status transition)
    // are listed as `None`.
    //
    // Note: actions that read GlobalSignals (RateReceived via i18n,
    // CantDo via helpers::cant_do_message, BondSlashed via
    // node_config) are excluded — they require a Dioxus runtime
    // and are tested separately.
    let cases: Vec<(A, Option<P>, Option<TradeStatus>)> = vec![
        // Actions that don't transition from Pending (return None).
        (A::BuyerInvoiceAccepted, None, None),
        (A::TradePubkey, None, None),
        // Actions that DO transition from Pending.
        (A::PayInvoice, Some(P::PaymentRequest(None, "lnbc1x".into(), None)), Some(TradeStatus::WaitingSellerToPay)),
        (A::AddInvoice, Some(P::Order(mostro_core::order::SmallOrder::default())), Some(TradeStatus::WaitingBuyerInvoice)),
        (A::WaitingSellerToPay, None, Some(TradeStatus::WaitingSellerToPay)),
        (A::WaitingBuyerInvoice, None, Some(TradeStatus::WaitingBuyerInvoice)),
    ];

    for (action, payload, expected) in cases {
        let mut trade = default_test_trade(TradeStatus::Pending);
        let label = format!("{action:?}");
        let (actual, _toasts) =
            apply_mostro_action_from(
                &mut trade,
                action,
                &payload,
                test_sender(),
                &test_sender(),
                "deadbeef",
            );
        assert_eq!(
            actual, expected,
            "conformance violation for action {label} from Pending with payload {payload:?}"
        );
    }
}

// ── S2: Mostro responses must come from the daemon ──────────────
// The daemon signs every seal with its single keypair. An envelope
// from any other key — however well-formed — must be refused before
// its action or payload reaches trade state.

/// A key that is NOT the daemon: stands in for an attacker (or a
/// malicious relay) crafting envelopes addressed to one of our trade
/// keys.
const IMPOSTOR_PK_HEX: &str = "1111111111111111111111111111111111111111111111111111111111111111";

fn impostor() -> PublicKey {
    PublicKey::from_hex(IMPOSTOR_PK_HEX).unwrap()
}

/// A daemon-shaped `PayInvoice` carrying a hold invoice: exactly what a
/// forger would send to make the user pay an attacker's invoice.
fn pay_invoice_message(bolt11: &str) -> mostro_core::prelude::Message {
    mostro_core::prelude::Message::new_order(
        None,
        Some(1),
        Some(0),
        A::PayInvoice,
        Some(P::PaymentRequest(None, bolt11.to_string(), None)),
    )
}

/// Wrap `message` for `receiver` on `transport`, with `sender` in both
/// key roles (the daemon's single-keypair shape).
async fn wrap_for(
    transport: Transport,
    sender: &nostr::key::Keys,
    receiver: PublicKey,
    message: &mostro_core::prelude::Message,
    signed: bool,
) -> Event {
    mostro_core::transport::wrap_message_with(
        transport,
        message,
        sender,
        sender,
        receiver,
        WrapOptions {
            pow: 0,
            expiration: None,
            signed,
        },
    )
    .await
    .expect("wrap")
}

/// Pure gate: both the seal signer and the rumor author must be the
/// expected key; either one being foreign is a refusal.
#[test]
fn test_is_daemon_message_requires_seal_and_rumor_from_daemon() {
    let daemon = test_sender();
    let other = impostor();
    let base = UnwrappedMessage::new(
        pay_invoice_message("lnbc1x"),
        daemon,
        daemon,
        Timestamp::from(0),
    );
    assert!(is_daemon_message(&base, &daemon));
    assert!(!is_daemon_message(&base, &other), "wrong expected key");
    let foreign_seal = UnwrappedMessage::new(
        pay_invoice_message("lnbc1x"),
        daemon,
        other,
        Timestamp::from(0),
    );
    assert!(!is_daemon_message(&foreign_seal, &daemon), "foreign seal signer");
    let foreign_rumor = UnwrappedMessage::new(
        pay_invoice_message("lnbc1x"),
        other,
        daemon,
        Timestamp::from(0),
    );
    assert!(!is_daemon_message(&foreign_rumor, &daemon), "foreign rumor author");
}

/// Gift-wrap (v1): a `PayInvoice` sealed by a non-daemon key is refused
/// Verify that forged kind-14 envelopes from a non-daemon sender are refused
/// while the identical message sealed by the daemon is accepted.
#[tokio::test]
async fn test_forged_envelope_from_non_daemon_is_refused() {
    let trade_keys = nostr::key::Keys::generate();
    let daemon = nostr::key::Keys::generate();
    let attacker = nostr::key::Keys::generate();
    let expected_daemon = daemon.public_key();

    let forged = wrap_for(
        Transport::Nip44Direct,
        &attacker,
        trade_keys.public_key(),
        &pay_invoice_message("lnbc1evil"),
        true,
    )
    .await;
    assert!(
        unwrap_mostro_response_from(&forged, &trade_keys, &expected_daemon)
            .await
            .is_err(),
        "forged envelope must be refused"
    );

    let unchecked = mostro_core::transport::unwrap_incoming(&forged, &trade_keys)
        .await
        .expect("forged envelope is structurally valid")
        .expect("addressed to this trade key");
    assert_eq!(unchecked.identity, attacker.public_key());
    assert!(!is_daemon_message(&unchecked, &expected_daemon));

    let legit = wrap_for(
        Transport::Nip44Direct,
        &daemon,
        trade_keys.public_key(),
        &pay_invoice_message("lnbc1real"),
        false,
    )
    .await;
    let unwrapped = unwrap_mostro_response_from(&legit, &trade_keys, &expected_daemon)
        .await
        .expect("daemon envelope must be accepted")
        .expect("addressed to this trade key");
    assert_eq!(unwrapped.message.inner_action(), Some(A::PayInvoice));
    assert_eq!(unwrapped.identity, expected_daemon);
    assert_eq!(unwrapped.sender, expected_daemon);
}

/// NIP-44 direct (v2): same contract on the kind-14 transport.
#[tokio::test]
async fn test_forged_nip44_direct_from_non_daemon_is_refused() {
    let trade_keys = nostr::key::Keys::generate();
    let daemon = nostr::key::Keys::generate();
    let attacker = nostr::key::Keys::generate();
    let expected_daemon = daemon.public_key();

    let forged = wrap_for(
        Transport::Nip44Direct,
        &attacker,
        trade_keys.public_key(),
        &pay_invoice_message("lnbc1evil"),
        true,
    )
    .await;
    assert_eq!(forged.kind, NostrKind::PrivateDirectMessage);
    assert!(
        unwrap_mostro_response_from(&forged, &trade_keys, &expected_daemon)
            .await
            .is_err(),
        "forged kind-14 from a non-daemon author must be refused"
    );

    let legit = wrap_for(
        Transport::Nip44Direct,
        &daemon,
        trade_keys.public_key(),
        &pay_invoice_message("lnbc1real"),
        false,
    )
    .await;
    let unwrapped = unwrap_mostro_response_from(&legit, &trade_keys, &expected_daemon)
        .await
        .expect("daemon kind-14 must be accepted")
        .expect("addressed to this trade key");
    assert_eq!(unwrapped.message.inner_action(), Some(A::PayInvoice));
    assert_eq!(unwrapped.identity, expected_daemon);
    assert_eq!(unwrapped.sender, expected_daemon);
}

/// Defense-in-depth: the action applier itself refuses a non-daemon
/// sender and leaves the trade byte-for-byte unchanged — a forged
/// `PayInvoice` never stashes its invoice.
#[test]
fn test_apply_mostro_action_from_refuses_non_daemon_sender() {
    let mut trade = default_test_trade(TradeStatus::Pending);
    let before = trade.clone();
    let payload = Some(P::PaymentRequest(None, "lnbc1evil".to_string(), None));

    let (status, toasts) = apply_mostro_action_from(
        &mut trade,
        A::PayInvoice,
        &payload,
        impostor(),
        &test_sender(),
        "deadbeef",
    );
    assert_eq!(status, None, "forged action must not change status");
    assert!(toasts.is_empty(), "forged action must not surface a toast");
    assert_eq!(trade, before, "forged action must not mutate the trade");
    assert!(
        trade.pending_hold_invoice.is_none(),
        "forged invoice must never be stashed"
    );
}

/// Positive counterpart: the same action from the daemon is applied.
#[test]
fn test_apply_mostro_action_from_accepts_daemon_sender() {
    let mut trade = default_test_trade(TradeStatus::Pending);
    let payload = Some(P::PaymentRequest(None, "lnbc1real".to_string(), None));

    let (status, _) = apply_mostro_action_from(
        &mut trade,
        A::PayInvoice,
        &payload,
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert_eq!(status, Some(TradeStatus::WaitingSellerToPay));
    assert_eq!(trade.pending_hold_invoice.as_deref(), Some("lnbc1real"));
}

#[test]
fn test_payment_failed_reason_stored_and_guided() {
    let mut trade = default_test_trade(TradeStatus::Settled);
    let mut info = PaymentFailedInfo::new(3, 60);
    info.reason = Some(mostro_core::message::PaymentFailedReason::NoRoute);
    let payload = Some(P::PaymentFailed(info));

    let (status, toasts) = apply_mostro_action_from(
        &mut trade,
        A::PaymentFailed,
        &payload,
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert_eq!(status, Some(TradeStatus::PaymentFailed));
    assert_eq!(trade.payment_failed_attempts, Some(3));
    assert_eq!(trade.payment_failed_retries_interval, Some(60));
    assert_eq!(trade.payment_failed_reason.as_deref(), Some("no-route"));
    assert!(payment_failed_code_guidance("no-route").is_some());
    assert!(!toasts.is_empty());
}

#[test]
fn test_purchase_completed_stores_payout_proof() {
    let mut trade = default_test_trade(TradeStatus::Settled);
    let proof = mostro_core::message::PayoutProof {
        payment_request: "lnbc100n1proof".to_string(),
        preimage: "aa".repeat(32),
        amount: 21_000,
    };
    let payload = Some(P::PayoutProof(proof));

    let (status, _) = apply_mostro_action_from(
        &mut trade,
        A::PurchaseCompleted,
        &payload,
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert_eq!(status, Some(TradeStatus::Success));
    let stored = trade.payout_proof.expect("payout proof must be stored");
    assert_eq!(stored.payment_request, "lnbc100n1proof");
    assert_eq!(stored.preimage, "aa".repeat(32));
    assert_eq!(stored.amount, 21_000);
}

#[test]
fn test_bond_slashed_is_forfeiture_notice_not_payout_claim() {
    let mut trade = default_test_trade(TradeStatus::Dispute);
    trade.needs_bond_invoice = true;
    let (status, _) = apply_mostro_action_from(
        &mut trade,
        A::BondSlashed,
        &None,
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert_eq!(status, None);
    assert!(!trade.needs_bond_payout, "BondSlashed must not prompt slashed user to claim payout");
    assert!(!trade.needs_bond_invoice);
}

#[test]
fn test_dm_backfill_filter_sets_nonzero_limit_and_since() {
    let pk = nostr::key::Keys::generate().public_key();
    let daemon = nostr::key::Keys::generate().public_key();
    let last_sync_secs: i64 = 1_700_000_000;
    let filter = dm_backfill_filter(Transport::Nip44Direct, Some(daemon), &[pk], last_sync_secs)
        .expect("backfill filter should build when daemon pubkey is present");
    assert_ne!(filter.limit, Some(0), "backfill filter must NEVER have limit: 0");
    assert!(filter.limit.is_some_and(|n| n > 0));
    assert!(filter.since.is_some());
    assert!(
        dm_backfill_filter(Transport::Nip44Direct, None, &[pk], last_sync_secs).is_none(),
        "backfill filter must fail closed without a daemon pubkey"
    );
}

#[test]
fn test_select_matching_trade_disambiguates_privacy_mode_trades() {
    let id_a = uuid::Uuid::new_v4();
    let id_b = uuid::Uuid::new_v4();
    let entries = vec![
        TradeRouteEntry {
            trade_index: 0,
            order_id: id_a.to_string(),
            last_request_id: Some(101),
            privacy_mode: true,
        },
        TradeRouteEntry {
            trade_index: 0,
            order_id: id_b.to_string(),
            last_request_id: Some(202),
            privacy_mode: true,
        },
    ];

    // Match by explicit order UUID
    assert_eq!(
        select_matching_trade(&entries, Some(id_b), None).map(|e| e.order_id.as_str()),
        Some(id_b.to_string().as_str())
    );
    // Match by request_id when order_id is not yet on the message
    assert_eq!(
        select_matching_trade(&entries, None, Some(101)).map(|e| e.order_id.as_str()),
        Some(id_a.to_string().as_str())
    );
    // Ambiguous message with multiple candidates must NOT blindly pick entry 0
    assert_eq!(select_matching_trade(&entries, None, None), None);
}

#[test]
fn test_bond_payout_lifecycle_persists_amount_and_clears_on_accept() {
    let mut trade = default_test_trade(TradeStatus::CanceledByAdmin);
    let order = mostro_core::order::SmallOrder {
        amount: 2500,
        ..Default::default()
    };
    let bpr = mostro_core::message::BondPayoutRequest {
        order,
        slashed_at: 1_700_000_000,
    };
    let (_, _) = apply_mostro_action_from(
        &mut trade,
        A::AddBondInvoice,
        &Some(P::BondPayoutRequest(bpr)),
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert!(trade.needs_bond_payout);
    assert_eq!(trade.bond_payout_amount_sats, Some(2500));
    assert!(!trade.bond_payout_accepted);

    let (_, _) = apply_mostro_action_from(
        &mut trade,
        A::BondInvoiceAccepted,
        &None,
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert!(
        trade.needs_bond_payout,
        "BondInvoiceAccepted must keep needs_bond_payout=true until BondPayoutCompleted"
    );
    assert!(trade.bond_payout_accepted);

    let (_, _) = apply_mostro_action_from(
        &mut trade,
        A::BondPayoutCompleted,
        &None,
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert!(!trade.needs_bond_payout);
    assert!(trade.bond_payout_completed);
}

#[test]
fn test_check_add_invoice_amount_drift_mostro_078() {
    assert!(check_add_invoice_amount_drift(100_000, 105_000).is_none());
    assert!(check_add_invoice_amount_drift(100_000, 120_000).is_some());
    assert!(check_add_invoice_amount_drift(0, 100_000).is_none());
}

#[test]
fn test_v20_5_payer_and_cashu_and_peer_reputation_actions() {
    let mut trade = default_test_trade(TradeStatus::WaitingSellerToPay);
    trade.kind = "sell".to_string();
    trade.role = crate::stores::mostro::trade_store::TradeRole::Taker; // buyer

    let peer = mostro_core::message::Peer {
        pubkey: "aa".repeat(32),
        reputation: Some(mostro_core::prelude::UserInfo {
            rating: 4.85,
            reviews: 19,
            operating_days: 90,
            since: Some(1_690_000_000),
        }),
    };
    let (_, _) = apply_mostro_action_from(
        &mut trade,
        A::HoldInvoicePaymentAccepted,
        &Some(P::Peer(peer)),
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    let rep = trade
        .counterparty_reputation
        .as_ref()
        .expect("Peer.reputation must be stored on trade");
    assert_eq!(rep.reviews, 19);
    assert_eq!(rep.days, 90);

    let hash = "ab".repeat(32);
    let (_, _) = apply_mostro_action_from(
        &mut trade,
        A::PayerDeclared,
        &Some(P::PayerDeclaration(mostro_core::payer::PayerDeclaration::new(
            hash.clone(),
        ))),
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert_eq!(trade.payer_declaration_hash.as_deref(), Some(hash.as_str()));
    assert!(trade.payer_declared_by_me);

    let hist = mostro_core::payer::PaymentHistory {
        payment_hash: hash.clone(),
        buyer_mode: mostro_core::payer::BuyerMode::Reputation,
        successful_trades: 4,
        distinct_counterparties: 3,
        experienced_counterparties: 2,
        first_success_at: Some(1_699_000_000),
        last_success_at: Some(1_700_000_000),
    };
    let (_, _) = apply_mostro_action_from(
        &mut trade,
        A::PaymentHistory,
        &Some(P::PaymentHistory(hist.clone())),
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert_eq!(trade.payer_history.as_ref(), Some(&hist));

    let mut cashu_trade = default_test_trade(TradeStatus::WaitingSellerToPay);
    let (status, _) = apply_mostro_action_from(
        &mut cashu_trade,
        A::CashuEscrowLocked,
        &None,
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert_eq!(cashu_trade.cashu_escrow_locked, Some(true));
    assert_eq!(status, Some(TradeStatus::Active));
}

#[test]
fn test_maker_new_order_pending_republish_clears_stale_taker_state() {
    let mut trade = default_test_trade(TradeStatus::WaitingBuyerInvoice);
    trade.role = crate::stores::mostro::trade_store::TradeRole::Maker;
    trade.counterparty_pubkey = Some("cc".repeat(32));
    trade.pending_hold_invoice = Some("lnbc1old".to_string());
    let small = mostro_core::order::SmallOrder {
        status: Some(mostro_core::order::Status::Pending),
        ..Default::default()
    };
    let (status, _) = apply_mostro_action_from(
        &mut trade,
        A::NewOrder,
        &Some(P::Order(small)),
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert_eq!(status, Some(TradeStatus::Pending));
    assert!(trade.counterparty_pubkey.is_none());
    assert!(trade.pending_hold_invoice.is_none());
}

#[test]
fn test_buyer_and_seller_fee_lifecycle_separates_gross_from_net_and_total_sats() {
    let mut buyer_trade = default_test_trade(TradeStatus::Pending);
    buyer_trade.sats_amount = Some(100_000);
    assert!(!buyer_trade.has_authoritative_buyer_net_sats());
    // Before daemon AddInvoice arrives, effective buyer payout deducts half-fee once from gross.
    assert_eq!(buyer_trade.effective_buyer_payout_sats(Some(0.006)), Some(99_700));
    assert_eq!(buyer_trade.display_sats(), Some(100_000));

    // Daemon sends AddInvoice with SmallOrder.amount = order.amount - order.fee (99,700 net).
    let add_inv_order = mostro_core::order::SmallOrder {
        amount: 99_700,
        ..Default::default()
    };
    let (status, _) = apply_mostro_action_from(
        &mut buyer_trade,
        A::AddInvoice,
        &Some(P::Order(add_inv_order)),
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert_eq!(status, Some(TradeStatus::WaitingBuyerInvoice));
    assert_eq!(buyer_trade.sats_amount, Some(100_000), "gross sats_amount must not be clobbered");
    assert_eq!(buyer_trade.buyer_net_sats, Some(99_700));
    assert!(buyer_trade.has_authoritative_buyer_net_sats());
    // Crucial: must NOT subtract half-fee a second time (no 99,401 double deduction).
    assert_eq!(buyer_trade.effective_buyer_payout_sats(Some(0.006)), Some(99_700));

    // Daemon sends HoldInvoicePaymentAccepted with buyer net amount (99,700).
    let hipa_order = mostro_core::order::SmallOrder {
        amount: 99_700,
        ..Default::default()
    };
    let (status2, _) = apply_mostro_action_from(
        &mut buyer_trade,
        A::HoldInvoicePaymentAccepted,
        &Some(P::Order(hipa_order)),
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert_eq!(status2, Some(TradeStatus::Active));
    assert_eq!(buyer_trade.sats_amount, Some(100_000));
    assert_eq!(buyer_trade.buyer_net_sats, Some(99_700));

    // Daemon sends PurchaseCompleted with net PayoutProof.amount (99,700).
    buyer_trade.status = TradeStatus::Settled;
    let proof = mostro_core::message::PayoutProof {
        payment_request: "lnbc1proof".to_string(),
        preimage: "aa".repeat(32),
        amount: 99_700,
    };
    let (status3, _) = apply_mostro_action_from(
        &mut buyer_trade,
        A::PurchaseCompleted,
        &Some(P::PayoutProof(proof)),
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert_eq!(status3, Some(TradeStatus::Success));
    assert_eq!(buyer_trade.sats_amount, Some(100_000));
    assert_eq!(buyer_trade.buyer_net_sats, Some(99_700));
    assert_eq!(buyer_trade.effective_buyer_payout_sats(Some(0.006)), Some(99_700));

    // Market-price trade starting with sats_amount = None still displays and computes buyer_net_sats.
    let mut market_buyer = default_test_trade(TradeStatus::Pending);
    market_buyer.sats_amount = None;
    let market_order = mostro_core::order::SmallOrder {
        amount: 99_700,
        ..Default::default()
    };
    let _ = apply_mostro_action_from(
        &mut market_buyer,
        A::AddInvoice,
        &Some(P::Order(market_order)),
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert_eq!(market_buyer.sats_amount, None);
    assert_eq!(market_buyer.buyer_net_sats, Some(99_700));
    assert_eq!(market_buyer.display_sats(), Some(99_700));
    assert_eq!(market_buyer.effective_buyer_payout_sats(Some(0.006)), Some(99_700));

    // Seller path: PayInvoice carries order.amount + order.fee (100,300) into seller_total_sats.
    let mut seller_trade = default_test_trade(TradeStatus::Pending);
    seller_trade.sats_amount = Some(100_000);
    let pay_inv_order = mostro_core::order::SmallOrder {
        amount: 100_300,
        ..Default::default()
    };
    let (s_status, _) = apply_mostro_action_from(
        &mut seller_trade,
        A::PayInvoice,
        &Some(P::PaymentRequest(
            Some(pay_inv_order),
            "lnbc1hold".to_string(),
            None,
        )),
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert_eq!(s_status, Some(TradeStatus::WaitingSellerToPay));
    assert_eq!(seller_trade.sats_amount, Some(100_000), "gross sats_amount must stay gross");
    assert_eq!(seller_trade.seller_total_sats, Some(100_300));
    assert_eq!(seller_trade.display_sats(), Some(100_000));

    // BuyerTookOrder also updates seller_total_sats without clobbering gross sats_amount.
    let mut maker_seller = default_test_trade(TradeStatus::Pending);
    maker_seller.sats_amount = Some(100_000);
    let bto_order = mostro_core::order::SmallOrder {
        amount: 100_300,
        ..Default::default()
    };
    let _ = apply_mostro_action_from(
        &mut maker_seller,
        A::BuyerTookOrder,
        &Some(P::Order(bto_order)),
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert_eq!(maker_seller.sats_amount, Some(100_000));
    assert_eq!(maker_seller.seller_total_sats, Some(100_300));
}

#[test]
fn test_mostro_078_add_invoice_fixed_and_market_validation() {
    let mut fixed_trade = default_test_trade(TradeStatus::WaitingBuyerInvoice);
    fixed_trade.fixed_price_sats = Some(100_000);
    fixed_trade.sats_amount = Some(100_000);
    fixed_trade.fiat_code = "USD".to_string();
    fixed_trade.fiat_amount = "100".to_string();

    // Exact net sats (100,000 - 300 split fee = 99,700) succeeds without warning.
    let ok_order = mostro_core::order::SmallOrder {
        id: uuid::Uuid::parse_str(&fixed_trade.order_id).ok(),
        amount: 99_700,
        fiat_code: "USD".to_string(),
        fiat_amount: 100,
        status: Some(mostro_core::order::Status::WaitingBuyerInvoice),
        ..Default::default()
    };
    let (sats, warn) = validate_add_invoice_for_trade(
        &fixed_trade,
        &ok_order,
        Some(0.006),
        AddInvoiceFeeCheck::ExactRequired,
    )
    .expect("exact fixed-price net sats must pass");
    assert_eq!(sats, 99_700);
    assert!(warn.is_none());

    // Fixed-price under-quote (daemon offers 80,000 instead of 99,700) must fail closed.
    let mut under_order = ok_order.clone();
    under_order.amount = 80_000;
    assert!(
        validate_add_invoice_for_trade(
            &fixed_trade,
            &under_order,
            Some(0.006),
            AddInvoiceFeeCheck::ExactRequired,
        )
        .is_err()
    );

    // Currency mismatch must fail closed.
    let mut wrong_ccy = ok_order.clone();
    wrong_ccy.fiat_code = "EUR".to_string();
    assert!(
        validate_add_invoice_for_trade(
            &fixed_trade,
            &wrong_ccy,
            Some(0.006),
            AddInvoiceFeeCheck::ExactRequired,
        )
        .is_err()
    );

    // Market-price order with >15% drift returns Ok with an inline drift warning.
    let mut market_trade = default_test_trade(TradeStatus::WaitingBuyerInvoice);
    market_trade.fixed_price_sats = None;
    market_trade.sats_amount = Some(100_000);
    market_trade.fiat_code = "USD".to_string();
    market_trade.fiat_amount = "100".to_string();
    let drifted = mostro_core::order::SmallOrder {
        amount: 75_000,
        fiat_code: "USD".to_string(),
        fiat_amount: 100,
        status: Some(mostro_core::order::Status::WaitingBuyerInvoice),
        ..Default::default()
    };
    let (quoted, drift_warn) = validate_add_invoice_for_trade(
        &market_trade,
        &drifted,
        Some(0.006),
        AddInvoiceFeeCheck::ExactOrUpperBound,
    )
    .expect("market drift warns inline rather than dropping action");
    assert_eq!(quoted, 75_000);
    assert!(drift_warn.is_some());
}

#[test]
fn test_hold_invoice_payment_canceled_preserves_fiat_sent_and_dispute() {
    // Mid-dispute or after fiat was sent, HoldInvoicePaymentCanceled must NOT overwrite
    // the trade to Canceled (`C4`).
    for protected in [TradeStatus::FiatSent, TradeStatus::Dispute] {
        let mut trade = default_test_trade(protected);
        let (next_status, toasts) = apply_mostro_action_from(
            &mut trade,
            A::HoldInvoicePaymentCanceled,
            &None,
            test_sender(),
            &test_sender(),
            "deadbeef",
        );
        assert_eq!(next_status, None, "must preserve {protected:?}");
        assert_eq!(trade.status, protected);
        assert!(!toasts.is_empty());
    }

    // Pre-Active (`WaitingSellerToPay`) cleanly transitions to Canceled.
    let mut waiting = default_test_trade(TradeStatus::WaitingSellerToPay);
    let (next_status, _) = apply_mostro_action_from(
        &mut waiting,
        A::HoldInvoicePaymentCanceled,
        &None,
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert_eq!(next_status, Some(TradeStatus::Canceled));
}

#[test]
fn test_invoice_updated_promotes_pending_invoice_and_recovers_payment_failed() {
    let mut trade = default_test_trade(TradeStatus::PaymentFailed);
    trade.my_payout_invoice = Some("lnbc1old".to_string());
    trade.pending_payout_invoice = Some("lnbc1new".to_string());

    // Stale Settled / Released DM must NOT mask PaymentFailed (`C3`).
    let (stale, _) = apply_mostro_action_from(
        &mut trade,
        A::Released,
        &None,
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert_eq!(stale, None);
    assert_eq!(trade.status, TradeStatus::PaymentFailed);

    // Explicit Action::InvoiceUpdated promotes staged invoice and recovers to Settled (`C10`).
    let (recovered, _) = apply_mostro_action_from(
        &mut trade,
        A::InvoiceUpdated,
        &None,
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert_eq!(recovered, Some(TradeStatus::Settled));
    assert_eq!(trade.my_payout_invoice.as_deref(), Some("lnbc1new"));
    assert_eq!(trade.pending_payout_invoice, None);
}

#[test]
fn test_dispute_blocks_stale_fiat_sent_and_empty_kind_allows_waiting_progression() {
    // Out-of-order FiatSentOk must NEVER regress Dispute -> FiatSent (`C3`).
    let mut disputed = default_test_trade(TradeStatus::Dispute);
    let (next, _) = apply_mostro_action_from(
        &mut disputed,
        A::FiatSentOk,
        &None,
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert_eq!(next, None);
    assert_eq!(disputed.status, TradeStatus::Dispute);

    // Empty kind (early skeleton trade before SmallOrder arrives) must allow both
    // WaitingSellerToPay <-> WaitingBuyerInvoice directions (`C3`).
    assert!(crate::stores::mostro::trade_store::is_status_transition_allowed_for_trade_with_options(
        crate::stores::mostro::trade_store::TradeRole::Taker,
        "",
        &TradeStatus::WaitingSellerToPay,
        &TradeStatus::WaitingBuyerInvoice,
        false,
        false,
    ));
    assert!(crate::stores::mostro::trade_store::is_status_transition_allowed_for_trade_with_options(
        crate::stores::mostro::trade_store::TradeRole::Taker,
        "",
        &TradeStatus::WaitingBuyerInvoice,
        &TradeStatus::WaitingSellerToPay,
        false,
        false,
    ));
}

#[test]
fn test_p2_45_creation_or_take_reject_reasons_cover_v0_20_5_variants() {
    for reason in [
        CantDoReason::PendingOrderExists,
        CantDoReason::NotFound,
        CantDoReason::InvalidAmount,
        CantDoReason::OutOfRangeSatsAmount,
        CantDoReason::OutOfRangeFiatAmount,
        CantDoReason::InvalidFiatCurrency,
        CantDoReason::InvalidInvoice,
        CantDoReason::InvalidPaymentRequest,
        CantDoReason::InvalidTradeIndex,
        CantDoReason::InvalidOrderKind,
        CantDoReason::InvalidOrderStatus,
        CantDoReason::InvalidPubkey,
        CantDoReason::InvalidSignature,
        CantDoReason::InvalidParameters,
        CantDoReason::InvalidPayload,
        CantDoReason::InvalidAction,
        CantDoReason::OrderAlreadyCanceled,
        CantDoReason::CantCreateUser,
        CantDoReason::NotAllowedByStatus,
        CantDoReason::NotAuthorized,
        CantDoReason::PriceTooStale,
        CantDoReason::MaintenanceMode,
        CantDoReason::TooManyRequests,
        CantDoReason::InvalidMintUrl,
        CantDoReason::CashuMintUnavailable,
        CantDoReason::Unknown,
    ] {
        assert!(
            is_creation_or_take_reject_reason(&reason),
            "expected {reason:?} to trigger unconfirmed placeholder cleanup"
        );
    }

    for non_create_reason in [
        CantDoReason::InvalidPeer,
        CantDoReason::InvalidRating,
        CantDoReason::InvalidTextMessage,
        CantDoReason::IsNotYourOrder,
        CantDoReason::IsNotYourDispute,
        CantDoReason::DisputeTakenByAdmin,
        CantDoReason::DisputeCreationError,
        CantDoReason::InvalidDisputeStatus,
        CantDoReason::InvalidCashuToken,
        CantDoReason::CashuEscrowNotLocked,
        CantDoReason::CashuSignatureMissing,
        CantDoReason::InvalidPaymentHash,
        CantDoReason::PayerNotDeclared,
        CantDoReason::ReputationIdentityRequired,
    ] {
        assert!(
            !is_creation_or_take_reject_reason(&non_create_reason),
            "did not expect {non_create_reason:?} to be classified as create/take rejection"
        );
    }
}

#[test]
fn test_trade_pubkey_rotation_updates_maker_pubkey_and_watches_pre_rotation_key_briefly() {
    use super::super::trade_store::TradeRole;

    let k2 = Keys::generate();
    let k5 = Keys::generate();
    let k2_hex = k2.public_key().to_hex();
    let k5_hex = k5.public_key().to_hex();

    let mut trade = default_test_trade(TradeStatus::Pending);
    trade.order_id = uuid::Uuid::new_v4().to_string();
    trade.role = TradeRole::Maker;
    trade.trade_index = Some(2);
    trade.my_trade_pubkey = Some(k2_hex.clone());
    trade.maker_pubkey = k2_hex.clone();
    trade.pending_rotation_pubkey = Some(k5_hex.clone());
    trade.pending_rotation_index = Some(5);

    let (status, _) = apply_mostro_action_from(
        &mut trade,
        A::TradePubkey,
        &None,
        test_sender(),
        &test_sender(),
        &k5_hex,
    );
    assert_eq!(status, None);
    assert_eq!(trade.trade_index, Some(5));
    assert_eq!(trade.my_trade_pubkey.as_deref(), Some(k5_hex.as_str()));
    assert_eq!(
        trade.maker_pubkey, k5_hex,
        "confirmed Action::TradePubkey must sync maker_pubkey for TradeRole::Maker"
    );
    assert!(trade.pending_rotation_pubkey.is_none());
    assert!(trade.pending_rotation_index.is_none());

    // Pre-rotation key k2 stays watched briefly for in-flight takes and expires after grace window.
    let now = crate::platform::timestamp::now_secs();
    let active = active_pre_rotation_routes_for_order_at(&trade.order_id, now);
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].0, k2.public_key());
    assert_eq!(active[0].1.trade_index, 2);
    assert_eq!(active[0].1.order_id, trade.order_id);

    let expired = active_pre_rotation_routes_for_order_at(
        &trade.order_id,
        now + PRE_ROTATION_WATCH_GRACE_SECS + 1,
    );
    assert!(expired.is_empty());
}

#[test]
fn test_cashu_escrow_settled_to_dispute_action_allowed_and_lightning_blocked() {
    let dispute_id = uuid::Uuid::new_v4();
    let payload = Some(P::Dispute(dispute_id, None));

    // Cashu Track B/D: Settled -> Dispute is allowed when cashu_mint_url is set.
    let mut cashu = default_test_trade(TradeStatus::Settled);
    cashu.cashu_mint_url = Some("https://mint.example.com".to_string());
    let (status, _) = apply_mostro_action_from(
        &mut cashu,
        A::DisputeInitiatedByYou,
        &payload,
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert_eq!(status, Some(TradeStatus::Dispute));
    assert_eq!(cashu.dispute_id.as_deref(), Some(dispute_id.to_string().as_str()));

    // Lightning trade without cashu_mint_url still blocks Settled -> Dispute and rolls back.
    let mut ln = default_test_trade(TradeStatus::Settled);
    ln.cashu_mint_url = None;
    let (ln_status, _) = apply_mostro_action_from(
        &mut ln,
        A::DisputeInitiatedByYou,
        &payload,
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert_eq!(ln_status, None);
    assert!(ln.dispute_id.is_none());
}

#[test]
fn test_fiat_sent_ok_preserves_armed_peer_cancel_initiator() {
    use crate::stores::mostro::trade_store::CancelInitiator;

    let mut trade = default_test_trade(TradeStatus::Active);
    // Step 1: Seller initiates cooperative cancel while trade is Active.
    let (st1, _) = apply_mostro_action_from(
        &mut trade,
        A::CooperativeCancelInitiatedByPeer,
        &None,
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert_eq!(st1, Some(TradeStatus::CancelPending));
    trade.status = TradeStatus::CancelPending;
    assert_eq!(trade.cancel_initiator, Some(CancelInitiator::Peer));

    // Step 2: Buyer ignores cancel and marks FiatSent -> daemon replies FiatSentOk.
    // Because the daemon keeps `cancel_initiator_pubkey` armed in SQLite, `FiatSentOk`
    // MUST preserve `trade.cancel_initiator == Some(CancelInitiator::Peer)`.
    let (st2, _) = apply_mostro_action_from(
        &mut trade,
        A::FiatSentOk,
        &None,
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert_eq!(st2, Some(TradeStatus::FiatSent));
    assert!(trade.fiat_was_sent);
    assert_eq!(
        trade.cancel_initiator,
        Some(CancelInitiator::Peer),
        "FiatSentOk must preserve armed peer cancel_initiator"
    );
}

#[test]
fn test_cooperatively_canceled_blocks_dispute_and_actions_filter_untrusted_cashu_mints() {
    let dispute_id = uuid::Uuid::new_v4();
    let mut canceled = default_test_trade(TradeStatus::CooperativelyCanceled);
    let (st, _) = apply_mostro_action_from(
        &mut canceled,
        A::DisputeInitiatedByPeer,
        &Some(P::Dispute(dispute_id, None)),
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert_eq!(st, None, "CooperativelyCanceled must not transition to Dispute");
    assert!(canceled.dispute_id.is_none());

    // Untrusted loopback/private cashu_mint_url in WaitingSellerToPay / NewOrder must be ignored.
    let mut trade = default_test_trade(TradeStatus::Pending);
    let bad_order = mostro_core::prelude::SmallOrder {
        cashu_mint_url: Some("http://127.0.0.1:3338".to_string()),
        ..Default::default()
    };
    let _ = apply_mostro_action_from(
        &mut trade,
        A::WaitingSellerToPay,
        &Some(P::Order(bad_order)),
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert_eq!(trade.cashu_mint_url, None);

    let good_order = mostro_core::prelude::SmallOrder {
        cashu_mint_url: Some("HTTPS://Mint.Example.com:443/".to_string()),
        ..Default::default()
    };
    let _ = apply_mostro_action_from(
        &mut trade,
        A::WaitingSellerToPay,
        &Some(P::Order(good_order)),
        test_sender(),
        &test_sender(),
        "deadbeef",
    );
    assert_eq!(
        trade.cashu_mint_url.as_deref(),
        Some("https://mint.example.com")
    );
}
