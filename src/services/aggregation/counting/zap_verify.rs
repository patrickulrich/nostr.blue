use crate::services::payments::lnurl::{self, LnurlPubkeyLookup};
use crate::utils::nips::nip57_verify::{self, VerifiedZap, ZapError, ZapExpectation};
use futures::FutureExt;
use instant::Duration;
use nostr::prelude::{Event, EventId, Kind};
use std::collections::HashSet;

/// Verify a kind-9735 zap receipt and return its bound data, or `None` when
/// it does not verify (see `utils::nips::nip57_verify`).
///
/// The shared entry point for every synchronous consumer of zap receipts
/// (counting, notifications, zap goals, pin boards, search engagement):
/// receipt data is remote input, and the amount and the zapper are only
/// taken from a receipt whose invoice matches its zap request and which is
/// signed by the recipient's LNURL provider. When `target` is given the
/// request must reference that note.
///
/// A receipt whose recipient is not resolved yet is rejected and the
/// provider key is looked up in the background so the next evaluation can
/// accept it; reactive callers should read
/// [`crate::services::payments::lnurl::LNURL_PUBKEY_VERSION`] to re-run when
/// a key becomes known. A receipt is never accepted unverified.
pub fn verified_zap(event: &Event, target: Option<&EventId>) -> Option<VerifiedZap> {
    let expected = ZapExpectation {
        target_event: target,
        target_pubkey: None,
        target_coordinate: None,
    };
    match nip57_verify::verify_zap_receipt(event, &expected) {
        Ok(zap) => Some(zap),
        Err(ZapError::UnboundSigner) => {
            if let Some(recipient) = nip57_verify::zap_receipt_recipient(event) {
                lnurl::request_lnurl_pubkey_resolution(&recipient);
            }
            None
        }
        Err(_) => None,
    }
}

/// Verify a kind-9735 zap receipt and pair it with the addressable event
/// its zap request names — for receipts that credit an `a`-tagged event (a
/// recipe, a track).
///
/// `None` when the receipt does not verify or its request names no
/// coordinate. The coordinate is read from the *verified* request, never
/// from the receipt's own `a` tag: anyone may write that.
pub fn verified_zap_for_coordinate(receipt: &Event) -> Option<(VerifiedZap, String)> {
    let verified = verified_zap(receipt, None)?;
    let request = nip57_verify::zap_request_from_receipt(receipt).ok()?;
    let coordinate = request
        .tags
        .iter()
        .find(|tag| tag.kind() == "a")
        .and_then(|tag| tag.content())?
        .to_string();
    Some((verified, coordinate))
}

/// The zap amount in whole satoshis from a verified kind-9735 receipt.
///
/// `None` when the receipt does not verify. The bolt11 invoice is the only
/// source of the amount; the former fallback that read `amount` out of the
/// receipt's `description` JSON let a forged receipt inflate any total.
pub fn extract_zap_amount(event: &Event) -> Option<u64> {
    verified_zap(event, None).map(|zap| zap.amount_sats())
}

/// Verify a kind-9735 zap receipt bound to BOTH `event_id` and `recipient`.
///
/// On `Err(ZapError::UnboundSigner)`, schedules background LNURL provider-key
/// resolution for `recipient` and returns `Err(ZapError::UnboundSigner)` so
/// callers (`zap_goals_store`, zap polls) can distinguish pending keys from
/// rejected receipts.
pub fn verified_zap_to(
    receipt: &Event,
    event_id: &EventId,
    recipient: &nostr::key::PublicKey,
) -> Result<VerifiedZap, ZapError> {
    let expected = ZapExpectation {
        target_event: Some(event_id),
        target_pubkey: Some(recipient),
        target_coordinate: None,
    };
    let result = nip57_verify::verify_zap_receipt(receipt, &expected);
    if matches!(result, Err(ZapError::UnboundSigner)) {
        lnurl::request_lnurl_pubkey_resolution(recipient);
    }
    result
}

/// Resolve the LNURL provider keys of every pubkey in `recipients`, pre-fetching
/// missing kind-0 profiles first so `resolve_lnurl_pubkey` has the author's
/// `lud16`/`lud06` address. Bounded by [`LNURL_KEY_PRIME_BUDGET`].
pub async fn prime_zap_recipient_pubkeys(recipients: &[nostr::key::PublicKey]) {
    let mut unique: Vec<nostr::key::PublicKey> = recipients.to_vec();
    unique.sort();
    unique.dedup();
    let pending: Vec<nostr::key::PublicKey> = unique
        .into_iter()
        .filter(|recipient| {
            !matches!(
                lnurl::cached_lnurl_pubkey(recipient),
                LnurlPubkeyLookup::Known(_)
            )
        })
        .collect();
    if pending.is_empty() {
        return;
    }

    let work = async {
        let missing_profiles: Vec<String> = pending
            .iter()
            .map(|pk| pk.to_hex())
            .filter(|hex| crate::stores::profiles::get_profile(hex).is_none())
            .collect();
        if !missing_profiles.is_empty() {
            let _ = futures::future::join_all(
                missing_profiles
                    .into_iter()
                    .map(crate::stores::profiles::fetch_profile),
            )
            .await;
        }
        let _ = futures::future::join_all(pending.iter().map(lnurl::resolve_lnurl_pubkey)).await;
    }
    .fuse();
    tokio::pin!(work);
    let budget = crate::platform::timer::sleep(LNURL_KEY_PRIME_BUDGET).fuse();
    tokio::pin!(budget);
    futures::future::select(work, budget).await;
}

/// Resolve the LNURL provider keys of every zap recipient in `events` before
/// the receipts are counted, so they can be verified in this pass. Bounded:
/// the wait ends after `LNURL_KEY_PRIME_BUDGET` regardless of how many
/// recipients remain unresolved (their receipts then stay uncounted until
/// the keys are cached, and the lookup continues in the background).
pub async fn prime_zap_recipient_keys(events: &[Event]) {
    let recipients: Vec<nostr::key::PublicKey> = events
        .iter()
        .filter(|event| event.kind == Kind::ZapReceipt)
        .filter_map(nip57_verify::zap_receipt_recipient)
        .collect();
    prime_zap_recipient_pubkeys(&recipients).await;
}

/// How long a count fetch waits for provider-key lookups before counting.
pub(super) const LNURL_KEY_PRIME_BUDGET: Duration = Duration::from_secs(3);

