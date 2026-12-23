//! Canonical single-source-of-truth `NextStep` state engine for Mostro trades.
//!
//! Unifies app-wide urgent banners, `My Trades` action buckets & badges,
//! `MostroTradeDetail` hero guidance, and `TradeActionPanel` prompts onto one
//! pure-Rust derivation with zero UI drift.

/// Normalized lifecycle state inputs for [`derive_next_step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TradePhase {
    Pending,
    WaitingBuyerInvoice,
    WaitingSellerToPay,
    WaitingBond,
    WaitingTakerBond,
    WaitingMakerBond,
    Active,
    FiatSent,
    Settled,
    Success,
    Canceled,
    CancelPending,
    CooperativelyCanceled,
    CanceledByAdmin,
    Expired,
    Dispute,
    PaymentFailed,
}

/// Who initiated a cooperative or administrative cancellation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CancelActor {
    User,
    Peer,
    Admin,
    Daemon,
}

/// Pure, runtime-free snapshot of a trade's actionable state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NextStepInput {
    pub phase: TradePhase,
    pub is_buyer: bool,
    pub is_maker: bool,
    pub is_cashu_escrow: bool,
    pub cashu_escrow_locked: bool,
    pub is_scruple: bool,
    pub has_pending_hold_invoice: bool,
    pub needs_bond_payout: bool,
    pub bond_payout_accepted: bool,
    pub bond_payout_expired: bool,
    pub bond_payout_amount_sats: Option<i64>,
    pub requires_payer_declaration: bool,
    pub payer_declared_by_me: bool,
    pub cancel_actor: Option<CancelActor>,
    pub fiat_was_sent: bool,
    pub rated: bool,
    pub payment_failed_reason: Option<String>,
}

/// Semantic visual tone for badges, hero cards, and banners.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NextStepTone {
    /// Immediate user action needed (amber/primary).
    ActionRequired,
    /// Time-sensitive or recovery action (red/amber).
    Urgent,
    /// Waiting on counterparty or daemon (neutral/blue).
    Waiting,
    /// Active mediation / dispute (purple/red).
    Dispute,
    /// Completed successfully (emerald).
    Completed,
    /// Closed / canceled / expired (muted).
    Closed,
}

/// Canonical next action or waiting state for a Mostro trade.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NextStep {
    ClaimSlashedBond {
        amount_sats: Option<i64>,
        expired: bool,
    },
    FixFailedPayout {
        reason: Option<String>,
    },
    RespondToCancel,
    PayBondInvoice {
        is_maker: bool,
    },
    AddInvoice,
    LockCashuEscrow,
    PayHoldInvoice,
    DeclarePayer,
    SendPaymentAndMarkSent {
        is_scruple: bool,
    },
    VerifyAndRelease {
        is_scruple: bool,
    },
    RateCounterparty,
    DisputeInProgress,
    WaitForCounterparty {
        summary: &'static str,
    },
    Settling,
    Completed,
    Closed,
}

impl NextStep {
    /// Whether the local user needs to perform an action right now (drives
    /// `My Trades` "Action Needed" bucket and tab badge count).
    pub fn is_user_action(&self) -> bool {
        matches!(
            self,
            NextStep::ClaimSlashedBond { expired: false, .. }
                | NextStep::FixFailedPayout { .. }
                | NextStep::RespondToCancel
                | NextStep::PayBondInvoice { .. }
                | NextStep::AddInvoice
                | NextStep::LockCashuEscrow
                | NextStep::PayHoldInvoice
                | NextStep::DeclarePayer
                | NextStep::SendPaymentAndMarkSent { .. }
                | NextStep::VerifyAndRelease { .. }
        )
    }

    /// Whether this step should surface in the app-wide `MostroUrgentTradeBanner`.
    pub fn is_urgent(&self) -> bool {
        self.is_user_action()
    }

    /// Whether this step represents a soft post-completion action (rating).
    pub fn is_optional_followup(&self) -> bool {
        matches!(self, NextStep::RateCounterparty)
    }

    /// Semantic tone for UI styling.
    pub fn tone(&self) -> NextStepTone {
        match self {
            NextStep::ClaimSlashedBond { expired: false, .. }
            | NextStep::FixFailedPayout { .. }
            | NextStep::RespondToCancel => NextStepTone::Urgent,
            NextStep::ClaimSlashedBond { expired: true, .. } | NextStep::Closed => {
                NextStepTone::Closed
            }
            NextStep::PayBondInvoice { .. }
            | NextStep::AddInvoice
            | NextStep::LockCashuEscrow
            | NextStep::PayHoldInvoice
            | NextStep::DeclarePayer
            | NextStep::SendPaymentAndMarkSent { .. }
            | NextStep::VerifyAndRelease { .. } => NextStepTone::ActionRequired,
            NextStep::DisputeInProgress => NextStepTone::Dispute,
            NextStep::WaitForCounterparty { .. } | NextStep::Settling => NextStepTone::Waiting,
            NextStep::RateCounterparty | NextStep::Completed => NextStepTone::Completed,
        }
    }

