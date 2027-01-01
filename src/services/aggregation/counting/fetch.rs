use nostrblue_protocol::CompactSortExt;
use super::super::*;
use super::attribution::{
    BchTipAccumulator, Bolt12ZapAccumulator, OnchainZapAccumulator, ScrupleTipAccumulator,
};
use super::onchain_zap_verify::{OnchainZapVerifier, VerifiedOnchainZap};
use super::MAX_RELAY_LIMIT;
use crate::stores::nostr_client::get_client;
use crate::stores::signer::SIGNER_INFO;
use dioxus::prelude::ReadableExt;
use std::time::Duration;
use nostr::prelude::{Event, EventId, Filter, Kind, SingleLetterTag, Timestamp};
use nostr_sdk::client::Client;
use std::collections::{HashMap, HashSet};

pub(super) struct FetchEventsPage {
    pub(super) events: Vec<Event>,
    pub(super) relay_page_len: usize,
    pub(super) relay_oldest_created_at: Option<u64>,
    pub(super) relay_failed: bool,
}

pub(super) struct PaginatedFetchResult {
    pub(super) events: Vec<Event>,
    pub(super) relay_failed: bool,
    pub(super) truncated: bool,
}

/// R5a: caps concurrent count-backfill fetches. The SDK parses + saves
/// every incoming event on the single wasm thread as streams arrive, so
/// concurrent count fetches stack their parse bursts into one long
/// main-thread stall (observed: three simultaneous count_fetch spans, a
/// 3.4s event-loop slip, and a 5s render-probe reading contaminated by
/// ingest work). tokio::sync::Semaphore is executor-agnostic (no
/// timer/reactor), so it works on the wasm single-thread runtime too.
/// const_new avoids lazy init.
///
/// Permit count history: 2 (R5a) → 1 (3c-9). Even after 3c-8 capped the
/// per-fetch fan-out at 3 targeted relays, two independent count
/// pipelines — the idle-deferred pagination flush and the global
/// processor's micro batch — could still hold both permits and land
/// their parse bursts together (observed twice: 2450ms and 3762ms
/// stalls, each with exactly two open count_fetch spans). One permit
/// serializes them: the second waits on the gate instead of parsing
/// concurrently. Wall-clock cost during boot only; counts converge via
/// the live stream regardless of fetch order.
pub(super) static COUNT_FETCH_GATE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

/// Foreground interactive lane (active viewers, single-note detail, zap
/// receipt lookups) so opening a note or profile never queues behind a slow
/// background feed count batch.
pub(super) static FOREGROUND_COUNT_GATE: tokio::sync::Semaphore =
    tokio::sync::Semaphore::const_new(2);

/// Threshold (inclusive) below which a count fetch is considered foreground /
/// interactive (single viewer or small thread cluster) vs bulk feed backfill.
const FOREGROUND_ANCHOR_THRESHOLD: usize = 5;

