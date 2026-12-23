//! Bounties Service
//!
//! Handles fetching, state-folding, claiming, cancelling, and safely paying
//! Kind 9806 bounty events for git issues.
use crate::services::git_hosting::relay_routing::{
    fetch_code_events_fresh, fetch_code_events_with_db_merge, publish_code_event,
    repo_relays_for_coordinate,
};
use crate::stores::code_store::{cache_bounty_events, set_cached_bounties};
use crate::stores::nostr_client::FetchProfile;
use crate::stores::nwc_store;
use crate::stores::publish_queue::types::QueueEventType;
use crate::utils::nip34::{fold_bounty_events, Bounty, BountyStatus};
use nostr_sdk::prelude::*;

/// Fetch and fold canonical bounties for an issue by event ID hex.
pub async fn fetch_bounties_for_issue(issue_event_id: &str) -> Result<Vec<Bounty>, String> {
    let event_id =
        EventId::from_hex(issue_event_id).map_err(|e| format!("Invalid event ID: {e}"))?;
    let filter = Filter::new()
        .kind(Kind::Custom(Bounty::KIND))
        .event(event_id);
    let events = fetch_code_events_with_db_merge(filter, &[], FetchProfile::Std)
        .await
        .map_err(|e| format!("Failed to fetch bounties: {e}"))?;
    let folded = fold_bounty_events(&events);
    set_cached_bounties(issue_event_id, folded.clone());
    Ok(folded)
}

/// Fetch recent global bounties across all issues, folded into canonical rows.
pub async fn fetch_all_bounties(limit: usize) -> Result<Vec<Bounty>, String> {
    let fetch_limit = (limit * 3).max(150);
    let filter = Filter::new()
        .kind(Kind::Custom(Bounty::KIND))
        .limit(fetch_limit);
    let events = fetch_code_events_with_db_merge(filter, &[], FetchProfile::Discovery)
        .await
        .map_err(|e| format!("Failed to fetch bounties: {e}"))?;
    let mut folded = fold_bounty_events(&events);
    folded.truncate(limit);
    Ok(folded)
}

/// Fetch fresh canonical state for all bounties on an issue directly from relays
/// (never short-circuiting on local DB) for financial idempotency guards.
async fn fetch_fresh_bounties_for_issue(
    issue_event_id: EventId,
    repo_relays: &[String],
) -> Result<Vec<Bounty>, String> {
    let filter = Filter::new()
        .kind(Kind::Custom(Bounty::KIND))
        .event(issue_event_id);
    let events = fetch_code_events_fresh(filter, repo_relays, FetchProfile::Std)
        .await
        .map_err(|e| format!("Failed to verify bounty state from relays: {e}"))?;
    let folded = fold_bounty_events(&events);
    set_cached_bounties(&issue_event_id.to_hex(), folded.clone());
    Ok(folded)
}

/// Publish a new bounty on an issue.
pub async fn publish_bounty(
    issue_event_id: EventId,
    amount_sats: u64,
    repository: Option<&Coordinate>,
) -> Result<EventId, String> {
    if amount_sats == 0 {
        return Err("Bounty amount must be greater than 0".into());
    }
    let mut builder = EventBuilder::new(Kind::Custom(Bounty::KIND), "")
        .tag(Tag::custom(
            "e",
            [issue_event_id.to_hex(), String::new(), "issue".to_string()],
        ))
        .tag(Tag::custom("amount", [amount_sats.to_string()]))
        .tag(Tag::custom("status", ["pending"]))
        .tag(Tag::custom(
            "alt",
            [format!("Issue bounty: {amount_sats} sats")],
        ));
    let relays = if let Some(coord) = repository {
        builder = builder.tag(Tag::coordinate(coord.clone(), None));
        repo_relays_for_coordinate(coord)
    } else {
        Vec::new()
    };
    let event = publish_code_event(builder, &relays, QueueEventType::GitHosting).await?;
    cache_bounty_events(std::slice::from_ref(&event));
    Ok(event.id)
}

/// Update bounty status (publish a new Kind 9806 referencing the root bounty).
pub async fn update_bounty_status(
    bounty_event_id: EventId,
    issue_event_id: EventId,
    new_status: &str,
    amount_sats: u64,
    repository: Option<&Coordinate>,
) -> Result<EventId, String> {
    update_bounty_status_with_claimer(
        bounty_event_id,
        issue_event_id,
        new_status,
        amount_sats,
        None,
        repository,
    )
    .await
}