    /// Compact single-line prompt for urgent banners and trade list badges.
    pub fn short_label(&self) -> String {
        match self {
            NextStep::ClaimSlashedBond { expired: false, .. } => {
                "Claim anti-abuse bond payout".to_string()
            }
            NextStep::ClaimSlashedBond { expired: true, .. } => {
                "Bond payout claim expired".to_string()
            }
            NextStep::FixFailedPayout { .. } => "Payout failed — submit new invoice".to_string(),
            NextStep::RespondToCancel => "Counterparty requested mutual cancel".to_string(),
            NextStep::PayBondInvoice { is_maker: true } => {
                "Pay maker anti-abuse bond invoice".to_string()
            }
            NextStep::PayBondInvoice { is_maker: false } => {
                "Pay taker anti-abuse bond invoice".to_string()
            }
            NextStep::AddInvoice => "Submit payout Lightning invoice".to_string(),
            NextStep::LockCashuEscrow => "Lock 2-of-3 Cashu escrow tokens".to_string(),
            NextStep::PayHoldInvoice => "Pay Lightning hold invoice".to_string(),
            NextStep::DeclarePayer => "Declare payer account before sending".to_string(),
            NextStep::SendPaymentAndMarkSent { is_scruple: true } => {
                "Send XSL payment & mark sent".to_string()
            }
            NextStep::SendPaymentAndMarkSent { is_scruple: false } => {
                "Send fiat payment & mark sent".to_string()
            }
            NextStep::VerifyAndRelease { is_scruple: true } => {
                "Verify XSL tx & release sats".to_string()
            }
            NextStep::VerifyAndRelease { is_scruple: false } => {
                "Confirm fiat received & release sats".to_string()
            }
            NextStep::RateCounterparty => "Rate your counterparty".to_string(),
            NextStep::DisputeInProgress => "Dispute under solver mediation".to_string(),
            NextStep::WaitForCounterparty { summary } => (*summary).to_string(),
            NextStep::Settling => "Mostro is settling your payout".to_string(),
            NextStep::Completed => "Trade completed".to_string(),
            NextStep::Closed => "Trade closed".to_string(),
        }
    }

    /// Detailed guidance sentence for the `MostroTradeDetail` hero guidance card.
    pub fn guidance(&self) -> String {
        match self {
            NextStep::ClaimSlashedBond {
                amount_sats,
                expired: false,
            } => match amount_sats {
                Some(sats) if *sats > 0 => format!(
                    "Your counterparty's bond was slashed. Submit a Lightning invoice for {sats} sats before the claim window expires."
                ),
                _ => "Your counterparty's bond was slashed. Submit a Lightning invoice below to claim your bond payout.".to_string(),
            },
            NextStep::ClaimSlashedBond { expired: true, .. } => {
                "The bond payout claim window has expired.".to_string()
            }
            NextStep::FixFailedPayout { reason } => match reason.as_deref() {
                Some("payee-unreachable") => {
                    "Your wallet was unreachable when Mostro tried to pay. Provide a fresh Lightning invoice from an online wallet.".to_string()
                }
                Some("no-route") => {
                    "Mostro couldn't find a Lightning route to your invoice. Submit a new invoice with higher inbound liquidity or another wallet.".to_string()
                }
                _ => "Payout delivery failed. Submit a fresh Lightning invoice so Mostro can retry your sats payout.".to_string(),
            },
            NextStep::RespondToCancel => {
                "Your counterparty proposed a mutual cancel. Accept to close cleanly with no penalty, or continue the trade.".to_string()
            }
            NextStep::PayBondInvoice { .. } => {
                "Pay the anti-abuse bond hold invoice below. Your bond is automatically returned when the trade completes honestly.".to_string()
            }
            NextStep::AddInvoice => {
                "Provide a Lightning invoice (or Lightning Address) for the exact satoshi amount so Mostro can pay you once the seller releases.".to_string()
            }
            NextStep::LockCashuEscrow => {
                "Lock your sats into the 2-of-3 Cashu multisig escrow to activate the trade.".to_string()
            }
            NextStep::PayHoldInvoice => {
                "Pay the Lightning hold invoice to lock sats in escrow. Funds remain held until you confirm payment and release.".to_string()
            }
            NextStep::DeclarePayer => {
                "This daemon requires payer verification. Hash and declare the account you'll pay from before sending fiat.".to_string()
            }
            NextStep::SendPaymentAndMarkSent { is_scruple: true } => {
                "Send the agreed XSL amount to the seller's Scruple address, submit the txid, and mark payment sent.".to_string()
            }
            NextStep::SendPaymentAndMarkSent { is_scruple: false } => {
                "Coordinate payment details in encrypted peer chat, send the agreed fiat amount, then click Fiat Sent.".to_string()
            }
            NextStep::VerifyAndRelease { is_scruple: true } => {
                "Verify the buyer's XSL transaction on-chain (check confirmations & double-spend proof) before releasing sats.".to_string()
            }
            NextStep::VerifyAndRelease { is_scruple: false } => {
                "Check your bank or payment app directly to confirm settled funds arrived, then release the escrowed sats.".to_string()
            }
            NextStep::RateCounterparty => {
                "Settlement is complete. Leave an optional 1–5 star rating to strengthen Mostro's reputation network.".to_string()
            }
            NextStep::DisputeInProgress => {
                "A solver is mediating this dispute. Share evidence in the Solver Chat tab and avoid off-protocol side agreements.".to_string()
            }
            NextStep::WaitForCounterparty { summary } => format!("{summary}. You'll be notified automatically as soon as the state updates."),
            NextStep::Settling => {
                "Mostro has released escrow and is paying the buyer's Lightning invoice.".to_string()
            }
            NextStep::Completed => "All funds settled cleanly. Keep your payout proof for your records.".to_string(),
            NextStep::Closed => "No further action is required on this order.".to_string(),
        }
    }
}