pub(super) async fn fetch_events_for_filter(
    client: &std::sync::Arc<Client>,
    filter: Filter,
    timeout: Duration,
    authors: &[nostr::key::PublicKey],
    foreground: bool,
) -> Result<FetchEventsPage, String> {
    // R5a + lane split: background feed batches serialize through
    // COUNT_FETCH_GATE (1 permit), while foreground viewer lookups use
    // FOREGROUND_COUNT_GATE (2 permits) so opening a post never stalls behind
    // a background feed batch.
    let gate = if foreground {
        &FOREGROUND_COUNT_GATE
    } else {
        &COUNT_FETCH_GATE
    };
    let _fetch_permit = gate
        .acquire()
        .await
        .expect("count-fetch semaphore is never closed");
    // F3: count backfills are background data — skip the 2s read-relay
    // quorum wait the user-facing fetch path pays.
    // 3c-8: the relay leg is targeted at the relays covering the anchor
    // authors (`fetch_events_from_author_coverage_relays_with_client`)
    // instead of broadcast to every connected relay — the EOSE-burst
    // multiplier was the last unbounded count-fetch dimension after the
    // page/total caps.
    let (db_result, relay_result) = tokio::join!(
        client.database().query(filter.clone()),
        crate::stores::nostr_client::fetch_events_from_author_coverage_relays_with_client(
            client, filter, timeout, authors
        )
    );

    let db_events: Vec<Event> = match db_result {
        Ok(events) => events.into_iter().collect(),
        Err(e) => {
            log::debug!("Database query for interactions failed: {}", e);
            Vec::new()
        }
    };

    let (relay_events, relay_failed): (Vec<Event>, bool) = match relay_result {
        Ok(events) => (events, false),
        Err(e) => {
            if !db_events.is_empty() {
                log::warn!(
                    "Relay fetch failed but using {} cached events: {}",
                    db_events.len(),
                    e
                );
                (Vec::new(), true)
            } else {
                return Err(e);
            }
        }
    };
    let relay_page_len = relay_events.len();
    let relay_oldest_created_at = relay_events
        .iter()
        .map(|event| event.created_at.as_secs())
        .min();

    let mut event_map: HashMap<EventId, Event> = HashMap::new();
    for event in db_events {
        event_map.insert(event.id, event);
    }
    for event in relay_events {
        event_map.insert(event.id, event);
    }
    Ok(FetchEventsPage {
        events: event_map.into_values().collect(),
        relay_page_len,
        relay_oldest_created_at,
        relay_failed,
    })
}

#[allow(clippy::too_many_arguments)] // bounds triple + targeting input read best inline here
pub(super) async fn fetch_paginated_interaction_events(
    client: &std::sync::Arc<Client>,
    event_ids: &[EventId],
    kinds: &[Kind],
    timeout: Duration,
    page_limit: usize,
    max_pages: usize,
    max_total: usize,
    authors: &[nostr::key::PublicKey],
    until_ceiling: Option<Timestamp>,
) -> Result<PaginatedFetchResult, String> {
    let kinds = kinds.to_vec();
    paginate_count_fetch(
        client,
        event_ids,
        timeout,
        page_limit,
        max_pages,
        max_total,
        authors,
        until_ceiling,
        move |ids, _until| {
            let mut filter = Filter::new()
                .kinds(kinds.clone())
                .events(ids.to_vec())
                .limit(page_limit.min(MAX_RELAY_LIMIT));
            if let Some(until_ts) = _until {
                filter = filter.until(until_ts);
            }
            filter
        },
    )
    .await
}

/// Quote-repost pass (the engagement filter set carries a dedicated `#q`
/// filter arm): NIP-18 `q`-tag quotes of the
/// anchors, counted as reshares. Same pagination bounds as the e-tag pass.
#[allow(clippy::too_many_arguments)]
pub(super) async fn fetch_paginated_quote_events(
    client: &std::sync::Arc<Client>,
    event_ids: &[EventId],
    timeout: Duration,
    page_limit: usize,
    max_pages: usize,
    max_total: usize,
    authors: &[nostr::key::PublicKey],
    until_ceiling: Option<Timestamp>,
) -> Result<PaginatedFetchResult, String> {
    paginate_count_fetch(
        client,
        event_ids,
        timeout,
        page_limit,
        max_pages,
        max_total,
        authors,
        until_ceiling,
        move |ids, until| {
            let mut filter = Filter::new()
                .kinds(vec![Kind::TextNote, Kind::Comment])
                .custom_tags(
                    SingleLetterTag::from_char('q').expect("valid single-letter tag"),
                    ids.iter().map(|id| id.to_hex()),
                )
                .limit(page_limit.min(MAX_RELAY_LIMIT));
            if let Some(until_ts) = until {
                filter = filter.until(until_ts);
            }
            filter
        },
    )
    .await
}

