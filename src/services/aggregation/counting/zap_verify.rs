use crate::services::payments::lnurl::{self, LnurlPubkeyLookup};
use crate::utils::nips::nip57_verify::{self, VerifiedZap, ZapError, ZapExpectation};
use futures::FutureExt;
use std::time::Duration;
use nostr::nips::nip01::Coordinate;
use nostr::prelude::{Event, EventId, Kind, PublicKey};
use std::collections::HashSet;

pub use crate::utils::nips::nip57_verify::allowed_zap_recipients;

/// Verify a kind-9735 zap receipt bound to `allowed_recipients` (the anchor
/// event's author plus any NIP-57 `zap` split recipients) and optionally
/// `target` event ID. Fails closed when `allowed_recipients` is empty.
///
/// On `ZapError::UnboundSigner`, warms the LNURL provider key ONLY for a
/// recipient that already passed the `allowed_recipients` check (preventing
/// attacker-triggered LNURL probe amplification).
pub fn verified_zap_for_recipients(
    event: &Event,
    target: Option<&EventId>,
    allowed_recipients: &[PublicKey],
) -> Option<VerifiedZap> {
    let expected = ZapExpectation {
        target_event: target,
        allowed_recipients: Some(allowed_recipients),
        ..Default::default()
    };
    match nip57_verify::verify_zap_receipt(event, &expected) {
        Ok(zap) => Some(zap),
        Err(ZapError::UnboundSigner) => {
            if let Some(recipient) = nip57_verify::zap_receipt_recipient(event)
                && allowed_recipients.contains(&recipient)
            {
                lnurl::request_lnurl_pubkey_resolution(&recipient);
            }
            None
        }
        Err(_) => None,
    }
}

/// Verify a kind-9735 zap receipt addressed directly to a profile `recipient`.
pub fn verified_zap_for_profile(receipt: &Event, recipient: &PublicKey) -> Option<VerifiedZap> {
    let expected = ZapExpectation {
        target_pubkey: Some(recipient),
        ..Default::default()
    };
    match nip57_verify::verify_zap_receipt(receipt, &expected) {
        Ok(zap) => Some(zap),
        Err(ZapError::UnboundSigner) => {
            lnurl::request_lnurl_pubkey_resolution(recipient);
            None
        }
        Err(_) => None,
    }
}

/// Verify a kind-9735 zap receipt sent by `sender` (for profile "Sent" tabs).
/// Verifies signature + provider key of the receipt's recipient and asserts
/// `zap.sender == Some(*sender)`.
pub fn verified_zap_sent_by(receipt: &Event, sender: &PublicKey) -> Option<VerifiedZap> {
    let expected = ZapExpectation::default();
    match nip57_verify::verify_zap_receipt(receipt, &expected) {
        Ok(zap) if zap.sender == Some(*sender) => Some(zap),
        Err(ZapError::UnboundSigner) => {
            if let Ok(req) = nip57_verify::zap_request_from_receipt(receipt)
                && req.pubkey == *sender
                && !req.tags.iter().any(|t| t.kind() == "anon")
                && let Some(recipient) = req.tags.public_keys().next()
            {
                lnurl::request_lnurl_pubkey_resolution(&recipient);
            }
            None
        }
        _ => None,
    }
}

/// Verify a kind-9735 zap receipt for an addressable coordinate (`a` tag),
/// binding BOTH the coordinate and its allowed recipients (`allowed_recipients`,
/// or defaulting to `[coord.public_key]` when `allowed_recipients` is `None`).
pub fn verified_zap_for_coordinate_recipients(
    receipt: &Event,
    target_coordinate: Option<&str>,
    allowed_recipients: Option<&[PublicKey]>,
) -> Option<(VerifiedZap, String)> {
    let request = nip57_verify::zap_request_from_receipt(receipt).ok()?;
    let coordinate = request
        .tags
        .iter()
        .find(|tag| tag.kind() == "a")
        .and_then(|tag| tag.content())?
        .to_string();
    if let Some(expected_coord) = target_coordinate
        && coordinate != expected_coord
    {
        return None;
    }
    let fallback_author: Vec<PublicKey>;
    let allowed: &[PublicKey] = match allowed_recipients {
        Some(slice) => slice,
        None => {
            let coord = Coordinate::parse(&coordinate).ok()?;
            fallback_author = vec![coord.public_key];
            &fallback_author
        }
    };
    let expected = ZapExpectation {
        target_coordinate: Some(&coordinate),
        allowed_recipients: Some(allowed),
        ..Default::default()
    };
    match nip57_verify::verify_zap_receipt(receipt, &expected) {
        Ok(zap) => Some((zap, coordinate)),
        Err(ZapError::UnboundSigner) => {
            if let Some(recipient) = request.tags.public_keys().next()
                && allowed.contains(&recipient)
            {
                lnurl::request_lnurl_pubkey_resolution(&recipient);
            }
            None
        }
        Err(_) => None,
    }
}

/// Verify a kind-9735 zap receipt for an addressable coordinate (`a` tag) and
/// return `(VerifiedZap, coordinate, comment)` from the verified zap request.
pub fn verified_zap_with_comment_for_coordinate(
    receipt: &Event,
    target_coordinate: Option<&str>,
    allowed_recipients: Option<&[PublicKey]>,
) -> Option<(VerifiedZap, String, Option<String>)> {
    let (zap, coordinate) =
        verified_zap_for_coordinate_recipients(receipt, target_coordinate, allowed_recipients)?;
    let comment = nip57_verify::zap_request_from_receipt(receipt)
        .ok()
        .map(|req| req.content.trim().to_string())
        .filter(|s| !s.is_empty());
    Some((zap, coordinate, comment))
}