/// Derive the canonical [`NextStep`] for a trade snapshot.
pub fn derive_next_step(input: &NextStepInput) -> NextStep {
    // 1. Slashed-bond claim applies even on terminal trades.
    if input.needs_bond_payout && !input.bond_payout_accepted {
        return NextStep::ClaimSlashedBond {
            amount_sats: input.bond_payout_amount_sats,
            expired: input.bond_payout_expired,
        };
    }

    match input.phase {
        TradePhase::Pending => NextStep::WaitForCounterparty {
            summary: if input.is_maker {
                "Waiting for a taker to match your order"
            } else {
                "Waiting for Mostro daemon confirmation"
            },
        },
        TradePhase::WaitingMakerBond => {
            if input.is_maker {
                NextStep::PayBondInvoice { is_maker: true }
            } else {
                NextStep::WaitForCounterparty {
                    summary: "Waiting for maker to pay anti-abuse bond",
                }
            }
        }
        TradePhase::WaitingTakerBond => {
            if !input.is_maker {
                NextStep::PayBondInvoice { is_maker: false }
            } else {
                NextStep::WaitForCounterparty {
                    summary: "Waiting for taker to pay anti-abuse bond",
                }
            }
        }
        TradePhase::WaitingBond => {
            if input.has_pending_hold_invoice {
                NextStep::PayBondInvoice {
                    is_maker: input.is_maker,
                }
            } else {
                NextStep::WaitForCounterparty {
                    summary: "Waiting for counterparty anti-abuse bond",
                }
            }
        }
        TradePhase::WaitingSellerToPay => {
            if !input.is_buyer {
                if input.is_cashu_escrow && !input.cashu_escrow_locked {
                    NextStep::LockCashuEscrow
                } else {
                    NextStep::PayHoldInvoice
                }
            } else {
                NextStep::WaitForCounterparty {
                    summary: "Waiting for seller to fund escrow",
                }
            }
        }
        TradePhase::WaitingBuyerInvoice => {
            if input.is_buyer {
                NextStep::AddInvoice
            } else {
                NextStep::WaitForCounterparty {
                    summary: "Waiting for buyer to submit payout invoice",
                }
            }
        }
        TradePhase::Active => {
            if input.is_buyer {
                if input.requires_payer_declaration && !input.payer_declared_by_me {
                    NextStep::DeclarePayer
                } else {
                    NextStep::SendPaymentAndMarkSent {
                        is_scruple: input.is_scruple,
                    }
                }
            } else {
                NextStep::WaitForCounterparty {
                    summary: if input.is_scruple {
                        "Waiting for buyer to send XSL payment"
                    } else {
                        "Waiting for buyer to send fiat payment"
                    },
                }
            }
        }
        TradePhase::FiatSent => {
            if !input.is_buyer {
                NextStep::VerifyAndRelease {
                    is_scruple: input.is_scruple,
                }
            } else {
                NextStep::WaitForCounterparty {
                    summary: "Waiting for seller to confirm payment & release sats",
                }
            }
        }
        TradePhase::CancelPending => {
            if input.cancel_actor == Some(CancelActor::Peer) {
                NextStep::RespondToCancel
            } else if !input.is_buyer && input.fiat_was_sent {
                NextStep::VerifyAndRelease {
                    is_scruple: input.is_scruple,
                }
            } else {
                NextStep::WaitForCounterparty {
                    summary: "Waiting for counterparty to confirm mutual cancel",
                }
            }
        }
        TradePhase::PaymentFailed => {
            if input.is_buyer {
                NextStep::FixFailedPayout {
                    reason: input.payment_failed_reason.clone(),
                }
            } else {
                NextStep::WaitForCounterparty {
                    summary: "Waiting for buyer to provide a new payout invoice",
                }
            }
        }
        TradePhase::Settled => NextStep::Settling,
        TradePhase::Dispute => NextStep::DisputeInProgress,
        TradePhase::Success => {
            if !input.rated {
                NextStep::RateCounterparty
            } else {
                NextStep::Completed
            }
        }
        TradePhase::Canceled
        | TradePhase::CooperativelyCanceled
        | TradePhase::CanceledByAdmin
        | TradePhase::Expired => NextStep::Closed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base(phase: TradePhase, is_buyer: bool, is_maker: bool) -> NextStepInput {
        NextStepInput {
            phase,
            is_buyer,
            is_maker,
            is_cashu_escrow: false,
            cashu_escrow_locked: false,
            is_scruple: false,
            has_pending_hold_invoice: false,
            needs_bond_payout: false,
            bond_payout_accepted: false,
            bond_payout_expired: false,
            bond_payout_amount_sats: None,
            requires_payer_declaration: false,
            payer_declared_by_me: false,
            cancel_actor: None,
            fiat_was_sent: false,
            rated: false,
            payment_failed_reason: None,
        }
    }

    #[test]
    fn buyer_and_seller_steps_cover_escrow_payer_scruple_and_bonds() {
        // Seller Lightning vs Cashu escrow
        let ln_seller = base(TradePhase::WaitingSellerToPay, false, true);
        assert_eq!(derive_next_step(&ln_seller), NextStep::PayHoldInvoice);
        assert!(derive_next_step(&ln_seller).is_urgent());

        let mut cashu_seller = base(TradePhase::WaitingSellerToPay, false, true);
        cashu_seller.is_cashu_escrow = true;
        assert_eq!(derive_next_step(&cashu_seller), NextStep::LockCashuEscrow);

        // Buyer waits while seller pays escrow
        let waiting_buyer = base(TradePhase::WaitingSellerToPay, true, false);
        assert!(!derive_next_step(&waiting_buyer).is_user_action());

        // Buyer active with payer declaration requirement vs normal vs Scruple
        let mut payer_req = base(TradePhase::Active, true, false);
        payer_req.requires_payer_declaration = true;
        assert_eq!(derive_next_step(&payer_req), NextStep::DeclarePayer);
        payer_req.payer_declared_by_me = true;
        assert_eq!(
            derive_next_step(&payer_req),
            NextStep::SendPaymentAndMarkSent { is_scruple: false }
        );

        let mut xsl_seller = base(TradePhase::FiatSent, false, true);
        xsl_seller.is_scruple = true;
        assert_eq!(
            derive_next_step(&xsl_seller),
            NextStep::VerifyAndRelease { is_scruple: true }
        );

        // Slashed bond claim overrides terminal Closed status until accepted or expired
        let mut bond_claim = base(TradePhase::CanceledByAdmin, true, false);
        bond_claim.needs_bond_payout = true;
        bond_claim.bond_payout_amount_sats = Some(5_000);
        let step = derive_next_step(&bond_claim);
        assert_eq!(
            step,
            NextStep::ClaimSlashedBond {
                amount_sats: Some(5_000),
                expired: false
            }
        );
        assert!(step.is_urgent());

        bond_claim.bond_payout_expired = true;
        assert!(!derive_next_step(&bond_claim).is_urgent());
    }

    #[test]
    fn bond_gating_and_mutual_cancel_match_role_semantics() {
        assert_eq!(
            derive_next_step(&base(TradePhase::WaitingMakerBond, true, true)),
            NextStep::PayBondInvoice { is_maker: true }
        );
        assert!(!derive_next_step(&base(TradePhase::WaitingMakerBond, true, false)).is_urgent());

        assert_eq!(
            derive_next_step(&base(TradePhase::WaitingTakerBond, false, false)),
            NextStep::PayBondInvoice { is_maker: false }
        );
        assert!(!derive_next_step(&base(TradePhase::WaitingTakerBond, false, true)).is_urgent());

        let mut cancel_peer = base(TradePhase::CancelPending, true, true);
        cancel_peer.cancel_actor = Some(CancelActor::Peer);
        assert_eq!(derive_next_step(&cancel_peer), NextStep::RespondToCancel);
        assert_eq!(derive_next_step(&cancel_peer).tone(), NextStepTone::Urgent);

        let mut cancel_self = base(TradePhase::CancelPending, true, true);
        cancel_self.cancel_actor = Some(CancelActor::User);
        assert!(!derive_next_step(&cancel_self).is_user_action());
    }
}