/// Shared pagination loop for the count-backfill fetch dimensions (e-tag
/// interactions, `#q` quotes). `make_filter` receives the anchor ids and
/// the running `until` cursor.
#[allow(clippy::too_many_arguments)]
pub(super) async fn paginate_count_fetch<F>(
    client: &std::sync::Arc<Client>,
    event_ids: &[EventId],
    timeout: Duration,
    page_limit: usize,
    max_pages: usize,
    max_total: usize,
    authors: &[nostr::key::PublicKey],
    until_ceiling: Option<Timestamp>,
    make_filter: F,
) -> Result<PaginatedFetchResult, String>
where
    F: Fn(&[EventId], Option<Timestamp>) -> Filter,
{
    let mut all_events: HashMap<EventId, Event> = HashMap::new();
    // Seed the cursor with the caller's partition bound (R3 review: the
    // note viewer splits time with its live interaction stream — page 1
    // asks for events strictly older than the stream's `since`, then the
    // cursor walks older as usual).
    let mut until: Option<Timestamp> = until_ceiling;
    let mut previous_oldest_created_at = None;
    let mut pages = 0usize;
    let mut relay_failed = false;
    let mut truncated = false;

    loop {
        if pages >= max_pages || all_events.len() >= max_total {
            truncated = true;
            break;
        }
        pages += 1;
        let filter = make_filter(event_ids, until);

        let foreground = event_ids.len() <= FOREGROUND_ANCHOR_THRESHOLD;
        let page = fetch_events_for_filter(client, filter, timeout, authors, foreground).await?;
        relay_failed |= page.relay_failed;
        if page.events.is_empty() {
            break;
        }

        let previous_len = all_events.len();
        for event in page.events {
            #[cfg(feature = "native")]
            {
                if matches!(event.kind, Kind::TextNote | Kind::Comment | Kind::VoiceMessage | Kind::VoiceMessageReply) {
                    crate::stores::ndb::cache_event(&event);
                }
            }
            all_events.insert(event.id, event);
        }
        // Enforce max_total AFTER the page too: the loop-head check runs
        // before each fetch, so page_limit × max_pages could overshoot the
        // documented total (200×2=400 vs 300). Truncate deterministically
        // (keep newest) so the documented burst bound is the enforced one.
        if all_events.len() > max_total {
            enforce_max_total(&mut all_events, max_total);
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

        if pages >= max_pages || all_events.len() >= max_total {
            truncated = true;
            break;
        }

        previous_oldest_created_at = Some(oldest_created_at);
        until = Some(Timestamp::from(oldest_created_at.saturating_sub(1)));
    }

    Ok(PaginatedFetchResult {
        events: all_events.into_values().collect(),
        relay_failed,
        truncated,
    })
}

/// Trim an accumulated interaction map to `max_total` events, keeping the
/// NEWEST by `created_at` (deterministic; dropped counts converge via the
/// live stream).
pub(super) fn enforce_max_total(all_events: &mut HashMap<EventId, Event>, max_total: usize) {
    let mut by_recency: Vec<Event> = std::mem::take(all_events).into_values().collect();
    by_recency.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));
    by_recency.truncate(max_total);
    *all_events = by_recency.into_iter().map(|e| (e.id, e)).collect();
}

/// All zap & tip receipt kinds queried by [`fetch_zap_receipt_counts`].
pub(super) const ZAP_RECEIPT_FETCH_KINDS: [Kind; 5] = [
    Kind::ZapReceipt,
    Kind::Custom(nostrblue_protocol::nips::nip_b1::KIND_BOLT12_ZAP),
    Kind::Custom(nostrblue_protocol::nips::nip_bc::KIND_ONCHAIN_ZAP),
    Kind::Custom(nostrblue_protocol::scruple_tips::KIND_SCRUPLE_TIP),
    Kind::Custom(nostrblue_protocol::bch_tips::KIND_BCH_TIP),
];

#[derive(Default)]
struct ZapAndTipAccumulators {
    scruple_tips: ScrupleTipAccumulator,
    bch_tips: BchTipAccumulator,
    bolt12_zaps: Bolt12ZapAccumulator,
    onchain_zaps: OnchainZapAccumulator,
}

