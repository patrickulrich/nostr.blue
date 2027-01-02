use nostrblue_protocol::CompactSortExt;
use crate::stores::nostr_client::{self, PublishResult};
use crate::stores::profiles;
use crate::services::aggregation::{prime_zap_recipient_pubkeys, verified_zap_to};
use crate::utils::nips::nip57_verify::{VerifiedZap, ZapError};
use ::url::Url;
use nostr_sdk::prelude::*;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

pub const KIND_ZAP_GOAL: u16 = 9041;
pub const PROJECT_DONATION_LUD16: &str = "nostrblue@sats.love";
pub const PROJECT_DONATION_NPUB: &str =
    "npub10vz2md22xl8arjprqysn8f7j2guewzunaktnn94c55hlwcwyyu4qm6ac8k";
pub const PROJECT_GOAL_AUTHOR_NPUB: &str = PROJECT_DONATION_NPUB;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZapGoalsFeedType {
    Following,
    Global,
}

impl ZapGoalsFeedType {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Following => "Following",
            Self::Global => "Global",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ZapGoal {
    pub event: Event,
    pub event_id: String,
    pub author_pubkey: String,
    pub amount_sats: u64,
    pub amount_msats: u64,
    pub relays: Vec<String>,
    pub summary: Option<String>,
    pub image: Option<String>,
    pub url: Option<String>,
    pub content: String,
    pub created_at: u64,
    pub closed_at: Option<u64>,
    pub is_project_goal: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ZapGoalContributor {
    pub pubkey: String,
    pub amount_sats: u64,
    pub latest_zap_at: u64,
    pub comment: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ZapGoalProgress {
    pub goal: ZapGoal,
    pub raised_sats: u64,
    pub contributor_count: usize,
    pub percentage: f32,
    pub recent_contributors: Vec<ZapGoalContributor>,
}

pub fn project_pubkey() -> Result<PublicKey, String> {
    PublicKey::parse(PROJECT_GOAL_AUTHOR_NPUB).map_err(|e| format!("Invalid project pubkey: {e}"))
}

pub fn project_author_hex() -> Result<String, String> {
    project_pubkey().map(|pk| pk.to_hex())
}

fn now_ts() -> u64 {
    crate::platform::timestamp::now_secs()
}

fn parse_u64_tag(event: &Event, name: &str) -> Option<u64> {
    event.tags.iter().find_map(|tag| {
        let slice = tag.as_slice();
        if slice.first().map(|value| value.as_str()) == Some(name) {
            slice.get(1)?.as_str().parse::<u64>().ok()
        } else {
            None
        }
    })
}

fn parse_string_tag(event: &Event, name: &str) -> Option<String> {
    event.tags.iter().find_map(|tag| {
        let slice = tag.as_slice();
        if slice.first().map(|value| value.as_str()) == Some(name) {
            let value = slice.get(1)?.as_str().trim();
            if value.is_empty() {
                None
            } else {
                Some(value.to_string())
            }
        } else {
            None
        }
    })
}

fn parse_relays(event: &Event) -> Option<Vec<String>> {
    event.tags.iter().find_map(|tag| {
        let slice = tag.as_slice();
        if slice.first().map(|value| value.as_str()) == Some("relays") {
            let relays: Vec<String> = slice
                .iter()
                .skip(1)
                .map(|relay| relay.as_str().trim())
                .filter_map(validate_relay_url)
                .collect();
            if relays.is_empty() {
                None
            } else {
                Some(relays)
            }
        } else {
            None
        }
    })
}

fn validate_relay_url(relay: &str) -> Option<String> {
    let relay = relay.trim();
    if relay.is_empty() {
        return None;
    }

    let parsed = Url::parse(relay).ok()?;
    match parsed.scheme() {
        "ws" | "wss" => {}
        _ => return None,
    }

    parsed.host_str()?;
    Some(parsed.to_string())
}

fn normalize_relays(relays: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    relays
        .iter()
        .filter_map(|relay| validate_relay_url(relay))
        .filter(|relay| seen.insert(relay.clone()))
        .collect()
}

async fn fetch_zap_goal_events_paginated(
    mut filter: Filter,
    target_goal_count: usize,
) -> Result<Vec<Event>, String> {
    let timeout = Duration::from_secs(10);
    let batch_size = target_goal_count.max(25);
    let mut events = Vec::new();
    let mut parsed_count = 0usize;
    let mut seen = HashSet::new();
    let mut previous_oldest_created_at = None;

    loop {
        let page = nostr_client::fetch_events_db_merge(filter.clone().limit(batch_size), timeout)
            .await?;
        if page.is_empty() {
            break;
        }

        let oldest_created_at = page.iter().map(|event| event.created_at.as_secs()).min();
        let seen_before = seen.len();
        for event in page {
            if seen.insert(event.id) {
                if parse_goal_event(&event)
                    .as_ref()
                    .is_some_and(goal_is_active)
                {
                    parsed_count += 1;
                }
                events.push(event);
            }
        }

        if parsed_count >= target_goal_count {
            break;
        }

        let Some(oldest_created_at) = oldest_created_at else {
            break;
        };
        if oldest_created_at == 0
            || previous_oldest_created_at == Some(oldest_created_at)
            || seen.len() == seen_before
        {
            break;
        }
        previous_oldest_created_at = Some(oldest_created_at);
        filter = filter.until(Timestamp::from(oldest_created_at.saturating_sub(1)));
    }

    Ok(events)
}

const SAFETY_MAX_RECEIPTS: usize = 5_000;
const SAFETY_MAX_RECEIPT_PAGES: usize = 20;

async fn fetch_zap_receipts_paginated(
    goal_event_id: EventId,
    goal_author: &PublicKey,
    goal_relays: &[String],
    closed_at: Option<u64>,
) -> Result<Vec<Event>, String> {
    let timeout = Duration::from_secs(10);
    let mut filter = Filter::new().kind(Kind::ZapReceipt).event(goal_event_id);
    let mut verified_receipts = Vec::new();
    let mut seen = HashSet::new();
    let mut previous_oldest_created_at = None;

    // Connect ephemeral goal relays (NIP-75 `relays` tag) so zaps published to goal-specific
    // relays are included alongside local DB + connected READ relays.
    let eph_guard = if !goal_relays.is_empty()
        && let Some(client) = nostr_client::get_client()
    {
        Some((
            client.clone(),
            crate::stores::relay::coverage::connect_ephemeral_relays_guarded(&client, goal_relays)
                .await,
        ))
    } else {
        None
    };

    let target_relay_urls: Vec<RelayUrl> = eph_guard
        .as_ref()
        .map(|(_, guard)| {
            guard
                .connected
                .iter()
                .filter_map(|u| RelayUrl::parse(u).ok())
                .collect()
        })
        .unwrap_or_default();

    for _page_num in 0..SAFETY_MAX_RECEIPT_PAGES {
        let page_filter = filter.clone().limit(500);
        let db_and_read = nostr_client::fetch_events_db_merge(page_filter.clone(), timeout);
        let goal_relay_fut = async {
            if target_relay_urls.is_empty() {
                return Vec::new();
            }
            let targets: Vec<(RelayUrl, Vec<Filter>)> = target_relay_urls
                .iter()
                .cloned()
                .map(|url| (url, vec![page_filter.clone()]))
                .collect();
            nostr_client::fetch(
                nostr_client::FetchTarget::Targeted(targets),
                nostr_client::FetchProfile::Std,
            )
            .await
            .unwrap_or_default()
        };

        let (read_res, goal_events) = futures::future::join(db_and_read, goal_relay_fut).await;
        let mut page = match read_res {
            Ok(ev) => ev,
            Err(e) if goal_events.is_empty() => {
                if let Some((_, guard)) = eph_guard {
                    guard.cleanup().await;
                }
                return Err(e);
            }
            Err(_) => Vec::new(),
        };
        page.extend(goal_events);
        if page.is_empty() {
            break;
        }

        let oldest_created_at = page.iter().map(|event| event.created_at.as_secs()).min();
        let seen_before = seen.len();
        for receipt in page {
            if !seen.insert(receipt.id) {
                continue;
            }
            if verified_receipts.len() >= SAFETY_MAX_RECEIPTS {
                break;
            }
            if closed_at.is_some_and(|close_ts| receipt.created_at.as_secs() > close_ts) {
                continue;
            }
            // Verify signature + NIP-57 `nostrPubkey` & goal binding BEFORE counting toward cap
            // so unverified forged zap-receipt spam cannot exhaust `SAFETY_MAX_RECEIPTS`.
            if receipt.verify().is_ok()
                && verify_goal_receipt(&receipt, &goal_event_id, goal_author).is_ok()
            {
                verified_receipts.push(receipt);
            }
        }

        if verified_receipts.len() >= SAFETY_MAX_RECEIPTS {
            break;
        }

        let Some(oldest_created_at) = oldest_created_at else {
            break;
        };
        if oldest_created_at == 0
            || previous_oldest_created_at == Some(oldest_created_at)
            || seen.len() == seen_before
        {
            break;
        }
        previous_oldest_created_at = Some(oldest_created_at);
        filter = filter.until(Timestamp::from(oldest_created_at.saturating_sub(1)));
    }

    if let Some((_, guard)) = eph_guard {
        guard.cleanup().await;
    }

    Ok(verified_receipts)
}

pub fn parse_goal_event(event: &Event) -> Option<ZapGoal> {
    if event.kind != Kind::Custom(KIND_ZAP_GOAL) {
        return None;
    }
    if event.verify().is_err() {
        return None;
    }

    let amount_msats = parse_u64_tag(event, "amount")?;
    if amount_msats == 0 || amount_msats % 1000 != 0 {
        return None;
    }
    let relays = parse_relays(event)?;
    let closed_at = parse_u64_tag(event, "closed_at");

    let author_pubkey = event.pubkey.to_hex();
    let is_project_goal = project_author_hex()
        .map(|project| project == author_pubkey)
        .unwrap_or(false);

    Some(ZapGoal {
        event: event.clone(),
        event_id: event.id.to_hex(),
        author_pubkey,
        amount_sats: amount_msats / 1000,
        amount_msats,
        relays,
        summary: parse_string_tag(event, "summary"),
        image: parse_string_tag(event, "image")
            .filter(|u| crate::utils::validation::is_valid_http_url(u)),
        url: parse_string_tag(event, "r")
            .filter(|u| crate::utils::validation::is_valid_http_url(u)),
        content: event.content.clone(),
        created_at: event.created_at.as_secs(),
        closed_at,
        is_project_goal,
    })
}

fn sort_goals(goals: &mut [ZapGoal]) {
    goals.sort_compact_by(|left, right| {
        right
            .is_project_goal
            .cmp(&left.is_project_goal)
            .then_with(|| {
                left.closed_at
                    .unwrap_or(u64::MAX)
                    .cmp(&right.closed_at.unwrap_or(u64::MAX))
            })
            .then_with(|| right.created_at.cmp(&left.created_at))
    });
}

fn goal_is_active(goal: &ZapGoal) -> bool {
    goal.closed_at.is_none_or(|closed_at| closed_at > now_ts())
}

pub fn filter_goals_by_query(goals: &[ZapGoalProgress], query: &str) -> Vec<ZapGoalProgress> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return goals.to_vec();
    }

    goals
        .iter()
        .filter(|goal| {
            let profile = profiles::get_cached_profile(&goal.goal.author_pubkey);
            let author_name = profile
                .as_ref()
                .map(|profile| profile.get_display_name().to_lowercase())
                .unwrap_or_default();
            goal.goal
                .summary
                .as_deref()
                .unwrap_or_default()
                .to_lowercase()
                .contains(&query)
                || goal.goal.content.to_lowercase().contains(&query)
                || author_name.contains(&query)
                || goal.goal.author_pubkey.to_lowercase().contains(&query)
        })
        .cloned()
        .collect()
}

pub async fn fetch_project_goals(limit: usize) -> Result<Vec<ZapGoal>, String> {
    let author = project_pubkey()?;
    fetch_goals_for_authors(vec![author], limit, None).await
}

pub async fn fetch_goals_for_authors(
    authors: Vec<PublicKey>,
    limit: usize,
    until: Option<u64>,
) -> Result<Vec<ZapGoal>, String> {
    if authors.is_empty() {
        return Ok(Vec::new());
    }

    let mut filter = Filter::new()
        .kind(Kind::Custom(KIND_ZAP_GOAL))
        .authors(authors);
    if let Some(until) = until {
        filter = filter.until(Timestamp::from(until));
    }

    let mut goals: Vec<ZapGoal> = fetch_zap_goal_events_paginated(filter, limit)
        .await?
        .into_iter()
        .filter_map(|event| parse_goal_event(&event))
        .filter(goal_is_active)
        .collect();
    dedupe_goals(&mut goals);
    sort_goals(&mut goals);
    goals.truncate(limit);
    Ok(goals)
}

pub async fn fetch_global_goals(limit: usize, until: Option<u64>) -> Result<Vec<ZapGoal>, String> {
    let mut filter = Filter::new().kind(Kind::Custom(KIND_ZAP_GOAL));
    if let Some(until) = until {
        filter = filter.until(Timestamp::from(until));
    }

    let mut goals: Vec<ZapGoal> = fetch_zap_goal_events_paginated(filter, limit)
        .await?
        .into_iter()
        .filter_map(|event| parse_goal_event(&event))
        .filter(goal_is_active)
        .collect();
    dedupe_goals(&mut goals);
    sort_goals(&mut goals);
    goals.truncate(limit);
    Ok(goals)
}

pub fn dedupe_goals(goals: &mut Vec<ZapGoal>) {
    let mut seen = HashSet::new();
    goals.retain(|goal| seen.insert(goal.event_id.clone()));
}

fn msats_to_sats(amount_msats: u64) -> Option<u64> {
    (amount_msats > 0 && amount_msats.is_multiple_of(1000)).then_some(amount_msats / 1000)
}

fn extract_zap_comment(event: &Event) -> Option<String> {
    let request = crate::utils::nips::nip57_verify::zap_request_from_receipt(event).ok()?;
    let trimmed = request.content.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Verify a zap receipt against the goal it claims to fund.
///
/// The receipt's own `p`/`e` tags are not trusted: the *zap request* embedded
/// in the receipt must reference `goal_event_id` and `goal_author`, and the
/// receipt must verify end to end (invoice matches the request, signed by the
/// recipient's LNURL provider — see `utils::nips::nip57_verify`). A receipt
/// whose recipient is not resolved yet schedules the provider-key lookup so
/// the next progress fetch can accept it.
fn verify_goal_receipt(
    receipt: &Event,
    goal_event_id: &EventId,
    goal_author: &PublicKey,
) -> Result<VerifiedZap, ZapError> {
    verified_zap_to(receipt, goal_event_id, goal_author)
}

fn tally_verified_goal_receipts(
    goal: &ZapGoal,
    verified_receipts: Vec<(Event, VerifiedZap)>,
) -> ZapGoalProgress {
    let mut total_sats = 0u64;
    let mut contributors: HashMap<String, ZapGoalContributor> = HashMap::new();
    let mut validated_receipts = 0usize;
    let mut seen_event_ids: HashSet<EventId> = HashSet::new();
    let mut seen_invoices: HashSet<String> = HashSet::new();

    for (receipt, verified) in verified_receipts {
        if !seen_event_ids.insert(receipt.id) {
            continue;
        }
        let created_at = receipt.created_at.as_secs();
        if goal
            .closed_at
            .is_some_and(|closed_at| created_at > closed_at)
        {
            continue;
        }
        // Deduplicate by normalized BOLT11 invoice via the NIP-57 verifier helper
        // so duplicate kind:9735 receipts for the same Lightning payment never double-count.
        if let Some(inv_key) = crate::utils::nips::nip57_verify::normalized_receipt_bolt11(&receipt)
            && !seen_invoices.insert(inv_key)
        {
            continue;
        }
        let amount_sats = match msats_to_sats(verified.amount_msats) {
            Some(amount) if amount > 0 => amount,
            _ => continue,
        };
        validated_receipts = validated_receipts.saturating_add(1);
        if validated_receipts > SAFETY_MAX_RECEIPTS {
            break;
        }
        total_sats = total_sats.saturating_add(amount_sats);

        if let Some(pubkey) = verified.sender.map(|sender| sender.to_hex()) {
            let comment = extract_zap_comment(&receipt);
            contributors
                .entry(pubkey.clone())
                .and_modify(|entry| {
                    entry.amount_sats = entry.amount_sats.saturating_add(amount_sats);
                    if created_at >= entry.latest_zap_at {
                        entry.latest_zap_at = created_at;
                        if comment.is_some() {
                            entry.comment = comment.clone();
                        }
                    }
                })
                .or_insert(ZapGoalContributor {
                    pubkey,
                    amount_sats,
                    latest_zap_at: created_at,
                    comment,
                });
        }
    }

    let contributor_count = contributors.len();
    let mut recent_contributors: Vec<ZapGoalContributor> = contributors.into_values().collect();
    recent_contributors.sort_compact_by(|left, right| {
        right
            .latest_zap_at
            .cmp(&left.latest_zap_at)
            .then_with(|| right.amount_sats.cmp(&left.amount_sats))
    });
    recent_contributors.truncate(8);

    ZapGoalProgress {
        goal: goal.clone(),
        raised_sats: total_sats,
        contributor_count,
        percentage: if goal.amount_sats == 0 {
            0.0
        } else {
            (total_sats as f32 / goal.amount_sats as f32) * 100.0
        },
        recent_contributors,
    }
}

pub async fn fetch_goal_progress(goal: &ZapGoal) -> Result<ZapGoalProgress, String> {
    let goal_event_id = EventId::parse(&goal.event_id)
        .map_err(|e| format!("Invalid goal event id {}: {e}", goal.event_id))?;
    let goal_author = PublicKey::parse(&goal.author_pubkey)
        .map_err(|e| format!("Invalid goal author {}: {e}", goal.author_pubkey))?;
    // Receipts can only be verified once the goal author's LNURL provider
    // key is known: resolve it BEFORE paginating so unverified spam cannot
    // exhaust `SAFETY_MAX_RECEIPTS`.
    prime_zap_recipient_pubkeys(&[goal_author]).await;
    let receipts =
        fetch_zap_receipts_paginated(goal_event_id, &goal_author, &goal.relays, goal.closed_at)
            .await?;

    let verified_receipts: Vec<(Event, VerifiedZap)> = receipts
        .into_iter()
        .filter_map(|receipt| {
            // Only a receipt whose verified NIP-57 Lightning zap request references this
            // goal and its author counts; the amount comes from the verified BOLT11 invoice.
            let verified = verify_goal_receipt(&receipt, &goal_event_id, &goal_author).ok()?;
            Some((receipt, verified))
        })
        .collect();

    Ok(tally_verified_goal_receipts(goal, verified_receipts))
}

pub async fn fetch_goal_progress_batch(goals: &[ZapGoal]) -> Result<Vec<ZapGoalProgress>, String> {
    let results = futures::future::join_all(goals.iter().map(fetch_goal_progress)).await;
    let mut progress = Vec::new();
    for (goal, result) in goals.iter().zip(results) {
        match result {
            Ok(goal_progress) => progress.push(goal_progress),
            Err(error) => {
                log::warn!(
                    "Falling back to empty zap goal progress for {} ({}): {}",
                    goal.event_id,
                    goal.author_pubkey,
                    error
                );
                progress.push(ZapGoalProgress {
                    goal: goal.clone(),
                    raised_sats: 0,
                    contributor_count: 0,
                    percentage: 0.0,
                    recent_contributors: Vec::new(),
                });
            }
        }
    }
    Ok(progress)
}

pub async fn publish_zap_goal_tracked(
    amount_sats: u64,
    summary: Option<String>,
    content: String,
    image: Option<String>,
    closed_at: Option<u64>,
    relays: Vec<String>,
    url: Option<String>,
) -> Result<PublishResult, String> {
    let _client = nostr_client::get_client().ok_or("Client not initialized")?;
    if amount_sats == 0 {
        return Err("Amount must be greater than zero".to_string());
    }
    if let Some(closed_at) = closed_at {
        let now = crate::platform::timestamp::now_secs();
        if closed_at <= now {
            return Err("closed_at must be a future timestamp".to_string());
        }
    }
    let relays = normalize_relays(&relays);
    if relays.is_empty() {
        return Err("At least one valid relay is required".to_string());
    }
    let msats = amount_sats
        .checked_mul(1000)
        .ok_or_else(|| "amount is too large".to_string())?;

    let mut builder = EventBuilder::new(Kind::Custom(KIND_ZAP_GOAL), content).tag(Tag::custom("amount",
        vec![msats.to_string()],
    ));
    builder = builder.tag(Tag::custom("relays", relays));

    if let Some(summary) = summary
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        builder = builder.tag(Tag::custom("summary",
            vec![summary.to_string()],
        ));
    }
    if let Some(image) = image
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        if !crate::utils::validation::is_valid_http_url(image) {
            return Err("Image URL must be a valid http(s) URL".to_string());
        }
        builder = builder.tag(Tag::custom("image", vec![image.to_string()]));
    }
    if let Some(url) = url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        if !crate::utils::validation::is_valid_http_url(url) {
            return Err("Goal URL must be a valid http(s) URL".to_string());
        }
        builder = builder.tag(Tag::custom("r", vec![url.to_string()]));
    }
    if let Some(closed_at) = closed_at {
        builder = builder.tag(Tag::custom("closed_at",
            vec![closed_at.to_string()],
        ));
    }

    let (queue_id, event) = crate::stores::publish_queue::enqueue_builder_tracked(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other("zap_goal".to_string()),
    )
    .await
    .map_err(|e| format!("Failed to sign: {e}"))?;
    let event_id = event.id.to_hex();
    Ok(PublishResult::queued(queue_id, event_id))
}