async fn update_bounty_status_with_claimer(
    root_bounty_id: EventId,
    issue_event_id: EventId,
    new_status: &str,
    amount_sats: u64,
    claimer: Option<PublicKey>,
    repository: Option<&Coordinate>,
) -> Result<EventId, String> {
    const VALID_STATUSES: &[&str] = &["pending", "claimed", "paying", "paid", "cancelled"];
    if !VALID_STATUSES.contains(&new_status) {
        return Err(format!(
            "Invalid bounty status '{}'. Must be one of: {}",
            new_status,
            VALID_STATUSES.join(", ")
        ));
    }
    if amount_sats == 0 {
        return Err("Bounty amount must be greater than 0".into());
    }

    let mut builder = EventBuilder::new(Kind::Custom(Bounty::KIND), "")
        .tag(Tag::custom(
            "e",
            [issue_event_id.to_hex(), String::new(), "issue".to_string()],
        ))
        .tag(Tag::custom(
            "e",
            [root_bounty_id.to_hex(), String::new(), "root".to_string()],
        ))
        .tag(Tag::custom("amount", [amount_sats.to_string()]))
        .tag(Tag::custom("status", [new_status]))
        .tag(Tag::custom(
            "alt",
            [format!("Bounty status updated to {new_status}")],
        ));
    if let Some(pk) = claimer {
        builder = builder.tag(Tag::public_key(pk));
    }
    let relays = if let Some(coord) = repository {
        builder = builder.tag(Tag::coordinate(coord.clone(), None));
        repo_relays_for_coordinate(coord)
    } else {
        Vec::new()
    };
    let event = publish_code_event(builder, &relays, QueueEventType::GitHosting).await?;
    cache_bounty_events(std::slice::from_ref(&event));
    Ok(event.id)
}

/// Claim a bounty (sets status to "claimed" and tags the claimer after verifying
/// canonical folded state directly from relays).
pub async fn claim_bounty(
    bounty_event_id: EventId,
    issue_event_id: EventId,
    amount_sats: u64,
    repository: Option<&Coordinate>,
) -> Result<EventId, String> {
    let relays = repository
        .map(repo_relays_for_coordinate)
        .unwrap_or_default();
    let bounty_hex = bounty_event_id.to_hex();
    let folded = fetch_fresh_bounties_for_issue(issue_event_id, &relays).await?;
    let current = folded
        .iter()
        .find(|b| b.root_event_id == bounty_hex || b.event_id == bounty_hex)
        .ok_or_else(|| "Bounty event not found on relays".to_string())?;

    match current.status {
        BountyStatus::Paid => {
            return Err("Cannot claim a bounty that has already been paid".to_string());
        }
        BountyStatus::Paying => {
            return Err("Bounty payment is already in progress".to_string());
        }
        BountyStatus::Claimed => {
            return Err("Bounty has already been claimed".to_string());
        }
        BountyStatus::Cancelled => {
            return Err("Cannot claim a cancelled bounty".to_string());
        }
        BountyStatus::Pending => {}
    }

    let root_id = EventId::from_hex(&current.root_event_id).unwrap_or(bounty_event_id);
    let claimer_pubkey = crate::stores::nostr_client::get_cached_pubkey()
        .map_err(|e| format!("Failed to get public key: {e}"))?;

    update_bounty_status_with_claimer(
        root_id,
        issue_event_id,
        "claimed",
        current.amount_sats.max(amount_sats),
        Some(claimer_pubkey),
        repository,
    )
    .await
}

/// Cancel an unpaid bounty (creator/owner only).
pub async fn cancel_bounty(
    bounty_event_id: EventId,
    issue_event_id: EventId,
    amount_sats: u64,
    repository: Option<&Coordinate>,
) -> Result<EventId, String> {
    let relays = repository
        .map(repo_relays_for_coordinate)
        .unwrap_or_default();
    let bounty_hex = bounty_event_id.to_hex();
    let folded = fetch_fresh_bounties_for_issue(issue_event_id, &relays).await?;
    let current = folded
        .iter()
        .find(|b| b.root_event_id == bounty_hex || b.event_id == bounty_hex)
        .ok_or_else(|| "Bounty event not found on relays".to_string())?;
    if current.status == BountyStatus::Paid || current.status == BountyStatus::Paying {
        return Err("Cannot cancel a bounty that is being paid or already paid".to_string());
    }
    let root_id = EventId::from_hex(&current.root_event_id).unwrap_or(bounty_event_id);
    update_bounty_status_with_claimer(
        root_id,
        issue_event_id,
        "cancelled",
        current.amount_sats.max(amount_sats),
        None,
        repository,
    )
    .await
}

