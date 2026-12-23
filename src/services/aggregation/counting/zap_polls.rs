use super::super::*;
use super::fetch::{enforce_max_total, fetch_events_for_filter};
use super::zap_verify::LNURL_KEY_PRIME_BUDGET;
use super::MAX_RELAY_LIMIT;
use crate::services::payments::lnurl::{self, LnurlPubkeyLookup};
use crate::stores::nostr_client::get_client;
use crate::utils::nips::nip57_verify::{self, VerifiedZap, ZapError, ZapExpectation};
use std::time::Duration;
use universal_time::Instant;
use nostr::prelude::{Event, EventId, Filter, Kind, Timestamp};
use nostr_sdk::client::Client;
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

// ---------------------------------------------------------------------------
// Zap-poll verified vote fetching, caching, and in-memory re-verification
// ---------------------------------------------------------------------------

const ZAP_POLL_TALLY_CACHE_SIZE: usize = 1_000;
const ZAP_POLL_TALLY_CACHE_TTL: Duration = Duration::from_secs(300);
const ZAP_POLL_ID_CHUNK_SIZE: usize = 20;
pub(super) const ZAP_POLL_BATCH_PAGE_LIMIT: usize = 200;
pub(super) const ZAP_POLL_BATCH_MAX_PAGES: usize = 2;
pub(super) const ZAP_POLL_BATCH_MAX_TOTAL: usize = 300;
const ZAP_POLL_VERIFY_YIELD_EVERY: usize = 50;

pub(super) fn zap_poll_batch_limits() -> (usize, usize, usize) {
    (
        ZAP_POLL_BATCH_PAGE_LIMIT,
        ZAP_POLL_BATCH_MAX_PAGES,
        ZAP_POLL_BATCH_MAX_TOTAL,
    )
}

struct CachedZapPollReport {
    report: ZapPollVoteReport,
    cached_at: Instant,
}

static ZAP_POLL_TALLY_CACHE: OnceLock<Mutex<LruCache<EventId, CachedZapPollReport>>> =
    OnceLock::new();

fn get_zap_poll_tally_cache() -> &'static Mutex<LruCache<EventId, CachedZapPollReport>> {
    ZAP_POLL_TALLY_CACHE.get_or_init(|| {
        Mutex::new(LruCache::new(
            NonZeroUsize::new(ZAP_POLL_TALLY_CACHE_SIZE).unwrap(),
        ))
    })
}

pub(super) fn get_cached_zap_poll_report(poll_id: &EventId) -> Option<ZapPollVoteReport> {
    let mut cache = get_zap_poll_tally_cache()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let cached = cache.get(poll_id)?;
    if cached.cached_at.elapsed() > ZAP_POLL_TALLY_CACHE_TTL {
        cache.pop(poll_id);
        return None;
    }
    Some(cached.report.clone())
}

pub(super) fn cache_zap_poll_report(poll_id: EventId, report: &ZapPollVoteReport) {
    if report.pending > 0 {
        return;
    }
    let mut cache = get_zap_poll_tally_cache()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    cache.put(
        poll_id,
        CachedZapPollReport {
            report: report.clone(),
            cached_at: Instant::now(),
        },
    );
}

/// Evict any cached vote tally for `poll_id` so the next fetch pulls fresh
/// NIP-57 receipts from relays (e.g. right after casting a zap-poll vote).
pub fn invalidate_zap_poll_cache(poll_id: &EventId) {
    let mut cache = get_zap_poll_tally_cache()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    cache.pop(poll_id);
}

/// Opaque container of kind-9735 receipts whose poll-author LNURL provider key
/// was not yet known (`ZapError::UnboundSigner`). Keeps receipt inspection
/// inside `services::aggregation` while letting cards re-verify in memory once
/// `LNURL_PUBKEY_VERSION` advances.
#[derive(Clone, Default)]
pub struct PendingZapPollReceipts {
    receipts: Vec<Event>,
}