pub fn format_time_remaining(closed_at: Option<u64>) -> String {
    let Some(closed_at) = closed_at else {
        return "Open-ended".to_string();
    };
    let now = now_ts();
    if closed_at <= now {
        return "Closed".to_string();
    }

    let remaining = closed_at - now;
    let days = remaining / 86_400;
    let hours = (remaining % 86_400) / 3600;
    if days > 0 {
        format!("{days}d {hours}h left")
    } else {
        let minutes = (remaining % 3600) / 60;
        format!("{hours}h {minutes}m left")
    }
}

pub fn format_goal_date(timestamp: u64) -> String {
    let timestamp = timestamp.min(253_402_300_799);
    chrono::DateTime::<chrono::Utc>::from_timestamp(timestamp as i64, 0)
        .map(|date| date.format("%b %-d, %Y").to_string())
        .unwrap_or_else(|| "Unknown date".to_string())
}

#[cfg(test)]
mod tests {
    use super::{normalize_relays, parse_goal_event, verify_goal_receipt};
    use crate::utils::nips::nip57_verify::ZapError;
    use nostr_sdk::prelude::EventId;
    use nostr::prelude::{EventBuilder, Keys, Kind, Tag, FinalizeEvent};

    #[test]
    fn normalize_relays_trims_filters_and_dedupes() {
        assert_eq!(
            normalize_relays(&[
                " wss://relay.one ".to_string(),
                "".to_string(),
                "https://relay.invalid".to_string(),
                "wss://".to_string(),
                "wss://:".to_string(),
                "ws://relay.two".to_string(),
                "wss://relay.one".to_string(),
            ]),
            vec![
                "wss://relay.one/".to_string(),
                "ws://relay.two/".to_string(),
            ]
        );
    }