/// Release a bounty by paying via NWC and marking as "paid".
///
/// Safety guarantees:
/// 1. Queries ALL Kind 9806 events referencing `issue_event_id` directly from relays
///    and folds their canonical state to prevent double-payment across status updates.
/// 2. Fetches the claimer's profile (`stores::profiles::fetch_profile`) and obtains +
///    validates the BOLT11 invoice **BEFORE** publishing `"paying"` so transient
///    profile/LNURL failures never lock the bounty in `"paying"`.
/// 3. Publishes `"paying"` immediately before `pay_invoice_verified`, then `"paid"`.
pub async fn release_bounty(
    bounty_event_id: EventId,
    issue_event_id: EventId,
    claimer_pubkey: &str,
    amount_sats: u64,
    repository: Option<&Coordinate>,
) -> Result<EventId, String> {
    if !nwc_store::is_connected() {
        return Err("NWC wallet not connected. Connect a wallet in Settings first.".to_string());
    }

    let relays = repository
        .map(repo_relays_for_coordinate)
        .unwrap_or_default();
    let bounty_hex = bounty_event_id.to_hex();

    // 1. Fresh relay verification across the entire issue's Kind 9806 event chain
    let folded = fetch_fresh_bounties_for_issue(issue_event_id, &relays).await?;
    let current = folded
        .iter()
        .find(|b| b.root_event_id == bounty_hex || b.event_id == bounty_hex)
        .ok_or_else(|| "Bounty event not found on relays".to_string())?;

    match current.status {
        BountyStatus::Paid => return Err("Bounty has already been paid".to_string()),
        BountyStatus::Paying => return Err("Bounty payment is already in progress".to_string()),
        BountyStatus::Cancelled => return Err("Bounty has been cancelled".to_string()),
        BountyStatus::Pending => {
            return Err("Bounty has not been claimed yet".to_string());
        }
        BountyStatus::Claimed => {}
    }

    if current.claimer.as_deref() != Some(claimer_pubkey) {
        return Err("Claimer pubkey mismatch".to_string());
    }
    if current.amount_sats != amount_sats {
        return Err(format!(
            "Amount mismatch: expected {} sats, bounty has {} sats",
            amount_sats, current.amount_sats
        ));
    }

    let claimer_pk = PublicKey::parse(claimer_pubkey)
        .map_err(|e| format!("Invalid claimer public key: {e}"))?;
    let root_id = EventId::from_hex(&current.root_event_id).unwrap_or(bounty_event_id);

    // 2. Fetch claimer profile & generate/validate invoice BEFORE publishing "paying"
    let profile = match crate::stores::profiles::fetch_profile(claimer_pubkey.to_string()).await {
        Ok(p) => Some(p),
        Err(_) => crate::stores::profiles::get_cached_profile(claimer_pubkey),
    };
    let lud16 = profile.and_then(|p| p.lud16).filter(|s| !s.trim().is_empty());
    let lud16 = lud16.ok_or_else(|| {
        "Could not find claimer's Lightning address (lud16). Ask the claimer to add one to their Nostr profile.".to_string()
    })?;

    let invoice = crate::services::payments::lnurl::get_invoice_from_lud16(
        &lud16,
        amount_sats,
        Some("Bounty payment"),
    )
    .await
    .map_err(|e| format!("Failed to get invoice: {e}"))?;

    crate::utils::bolt11::validate_invoice(
        &invoice,
        crate::utils::bolt11::InvoiceExpectation::for_sats(amount_sats)?,
    )
    .map_err(|e| format!("Refusing to pay invalid invoice: {e}"))?;

    // 3. Publish "paying" right before sending sats
    update_bounty_status_with_claimer(
        root_id,
        issue_event_id,
        "paying",
        amount_sats,
        Some(claimer_pk),
        repository,
    )
    .await?;

    // 4. Execute NWC payment
    match nwc_store::pay_invoice_verified(invoice).await {
        nwc_store::NwcPayOutcome::Paid { .. } => {}
        nwc_store::NwcPayOutcome::Ambiguous(msg) => {
            return Err(format!("Payment status unconfirmed: {msg}"));
        }
        nwc_store::NwcPayOutcome::Failed(e) => {
            return Err(format!("Payment failed: {e}"));
        }
    }

    // 5. Mark as paid
    update_bounty_status_with_claimer(
        root_id,
        issue_event_id,
        "paid",
        amount_sats,
        Some(claimer_pk),
        repository,
    )
    .await
}

/// Fetch bounties for an issue by event ID string (convenience wrapper)
pub async fn fetch_bounties_for_issue_by_id(issue_ref: &str) -> Result<Vec<Bounty>, String> {
    use crate::utils::nip34::decode_event_id;
    let event_id =
        decode_event_id(issue_ref).map_err(|e| format!("Invalid event reference: {e}"))?;
    fetch_bounties_for_issue(&event_id.to_hex()).await
}