impl PendingZapPollReceipts {
    /// Re-verify retained pending receipts against `poll` in memory and merge
    /// any newly verified votes into `base`.
    pub fn reverify(&self, poll: &Event, base: &ZapPollVoteReport) -> ZapPollVoteReport {
        if self.receipts.is_empty() {
            return base.clone();
        }
        let rerun = classify_zap_poll_receipts(poll, &self.receipts, base.truncated);
        let mut seen: HashSet<EventId> = base.votes.iter().map(|v| v.receipt_id).collect();
        let mut votes = base.votes.clone();
        let mut vote_senders = base.vote_senders.clone();
        for vote in rerun.votes {
            if seen.insert(vote.receipt_id) {
                if let Some(sender) = rerun.vote_senders.get(&vote.receipt_id) {
                    vote_senders.insert(vote.receipt_id, sender.clone());
                }
                votes.push(vote);
            }
        }
        let merged = ZapPollVoteReport {
            votes,
            vote_senders,
            rejected: base.rejected.saturating_add(rerun.rejected),
            pending: rerun.pending,
            truncated: base.truncated,
            pending_receipts: rerun.pending_receipts,
        };
        if merged.pending == 0 {
            cache_zap_poll_report(poll.id, &merged);
        }
        merged
    }
}

/// Verified vote extraction report for one zap poll.
#[derive(Clone, Default)]
pub struct ZapPollVoteReport {
    pub votes: Vec<crate::utils::nips::zap_poll::ZapPollVote>,
    /// Verified zap-request sender pubkey (hex) and receipt timestamp keyed by receipt event ID.
    pub vote_senders: HashMap<EventId, (String, u64)>,
    pub rejected: usize,
    pub pending: usize,
    pub truncated: bool,
    pub pending_receipts: PendingZapPollReceipts,
}

impl PartialEq for ZapPollVoteReport {
    fn eq(&self, other: &Self) -> bool {
        self.votes == other.votes
            && self.rejected == other.rejected
            && self.pending == other.pending
            && self.truncated == other.truncated
            && self.pending_receipts.receipts.len() == other.pending_receipts.receipts.len()
    }
}

pub(super) fn classify_one_zap_poll_receipt(
    poll: &Event,
    receipt: &Event,
    votes: &mut Vec<crate::utils::nips::zap_poll::ZapPollVote>,
    vote_senders: &mut HashMap<EventId, (String, u64)>,
    rejected: &mut usize,
    pending: &mut usize,
    pending_receipts: &mut Vec<Event>,
) {
    match verified_zap_to(receipt, &poll.id, &poll.pubkey) {
        Ok(verified) => {
            let parsed_req = nip57_verify::zap_request_from_receipt(receipt).ok();
            let option = parsed_req.as_ref().and_then(|req| {
                crate::utils::event::tag_value(req, "poll_option")
                    .and_then(|v| v.trim().parse::<u32>().ok())
            });
            match option {
                Some(option) => {
                    if let Some(req) = parsed_req.as_ref() {
                        vote_senders.insert(
                            receipt.id,
                            (req.pubkey.to_hex(), receipt.created_at.as_secs()),
                        );
                    }
                    votes.push(crate::utils::nips::zap_poll::ZapPollVote {
                        receipt_id: receipt.id,
                        amount_msats: verified.amount_msats,
                        option,
                    });
                }
                None => *rejected += 1,
            }
        }
        Err(ZapError::UnboundSigner) => {
            *pending += 1;
            pending_receipts.push(receipt.clone());
        }
        Err(_) => {
            *rejected += 1;
        }
    }
}

/// Classify a slice of kind-9735 receipts for `poll` into verified votes,
/// pending receipts (`UnboundSigner`), and rejected receipts.
pub(crate) fn classify_zap_poll_receipts(
    poll: &Event,
    receipts: &[Event],
    truncated: bool,
) -> ZapPollVoteReport {
    let mut votes = Vec::new();
    let mut vote_senders = HashMap::new();
    let mut rejected = 0usize;
    let mut pending = 0usize;
    let mut pending_receipts = Vec::new();
    for receipt in receipts {
        classify_one_zap_poll_receipt(
            poll,
            receipt,
            &mut votes,
            &mut vote_senders,
            &mut rejected,
            &mut pending,
            &mut pending_receipts,
        );
    }
    ZapPollVoteReport {
        votes,
        vote_senders,
        rejected,
        pending,
        truncated,
        pending_receipts: PendingZapPollReceipts {
            receipts: pending_receipts,
        },
    }
}

