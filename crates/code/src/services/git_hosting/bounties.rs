//! Bounties Service
//!
//! Handles fetching, state-folding, claiming, cancelling, and safely paying
//! Kind 9806 bounty events for git issues.
use crate::services::git_hosting::relay_routing::{
    fetch_code_events_fresh, fetch_code_events_with_db_merge, publish_code_event,
    repo_relays_for_coordinate,
};
use crate::services::payments::rails::lightning_dispatch::{
    self, InstantLightningOutcome,
};
use crate::stores::nostr_client::FetchProfile;
use crate::stores::publish_queue::types::QueueEventType;
use crate::utils::nip34::{
    fold_bounty_events, is_authorized_bounty_actor, Bounty, BountyStatus,
};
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
    Ok(folded)
}

/// Build a root Kind 9806 bounty event emitting both standard tags (`amount`, `status`)
/// and an interoperable JSON `content` payload.
pub(crate) fn build_bounty_event_builder(
    issue_event_id: EventId,
    amount_sats: u64,
    repository: Option<&Coordinate>,
) -> EventBuilder {
    let content = serde_json::json!({
        "amount": amount_sats,
        "status": "pending",
    })
    .to_string();
    let mut builder = EventBuilder::new(Kind::Custom(Bounty::KIND), content)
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
    if let Some(coord) = repository {
        builder = builder.tag(Tag::coordinate(coord.clone(), None));
    }
    builder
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
    let builder = build_bounty_event_builder(issue_event_id, amount_sats, repository);
    let relays = repository
        .map(repo_relays_for_coordinate)
        .unwrap_or_default();
    let event = publish_code_event(builder, &relays, QueueEventType::GitHosting).await?;
    Ok(event.id)
}

pub(crate) fn build_bounty_status_event_builder(
    root_bounty_id: EventId,
    issue_event_id: EventId,
    new_status: &str,
    amount_sats: u64,
    claimer: Option<PublicKey>,
    repository: Option<&Coordinate>,
    min_created_at: Option<u64>,
) -> EventBuilder {
    let content = serde_json::json!({
        "amount": amount_sats,
        "status": new_status,
    })
    .to_string();
    let mut builder = EventBuilder::new(Kind::Custom(Bounty::KIND), content)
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
    if let Some(min_ts) = min_created_at {
        let ts = crate::platform::timestamp::now_secs().max(min_ts);
        builder = builder.custom_created_at(Timestamp::from(ts));
    }
    if let Some(pk) = claimer {
        builder = builder.tag(Tag::custom(
            "p",
            [pk.to_hex(), String::new(), "claimed_by".to_string()],
        ));
    }
    if let Some(coord) = repository {
        builder = builder.tag(Tag::coordinate(coord.clone(), None));
    }
    builder
}

async fn update_bounty_status_event(
    root_bounty_id: EventId,
    issue_event_id: EventId,
    new_status: &str,
    amount_sats: u64,
    claimer: Option<PublicKey>,
    repository: Option<&Coordinate>,
    min_created_at: Option<u64>,
) -> Result<Event, String> {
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

    let builder = build_bounty_status_event_builder(
        root_bounty_id,
        issue_event_id,
        new_status,
        amount_sats,
        claimer,
        repository,
        min_created_at,
    );
    let relays = repository
        .map(repo_relays_for_coordinate)
        .unwrap_or_default();
    publish_code_event(builder, &relays, QueueEventType::GitHosting).await
}

