use nostr::prelude::*;

pub fn cant_do_message(reason: &mostro_core::prelude::CantDoReason) -> String {
    use mostro_core::prelude::CantDoReason;
    #[allow(unreachable_patterns)]
    match reason {
        CantDoReason::InvalidSignature => "Invalid signature. Try re-authenticating.".to_string(),
        CantDoReason::InvalidTradeIndex => "Trade index conflict. Try restoring your session.".to_string(),
        CantDoReason::InvalidAmount => "The amount is invalid.".to_string(),
        CantDoReason::InvalidInvoice => "The invoice is invalid or expired.".to_string(),
        CantDoReason::InvalidPaymentRequest => "The payment request is invalid.".to_string(),
        CantDoReason::InvalidPeer => "Invalid counterparty.".to_string(),
        CantDoReason::InvalidRating => "Rating must be between 1 and 5.".to_string(),
        CantDoReason::InvalidTextMessage => "Invalid message content.".to_string(),
        CantDoReason::InvalidOrderKind => "Invalid order type.".to_string(),
        CantDoReason::InvalidOrderStatus => "The order is in an unexpected state.".to_string(),
        CantDoReason::InvalidPubkey => "Invalid public key.".to_string(),
        CantDoReason::InvalidParameters => "Invalid parameters.".to_string(),
        CantDoReason::InvalidPayload => "Invalid message payload.".to_string(),
        CantDoReason::OrderAlreadyCanceled => "This order has already been canceled.".to_string(),
        CantDoReason::CantCreateUser => "Could not create your account on the daemon.".to_string(),
        CantDoReason::IsNotYourOrder => "This is not your order.".to_string(),
        CantDoReason::NotAllowedByStatus => "Action not allowed in the current state.".to_string(),
        CantDoReason::OutOfRangeFiatAmount => "The fiat amount is outside the allowed range.".to_string(),
        CantDoReason::OutOfRangeSatsAmount => "The sats amount is outside the allowed range.".to_string(),
        CantDoReason::IsNotYourDispute => "This dispute does not belong to you.".to_string(),
        CantDoReason::DisputeTakenByAdmin => "This dispute has already been taken by an admin.".to_string(),
        CantDoReason::NotAuthorized => "You are not authorized for this action.".to_string(),
        CantDoReason::DisputeCreationError => "Could not create a dispute.".to_string(),
        CantDoReason::NotFound => "Resource not found.".to_string(),
        CantDoReason::InvalidDisputeStatus => "Invalid dispute status.".to_string(),
        CantDoReason::InvalidAction => "Invalid action.".to_string(),
        CantDoReason::PendingOrderExists => "You already have a pending order.".to_string(),
        CantDoReason::InvalidFiatCurrency => "Unsupported fiat currency.".to_string(),
        CantDoReason::TooManyRequests => "Too many requests. Please wait.".to_string(),
        CantDoReason::PriceTooStale => "Exchange rate is too stale to price this order. \
            Retry shortly or use a fixed amount.".to_string(),
        // Cashu 2-of-3 escrow reasons (mostro-core 0.12.x+, actioned when we
        // implement the Cashu escrow feature). Surface a clear message now
        // instead of the Debug-formatted catch-all below.
        CantDoReason::InvalidCashuToken => "The Cashu token is invalid.".to_string(),
        CantDoReason::CashuMintUnavailable => "The Cashu mint is unavailable.".to_string(),
        CantDoReason::InvalidMintUrl => "The mint URL is invalid.".to_string(),
        CantDoReason::CashuEscrowNotLocked => "The Cashu escrow is not locked.".to_string(),
        CantDoReason::CashuSignatureMissing => "The Cashu signature is missing.".to_string(),
        // mostro-core 0.14.6+ / 0.18.0
        CantDoReason::MaintenanceMode => {
            "The Mostro daemon is in maintenance mode. Please try again later.".to_string()
        }
        CantDoReason::InvalidPaymentHash => {
            "The payer declaration payment hash is invalid.".to_string()
        }
        CantDoReason::PayerNotDeclared => {
            "This daemon requires a payer declaration before marking fiat sent.".to_string()
        }
        CantDoReason::ReputationIdentityRequired => {
            "Reputation queries require identity mode (disabled in Privacy Mode).".to_string()
        }
        CantDoReason::NotEligibleForReputationExport => {
            "Not yet eligible to export portable reputation (requires at least 10 trades and 5 ratings).".to_string()
        }
        CantDoReason::ReputationBoundToOtherIdentity => {
            "This reputation is bound to another identity and needs a rebind authorization.".to_string()
        }
        CantDoReason::InvalidReputationRebind => {
            "The reputation rebind authorization is invalid or expired.".to_string()
        }
        CantDoReason::InvalidReputationAttestation => {
            "The reputation attestation is invalid or malformed.".to_string()
        }
        CantDoReason::UntrustedReputationIssuer => {
            "This daemon does not trust the issuer of that reputation attestation.".to_string()
        }
        CantDoReason::ExpiredReputationAttestation => {
            "This reputation attestation has expired.".to_string()
        }
        CantDoReason::ReputationIdentityMismatch => {
            "This reputation attestation belongs to a different identity.".to_string()
        }
        CantDoReason::ReputationAlreadyImported => {
            "Reputation from this source has already been imported.".to_string()
        }
        CantDoReason::Unknown => "The Mostro daemon refused this action.".to_string(),
        _ => {
            log::warn!("Unknown CantDoReason received from daemon: {reason:?}");
            format!("Error: {reason:?}")
        }
    }
}

pub fn parse_node_pubkey(input: &str) -> Result<PublicKey, String> {
    nostrblue_protocol::nip19::parse_pubkey(input)
        .ok_or_else(|| format!("invalid pubkey (hex or npub): {input}"))
}

/// Extract a peer's trade pubkey from a `Payload::Peer`.
///
/// Used for `Action::AdminTakeDispute` / `AdminTookDispute` (the daemon sends
/// the solver's pubkey inside `Payload::Peer.pubkey`, NOT as the gift-wrap
/// rumor sender) and for `Action::FiatSentOk` (counterparty reputation
/// disclosure). Returns `None` for non-`Peer` payloads or unparseable pubkeys.
pub fn extract_peer_pubkey(payload: &Option<mostro_core::prelude::Payload>) -> Option<PublicKey> {
    use mostro_core::prelude::Payload;
    match payload {
        Some(Payload::Peer(peer)) => parse_node_pubkey(&peer.pubkey).ok(),
        _ => None,
    }
}
