use nostr::prelude::*;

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
    enum ActionSideEffect {
        AutoCloseByRelease(String),
        AutoCloseByCancel(String),
        MarkAdminSettled(String),
        MarkAdminCanceled(String),
        RecordPeerReputation(mostro_core::prelude::Peer),
        MergeOrders(Vec<mostro_core::prelude::SmallOrder>),
    }
    let mut side_effects: Vec<ActionSideEffect> = Vec::new();

    let status = match action {
        A::AddBondInvoice => {
            let is_payout = matches!(kind, P::BondPayoutRequest(_));
            if let P::BondPayoutRequest(bpr) = kind {
                trade.bond_slashed_at = Some(bpr.slashed_at);
                if bpr.order.amount > 0 {
                    trade.bond_payout_amount_sats = Some(bpr.order.amount);
                }
                let window_days = super::super::node_config::resolve_daemon_for_trade(trade)
                    .map(|r| r.config.bond_payout_claim_window_days)
                    .ok()
                    .or_else(|| {
                        dioxus::core::Runtime::try_current()
                            .and_then(|_| super::super::node_config::try_get())
                            .map(|n| n.bond_payout_claim_window_days)
                    })
                    .filter(|&d| d > 0)
                    .unwrap_or(15);
                let deadline = bpr.slashed_at + (window_days as i64 * 86400);
                trade.bond_payout_deadline = Some(deadline);
                trade.needs_bond_payout = true;
                trade.bond_payout_accepted = false;
                trade.bond_payout_completed = false;
                let amount_str = if bpr.order.amount > 0 {
                    format!(" ({} sats)", bpr.order.amount)
                } else {
                    String::new()
                };
                toasts.push(
                    MostroToast::warning("Bond payout claim").body(format!(
                        "A bond payout is ready to claim{amount_str}. Submit a Lightning invoice to receive your sats. Claim window: {}.",
                        format_future_deadline(deadline),
                    )).duration(std::time::Duration::from_secs(10)),
                );
            } else {
                // Only set `needs_bond_invoice` for paying an anti-abuse bond,
                // NOT when the daemon is asking for a winner's payout invoice.
                trade.needs_bond_invoice = true;
            }
            if is_payout {
                None
            } else {
                match trade.role {
                    super::super::trade_store::TradeRole::Maker => Some(S::WaitingMakerBond),
                    super::super::trade_store::TradeRole::Taker => Some(S::WaitingTakerBond),
                }
            }
        }
        A::AddInvoice => {
            match kind {
                P::Order(small_order) => {
                    // MOSTRO-078: cross-check daemon-quoted AddInvoice payload
                    // against the local trade record before persisting `buyer_net_sats`.
                    let node_fee = trade
                        .daemon_fee_rate
                        .or_else(|| {
                            super::super::node_config::resolve_daemon_for_trade(trade)
                                .ok()
                                .and_then(|r| r.config.fee)
                        })
                        .or_else(|| {
                            dioxus::core::Runtime::try_current()
                                .and_then(|_| super::super::node_config::try_get())
                                .and_then(|n| n.fee)
                        });
                    match validate_add_invoice_for_trade(
                        trade,
                        small_order,
                        node_fee,
                        AddInvoiceFeeCheck::ExactOrUpperBound,
                    ) {
                        Ok((trusted_net, drift_warning)) => {
                            if trusted_net > 0 {
                                trade.buyer_net_sats = Some(trusted_net);
                            }
                            if let Some(warning) = drift_warning {
                                trade.add_invoice_drift_warning = Some(warning.clone());
                                toasts.push(
                                    MostroToast::warning("Check payout amount")
                                        .body(warning)
                                        .duration(std::time::Duration::from_secs(10)),
                                );
                            } else {
                                trade.add_invoice_drift_warning = None;
                            }
                        }
                        Err(reason) => {
                            log::warn!(
                                "mostro MOSTRO-078: rejected AddInvoice reply on trade {}: {reason}",
                                trade.order_id
                            );
                            *trade = snapshot;
                            trade.add_invoice_drift_warning = Some(reason.clone());
                            toasts.push(
                                MostroToast::error("Payout quote mismatch")
                                    .body(reason)
                                    .duration(std::time::Duration::from_secs(12)),
                            );
                            return (None, toasts);
                        }
                    }
                    if trade.status == S::PaymentFailed {
                        None
                    } else if matches!(trade.status, S::Settled | S::Success) {
                        toasts.push(
                            MostroToast::warning("Replacement payout invoice needed")
                                .body("Mostro could not pay your previous invoice. Submit a fresh invoice to receive your sats.")
                                .duration(std::time::Duration::from_secs(10)),
                        );
                        Some(S::PaymentFailed)
                    } else {
                        Some(S::WaitingBuyerInvoice)
                    }
                }
                P::PaymentRequest(_, _, _) => {
                    // `Payload::PaymentRequest` on `Action::AddInvoice` is strictly client → daemon
                    // (buyer submitting an invoice). Upstream daemons send `Payload::Order(SmallOrder)`
                    // or `Payload::Peer` (reputation notice). Fail closed so a hostile/forked daemon
                    // cannot smuggle an unvalidated quote or bypass `MOSTRO-078` / `PaymentFailed` recovery.
                    log::warn!(
                        "mostro P2-28: rejected daemon-sent Action::AddInvoice carrying unexpected Payload::PaymentRequest on trade {}",
                        trade.order_id
                    );
                    *trade = snapshot;
                    toasts.push(
                        MostroToast::warning("Ignored unexpected invoice payload")
                            .body("Daemon sent an invalid PaymentRequest payload on AddInvoice; ignoring it for safety.")
                            .duration(std::time::Duration::from_secs(8)),
                    );
                    return (None, toasts);
                }
                P::Peer(peer) => {
                    // `mostro/src/util.rs::notify_taker_reputation` sends `Action::AddInvoice`
                    // carrying `Payload::Peer(Peer { pubkey: "", reputation: Some(...) })` as a
                    // pure reputation metadata notice without changing status.
                    record_counterparty_peer_on_trade(trade, peer);
                    side_effects.push(ActionSideEffect::RecordPeerReputation(peer.clone()));
                    None
                }
                _ if trade.status == S::PaymentFailed => None,
                _ if matches!(trade.status, S::Settled | S::Success) => Some(S::PaymentFailed),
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
            match kind {
                P::PaymentRequest(maybe_order, bolt11, _) => {
                    if let Some(order) = maybe_order {
                        // Per `mostro/src/util.rs:1890`, `PayInvoice` carries
                        // `order.amount + order.fee` (seller total). Store it in
                        // `seller_total_sats` without clobbering gross `sats_amount`.
                        if order.amount > 0 {
                            trade.seller_total_sats = Some(order.amount);
                        }
                        if order.fiat_amount > 0 {
                            trade.fiat_amount = order.fiat_amount.to_string();
                        }
                        if !order.fiat_code.is_empty() {
                            trade.fiat_code = order.fiat_code.clone();
                        }
                    }
                    trade.pending_hold_invoice = Some(bolt11.clone());
                    trade.is_bond_invoice = Some(false);
                }
                P::Peer(peer) => {
                    // `mostro/src/util.rs::notify_taker_reputation` sends `Action::PayInvoice`
                    // carrying `Payload::Peer(Peer { pubkey: "", reputation: Some(...) })` as a
                    // pure reputation metadata notice (no bolt11 invoice, no status transition).
                    record_counterparty_peer_on_trade(trade, peer);
                    if dioxus::core::Runtime::try_current().is_some() {
                        super::super::ratings::record_peer_reputation(peer);
                    }
                    return (None, toasts);
                }
                _ => {}
            }
            Some(S::WaitingSellerToPay)
        }
        A::PayBondInvoice => {
            if let P::PaymentRequest(maybe_order, bolt11, _) = kind {
                if let Some(order) = maybe_order {
                    if let Some(real_id) = order.id
                        && trade.is_placeholder()
                    {
                        let real_str = real_id.to_string();
                        trade.order_id = real_str.clone();
                        if trade.d_tag.is_empty() {
                            trade.d_tag = real_str;
                        }
                    }
                    if order.fiat_amount > 0 && trade.fiat_amount.is_empty() {
                        trade.fiat_amount = order.fiat_amount.to_string();
                    }
                }
                trade.pending_hold_invoice = Some(bolt11.clone());
            }
            trade.is_bond_invoice = Some(true);
            match trade.role {
                super::super::trade_store::TradeRole::Maker => Some(S::WaitingMakerBond),
                super::super::trade_store::TradeRole::Taker => Some(S::WaitingTakerBond),
            }
        }
        A::WaitingSellerToPay => {
            match kind {
                P::Peer(peer) => {
                    record_counterparty_peer_on_trade(trade, peer);
                    side_effects.push(ActionSideEffect::RecordPeerReputation(peer.clone()));
                }
                // `mostro/src/util.rs::show_cashu_escrow_request` emits `WaitingSellerToPay`
                // carrying `Payload::Order(new_order)` with `amount`, `buyer_trade_pubkey`,
                // and `cashu_mint_url` for Cashu 2-of-3 escrow locking.
                P::Order(order) => {
                    if order.amount > 0 {
                        trade.sats_amount = Some(order.amount);
                    }
                    if order.fiat_amount > 0 {
                        trade.fiat_amount = order.fiat_amount.to_string();
                    }
                    if let Some(ref raw_mint) = order.cashu_mint_url
                        && let Ok(canon_mint) =
                            nostrblue_protocol::cashu_types::canonicalize_escrow_mint_url(raw_mint)
                    {
                        trade.cashu_mint_url = Some(canon_mint);
                    }
                    if trade.counterparty_pubkey.is_none() {
                        let candidates = [
                            order.buyer_trade_pubkey.as_deref(),
                            order.seller_trade_pubkey.as_deref(),
                        ];
                        for pk in candidates.iter().flatten() {
                            if let Some(norm) = normalize_pubkey_hex(pk)
                                && !my_pk_hex.eq_ignore_ascii_case(&norm)
                            {
                                trade.counterparty_pubkey = Some(norm);
                                break;
                            }
                        }
                    }
                }
                _ => {}
            }
            Some(S::WaitingSellerToPay)
        }
        A::WaitingBuyerInvoice => {
            if let P::Peer(peer) = kind {
                record_counterparty_peer_on_trade(trade, peer);
                side_effects.push(ActionSideEffect::RecordPeerReputation(peer.clone()));
            }
            Some(S::WaitingBuyerInvoice)
        }
        A::HoldInvoicePaymentAccepted => {
            match kind {
                P::Order(order) => {
                    // Per `mostro/src/app/add_invoice.rs:218` and `flow.rs:130`,
                    // `HoldInvoicePaymentAccepted` delivers buyer net (`amount - fee`).
                    if order.amount > 0 {
                        trade.buyer_net_sats = Some(order.amount);
                    }
                    if order.fiat_amount > 0 {
                        trade.fiat_amount = order.fiat_amount.to_string();
                    }
                    if trade.counterparty_pubkey.is_none() {
                        let candidates = [
                            order.buyer_trade_pubkey.as_deref(),
                            order.seller_trade_pubkey.as_deref(),
                        ];
                        for pk in candidates.iter().flatten() {
                            if let Some(norm) = normalize_pubkey_hex(pk)
                                && !my_pk_hex.eq_ignore_ascii_case(&norm)
                            {
                                trade.counterparty_pubkey = Some(norm);
                                break;
                            }
                        }
                    }
                }
                P::Peer(peer) => {
                    record_counterparty_peer_on_trade(trade, peer);
                    side_effects.push(ActionSideEffect::RecordPeerReputation(peer.clone()));
                }
                _ => {}
            }
            trade.pending_hold_invoice = None;
            trade.is_bond_invoice = None;
            Some(S::Active)
        }
        A::BuyerTookOrder => {
            match kind {
                P::Order(order) => {
                    // Per `mostro/src/app/add_invoice.rs:204` and `flow.rs:122`,
                    // `BuyerTookOrder` delivers seller total (`amount + fee`).
                    if order.amount > 0 {
                        trade.seller_total_sats = Some(order.amount);
                    }
                    if order.fiat_amount > 0 {
                        trade.fiat_amount = order.fiat_amount.to_string();
                    }
                    if let Some(buyer_pk) = &order.buyer_trade_pubkey
                        && trade.counterparty_pubkey.is_none()
                        && let Some(norm) = normalize_pubkey_hex(buyer_pk)
                        && !my_pk_hex.eq_ignore_ascii_case(&norm)
                    {
                        trade.counterparty_pubkey = Some(norm);
                    }
                }
                P::Peer(peer) => {
                    record_counterparty_peer_on_trade(trade, peer);
                    if dioxus::core::Runtime::try_current().is_some() {
                        super::super::ratings::record_peer_reputation(peer);
                    }
                    return (None, toasts);
                }
                _ => {}
            }
            Some(S::Active)
        }
        A::FiatSentOk => {
            if let P::Peer(peer) = kind {
                record_counterparty_peer_on_trade(trade, peer);
                side_effects.push(ActionSideEffect::RecordPeerReputation(peer.clone()));
            }
            // CRITICAL FUND SAFETY: Do NOT clear `trade.cancel_initiator` here!
            // The Mostro daemon's `fiat_sent_action` keeps `order.cancel_initiator_pubkey`
            // armed in SQLite. Preserving `Some(CancelInitiator::Peer)` lets the UI block
            // the buyer from inadvertently completing cooperative cancel step 2 after fiat
            // was sent (which would refund the seller's hold invoice).
            trade.fiat_was_sent = true;
            Some(S::FiatSent)
        }
        A::HoldInvoicePaymentSettled | A::Released => {
            trade.cancel_initiator = None;
            if let Some(ref did) = trade.dispute_id {
                side_effects.push(ActionSideEffect::AutoCloseByRelease(did.clone()));
            }
            Some(S::Settled)
        }
        A::PurchaseCompleted => {
            trade.cancel_initiator = None;
            if let P::PayoutProof(proof) = kind {
                trade.payout_proof = Some(super::super::trade_store::PayoutProofRecord {
                    payment_request: proof.payment_request.clone(),
                    preimage: proof.preimage.clone(),
                    amount: proof.amount,
                });
                if proof.amount > 0 {
                    trade.buyer_net_sats = Some(proof.amount);
                }
            }
            trade.payment_failed_reason = None;
            Some(S::Success)
        }
        A::Canceled => {
            if let Some(ref did) = trade.dispute_id {
                side_effects.push(ActionSideEffect::AutoCloseByCancel(did.clone()));
            }
            if trade.cancel_initiator.is_none() {
                trade.cancel_initiator = Some(super::super::trade_store::CancelInitiator::Daemon);
            }
            Some(S::Canceled)
        }
        A::HoldInvoicePaymentCanceled => {
            // `mostrod` emits `HoldInvoicePaymentCanceled` when the Lightning
            // hold invoice expires or is canceled at LND. If the buyer already
            // marked fiat sent or a dispute is open, NEVER mark the trade
            // `Canceled` or auto-close the dispute — the trade remains in
            // `FiatSent`/`Dispute` until resolved by the parties or a solver.
            if matches!(trade.status, S::FiatSent | S::Dispute) {
                toasts.push(
                    MostroToast::error("Hold invoice canceled during active dispute/fiat phase")
                        .body("The Lightning hold invoice expired or was canceled while fiat was already sent or disputed. Your trade and dispute remain open — contact the solver in Dispute Chat.")
                        .duration(std::time::Duration::from_secs(12)),
                );
                None
            } else {
                if trade.cancel_initiator.is_none() {
                    trade.cancel_initiator =
                        Some(super::super::trade_store::CancelInitiator::Daemon);
                }
                Some(S::Canceled)
            }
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
            if let Some(ref did) = trade.dispute_id {
                side_effects.push(ActionSideEffect::AutoCloseByCancel(did.clone()));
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
            let previous_solver = trade.solver_pubkey.clone();
            let mut took_over = false;
            if let Some(solver_pk) = super::super::helpers::extract_peer_pubkey(payload) {
                let solver_hex = solver_pk.to_hex();
                if let Some(ref prev) = previous_solver
                    && !prev.eq_ignore_ascii_case(&solver_hex)
                {
                    took_over = true;
                }
                trade.solver_pubkey = Some(solver_hex);
            } else {
                log::warn!(
                    "AdminTookDispute for trade {} missing Payload::Peer; \
                     solver_pubkey left unset (was {:#?})",
                    trade.order_id,
                    payload
                );
            }
            if let Some(P::Peer(peer)) = payload {
                side_effects.push(ActionSideEffect::RecordPeerReputation(peer.clone()));
            }
            if took_over {
                toasts.push(
                    MostroToast::info("Human solver took over")
                        .body("A human solver has taken over your dispute.")
                        .duration(std::time::Duration::from_secs(6)),
                );
            } else {
                toasts.push(
                    MostroToast::info("Solver assigned")
                        .body("A solver has been assigned to your dispute.")
                        .duration(std::time::Duration::from_secs(5)),
                );
            }
            Some(S::Dispute)
        }
        A::AdminCanceled => {
            // Phase 3.5 (F15): admin/solver canceled. If bonds are enabled
            // on the daemon, a trailing `Action::BondSlashed` may follow
            // within ~60s; `cleanup_expired` honors `cancel_initiator ==
            // Admin` to defer deletion past that window.
            trade.cancel_initiator = Some(super::super::trade_store::CancelInitiator::Admin);
            if let Some(ref did) = trade.dispute_id {
                side_effects.push(ActionSideEffect::MarkAdminCanceled(did.clone()));
            }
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
            if let Some(ref did) = trade.dispute_id {
                side_effects.push(ActionSideEffect::MarkAdminSettled(did.clone()));
            }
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
                trade.payment_failed_reason = info.reason.map(payment_failed_reason_code);
                let guidance = info
                    .reason
                    .map(payment_failed_reason_guidance)
                    .unwrap_or_default();
                let body = if guidance.is_empty() {
                    format!(
                        "Up to {} retries, every {}s.",
                        info.payment_attempts, info.payment_retries_interval
                    )
                } else {
                    format!(
                        "{guidance} (Up to {} retries, every {}s.)",
                        info.payment_attempts, info.payment_retries_interval
                    )
                };
                toasts.push(
                    MostroToast::error("Payment failed")
                        .body(body)
                        .duration(std::time::Duration::from_secs(10)),
                );
            }
            Some(S::PaymentFailed)
        }
        A::BondInvoiceAccepted => {
            trade.needs_bond_invoice = false;
            // Keep `needs_bond_payout = true` until `BondPayoutCompleted` arrives so
            // `has_unpaid_bond_claim` keeps monitoring/GC/key-rotation protection active
            // in case LND retries exhaust and the daemon re-prompts for a fresh invoice.
            // UI components gate the submit-invoice prompt on `!bond_payout_accepted`.
            trade.needs_bond_payout = true;
            trade.bond_payout_accepted = true;
            toasts.push(
                MostroToast::info("Bond payout accepted")
                    .body("Your bond payout invoice has been accepted by the daemon.")
                    .duration(std::time::Duration::from_secs(4)),
            );
            None
        }
        A::InvoiceUpdated => {
            // `InvoiceUpdated` confirms the buyer's replacement payout invoice on
            // `SettledHoldInvoice` (`mostro/src/app/add_invoice.rs:25-60`) — NEVER
            // touch `pending_hold_invoice` (which holds seller hold/bond invoices).
            if let Some(pending) = trade.pending_payout_invoice.take() {
                trade.my_payout_invoice = Some(pending);
            } else if let P::PaymentRequest(_, bolt11, _) = kind {
                trade.my_payout_invoice = Some(bolt11.clone());
            } else if let P::Order(ord) = kind
                && let Some(ref inv) = ord.buyer_invoice
                && !inv.trim().is_empty()
            {
                trade.my_payout_invoice = Some(inv.trim().to_string());
            }
            trade.payment_failed_reason = None;
            trade.payment_failed_attempts = None;
            trade.payment_failed_retries_interval = None;
            toasts.push(
                MostroToast::info("Invoice updated")
                    .body("Your replacement payout invoice was accepted — payout retry is in progress.")
                    .duration(std::time::Duration::from_secs(5)),
            );
            if trade.status == S::PaymentFailed {
                Some(S::Settled)
            } else {
                None
            }
        }
        A::NewOrder => {
            let mut republished_to_pending = false;
            if let P::Order(order) = kind {
                if let Some(real_id) = order.id {
                    let real_str = real_id.to_string();
                    trade.order_id = real_str.clone();
                    if trade.d_tag.is_empty() {
                        trade.d_tag = real_str;
                    }
                }
                if order.amount > 0 {
                    trade.sats_amount = Some(order.amount);
                }
                if order.fiat_amount > 0 && trade.fiat_amount.is_empty() {
                    trade.fiat_amount = order.fiat_amount.to_string();
                }
                if !order.fiat_code.is_empty() && trade.fiat_code.is_empty() {
                    trade.fiat_code = order.fiat_code.clone();
                }
                if order.min_amount.is_some() {
                    trade.min_fiat = order.min_amount.map(|v| v as f64);
                }
                if order.max_amount.is_some() {
                    trade.max_fiat = order.max_amount.map(|v| v as f64);
                }
                if let Some(exp) = order.expires_at
                    && exp > 0
                {
                    trade.expires_at = Some(exp);
                }
                if let Some(ref raw_mint) = order.cashu_mint_url
                    && let Ok(canon_mint) =
                        nostrblue_protocol::cashu_types::canonicalize_escrow_mint_url(raw_mint)
                {
                    trade.cashu_mint_url = Some(canon_mint);
                }
                // Maker book republish / post-maker-bond completion: the daemon
                // returns the maker's order to `Pending` on the book when a
                // prospective taker timed out or the maker's upfront bond settled.
                if trade.role == super::super::trade_store::TradeRole::Maker
                    && order.status == Some(mostro_core::order::Status::Pending)
                    && matches!(
                        trade.status,
                        S::WaitingBond
                            | S::WaitingMakerBond
                            | S::WaitingTakerBond
                            | S::WaitingBuyerInvoice
                            | S::WaitingSellerToPay
                    )
                {
                    trade.pending_hold_invoice = None;
                    trade.is_bond_invoice = None;
                    trade.needs_bond_invoice = false;
                    trade.counterparty_pubkey = None;
                    trade.counterparty_reputation = None;
                    trade.my_payout_invoice = None;
                    trade.pending_payout_invoice = None;
                    trade.add_invoice_drift_warning = None;
                    trade.buyer_net_sats = None;
                    trade.seller_total_sats = None;
                    trade.payer_declaration_hash = None;
                    trade.payer_declared_by_me = false;
                    trade.payer_history = None;
                    trade.fiat_was_sent = false;
                    trade.cancel_initiator = None;
                    republished_to_pending = true;
                    toasts.push(
                        MostroToast::info("Order back on book")
                            .body("Your order is now active on the public order book.")
                            .duration(std::time::Duration::from_secs(5)),
                    );
                }
            }
            if republished_to_pending {
                Some(S::Pending)
            } else {
                None
            }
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
            // Advance Settled -> Success, and for sellers also allow FiatSent -> Success
            // in case `HoldInvoicePaymentSettled` was dropped or reordered behind `Rate` (`H2`).
            if trade.status == S::Settled
                || (trade.is_seller() && trade.status == S::FiatSent)
            {
                trade.cancel_initiator = None;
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
            // `Action::BondSlashed` is the forfeiture notice sent to the
            // SLASHED user (who loses their bond and has NO claim). Only the
            // winning counterparty receives `Action::AddBondInvoice(BondPayoutRequest)`.
            let now = crate::platform::timestamp::now_secs() as i64;
            trade.bond_slashed_at = Some(now);
            trade.needs_bond_payout = false;
            trade.needs_bond_invoice = false;
            let amount_hint = if let P::Order(slashed_order) = kind {
                format!("{} sats", slashed_order.amount)
            } else {
                "see trade detail".to_string()
            };
            let cause_is_dispute = trade.dispute_id.is_some()
                || matches!(trade.status, S::Dispute);
            let (title, detail) = if cause_is_dispute {
                (
                    "Bond slashed (dispute)",
                    "A solver decided the dispute against you.",
                )
            } else {
                (
                    "Bond slashed (timeout)",
                    "You missed a waiting-state deadline.",
                )
            };
            toasts.push(
                MostroToast::warning(title)
                    .body(format!(
                        "{detail} Your anti-abuse bond ({amount_hint}) was forfeited."
                    ))
                    .duration(std::time::Duration::from_secs(8)),
            );
            None
        }
        A::BondPayoutCompleted => {
            trade.needs_bond_payout = false;
            trade.needs_bond_invoice = false;
            trade.bond_payout_accepted = true;
            trade.bond_payout_completed = true;
            toasts.push(
                MostroToast::info("Bond payout complete")
                    .body("Your bond payout has been processed.")
                    .duration(std::time::Duration::from_secs(5)),
            );
            None
        }
        A::TradePubkey => {
            if let P::Peer(peer) = kind {
                if let Some(norm) = normalize_pubkey_hex(&peer.pubkey)
                    && !my_pk_hex.eq_ignore_ascii_case(&norm)
                {
                    trade.counterparty_pubkey = Some(norm);
                }
                record_counterparty_peer_on_trade(trade, peer);
                side_effects.push(ActionSideEffect::RecordPeerReputation(peer.clone()));
            } else {
                // Late maker key-rotation confirmation arriving via session monitor:
                // promote any staged pending_rotation_pubkey / pending_rotation_index,
                // keep watching the pre-rotation key briefly for in-flight takes,
                // keep `maker_pubkey` synced for Maker, and mark the new key for
                // `pow_first_contact` during the daemon's 60s `SpamGate` refresh window.
                let prev_pk_and_idx = trade.my_trade_pubkey.clone().zip(trade.trade_index);
                if let Some(rot_pk) = trade.pending_rotation_pubkey.take() {
                    super::super::node_config::mark_trade_pubkey_needs_first_contact_pow(&rot_pk);
                    if let Some((prev_pk, prev_idx)) = prev_pk_and_idx
                        && !prev_pk.eq_ignore_ascii_case(&rot_pk)
                    {
                        super::orders::register_recent_pre_rotation_key(
                            &trade.order_id,
                            &prev_pk,
                            prev_idx,
                            trade.privacy_mode,
                            trade.last_request_id,
                        );
                    }
                    trade.my_trade_pubkey = Some(rot_pk.clone());
                    if trade.role == super::super::trade_store::TradeRole::Maker {
                        trade.maker_pubkey = rot_pk;
                    }
                }
                if let Some(rot_idx) = trade.pending_rotation_index.take() {
                    trade.trade_index = Some(rot_idx);
                }
                toasts.push(
                    MostroToast::info("Trade key rotated")
                        .body("Your maker trade pubkey was rotated on the daemon.")
                        .duration(std::time::Duration::from_secs(4)),
                );
            }
            None
        }
        A::PayerDeclared => {
            if let P::PayerDeclaration(decl) = kind {
                trade.payer_declaration_hash = Some(decl.payment_hash.clone());
                if trade.is_buyer() {
                    trade.payer_declared_by_me = true;
                    toasts.push(
                        MostroToast::info("Payer account declared")
                            .body("Your fiat sender commitment was recorded by Mostro.")
                            .duration(std::time::Duration::from_secs(4)),
                    );
                } else {
                    toasts.push(
                        MostroToast::info("Buyer declared payer account")
                            .body("Verify the buyer's fiat sender details against their committed hash before releasing.")
                            .duration(std::time::Duration::from_secs(6)),
                    );
                }
            }
            None
        }
        A::PaymentHistory => {
            if let P::PaymentHistory(hist) = kind {
                trade.payer_history = Some(hist.clone());
                if !hist.payment_hash.is_empty() {
                    trade.payer_declaration_hash = Some(hist.payment_hash.clone());
                }
                let summary = match hist.buyer_mode {
                    mostro_core::payer::BuyerMode::Reputation => format!(
                        "{} prior successful trade(s) across {} distinct seller(s).",
                        hist.successful_trades, hist.distinct_counterparties
                    ),
                    mostro_core::payer::BuyerMode::FullPrivacy
                    | mostro_core::payer::BuyerMode::Unknown => {
                        "Full Privacy buyer — cross-trade history unavailable.".to_string()
                    }
                };
                toasts.push(
                    MostroToast::info("Payer history received")
                        .body(summary)
                        .duration(std::time::Duration::from_secs(6)),
                );
            }
            None
        }
        A::CashuEscrowLocked => {
            trade.cashu_escrow_locked = Some(true);
            toasts.push(
                MostroToast::info("Cashu escrow locked")
                    .body("The 2-of-3 Cashu escrow token is locked on the daemon — trade is now active.")
                    .duration(std::time::Duration::from_secs(5)),
            );
            // `mostrod v0.20.5` emits ONLY `Action::CashuEscrowLocked` (payload: None)
            // when Cashu escrow locks (never `HoldInvoicePaymentAccepted`); advance
            // `WaitingSellerToPay` -> `Active` so both parties can proceed.
            Some(S::Active)
        }
        A::CashuPmSignature => {
            if let P::CashuSignatures(sigs) = kind {
                for sig in sigs {
                    if let Ok(encoded) = serde_json::to_string(sig)
                        && !trade.cashu_pm_signatures.iter().any(|existing| {
                            existing == &encoded
                                || serde_json::from_str::<mostro_core::prelude::CashuProofSignature>(
                                    existing,
                                )
                                .is_ok_and(|e| e.secret == sig.secret && e.signature == sig.signature)
                        })
                    {
                        trade.cashu_pm_signatures.push(encoded);
                    }
                }
            }
            toasts.push(
                MostroToast::info("Cashu signature received")
                    .body("The daemon delivered its Cashu escrow signature so you can sweep the locked ecash.")
                    .duration(std::time::Duration::from_secs(6)),
            );
            None
        }
        A::ReputationExported | A::ReputationImported => {
            log::debug!("Portable reputation response {action:?} handled on account channel");
            None
        }
        A::Orders => {
            if let P::Orders(small_orders) = kind {
                side_effects.push(ActionSideEffect::MergeOrders(small_orders.clone()));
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

    let allow_payment_failed_recovery = action == A::AddInvoice;
    let allow_invoice_updated_recovery = action == A::InvoiceUpdated;
    let is_cashu_escrow = trade
        .cashu_mint_url
        .as_deref()
        .is_some_and(|u| !u.trim().is_empty());
    if let Some(ref new_status) = status
        && !super::super::trade_store::is_status_transition_allowed_for_trade_with_flags(
            trade.role,
            &trade.kind,
            &trade.status,
            new_status,
            super::super::trade_store::StatusTransitionOptions {
                allow_payment_failed_recovery,
                allow_invoice_updated_recovery,
                is_cashu_escrow,
            },
        )
    {
        log::debug!(
            "apply_status rejected transition {:?} → {:?} from {action:?} on trade {}",
            trade.status,
            new_status,
            trade.order_id
        );
        *trade = snapshot;
        return (None, Vec::new());
    }

    // Execute global store side effects ONLY AFTER the monotonicity guard passes
    // and only when inside a Dioxus runtime (safe for headless unit tests).
    if dioxus::core::Runtime::try_current().is_some() {
        for effect in side_effects {
            match effect {
                ActionSideEffect::AutoCloseByRelease(did) => {
                    super::super::dispute_store::mark_auto_closed_by_release(&did);
                }
                ActionSideEffect::AutoCloseByCancel(did) => {
                    super::super::dispute_store::mark_auto_closed_by_cancel(&did);
                }
                ActionSideEffect::MarkAdminSettled(did) => {
                    super::super::dispute_store::mark_admin_settled(&did);
                }
                ActionSideEffect::MarkAdminCanceled(did) => {
                    super::super::dispute_store::mark_admin_canceled(&did);
                }
                ActionSideEffect::RecordPeerReputation(peer) => {
                    super::super::ratings::record_peer_reputation(&peer);
                }
                ActionSideEffect::MergeOrders(small_orders) => {
                    let count = super::super::restore::merge_small_orders(&small_orders);
                    if count > 0 {
                        log::info!("Action::Orders enriched {count} trades");
                        let order_id_for_publish = trade.order_id.clone();
                        crate::platform::spawn::spawn_forever_catch_unwind(
                            "mostro_merge_orders_publish",
                            async move {
                                let _ = super::super::trade_store::publish().await;
                                log::debug!(
                                    "Published trades after Orders merge for {order_id_for_publish}"
                                );
                            },
                        );
                    }
                }
            }
        }
    }

    (status, toasts)
}

/// Format a future Unix timestamp (seconds) as a readable countdown
/// (e.g. `"29d 23h remaining"` or `"expired"`). Unlike `format_relative_time`,
/// which is past-only, this handles future deadlines accurately.
pub fn format_future_deadline(deadline_secs: i64) -> String {
    let now = crate::platform::timestamp::now_secs() as i64;
    let remaining = deadline_secs.saturating_sub(now);
    if remaining <= 0 {
        return "expired".to_string();
    }
    let days = remaining / 86_400;
    let hours = (remaining % 86_400) / 3_600;
    let mins = (remaining % 3_600) / 60;
    if days > 0 {
        format!("{days}d {hours}h remaining")
    } else if hours > 0 {
        format!("{hours}h {mins}m remaining")
    } else {
        format!("{}m remaining", mins.max(1))
    }
}

/// Parse a Nostr pubkey (64-hex or `npub1...`) into canonical lowercase 64-hex.
pub(crate) fn normalize_pubkey_hex(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    PublicKey::parse(trimmed).ok().map(|pk| pk.to_hex())
}

/// Record counterparty pubkey + inline reputation snapshot on `Trade` only
/// (global `ratings` side effect is deferred past monotonicity verification).
fn record_counterparty_peer_on_trade(
    trade: &mut super::super::trade_store::Trade,
    peer: &mostro_core::prelude::Peer,
) {
    if trade.counterparty_pubkey.is_none()
        && let Some(norm) = normalize_pubkey_hex(&peer.pubkey)
    {
        trade.counterparty_pubkey = Some(norm);
    }
    if let Some(rep) = peer.reputation.as_ref() {
        trade.counterparty_reputation = Some(super::super::trade_store::CounterpartyReputation {
            rating: rep.rating,
            reviews: rep.reviews.max(0) as u32,
            days: rep.operating_days,
        });
    }
}

/// Fee verification strictness for `MOSTRO-078` `AddInvoice` checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddInvoiceFeeCheck {
    /// Sync `TakeSell` path: daemon `fee` is required for fixed-price orders.
    ExactRequired,
    /// Async DM path (e.g., post-bond): exact match if `fee` is known; otherwise
    /// require `0 < returned.amount <= book_amount`.
    ExactOrUpperBound,
}

/// Mostro split fee charged to each side (`(fee_rate * amount / 2.0).round()`),
/// matching `mostro::util::get_fee`.
pub fn mostro_split_fee(amount: i64, fee_rate: f64) -> i64 {
    if amount <= 0 || !fee_rate.is_finite() || fee_rate <= 0.0 {
        return 0;
    }
    ((fee_rate * amount as f64) / 2.0).round() as i64
}

/// Expected buyer payout invoice sats for a fixed-price order (`book_amount - split_fee`).
pub fn expected_buyer_invoice_sats(book_amount: i64, fee_rate: f64) -> i64 {
    book_amount.saturating_sub(mostro_split_fee(book_amount, fee_rate))
}

/// Strict `MOSTRO-078` validation for a sync `TakeSell` `Action::AddInvoice` reply
/// against the NIP-69 book order the user explicitly took.
pub fn validate_take_sell_add_invoice_reply(
    requested: &crate::utils::nip69::P2POrder,
    returned: &mostro_core::prelude::SmallOrder,
    take_fiat_amount: Option<i64>,
    fee_rate: Option<f64>,
    fee_check: AddInvoiceFeeCheck,
) -> Result<(i64, Option<String>), String> {
    let req_uuid = uuid::Uuid::parse_str(&requested.order_id)
        .map_err(|_| "Taken order is missing a valid UUID".to_string())?;
    let ret_uuid = returned
        .id
        .ok_or_else(|| "AddInvoice reply missing order id".to_string())?;
    if ret_uuid != req_uuid {
        return Err(format!(
            "AddInvoice order id mismatch: took {req_uuid}, daemon sent {ret_uuid}"
        ));
    }

    let kind = returned
        .kind
        .ok_or_else(|| "AddInvoice reply missing order kind".to_string())?;
    if kind != mostro_core::order::Kind::Sell {
        return Err(format!(
            "AddInvoice after take-sell must be a sell order, got {kind:?}"
        ));
    }

    let status = returned
        .status
        .ok_or_else(|| "AddInvoice reply missing order status".to_string())?;
    if status != mostro_core::order::Status::WaitingBuyerInvoice {
        return Err(format!(
            "AddInvoice status mismatch: expected waiting-buyer-invoice, got {status:?}"
        ));
    }

    if returned.fiat_code.trim().is_empty() {
        return Err("AddInvoice reply missing fiat currency".to_string());
    }
    if !returned.fiat_code.eq_ignore_ascii_case(&requested.currency) {
        return Err(format!(
            "AddInvoice currency mismatch: expected {}, got {}",
            requested.currency, returned.fiat_code
        ));
    }

    let expected_fiat = take_fiat_amount.or(match requested.fiat_amount {
        crate::utils::nip69::FiatAmount::Fixed(v) if v.is_finite() && v > 0.0 => {
            Some(v.round() as i64)
        }
        _ => None,
    });
    let expected_fiat = expected_fiat
        .filter(|&f| f > 0)
        .ok_or_else(|| "Taken order is missing a valid fiat amount".to_string())?;
    if returned.fiat_amount != expected_fiat {
        return Err(format!(
            "AddInvoice fiat amount mismatch: expected {expected_fiat}, got {}",
            returned.fiat_amount
        ));
    }

    if returned.amount <= 0 {
        return Err(format!(
            "AddInvoice quoted non-positive satoshis ({})",
            returned.amount
        ));
    }

    // Fixed-price book order (no range override): enforce exact net sats.
    if requested.amount_sats > 0 && take_fiat_amount.is_none() {
        let book_sats = i64::try_from(requested.amount_sats)
            .map_err(|_| "Book order satoshi amount out of range".to_string())?;
        if let Some(rate) = fee_rate {
            let expected = expected_buyer_invoice_sats(book_sats, rate);
            if returned.amount != expected {
                return Err(format!(
                    "AddInvoice sats mismatch: expected {expected} sats (book {book_sats} minus split fee), daemon quoted {} sats",
                    returned.amount
                ));
            }
            return Ok((expected, None));
        }
        return match fee_check {
            AddInvoiceFeeCheck::ExactRequired => Err(
                "Cannot verify fixed-price AddInvoice sats without daemon fee rate from kind-38385 info."
                    .to_string(),
            ),
            AddInvoiceFeeCheck::ExactOrUpperBound => {
                if returned.amount > book_sats {
                    Err(format!(
                        "AddInvoice sats ({}) exceeds fixed book order amount ({book_sats})",
                        returned.amount
                    ))
                } else {
                    Ok((returned.amount, None))
                }
            }
        };
    }

    // Market-price / range order: positive sats required; warn if >15% drift from local rate.
    let premium_factor = 1.0 - requested.premium.unwrap_or(0.0) / 100.0;
    let drift_warning = crate::services::btc_price::get_btc_price(&requested.currency)
        .and_then(|btc_price| {
            let raw = (expected_fiat as f64 / btc_price) * 100_000_000.0 * premium_factor;
            if raw.is_finite() && raw > 0.0 {
                let gross = raw.round() as i64;
                let expected_net = fee_rate
                    .map(|r| expected_buyer_invoice_sats(gross, r))
                    .unwrap_or(gross);
                check_add_invoice_amount_drift(expected_net, returned.amount)
            } else {
                None
            }
        });
    Ok((returned.amount, drift_warning))
}

/// `MOSTRO-078` validation for inbound async `Action::AddInvoice(Payload::Order)`
/// against an existing local `Trade` record.
pub fn validate_add_invoice_for_trade(
    trade: &super::super::trade_store::Trade,
    returned: &mostro_core::prelude::SmallOrder,
    fee_rate: Option<f64>,
    fee_check: AddInvoiceFeeCheck,
) -> Result<(i64, Option<String>), String> {
    if let Ok(trade_uuid) = uuid::Uuid::parse_str(&trade.order_id) {
        if let Some(ret_uuid) = returned.id {
            if ret_uuid != trade_uuid {
                return Err(format!(
                    "AddInvoice order id mismatch: expected {trade_uuid}, got {ret_uuid}"
                ));
            }
        } else if trade.fixed_price_sats.is_some() {
            return Err("AddInvoice reply missing order id".to_string());
        }
    }

    if let Some(ret_kind) = returned.kind
        && !trade.kind.is_empty()
        && !ret_kind.to_string().eq_ignore_ascii_case(&trade.kind)
    {
        return Err(format!(
            "AddInvoice order kind mismatch: expected {}, got {ret_kind}",
            trade.kind
        ));
    }

    if let Some(ret_status) = returned.status {
        let valid_status = if matches!(
            trade.status,
            super::super::trade_store::TradeStatus::Settled
                | super::super::trade_store::TradeStatus::Success
                | super::super::trade_store::TradeStatus::PaymentFailed
        ) {
            matches!(
                ret_status,
                mostro_core::order::Status::SettledHoldInvoice
                    | mostro_core::order::Status::WaitingBuyerInvoice
            )
        } else {
            ret_status == mostro_core::order::Status::WaitingBuyerInvoice
        };
        if !valid_status {
            return Err(format!(
                "AddInvoice status mismatch: unexpected daemon status {ret_status:?}"
            ));
        }
    }

    if !returned.fiat_code.trim().is_empty()
        && !trade.fiat_code.is_empty()
        && !returned.fiat_code.eq_ignore_ascii_case(&trade.fiat_code)
    {
        return Err(format!(
            "AddInvoice currency mismatch: expected {}, got {}",
            trade.fiat_code, returned.fiat_code
        ));
    }

    if returned.fiat_amount > 0
        && let Ok(expected_fiat) = trade.fiat_amount.trim().parse::<i64>()
        && expected_fiat > 0
        && returned.fiat_amount != expected_fiat
    {
        return Err(format!(
            "AddInvoice fiat amount mismatch: expected {expected_fiat}, got {}",
            returned.fiat_amount
        ));
    }

    if returned.amount <= 0 {
        // Legacy synthetic or metadata-only orders with amount == 0 on non-fixed trades
        // keep buyer_net_sats untouched, while fixed-price orders fail closed.
        if trade.fixed_price_sats.is_some() {
            return Err(format!(
                "AddInvoice quoted non-positive satoshis ({})",
                returned.amount
            ));
        }
        return Ok((0, None));
    }

    if let Some(book_sats) = trade.fixed_price_sats.filter(|&s| s > 0) {
        if let Some(rate) = fee_rate {
            let expected = expected_buyer_invoice_sats(book_sats, rate);
            if returned.amount != expected {
                return Err(format!(
                    "AddInvoice sats mismatch: expected {expected} sats (book {book_sats} minus split fee), daemon quoted {} sats",
                    returned.amount
                ));
            }
            return Ok((expected, None));
        }
        return match fee_check {
            AddInvoiceFeeCheck::ExactRequired => Err(
                "Cannot verify fixed-price AddInvoice sats without daemon fee rate.".to_string(),
            ),
            AddInvoiceFeeCheck::ExactOrUpperBound => {
                if returned.amount > book_sats {
                    Err(format!(
                        "AddInvoice sats ({}) exceeds fixed book order amount ({book_sats})",
                        returned.amount
                    ))
                } else {
                    Ok((returned.amount, None))
                }
            }
        };
    }

    // Market-price / estimated order: warn inline if >15% drift from expected net sats.
    let drift_warning = trade
        .effective_buyer_payout_sats(fee_rate)
        .and_then(|v| i64::try_from(v).ok())
        .filter(|&expected_net| expected_net > 0)
        .and_then(|expected_net| check_add_invoice_amount_drift(expected_net, returned.amount));
    Ok((returned.amount, drift_warning))
}

/// MOSTRO-078: verify that a daemon-provided `AddInvoice` sats quote does not
/// wildly diverge (>15%) from our locally expected book sats.
pub fn check_add_invoice_amount_drift(expected_sats: i64, quoted_sats: i64) -> Option<String> {
    if expected_sats <= 0 || quoted_sats <= 0 {
        return None;
    }
    let diff = (quoted_sats - expected_sats).abs() as f64;
    let ratio = diff / (expected_sats as f64);
    if ratio > 0.15 {
        Some(format!(
            "Daemon requested an invoice for {quoted_sats} sats, which differs by {:.1}% from expected {expected_sats} sats. Double-check the exchange rate before submitting.",
            ratio * 100.0
        ))
    } else {
        None
    }
}

/// Map `mostro-core 0.18.0` `PaymentFailedReason` to its stable kebab-case wire code.
pub fn payment_failed_reason_code(reason: mostro_core::prelude::PaymentFailedReason) -> String {
    match reason {
        mostro_core::prelude::PaymentFailedReason::PayeeUnreachable => {
            "payee-unreachable".to_string()
        }
        mostro_core::prelude::PaymentFailedReason::NoRoute => "no-route".to_string(),
        _ => "unknown".to_string(),
    }
}

/// Human-readable, actionable recovery guidance for a classified payout failure reason.
pub fn payment_failed_reason_guidance(
    reason: mostro_core::prelude::PaymentFailedReason,
) -> &'static str {
    match reason {
        mostro_core::prelude::PaymentFailedReason::PayeeUnreachable => {
            "Your wallet appears unreachable or offline. Open your Lightning wallet and keep it active, or submit an invoice from another wallet."
        }
        mostro_core::prelude::PaymentFailedReason::NoRoute => {
            "No Lightning payment route was found within the fee cap. Submit a fresh invoice from a wallet with stronger inbound liquidity."
        }
        _ => "",
    }
}

/// Human-readable guidance from a stored kebab-case reason code on [`Trade`].
pub fn payment_failed_code_guidance(code: &str) -> Option<&'static str> {
    match code {
        "payee-unreachable" => Some(payment_failed_reason_guidance(
            mostro_core::prelude::PaymentFailedReason::PayeeUnreachable,
        )),
        "no-route" => Some(payment_failed_reason_guidance(
            mostro_core::prelude::PaymentFailedReason::NoRoute,
        )),
        _ => None,
    }
}