/// Route fetched zap and tip receipt events for `event_id` into their respective
/// fail-closed accumulators (separating legacy `kind:9735` `#bch-tip` receipts
/// from NIP-57 Lightning zaps so they flow strictly through `BchTipAccumulator`).
fn route_zap_and_tip_events(
    event_id: &EventId,
    events: &[Event],
    allowed: &[nostr::key::PublicKey],
    current_user_pk: Option<nostr::key::PublicKey>,
    counts_map: &mut HashMap<String, InteractionCounts>,
    accumulators: &mut ZapAndTipAccumulators,
) {
    let event_key = event_id.to_hex();
    for event in events {
        match event.kind {
            Kind::ZapReceipt => {
                if nostrblue_protocol::bch_tips::is_legacy_bch_tip_event(event) {
                    if !allowed.is_empty()
                        && let Ok(parsed) = nostrblue_protocol::bch_tips::parse_bch_tip_event(event)
                        && parsed.target_event_id.as_deref() == Some(event_key.as_str())
                        && allowed
                            .iter()
                            .any(|pk| pk.to_hex() == parsed.recipient_pubkey)
                    {
                        accumulators
                            .bch_tips
                            .record(&event_key, &parsed.recipient_pubkey, event);
                    }
                    continue;
                }
                // Only receipts whose zap request references this note AND one of its
                // legitimate recipients (author or NIP-57 zap split) count.
                if let Some(zap) = verified_zap_for_recipients(event, Some(event_id), allowed) {
                    let counts = counts_map.entry(event_key.clone()).or_default();
                    counts.zaps += 1;
                    counts.zap_amount_sats = counts.zap_amount_sats.saturating_add(zap.amount_sats());
                    if current_user_pk.is_some() && current_user_pk == zap.sender {
                        counts.user_zapped = Some(true);
                    }
                }
            }
            Kind::Custom(k) if k == nostrblue_protocol::nips::nip_b1::KIND_BOLT12_ZAP => {
                accumulators.bolt12_zaps.record(&event_key, event, allowed);
            }
            Kind::Custom(k) if k == nostrblue_protocol::nips::nip_bc::KIND_ONCHAIN_ZAP => {
                accumulators.onchain_zaps.record(&event_key, event, allowed);
            }
            Kind::Custom(k) if k == nostrblue_protocol::scruple_tips::KIND_SCRUPLE_TIP => {
                if !allowed.is_empty()
                    && let Ok(parsed) = nostrblue_protocol::scruple_tips::parse_tip_event(event)
                    && parsed.target_event_id.as_deref() == Some(event_key.as_str())
                    && allowed
                        .iter()
                        .any(|pk| pk.to_hex() == parsed.recipient_pubkey)
                {
                    accumulators
                        .scruple_tips
                        .record(&event_key, &parsed.recipient_pubkey, event);
                }
            }
            Kind::Custom(k) if k == nostrblue_protocol::bch_tips::KIND_BCH_TIP => {
                if !allowed.is_empty()
                    && let Ok(parsed) = nostrblue_protocol::bch_tips::parse_bch_tip_event(event)
                    && parsed.target_event_id.as_deref() == Some(event_key.as_str())
                    && allowed
                        .iter()
                        .any(|pk| pk.to_hex() == parsed.recipient_pubkey)
                {
                    accumulators
                        .bch_tips
                        .record(&event_key, &parsed.recipient_pubkey, event);
                }
            }
            _ => {}
        }
    }
}