async fn update_bounty_status_with_claimer(
    root_bounty_id: EventId,
    issue_event_id: EventId,
    new_status: &str,
    amount_sats: u64,
    claimer: Option<PublicKey>,
    repository: Option<&Coordinate>,
) -> Result<EventId, String> {
    update_bounty_status_event(
        root_bounty_id,
        issue_event_id,
        new_status,
        amount_sats,
        claimer,
        repository,
        None,
    )
    .await
    .map(|ev| ev.id)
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
    let caller_pubkey = crate::stores::nostr_client::get_cached_pubkey()
        .map_err(|e| format!("Sign in to cancel a bounty: {e}"))?;
    let relays = repository
        .map(repo_relays_for_coordinate)
        .unwrap_or_default();
    let bounty_hex = bounty_event_id.to_hex();
    let folded = fetch_fresh_bounties_for_issue(issue_event_id, &relays).await?;
    let current = folded
        .iter()
        .find(|b| b.root_event_id == bounty_hex || b.event_id == bounty_hex)
        .ok_or_else(|| "Bounty event not found on relays".to_string())?;
    if !is_authorized_bounty_actor(&caller_pubkey.to_hex(), current) {
        return Err(
            "Only the bounty creator or repository owner can cancel this bounty.".to_string(),
        );
    }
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

/// Release a bounty by paying via the user's ranked instant Lightning rails and
/// marking as `"paid"`.
///
/// Safety guarantees:
/// 1. Queries ALL Kind 9806 events referencing `issue_event_id` directly from relays
///    and folds their canonical state to prevent double-payment across status updates.
/// 2. Verifies the authenticated caller is the bounty creator or repository owner
///    BEFORE generating any invoice, publishing `"paying"`, or sending sats.
/// 3. Fetches the claimer's profile (`stores::profiles::fetch_profile`) and obtains +
///    validates the BOLT11 invoice **BEFORE** publishing `"paying"` so transient
///    profile/LNURL failures never lock the bounty in `"paying"`.
/// 4. Publishes `"paying"` immediately before payment; on a **definitive** non-payment
///    failure (`NoReadyRail` / `AllFailed`), reverts `"paying"` -> `"claimed"` with a
///    strictly newer timestamp so transient Lightning errors never permanently brick
///    the bounty; on `Ambiguous`, preserves `"paying"` to block accidental double-pay
///    and directs the creator/owner to inspect their wallet and recover via
///    [`mark_bounty_paid_after_ambiguous`] or [`reopen_ambiguous_bounty_to_claimed`].
pub async fn release_bounty(
    bounty_event_id: EventId,
    issue_event_id: EventId,
    claimer_pubkey: &str,
    amount_sats: u64,
    repository: Option<&Coordinate>,
) -> Result<EventId, String> {
    let caller_pubkey = crate::stores::nostr_client::get_cached_pubkey()
        .map_err(|e| format!("Sign in to release a bounty: {e}"))?;

    if lightning_dispatch::ordered_ready_instant_rails(amount_sats.max(1), true).is_empty() {
        return Err(
            "No instant Lightning wallet ready with sufficient balance. Configure Spark, NWC, CLINK Debit, Cashu, or WebLN in Payments Settings first."
                .to_string(),
        );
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

    // 2. Verify creator/repo-owner authorization BEFORE any invoice/payment work.
    if !is_authorized_bounty_actor(&caller_pubkey.to_hex(), current) {
        return Err(
            "Only the bounty creator or repository owner is authorized to release this bounty."
                .to_string(),
        );
    }

    match current.status {
        BountyStatus::Paid => return Err("Bounty has already been paid".to_string()),
        BountyStatus::Paying => {
            return Err(
                "Bounty is currently in 'Paying' state (a previous payment may still be in-flight or unconfirmed). Check your wallet before confirming as paid or reopening."
                    .to_string(),
            );
        }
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

    // 3. Fetch claimer profile & generate/validate invoice BEFORE publishing "paying"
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

    // 4. Publish "paying" right before sending sats
    let paying_event = update_bounty_status_event(
        root_id,
        issue_event_id,
        "paying",
        amount_sats,
        Some(claimer_pk),
        repository,
        Some(current.created_at.saturating_add(1)),
    )
    .await?;
    let next_min_ts = paying_event.created_at.as_secs().saturating_add(1);

    // 5. Execute payment via user's ranked BTC Lightning rails (Spark / NWC / CLINK / Cashu / WebLN)
    match lightning_dispatch::pay_bolt11_by_priority(&invoice, amount_sats, true).await {
        InstantLightningOutcome::Paid { .. } => {}
        InstantLightningOutcome::Ambiguous {
            rail_label, reason, ..
        } => {
            // Do NOT auto-revert on ambiguous outcomes: sats may already be in-flight
            // or settled, so keeping `Paying` protects against double-payment while
            // directing the creator/owner to check their wallet and resolve explicitly.
            return Err(format!(
                "Payment status on {rail_label} is uncertain ({reason}). Bounty remains in 'Paying' state to prevent double-payment — check your wallet history, then confirm as paid or reopen to 'Claimed' if no funds were sent."
            ));
        }
        InstantLightningOutcome::NoReadyRail => {
            let revert_res = update_bounty_status_event(
                root_id,
                issue_event_id,
                "claimed",
                amount_sats,
                Some(claimer_pk),
                repository,
                Some(next_min_ts),
            )
            .await;
            return match revert_res {
                Ok(_) => Err(
                    "No instant Lightning wallet ready; bounty was reverted to 'Claimed' so you can retry once a wallet is configured."
                        .to_string(),
                ),
                Err(revert_err) => Err(format!(
                    "No instant Lightning wallet ready, and reverting bounty back to 'Claimed' failed ({revert_err})."
                )),
            };
        }
        InstantLightningOutcome::AllFailed(errs) => {
            let detail = errs
                .into_iter()
                .map(|(r, e)| format!("{r}: {e}"))
                .collect::<Vec<_>>()
                .join("; ");
            // Definite non-payment: revert `Paying` -> `Claimed` so a transient
            // routing/balance failure never permanently bricks the bounty.
            let revert_res = update_bounty_status_event(
                root_id,
                issue_event_id,
                "claimed",
                amount_sats,
                Some(claimer_pk),
                repository,
                Some(next_min_ts),
            )
            .await;
            return match revert_res {
                Ok(_) => Err(format!(
                    "Payment failed ({detail}); bounty was reverted to 'Claimed' so you can safely retry."
                )),
                Err(revert_err) => Err(format!(
                    "Payment failed ({detail}), and reverting bounty back to 'Claimed' failed ({revert_err})."
                )),
            };
        }
    }

    // 6. Mark as paid (strictly newer timestamp than the `paying` event)
    update_bounty_status_event(
        root_id,
        issue_event_id,
        "paid",
        amount_sats,
        Some(claimer_pk),
        repository,
        Some(next_min_ts),
    )
    .await
    .map(|ev| ev.id)
}

/// Explicit recovery for an `Ambiguous` bounty stuck in `Paying` once the
/// creator/owner verifies in their wallet that the payment DID settle.
pub async fn mark_bounty_paid_after_ambiguous(
    bounty_event_id: EventId,
    issue_event_id: EventId,
    claimer_pubkey: &str,
    amount_sats: u64,
    repository: Option<&Coordinate>,
) -> Result<EventId, String> {
    let caller_pubkey = crate::stores::nostr_client::get_cached_pubkey()
        .map_err(|e| format!("Sign in to confirm bounty payment: {e}"))?;
    let relays = repository
        .map(repo_relays_for_coordinate)
        .unwrap_or_default();
    let bounty_hex = bounty_event_id.to_hex();
    let folded = fetch_fresh_bounties_for_issue(issue_event_id, &relays).await?;
    let current = folded
        .iter()
        .find(|b| b.root_event_id == bounty_hex || b.event_id == bounty_hex)
        .ok_or_else(|| "Bounty event not found on relays".to_string())?;
    if !is_authorized_bounty_actor(&caller_pubkey.to_hex(), current) {
        return Err(
            "Only the bounty creator or repository owner can confirm this bounty payment."
                .to_string(),
        );
    }
    if current.status != BountyStatus::Paying {
        return Err(format!(
            "Bounty is in '{}' state; only 'Paying' bounties can be confirmed after an ambiguous payment.",
            current.status.label()
        ));
    }
    let claimer_pk = PublicKey::parse(claimer_pubkey)
        .map_err(|e| format!("Invalid claimer public key: {e}"))?;
    let root_id = EventId::from_hex(&current.root_event_id).unwrap_or(bounty_event_id);
    update_bounty_status_event(
        root_id,
        issue_event_id,
        "paid",
        current.amount_sats.max(amount_sats),
        Some(claimer_pk),
        repository,
        Some(current.created_at.saturating_add(1)),
    )
    .await
    .map(|ev| ev.id)
}

/// Explicit recovery for an `Ambiguous` bounty stuck in `Paying` once the
/// creator/owner verifies in their wallet that NO payment was sent.
pub async fn reopen_ambiguous_bounty_to_claimed(
    bounty_event_id: EventId,
    issue_event_id: EventId,
    claimer_pubkey: &str,
    amount_sats: u64,
    repository: Option<&Coordinate>,
) -> Result<EventId, String> {
    let caller_pubkey = crate::stores::nostr_client::get_cached_pubkey()
        .map_err(|e| format!("Sign in to reopen bounty: {e}"))?;
    let relays = repository
        .map(repo_relays_for_coordinate)
        .unwrap_or_default();
    let bounty_hex = bounty_event_id.to_hex();
    let folded = fetch_fresh_bounties_for_issue(issue_event_id, &relays).await?;
    let current = folded
        .iter()
        .find(|b| b.root_event_id == bounty_hex || b.event_id == bounty_hex)
        .ok_or_else(|| "Bounty event not found on relays".to_string())?;
    if !is_authorized_bounty_actor(&caller_pubkey.to_hex(), current) {
        return Err(
            "Only the bounty creator or repository owner can reopen this bounty.".to_string(),
        );
    }
    if current.status != BountyStatus::Paying {
        return Err(format!(
            "Bounty is in '{}' state; only 'Paying' bounties can be reopened.",
            current.status.label()
        ));
    }
    let claimer_pk = PublicKey::parse(claimer_pubkey)
        .map_err(|e| format!("Invalid claimer public key: {e}"))?;
    let root_id = EventId::from_hex(&current.root_event_id).unwrap_or(bounty_event_id);
    update_bounty_status_event(
        root_id,
        issue_event_id,
        "claimed",
        current.amount_sats.max(amount_sats),
        Some(claimer_pk),
        repository,
        Some(current.created_at.saturating_add(1)),
    )
    .await
    .map(|ev| ev.id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;

    #[test]
    fn test_build_bounty_event_emits_json_content_alongside_amount_tag() {
        let creator = Keys::generate();
        let claimer = Keys::generate();
        let repo =
            Coordinate::new(Kind::GitRepoAnnouncement, creator.public_key()).identifier("demo");
        let issue = EventBuilder::new(Kind::GitIssue, "issue")
            .finalize(&creator)
            .unwrap();

        let root_ev = build_bounty_event_builder(issue.id, 25_000, Some(&repo))
            .finalize(&creator)
            .unwrap();
        let json: serde_json::Value =
            serde_json::from_str(&root_ev.content).expect("root bounty content must be valid JSON");
        assert_eq!(json["amount"].as_u64(), Some(25_000));
        assert_eq!(json["status"].as_str(), Some("pending"));
        let parsed = Bounty::from_event(&root_ev).expect("root bounty parses back");
        assert_eq!(parsed.amount_sats, 25_000);
        assert_eq!(parsed.status, BountyStatus::Pending);
        assert_eq!(parsed.repository_coord, Some(repo.to_string()));

        let status_ev = build_bounty_status_event_builder(
            root_ev.id,
            issue.id,
            "claimed",
            25_000,
            Some(claimer.public_key()),
            Some(&repo),
            None,
        )
        .finalize(&claimer)
        .unwrap();
        let status_json: serde_json::Value = serde_json::from_str(&status_ev.content)
            .expect("status bounty content must be valid JSON");
        assert_eq!(status_json["amount"].as_u64(), Some(25_000));
        assert_eq!(status_json["status"].as_str(), Some("claimed"));
        let parsed_status = Bounty::from_event(&status_ev).expect("status bounty parses back");
        assert_eq!(parsed_status.status, BountyStatus::Claimed);
        assert_eq!(parsed_status.claimer, Some(claimer.public_key().to_hex()));
    }
}