pub(super) async fn classify_zap_poll_receipts_yielding(
    poll: &Event,
    receipts: &[Event],
    truncated: bool,
) -> ZapPollVoteReport {
    let mut votes = Vec::new();
    let mut vote_senders = HashMap::new();
    let mut rejected = 0usize;
    let mut pending = 0usize;
    let mut pending_receipts = Vec::new();
    for (idx, receipt) in receipts.iter().enumerate() {
        classify_one_zap_poll_receipt(
            poll,
            receipt,
            &mut votes,
            &mut vote_senders,
            &mut rejected,
            &mut pending,
            &mut pending_receipts,
        );
        if (idx + 1) % ZAP_POLL_VERIFY_YIELD_EVERY == 0 {
            crate::platform::timer::sleep_ms(0).await;
        }
    }
    ZapPollVoteReport {
        votes,
        vote_senders,
        rejected,
        pending,
        truncated,
        pending_receipts: PendingZapPollReceipts {
            receipts: pending_receipts,
        },
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn fetch_paginated_zap_receipts_with_truncation(
    client: &std::sync::Arc<Client>,
    event_ids: &[EventId],
    timeout: Duration,
    page_limit: usize,
    max_pages: usize,
    max_total: usize,
    authors: &[nostr::key::PublicKey],
) -> Result<(Vec<Event>, bool), String> {
    let mut all_events: HashMap<EventId, Event> = HashMap::new();
    let mut until: Option<Timestamp> = None;
    let mut previous_oldest_created_at = None;
    let mut pages = 0usize;
    let mut truncated = false;

    loop {
        if pages >= max_pages || all_events.len() >= max_total {
            break;
        }
        pages += 1;
        let mut filter = Filter::new()
            .kind(Kind::ZapReceipt)
            .events(event_ids.to_vec())
            .limit(page_limit.min(MAX_RELAY_LIMIT));
        if let Some(until_ts) = until {
            filter = filter.until(until_ts);
        }

        let page = fetch_events_for_filter(client, filter, timeout, authors, event_ids.len() <= 5).await?;
        if page.events.is_empty() {
            break;
        }

        let previous_len = all_events.len();
        for event in page.events {
            all_events.insert(event.id, event);
        }
        if all_events.len() >= max_total {
            if all_events.len() > max_total {
                enforce_max_total(&mut all_events, max_total);
            }
            truncated = true;
            break;
        }

        let Some(oldest_created_at) = page.relay_oldest_created_at else {
            break;
        };
        if page.relay_page_len < page_limit
            || oldest_created_at == 0
            || previous_oldest_created_at == Some(oldest_created_at)
            || all_events.len() == previous_len
        {
            break;
        }

        if pages >= max_pages {
            // Exhausted max_pages with a full last page.
            truncated = true;
            break;
        }

        previous_oldest_created_at = Some(oldest_created_at);
        until = Some(Timestamp::from(oldest_created_at.saturating_sub(1)));
    }

    Ok((all_events.into_values().collect(), truncated))
}

/// Fetch and verify zap-poll vote receipts for a single zap poll (used by
/// `PollViewer` and capped-poll escalation from [`fetch_zap_poll_votes_batch`]).
pub async fn fetch_zap_poll_votes(
    poll: &Event,
    timeout: Duration,
) -> Result<ZapPollVoteReport, String> {
    if let Some(cached) = get_cached_zap_poll_report(&poll.id) {
        return Ok(cached);
    }
    let client = get_client().ok_or("Client not initialized")?;
    let (page_limit, max_pages, max_total) = zap_backfill_limits();
    let (receipts, truncated) = fetch_paginated_zap_receipts_with_truncation(
        &client,
        &[poll.id],
        timeout,
        page_limit,
        max_pages,
        max_total,
        &[poll.pubkey],
    )
    .await?;
    prime_zap_recipient_pubkeys(&[poll.pubkey]).await;
    let report = classify_zap_poll_receipts_yielding(poll, &receipts, truncated).await;
    cache_zap_poll_report(poll.id, &report);
    Ok(report)
}

/// Page-batched zap-poll vote fetch and verification with a 5-minute TTL LRU
/// cache, 20-poll chunking, poll-author LNURL key priming, WASM yields every
/// 50 receipts, and single-poll escalation for capped chunks.
pub async fn fetch_zap_poll_votes_batch(
    polls: &[Event],
    timeout: Duration,
) -> Result<HashMap<EventId, ZapPollVoteReport>, String> {
    if polls.is_empty() {
        return Ok(HashMap::new());
    }
    let mut results: HashMap<EventId, ZapPollVoteReport> = HashMap::new();
    let mut uncached: Vec<Event> = Vec::new();
    let mut seen_polls: HashSet<EventId> = HashSet::new();

    for poll in polls {
        if !seen_polls.insert(poll.id) {
            continue;
        }
        if let Some(cached) = get_cached_zap_poll_report(&poll.id) {
            results.insert(poll.id, cached);
        } else {
            uncached.push(poll.clone());
        }
    }

    if uncached.is_empty() {
        return Ok(results);
    }

    let client = get_client().ok_or("Client not initialized")?;
    let unique_authors: Vec<nostr::key::PublicKey> = uncached.iter().map(|p| p.pubkey).collect();
    prime_zap_recipient_pubkeys(&unique_authors).await;

    let (page_limit, max_pages, max_total) = zap_poll_batch_limits();

    for chunk in uncached.chunks(ZAP_POLL_ID_CHUNK_SIZE) {
        let chunk_ids: Vec<EventId> = chunk.iter().map(|p| p.id).collect();
        let chunk_id_set: HashSet<EventId> = chunk_ids.iter().copied().collect();
        let chunk_authors: Vec<nostr::key::PublicKey> = chunk.iter().map(|p| p.pubkey).collect();

        let (receipts, chunk_truncated) = fetch_paginated_zap_receipts_with_truncation(
            &client,
            &chunk_ids,
            timeout,
            page_limit,
            max_pages,
            max_total,
            &chunk_authors,
        )
        .await?;

        if chunk_truncated {
            for poll in chunk {
                match fetch_zap_poll_votes(poll, timeout).await {
                    Ok(report) => {
                        results.insert(poll.id, report);
                    }
                    Err(e) => {
                        log::warn!("Escalated zap-poll tally fetch failed for {}: {e}", poll.id);
                    }
                }
            }
            continue;
        }

        let mut grouped: HashMap<EventId, Vec<Event>> = HashMap::new();
        for receipt in receipts {
            let mut matched_ids: HashSet<EventId> = HashSet::new();
            for tag in receipt.tags.iter() {
                if tag.kind() == "e"
                    && let Some(id) = tag.content().and_then(|s| EventId::parse(s).ok())
                        && chunk_id_set.contains(&id) {
                            matched_ids.insert(id);
                        }
            }
            if matched_ids.is_empty()
                && let Ok(req) = nip57_verify::zap_request_from_receipt(&receipt) {
                    for tag in req.tags.iter() {
                        if tag.kind() == "e"
                            && let Some(id) = tag.content().and_then(|s| EventId::parse(s).ok())
                                && chunk_id_set.contains(&id) {
                                    matched_ids.insert(id);
                                }
                    }
                }
            for poll_id in matched_ids {
                grouped.entry(poll_id).or_default().push(receipt.clone());
            }
        }

        for poll in chunk {
            let poll_receipts = grouped.remove(&poll.id).unwrap_or_default();
            let report = classify_zap_poll_receipts_yielding(poll, &poll_receipts, false).await;
            cache_zap_poll_report(poll.id, &report);
            results.insert(poll.id, report);
        }
    }

    Ok(results)
}