    #[test]
    fn parse_goal_event_rejects_zero_amount_goals() {
        let keys = Keys::generate();
        let event = EventBuilder::new(Kind::Custom(super::KIND_ZAP_GOAL), "goal")
            .tags(vec![
                Tag::parse(["amount", "0"]).unwrap(),
                Tag::parse(["relays", "wss://relay.one"]).unwrap(),
            ])
            .finalize(&keys)
            .unwrap();

        assert!(parse_goal_event(&event).is_none());
    }

    #[test]
    fn parse_goal_event_rejects_fractional_sat_goals() {
        let keys = Keys::generate();
        let event = EventBuilder::new(Kind::Custom(super::KIND_ZAP_GOAL), "goal")
            .tags(vec![
                Tag::parse(["amount", "1500"]).unwrap(),
                Tag::parse(["relays", "wss://relay.one"]).unwrap(),
            ])
            .finalize(&keys)
            .unwrap();

        assert!(parse_goal_event(&event).is_none());
    }

    #[test]
    fn receipt_without_a_verifiable_invoice_is_rejected() {
        // A description-only "receipt" (no bolt11) used to be counted from
        // its description `amount`; it must not verify.
        let keys = Keys::generate();
        let author = Keys::generate().public_key();
        let goal_id = EventId::from_slice(&[0x51; 32]).unwrap();
        let receipt = EventBuilder::new(Kind::ZapReceipt, "")
            .tags(vec![Tag::parse([
                "description",
                r#"{"tags":[["amount","1500"]]}"#,
            ])
            .unwrap()])
            .finalize(&keys)
            .unwrap();
        assert_eq!(
            verify_goal_receipt(&receipt, &goal_id, &author).unwrap_err(),
            ZapError::InvalidZapRequest
        );
    }