/// Verify a kind-9735 zap receipt and pair it with the addressable event
/// its zap request names, binding the zap recipient to the coordinate's author.
#[cfg(test)]
pub fn verified_zap_for_coordinate(receipt: &Event) -> Option<(VerifiedZap, String)> {
    verified_zap_for_coordinate_recipients(receipt, None, None)
}

/// The zap amount in whole satoshis from a verified kind-9735 receipt addressed
/// to `recipient`.
pub fn extract_zap_amount_for_recipient(event: &Event, recipient: &PublicKey) -> Option<u64> {
    verified_zap_for_profile(event, recipient).map(|zap| zap.amount_sats())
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
        ..Default::default()
    };
    let result = nip57_verify::verify_zap_receipt(receipt, &expected);
    if matches!(result, Err(ZapError::UnboundSigner)) {
        lnurl::request_lnurl_pubkey_resolution(recipient);
    }
    result
}

/// Resolve the LNURL provider keys of every pubkey in `recipients`, pre-fetching
/// missing kind-0 profiles in one batch first so `resolve_lnurl_pubkey` has the
/// author's `lud16`/`lud06` address. Bounded by [`LNURL_KEY_PRIME_BUDGET`].
///
/// Respects `is_full_proxy_active()` so passive feed/aggregation priming never
/// performs silent background HTTP probes under full Tor/SOCKS5 privacy mode.
pub async fn prime_zap_recipient_pubkeys(recipients: &[nostr::key::PublicKey]) {
    if crate::platform::http::is_full_proxy_active() {
        return;
    }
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
            let _ = crate::stores::profiles::fetch_profiles_batch(missing_profiles).await;
        }
        let _ = futures::future::join_all(pending.iter().map(lnurl::resolve_lnurl_pubkey)).await;
    }
    .fuse();
    tokio::pin!(work);
    let budget = crate::platform::timer::sleep(LNURL_KEY_PRIME_BUDGET).fuse();
    tokio::pin!(budget);
    futures::future::select(work, budget).await;
}

/// Resolve the LNURL provider keys of zap recipients in `events` intersected
/// with `allowed_recipients` (when `Some`) to avoid attacker LNURL probe
/// amplification. Bounded by [`LNURL_KEY_PRIME_BUDGET`].
pub async fn prime_zap_recipient_keys_filtered(
    events: &[Event],
    allowed_recipients: Option<&HashSet<PublicKey>>,
) {
    let recipients: Vec<PublicKey> = events
        .iter()
        .filter(|event| {
            event.kind == Kind::ZapReceipt
                && !nostrblue_protocol::bch_tips::is_legacy_bch_tip_event(event)
        })
        .filter_map(nip57_verify::zap_receipt_recipient)
        .filter(|pk| allowed_recipients.is_none_or(|allowed| allowed.contains(pk)))
        .collect();
    prime_zap_recipient_pubkeys(&recipients).await;
}

/// Verify a kind-9735 zap receipt against a map of `coordinate -> allowed_recipients`
/// (used by multi-coordinate batch fetchers like Nostr Music tracks so callers
/// never inspect receipt/request tags directly).
pub fn verified_zap_for_coordinate_map(
    receipt: &Event,
    allowed_by_coord: &std::collections::HashMap<String, Vec<PublicKey>>,
) -> Option<(VerifiedZap, String)> {
    let request = nip57_verify::zap_request_from_receipt(receipt).ok()?;
    let coord_str = request
        .tags
        .iter()
        .find(|t| t.kind() == "a")
        .and_then(|t| t.content())?;
    let allowed = allowed_by_coord.get(coord_str)?;
    verified_zap_for_coordinate_recipients(receipt, Some(coord_str), Some(allowed.as_slice()))
}

/// Resolve allowed NIP-57 zap recipients (`{ coord.public_key } ∪ zap splits`)
/// for an addressable coordinate (`kind:pubkey:d`), checking the local SDK DB
/// for any cached event carrying `zap` split tags without issuing network calls.
pub async fn resolve_coordinate_zap_recipients(
    client: Option<&std::sync::Arc<nostr_sdk::client::Client>>,
    coordinate: &str,
) -> Vec<PublicKey> {
    let Ok(coord) = Coordinate::parse(coordinate) else {
        return Vec::new();
    };
    let mut recipients = vec![coord.public_key];
    if let Some(client) = client {
        let filter = nostr::filter::Filter::new()
            .kind(coord.kind)
            .author(coord.public_key)
            .identifier(&coord.identifier)
            .limit(1);
        if let Ok(events) = client.database().query(filter).await
            && let Some(newest) = events.into_iter().max_by_key(|e| e.created_at)
        {
            for pk in allowed_zap_recipients(&newest) {
                if !recipients.contains(&pk) {
                    recipients.push(pk);
                }
            }
        }
    }
    recipients
}

/// How long a count fetch waits for provider-key lookups before counting.
pub(super) const LNURL_KEY_PRIME_BUDGET: Duration = Duration::from_secs(3);