pub(super) async fn fetch_zap_receipt_counts(
    event_id: &EventId,
    timeout: Duration,
) -> Result<InteractionCounts, String> {
    let client = get_client().ok_or("Client not initialized")?;
    let (zap_page_limit, zap_max_pages, zap_max_total) = zap_backfill_limits();
    // 3c-8: resolve anchor author + NIP-57 zap split recipients once from DB/cache
    // so the fetch targets author-covering relays AND receipt verification binds
    // strictly to this note's legitimate recipients.
    let anchor_recipients =
        resolve_anchor_recipients(&client, std::slice::from_ref(event_id)).await;
    let anchor_authors: Vec<nostr::key::PublicKey> = anchor_recipients
        .values()
        .filter_map(|pks| pks.first().copied())
        .collect();
    let events = fetch_paginated_interaction_events(
        &client,
        &[*event_id],
        &ZAP_RECEIPT_FETCH_KINDS,
        timeout,
        zap_page_limit,
        zap_max_pages,
        zap_max_total,
        &anchor_authors,
        None,
    )
    .await?
    .events;
    let event_key = event_id.to_hex();
    let allowed: &[nostr::key::PublicKey] = anchor_recipients
        .get(&event_key)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let allowed_set: HashSet<nostr::key::PublicKey> = allowed.iter().copied().collect();
    let bolt12_recipients: Vec<String> = events
        .iter()
        .filter(|ev| ev.kind == Kind::Custom(nostrblue_protocol::nips::nip_b1::KIND_BOLT12_ZAP))
        .filter_map(|ev| nostrblue_protocol::nips::nip_b1::verify_bolt12_zap_event(ev).ok())
        .filter(|v| {
            allowed_set
                .iter()
                .any(|pk| pk.to_hex().eq_ignore_ascii_case(&v.recipient_pubkey))
        })
        .map(|v| v.recipient_pubkey)
        .collect();
    let (_, _, verified_onchain_zaps): ((), (), HashMap<EventId, VerifiedOnchainZap>) = tokio::join!(
        prime_zap_recipient_keys_filtered(&events, Some(&allowed_set)),
        crate::stores::bolt12_store::prime_recipient_bolt12_offers(&bolt12_recipients),
        OnchainZapVerifier::verify_events_batch(&events),
    );
    let current_user_pk: Option<nostr::key::PublicKey> = SIGNER_INFO
        .peek()
        .as_ref()
        .and_then(|info| nostr::key::PublicKey::from_hex(&info.public_key).ok());
    let mut counts_map: HashMap<String, InteractionCounts> = HashMap::new();
    counts_map.insert(event_key.clone(), InteractionCounts::default());
    let mut accumulators = ZapAndTipAccumulators::default();

    route_zap_and_tip_events(
        event_id,
        &events,
        allowed,
        current_user_pk,
        &mut counts_map,
        &mut accumulators,
    );

    accumulators
        .scruple_tips
        .finalize_into(&mut counts_map, current_user_pk);
    accumulators
        .bch_tips
        .finalize_into(&mut counts_map, current_user_pk);
    accumulators
        .bolt12_zaps
        .finalize_into(&mut counts_map, current_user_pk);
    accumulators.onchain_zaps.finalize_into(
        &mut counts_map,
        current_user_pk,
        &verified_onchain_zaps,
    );

    Ok(counts_map.remove(&event_key).unwrap_or_default())
}

/// Resolve allowed NIP-57 zap recipients (`{ author } ∪ zap splits`) for each
/// anchor event in `ids` via one database query plus `event_cache::get_note`
/// fallback. The first element of each `Vec` is always the anchor's author.
pub(super) async fn resolve_anchor_recipients(
    client: &std::sync::Arc<Client>,
    ids: &[EventId],
) -> HashMap<String, Vec<nostr::key::PublicKey>> {
    let mut map: HashMap<String, Vec<nostr::key::PublicKey>> = HashMap::new();
    if ids.is_empty() {
        return map;
    }
    let filter = Filter::new().ids(ids.to_vec());
    match client.database().query(filter).await {
        Ok(events) => {
            for event in events {
                map.insert(event.id.to_hex(), allowed_zap_recipients(&event));
            }
        }
        Err(e) => {
            log::warn!("Count backfill: anchor recipient lookup failed: {}", e);
        }
    }
    for id in ids {
        let hex = id.to_hex();
        if !map.contains_key(&hex)
            && let Some(note) = crate::stores::event_cache::get_note(id)
        {
            map.insert(hex, allowed_zap_recipients(&note.event));
        }
    }
    log::debug!(
        "Count backfill: resolved {} anchor recipient sets for {} anchors",
        map.len(),
        ids.len()
    );
    map
}