    #[test]
    fn tally_deduplicates_bolt11_invoices_and_ignores_post_close_receipts() {
        let keys = Keys::generate();
        let sender = Keys::generate().public_key();
        let goal_ev = EventBuilder::new(Kind::Custom(super::KIND_ZAP_GOAL), "Fund release")
            .tags(vec![
                Tag::parse(["amount", "100000"]).unwrap(),
                Tag::parse(["relays", "wss://relay.one"]).unwrap(),
                Tag::parse(["closed_at", "2000"]).unwrap(),
            ])
            .finalize(&keys)
            .unwrap();
        let goal = parse_goal_event(&goal_ev).unwrap();

        let r1 = EventBuilder::new(Kind::ZapReceipt, "")
            .custom_created_at(nostr::types::Timestamp::from(1500))
            .tags(vec![Tag::parse(["bolt11", "lnbc50u1duplicate"]).unwrap()])
            .finalize(&keys)
            .unwrap();
        let r2_dup_invoice = EventBuilder::new(Kind::ZapReceipt, "")
            .custom_created_at(nostr::types::Timestamp::from(1600))
            .tags(vec![Tag::parse(["bolt11", "LNBC50U1DUPLICATE"]).unwrap()])
            .finalize(&keys)
            .unwrap();
        let r3_after_close = EventBuilder::new(Kind::ZapReceipt, "")
            .custom_created_at(nostr::types::Timestamp::from(2500))
            .tags(vec![Tag::parse(["bolt11", "lnbc50u1late"]).unwrap()])
            .finalize(&keys)
            .unwrap();

        let recipient = keys.public_key();
        let mk_verified = |msats: u64| super::VerifiedZap {
            amount_msats: msats,
            sender: Some(sender),
            recipient,
        };
        let progress = super::tally_verified_goal_receipts(
            &goal,
            vec![
                (r1, mk_verified(50_000)),
                (r2_dup_invoice, mk_verified(50_000)),
                (r3_after_close, mk_verified(50_000)),
            ],
        );
        assert_eq!(progress.raised_sats, 50);
        assert_eq!(progress.contributor_count, 1);
    }
}
