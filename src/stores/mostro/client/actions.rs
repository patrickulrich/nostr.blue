#![allow(unused_imports)]
use super::*;
use crate::stores::nostr_client;
use crate::stores::publish_queue::{self, types::QueueEventType};
use mostro_core::prelude::*;
use nostr::prelude::*;
use nostr_sdk::prelude::Kind as NostrKind;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

/// Apply a Mostro daemon action to a trade, returning the new status if changed.
/// This is the shared action→status logic used by both the home page and
/// trade detail page subscriptions. Returns `None` if the action doesn't
/// change status (no-ops like Rate, CantDo, etc.).
///
/// `trade` is modified in place. Returns the new `TradeStatus` if the action
/// produced one, plus a human-readable toast message (if any).
///
/// Sender authentication is part of the contract: the action is applied
/// only when `sender` equals `expected_daemon` (the daemon's single
/// keypair, which also signs the seal — see [`is_daemon_message`]). An
/// action from anyone else — a forged `PayInvoice`, cancel, settle or
/// restore — returns `(None, [])` with `trade` untouched, so a caller that
/// forgets to gate on the unwrap result still cannot be poisoned.
///
/// If the monotonicity guard rejects the status transition, all side-effect
/// mutations (pending_hold_invoice, bond_slashed_at, counterparty_pubkey, etc.)
/// are rolled back from the snapshot taken at function entry. This
/// snapshot-and-restore pattern prevents rejected transitions from leaking
/// field mutations into the persisted trade.
#[allow(clippy::type_complexity)]
pub fn apply_mostro_action_from(
    trade: &mut super::super::trade_store::Trade,
    action: mostro_core::prelude::Action,
    payload: &Option<mostro_core::prelude::Payload>,
    sender: PublicKey,
    expected_daemon: &PublicKey,
    my_pk_hex: &str,
) -> (
    Option<super::super::trade_store::TradeStatus>,
    Vec<super::super::toast::MostroToast>,
) {
    use mostro_core::prelude::{Action as A, Payload as P};
    use super::super::toast::MostroToast;
    use super::super::trade_store::TradeStatus as S;

    // Refuse before touching `trade`: only the configured daemon may move
    // a trade. This is defense-in-depth for callers that apply an action
    // without having gone through `unwrap_mostro_response_from`.
    if sender != *expected_daemon {
        log::warn!(
            "mostro: refused action {:?} on trade {} from non-daemon sender {} (expected {})",
            action,
            trade.order_id,
            sender,
            expected_daemon
        );
        return (None, Vec::new());
    }

    // Snapshot for rollback. If the monotonicity guard below rejects the
    // transition, we restore side-effect fields from this snapshot so that
    // rejected transitions don't leak mutations.
    let snapshot = trade.clone();

    let kind = match payload {
        Some(p) => p,
        None => &P::Amount(0),
    };

    let mut toasts: Vec<MostroToast> = Vec::new();

    let status = match action {
        A::AddBondInvoice => {
            let is_payout = matches!(kind, P::BondPayoutRequest(_));
            if let P::BondPayoutRequest(bpr) = kind {
                trade.bond_slashed_at = Some(bpr.slashed_at);
                let window_days = super::super::node_config::try_get()
                    .map(|n| n.bond_payout_claim_window_days)
                    .unwrap_or(30);
                let deadline = bpr.slashed_at + (window_days as i64 * 86400);
                trade.bond_payout_deadline = Some(deadline);
                trade.needs_bond_payout = true;
                toasts.push(
                    MostroToast::warning("Bond payout claim").body(format!(
                        "Counterparty's bond was slashed. Submit an invoice to claim your share. Deadline: {}",
                        crate::utils::format::format_relative_time_or(deadline as u64, "unknown"),
                    )).duration(std::time::Duration::from_secs(10)),
                );
            }
            trade.needs_bond_invoice = true;
            if is_payout {
                None
            } else {
                // Phase 2.1 (C1, Bug #1 fix): role-aware bond status —
                // single source of truth. Previously `trade_detail.rs`
                // returned the generic `WaitingBond` here, causing the
                // displayed status to differ depending on which
                // subscription (page vs background monitor) delivered
                // the event first.
                match trade.role {
                    super::super::trade_store::TradeRole::Maker => Some(S::WaitingMakerBond),
                    super::super::trade_store::TradeRole::Taker => Some(S::WaitingTakerBond),
                }
            }
        }
        A::AddInvoice => {
            match kind {
                P::Order(small_order) => {
                    // Daemon sends Order payload (both initial take-sell flow
                    // and post-payment-retry-exhaustion). Extract the sats
                    // amount so the buyer knows how much to invoice.
                    if small_order.amount > 0 {
                        trade.sats_amount = Some(small_order.amount);
                    }
                    // When the trade is at PaymentFailed (retries exhausted),
                    // keep it there for UI consistency — the TradeActionPanel
                    // already shows an invoice input at PaymentFailed status.
                    // Returning None skips the monotonicity guard entirely,
                    // preserving the sats_amount mutation without rollback.
                    if trade.status == S::PaymentFailed {
                        None
                    } else {
                        Some(S::WaitingBuyerInvoice)
                    }
                }
                P::PaymentRequest(_, bolt11, _) => {
                    trade.pending_hold_invoice = Some(bolt11.clone());
                    Some(S::WaitingBuyerInvoice)
                }
                _ if trade.status == S::PaymentFailed => None,
                _ => Some(S::WaitingBuyerInvoice),
            }
        }
        // `BuyerInvoiceAccepted` is a pure acknowledgment from the daemon
        // that the buyer's payout invoice was accepted. It is currently
        // never emitted by the daemon (no handler in `mostro/src/app/`),
        // but is reserved for future use. It must NOT transition status
        // or stash a payment request.
        A::BuyerInvoiceAccepted => {
            toasts.push(
                MostroToast::info("Invoice accepted")
                    .body("Your payout invoice has been accepted.")
                    .duration(std::time::Duration::from_secs(3)),
            );
            None
        }
        A::PayInvoice => {
            if let P::PaymentRequest(_, bolt11, _) = kind {
                trade.pending_hold_invoice = Some(bolt11.clone());
            }
            Some(S::WaitingSellerToPay)
        }
        A::PayBondInvoice => {
            if let P::PaymentRequest(_, bolt11, _) = kind {
                trade.pending_hold_invoice = Some(bolt11.clone());
            }
            trade.is_bond_invoice = Some(true);
            match trade.role {
                super::super::trade_store::TradeRole::Maker => Some(S::WaitingMakerBond),
                super::super::trade_store::TradeRole::Taker => Some(S::WaitingTakerBond),
            }
        }
        A::WaitingSellerToPay => Some(S::WaitingSellerToPay),
        A::WaitingBuyerInvoice => Some(S::WaitingBuyerInvoice),
        A::HoldInvoicePaymentAccepted => {
            if let P::Order(order) = kind
                && trade.counterparty_pubkey.is_none() {
                    let candidates = [
                        order.buyer_trade_pubkey.as_deref(),
                        order.seller_trade_pubkey.as_deref(),
                    ];
                    for pk in candidates.iter().flatten() {
                        if my_pk_hex != *pk && !pk.is_empty() {
                            trade.counterparty_pubkey = Some(pk.to_string());
                            break;
                        }
                    }
                }
            Some(S::Active)
        }
        A::BuyerTookOrder => {
            if let P::Order(order) = kind
                && let Some(buyer_pk) = &order.buyer_trade_pubkey
                    && trade.counterparty_pubkey.is_none() {
                        trade.counterparty_pubkey = Some(buyer_pk.clone());
                    }
            Some(S::Active)
        }
        A::FiatSentOk => {
            if let P::Peer(peer) = kind {
                trade.counterparty_pubkey = Some(peer.pubkey.clone());
                // Inline reputation snapshot (dormant until mostrod
                // populates `Peer.reputation`; keyed by the payload pubkey).
                super::super::ratings::record_peer_reputation(peer);
            }
            trade.fiat_was_sent = true;
            Some(S::FiatSent)
        }
        A::HoldInvoicePaymentSettled | A::Released => {
            // C2: defense-in-depth dispute auto-close. If this trade had
            // an open dispute, the daemon will republish the kind 38386
            // event with status `settled` (per
            // `docs/DISPUTE_AUTO_CLOSE_ON_USER_RESOLUTION.md`). The
            // dispute monitor at client.rs:1699-1751 picks up the
            // republish eventually, but we advance the local dispute
            // store immediately to close the latency window.
            if let Some(ref did) = trade.dispute_id {
                super::super::dispute_store::mark_auto_closed_by_release(did);
            }
            Some(S::Settled)
        }
        A::PurchaseCompleted => Some(S::Success),
        A::Canceled | A::HoldInvoicePaymentCanceled => {
            // C2: same defense-in-depth for cancel path.
            if let Some(ref did) = trade.dispute_id {
                super::super::dispute_store::mark_auto_closed_by_cancel(did);
            }
            if trade.cancel_initiator.is_none() {
                trade.cancel_initiator = Some(super::super::trade_store::CancelInitiator::Daemon);
            }
            Some(S::Canceled)
        }
        A::CooperativeCancelInitiatedByYou => {
            if trade.cancel_initiator.is_none() {
                trade.cancel_initiator = Some(super::super::trade_store::CancelInitiator::User);
            }
            toasts.push(
                MostroToast::info("Cancel requested")
                    .body("Waiting for counterparty to accept your cancel request.")
                    .duration(std::time::Duration::from_secs(5)),
            );
            Some(S::CancelPending)
        }
        A::CooperativeCancelInitiatedByPeer => {
            if trade.cancel_initiator.is_none() {
                trade.cancel_initiator = Some(super::super::trade_store::CancelInitiator::Peer);
            }
            // Caller has the fiat_was_sent context via the trade snapshot
            // — but we can read it from `trade` here since it's already
            // a field on the struct.
            let desc = if trade.fiat_was_sent {
                "Counterparty wants to cancel. Fiat was already sent — accepting will NOT reverse the transfer.".to_string()
            } else {
                "Counterparty wants to cancel the trade. Accept or wait for expiry.".to_string()
            };
            toasts.push(
                MostroToast::warning("Cancel requested")
                    .body(desc)
                    .duration(std::time::Duration::from_secs(7)),
            );
            Some(S::CancelPending)
        }
        A::CooperativeCancelAccepted => {
            // C2: defense-in-depth dispute auto-close on cooperative cancel
            // completion. Mirrors the `Canceled` arm above.
            if let Some(ref did) = trade.dispute_id {
                super::super::dispute_store::mark_auto_closed_by_cancel(did);
            }
            toasts.push(
                MostroToast::info("Trade canceled")
                    .body("Both parties agreed to cancel the trade.")
                    .duration(std::time::Duration::from_secs(5)),
            );
            Some(S::CooperativelyCanceled)
        }
        A::DisputeInitiatedByYou | A::DisputeInitiatedByPeer => {
            let label = if action == A::DisputeInitiatedByYou {
                "Dispute opened"
            } else {
                "Counterparty opened a dispute"
            };
            if let P::Dispute(dispute_id, _) = kind {
                trade.dispute_id = Some(dispute_id.to_string());
                toasts.push(
                    MostroToast::info(label)
                        .body(format!("Dispute ID: {dispute_id}"))
                        .duration(std::time::Duration::from_secs(5)),
                );
            }
            Some(S::Dispute)
        }
        A::AdminTakeDispute | A::AdminTookDispute => {
            // Solver pubkey arrives inside `Payload::Peer.pubkey` (per
            // mostro-core/src/message.rs:34-40 and the daemon's
            // admin_take_dispute.rs:266-284). The gift-wrap `sender` is the
            // daemon itself, NOT the solver — using it would derive the
            // admin-shared-key against the wrong pubkey and the dispute chat
            // would never decrypt. Fall back to leaving solver_pubkey unset
            // when the Peer payload is absent (safer than a wrong key).
            if let Some(solver_pk) = super::super::helpers::extract_peer_pubkey(payload) {
                trade.solver_pubkey = Some(solver_pk.to_hex());
            } else {
                log::warn!(
                    "AdminTookDispute for trade {} missing Payload::Peer; \
                     solver_pubkey left unset (was {:#?})",
                    trade.order_id,
                    payload
                );
            }
            // Solver reputation snapshot, when the daemon provides one.
            if let Some(P::Peer(peer)) = payload {
                super::super::ratings::record_peer_reputation(peer);
            }
            toasts.push(
                MostroToast::info("Solver assigned")
                    .body("A solver has been assigned to your dispute.")
                    .duration(std::time::Duration::from_secs(5)),
            );
            Some(S::Dispute)
        }
        A::AdminCanceled => {
            // Phase 3.5 (F15): admin/solver canceled. If bonds are enabled
            // on the daemon, a trailing `Action::BondSlashed` may follow
            // within ~60s; `cleanup_expired` honors `cancel_initiator ==
            // Admin` to defer deletion past that window.
            trade.cancel_initiator = Some(super::super::trade_store::CancelInitiator::Admin);
            toasts.push(
                MostroToast::info("Admin canceled")
                    .body("An admin has canceled this order.")
                    .duration(std::time::Duration::from_secs(5)),
            );
            Some(S::CanceledByAdmin)
        }
        // Per `mostro/src/app/admin_settle.rs:94-210`: when the daemon sends
        // `AdminSettled`, the order is in `SettledHoldInvoice` (intermediate);
        // `do_payment` runs afterward and either transitions to `Success`
        // (via `PurchaseCompleted`) or emits `PaymentFailed`. Mapping directly
        // to `Success` here would make `Success` (terminal) block the
        // subsequent `PaymentFailed` from being applied.
        A::AdminSettled => {
            toasts.push(
                MostroToast::info("Admin settled")
                    .body("An admin settled the dispute. Payout is in progress — the trade completes once the buyer's invoice is paid.")
                    .duration(std::time::Duration::from_secs(8)),
            );
            Some(S::Settled)
        }
        A::PaymentFailed => {
            if let P::PaymentFailed(info) = kind {
                trade.payment_failed_attempts = Some(info.payment_attempts);
                trade.payment_failed_retries_interval = Some(info.payment_retries_interval);
                toasts.push(
                    MostroToast::error("Payment failed")
                        .body(format!(
                            "Up to {} retries, every {}s",
                            info.payment_attempts, info.payment_retries_interval,
                        ))
                        .duration(std::time::Duration::from_secs(8)),
                );
            }
            Some(S::PaymentFailed)
        }
        A::BondInvoiceAccepted => {
            trade.needs_bond_invoice = false;
            toasts.push(
                MostroToast::info("Bond accepted")
                    .body("Your bond invoice has been accepted.")
                    .duration(std::time::Duration::from_secs(3)),
            );
            None
        }
        A::InvoiceUpdated => {
            if let P::PaymentRequest(_, bolt11, _) = kind {
                trade.pending_hold_invoice = Some(bolt11.clone());
            }
            toasts.push(
                MostroToast::info("Invoice updated")
                    .body("The payment invoice has been updated.")
                    .duration(std::time::Duration::from_secs(5)),
            );
            None
        }
        A::NewOrder => {
            if let P::Order(order) = kind
                && let Some(real_id) = order.id {
                    trade.order_id = real_id.to_string();
                }
            None
        }
        // Phase 2.3 (M4): surface the daemon's refusal to the user via the
        // toast tuple. Previously the reason was silently dropped in the
        // background monitor, leaving the user with no feedback when the
        // daemon rejected an action while the trade-detail page wasn't
        // mounted.
        A::CantDo => {
            let body = if let P::CantDo(Some(reason)) = kind {
                super::super::helpers::cant_do_message(reason)
            } else {
                "The daemon refused the request.".to_string()
            };
            toasts.push(MostroToast::error("Mostro refused").body(body));
            None
        }
        A::Rate => {
            // The daemon sends `Rate` to the seller AFTER
            // `HoldInvoicePaymentSettled` (release.rs:262-268) but never
            // sends `PurchaseCompleted` to the seller (only to the buyer,
            // release.rs:557-565). Without this inference, the seller's
            // trade would be stuck at `Settled` (non-terminal) forever.
            // The buyer also receives `Rate` (release.rs:592-600) but is
            // already at `Success` via `PurchaseCompleted`, so the
            // `Settled` guard makes this safe for both roles.
            if trade.status == S::Settled {
                toasts.push(
                    MostroToast::info("Rate your counterparty")
                        .body("The trade is complete. Please rate.")
                        .duration(std::time::Duration::from_secs(5)),
                );
                Some(S::Success)
            } else {
                None
            }
        }
        A::RateReceived => {
            // Surface the rating as a background toast so the user knows
            // they were rated by their counterparty. The mobile client maps
            // RateReceived to a notification; we use the in-app toast queue
            // (surfaced by mostro_toast_drainer at the root level).
            if let P::RatingUser(stars) = kind {
                let title = super::super::i18n::tr("mostro.rate_received_title");
                let stars_str = stars.to_string();
                let body = super::super::i18n::tr_with_args(
                    "mostro.rate_received_body",
                    &[("stars", stars_str.as_str())],
                );
                toasts.push(MostroToast::info(title).body(body));
            }
            None
        }
        // Phase 2.3 (M8) + Phase 3b: record the bond slash and surface a
        // CAUSE-AWARE toast. A `BondSlashed` action means the user's
        // anti-abuse bond was forfeited — either by a solver's dispute
        // decision OR by a waiting-state timeout. The daemon sends an
        // identical payload for both causes (mostro `ANTI_ABUSE_BOND.md`), so
        // we infer the cause from the trade's dispute history, mirroring
        // mobile's `bondSlashCause` helper: if a dispute was opened
        // (`dispute_id` set / status is Dispute), it's a dispute slash;
        // otherwise a timeout slash. The distinction matters for UX —
        // timeout slashes can be prevented by the user acting in time,
        // dispute slashes cannot.
        A::BondSlashed => {
            let now = crate::platform::timestamp::now_secs() as i64;
            trade.bond_slashed_at = Some(now);
            let window_days = super::super::node_config::try_get()
                .map(|n| n.bond_payout_claim_window_days)
                .unwrap_or(30);
            trade.bond_payout_deadline = Some(now + (window_days as i64 * 86400));
            trade.needs_bond_payout = true;
            trade.needs_bond_invoice = true;
            let amount_hint = if let P::Order(slashed_order) = kind {
                format!("{} sats", slashed_order.amount)
            } else {
                "see trade detail".to_string()
            };
            // Infer cause: dispute if a dispute was involved, else timeout.
            let cause_is_dispute = trade.dispute_id.is_some()
                || matches!(trade.status, S::Dispute);
            let (title, detail) = if cause_is_dispute {
                (
                    "Bond slashed (dispute)",
                    "A solver decided the dispute against you.".to_string(),
                )
            } else {
                (
                    "Bond slashed (timeout)",
                    "You missed a waiting-state deadline.".to_string(),
                )
            };
            toasts.push(
                MostroToast::warning(title).body(format!(
                    "{detail} Your anti-abuse bond ({amount_hint}) was \
                     forfeited. Submit a payout invoice before the claim \
                     window expires (in {window_days} days)."
                )).duration(std::time::Duration::from_secs(8)),
            );
            None
        }
        A::BondPayoutCompleted => {
            trade.needs_bond_payout = false;
            trade.needs_bond_invoice = false;
            toasts.push(
                MostroToast::info("Bond payout complete")
                    .body("Your bond payout has been processed.")
                    .duration(std::time::Duration::from_secs(5)),
            );
            None
        }
        A::TradePubkey => {
            if let P::Peer(peer) = kind
                && trade.counterparty_pubkey.is_none() {
                    trade.counterparty_pubkey = Some(peer.pubkey.clone());
                }
            None
        }
        // C5: handle `Action::Orders(Payload::Orders(Vec<SmallOrder>))`
        // arriving outside the restore path. The daemon supports this as
        // a general "query my orders" primitive (`app/orders::orders_action`),
        // so a future "refresh my trades" button could trigger it. Routes
        // through the same merge logic the restore pipeline uses
        // (`restore::merge_small_orders`).
        A::Orders => {
            if let P::Orders(small_orders) = kind {
                let count = super::super::restore::merge_small_orders(small_orders);
                if count > 0 {
                    log::info!("Action::Orders enriched {count} trades");
                    // Publish in the background — fire and forget.
                    let order_id_for_publish = trade.order_id.clone();
                    dioxus::prelude::spawn(async move {
                        let _ = super::super::trade_store::publish().await;
                        log::debug!(
                            "Published trades after Orders merge for {order_id_for_publish}"
                        );
                    });
                }
            }
            None
        }
        _ => {
            // Unknown Action variant — likely a new mostro-core release (e.g.
            // the Cashu-escrow actions AddCashuEscrow/CashuEscrowLocked/
            // CashuPmSignature). Bumped from debug to info so these are
            // visible without being noisy; the action is silently no-op'd
            // (no status change, no toast) until an explicit handler is added.
            log::info!(
                "Unhandled Mostro action in apply_mostro_action (no-op): {action:?}"
            );
            None
        }
    };

    if let Some(ref new_status) = status {
        // Phase 2.1 (C2): consult the canonical monotonicity predicate
        // (`is_status_transition_allowed`) rather than duplicating the
        // guard here. The predicate has the exception list
        // (Dispute / CancelPending / PaymentFailed / CooperativelyCanceled /
        // CanceledByAdmin) that permits legitimate cross-rank transitions
        // the previous local guard silently dropped — e.g., a
        // `CooperativeCancelInitiatedByPeer` arriving while the trade is
        // `FiatSent` (rank 3 → CancelPending rank 2), or a `Dispute`
        // opened from `FiatSent`.
        //
        // Uses the pure predicate rather than `apply_status` so this code
        // is testable without a Dioxus/wasm-bindgen timestamp context.
        if !super::super::trade_store::is_status_transition_allowed(&trade.status, new_status) {
            log::debug!(
                "apply_status rejected transition {:?} → {:?} from {action:?} on trade {}",
                trade.status,
                new_status,
                trade.order_id
            );
            // Rollback side-effect mutations from the snapshot so that
            // rejected transitions don't leak field changes (e.g., a stale
            // AddInvoice arriving after Success would otherwise set
            // pending_hold_invoice on a terminal trade).
            *trade = snapshot;
            return (None, Vec::new());
        }
    }

    (status, toasts)
}

/// Config-resolved form of [`apply_mostro_action_from`]: the expected daemon
/// is read from the persisted node config ([`configured_daemon_pubkey`]).
///
/// Fails closed — `(None, [])`, `trade` untouched — when no daemon is
/// configured, so a caller that cannot supply the key explicitly is never
/// left applying actions from anyone. Prefer the explicit `*_from` form
/// where the daemon key is already in scope.
#[allow(clippy::type_complexity)]
pub fn apply_mostro_action(
    trade: &mut super::super::trade_store::Trade,
    action: mostro_core::prelude::Action,
    payload: &Option<mostro_core::prelude::Payload>,
    sender: PublicKey,
    my_pk_hex: &str,
) -> (
    Option<super::super::trade_store::TradeStatus>,
    Vec<super::super::toast::MostroToast>,
) {
    let Some(expected_daemon) = configured_daemon_pubkey() else {
        log::warn!(
            "mostro: no daemon configured; refusing action {:?} on trade {}",
            action,
            trade.order_id
        );
        return (None, Vec::new());
    };
    apply_mostro_action_from(trade, action, payload, sender, &expected_daemon, my_pk_hex)
}