#[cfg(test)]
mod unit_tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent, Tag};
    use nostr::key::Keys;

    #[test]
    fn zap_receipt_fetch_includes_scruple_bch_and_routes_legacy_bch_tips() {
        assert!(ZAP_RECEIPT_FETCH_KINDS.contains(&Kind::ZapReceipt));
        assert!(ZAP_RECEIPT_FETCH_KINDS.contains(&Kind::Custom(
            nostrblue_protocol::nips::nip_b1::KIND_BOLT12_ZAP
        )));
        assert!(ZAP_RECEIPT_FETCH_KINDS.contains(&Kind::Custom(
            nostrblue_protocol::nips::nip_bc::KIND_ONCHAIN_ZAP
        )));
        assert!(ZAP_RECEIPT_FETCH_KINDS.contains(&Kind::Custom(
            nostrblue_protocol::scruple_tips::KIND_SCRUPLE_TIP
        )));
        assert!(ZAP_RECEIPT_FETCH_KINDS.contains(&Kind::Custom(
            nostrblue_protocol::bch_tips::KIND_BCH_TIP
        )));

        let author = Keys::generate();
        let tipper = Keys::generate();
        let note = EventBuilder::new(Kind::TextNote, "tip target")
            .finalize(&author)
            .unwrap();
        let note_hex = note.id.to_hex();
        let author_hex = author.public_key().to_hex();
        let txid_legacy = "a".repeat(64);
        let txid_canon = "b".repeat(64);

        let legacy_bch_ev = EventBuilder::new(
            Kind::ZapReceipt,
            serde_json::json!({ "txid": txid_legacy, "amount_sats": 5_000 }).to_string(),
        )
        .tags(vec![
            Tag::custom("p", vec![author_hex.clone()]),
            Tag::custom("e", vec![note_hex.clone()]),
            Tag::custom("t", vec!["bch-tip".to_string()]),
        ])
        .finalize(&tipper)
        .unwrap();

        let canon_bch_ev = EventBuilder::new(
            Kind::Custom(nostrblue_protocol::bch_tips::KIND_BCH_TIP),
            "bch tip",
        )
        .tags(vec![
            Tag::custom("p", vec![author_hex.clone()]),
            Tag::custom("e", vec![note_hex.clone()]),
            Tag::custom("txid", vec![txid_canon.clone()]),
            Tag::custom("amount", vec!["7000".to_string()]),
        ])
        .finalize(&tipper)
        .unwrap();

        let mut counts_map: HashMap<String, InteractionCounts> = HashMap::new();
        let mut accumulators = ZapAndTipAccumulators::default();

        route_zap_and_tip_events(
            &note.id,
            &[legacy_bch_ev, canon_bch_ev],
            &[author.public_key()],
            Some(tipper.public_key()),
            &mut counts_map,
            &mut accumulators,
        );

        accumulators.bch_tips.finalize_with_verifiers(
            &mut counts_map,
            Some(tipper.public_key()),
            |pk| {
                if pk == author_hex {
                    vec!["bitcoincash:qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqfnhks603".to_string()]
                } else {
                    vec![]
                }
            },
            |txid, pk, target| {
                if pk == author_hex && target == Some(note_hex.as_str()) {
                    if txid == txid_legacy {
                        Some((0, 5_000, false))
                    } else if txid == txid_canon {
                        Some((0, 7_000, false))
                    } else {
                        None
                    }
                } else {
                    None
                }
            },
        );

        let c = counts_map.get(&note_hex).expect("bch tips counted");
        assert_eq!(c.zaps, 0, "legacy BCH tips must never contaminate Lightning zaps");
        assert_eq!(c.bch_tips, 2);
        assert_eq!(c.bch_tip_sats, 12_000);
        assert_eq!(c.user_bch_tipped, Some(true));
    }
}

