use nostrblue_protocol::CompactSortExt;
use super::super::*;
use super::attribution::{
    apply_count_for_reference, attribute_referenced_events, BchTipAccumulator,
    Bolt12ZapAccumulator, OnchainZapAccumulator, ScrupleTipAccumulator,
};
use super::onchain_zap_verify::OnchainZapVerifier;
use super::fetch::{
    fetch_paginated_interaction_events, fetch_paginated_quote_events, resolve_anchor_recipients,
};
use super::zap_verify::prime_zap_recipient_keys_filtered;
use super::{
    interaction_backfill_limits, interaction_pagination_limits, ALL_COUNT_KINDS,
    FIRST_LOAD_COUNT_KINDS, INTERACTION_EVENT_BATCH_SIZE, NON_ZAP_COUNT_KINDS,
};
use crate::stores::nostr_client::get_client;
use crate::stores::signer::SIGNER_INFO;
use dioxus::prelude::ReadableExt;
use std::time::Duration;
use nostr::prelude::{Event, EventId, Kind, Timestamp};
use std::collections::{HashMap, HashSet};

/// Batch fetch interaction counts for multiple events
///
/// # Arguments
/// * `event_ids` - Vector of event IDs to fetch interactions for
/// * `timeout` - Query timeout duration
///
/// # Returns
/// HashMap mapping event_id (hex) to its interaction counts
///
/// # Example
/// ```
/// let event_ids = feed_events.iter().map(|e| e.id).collect();
/// let counts = fetch_interaction_counts_batch(event_ids, Duration::from_secs(5)).await?;
///
/// // Pass to NoteCard
/// NoteCard { event, counts: counts.get(&event.id.to_hex()) }
/// ```
/// Result of a counts batch fetch, partitioned by observation source
/// (R3 review): the note viewer needs to know which rows are relay-truth
/// (uncached, untruncated) — those may correct painted counts DOWNWARD
/// (NIP-25 deletions / un-likes are honored by relays but never pruned
/// from the local DB) — and which were served from the possibly-lagging
/// L2 cache, where max-merging stays correct.
#[derive(Debug, Default)]
pub struct InteractionCountsBatch {
    /// Per-anchor counts (cache-served ∪ freshly observed).
    pub counts: HashMap<String, InteractionCounts>,
    /// Ids whose rows came from the L2 cache (not re-observed).
    pub cached_ids: HashSet<String>,
    /// True when no per-chunk budget and no union cap truncated the
    /// relay observation: the fresh rows describe relay reality in full.
    pub complete: bool,
}

/// Relay-side counts backfill entry point for the UI accuracy surfaces
/// (note viewer, polls, workouts, explore, DVM, AI tools).
///
/// R3 review — two fixes over the shared path:
/// - **Union budget scales with chunks**: the batch-level cap previously
///   truncated the deduped union to the per-chunk budget (300) no matter
///   how many 100-id chunks the caller spanned, so threads with >100 ids
///   systematically dropped interactions on older replies/parents
///   (newest-wins truncation) and pinned the under-count into the L2
///   cache for the 5-min TTL. Each chunk keeps its own contiguous-burst
///   budget; the union budget is `per_chunk × n_chunks`, clamped by
///   [`INTERACTION_UNION_ABS_MAX`] to preserve the boot burst-bound
///   invariant (the ingest loop yields every 50 events).
/// - **`until_ceiling`**: optional exclusive upper bound for the count
///   fetch (the note viewer partitions time with its live interaction
///   stream — the stream owns events ≥ T, the backfills are bounded
///   strictly below T — so an interaction cannot be counted by both the
///   stream's +1 increments and this set-recount).
pub async fn fetch_interaction_counts_batch_partitioned(
    event_ids: Vec<EventId>,
    timeout: Duration,
    until_ceiling: Option<Timestamp>,
) -> Result<InteractionCountsBatch, String> {
    let (page_limit, max_pages, per_chunk_total) = interaction_backfill_limits();
    let n_chunks = event_ids.len().div_ceil(INTERACTION_EVENT_BATCH_SIZE).max(1);
    let union_total = (per_chunk_total * n_chunks).min(INTERACTION_UNION_ABS_MAX);
    fetch_interaction_counts_batch_with_limits(
        event_ids,
        timeout,
        &ALL_COUNT_KINDS,
        page_limit,
        max_pages,
        per_chunk_total,
        union_total,
        until_ceiling,
    )
    .await
}

/// Absolute ceiling for the scaled union budget (see
/// [`fetch_interaction_counts_batch_partitioned`]): bounds the worst-case
/// parse+verify+save burst on the single wasm thread even for very large
/// accuracy-surface id sets.
pub(super) const INTERACTION_UNION_ABS_MAX: usize = 1_200;

pub async fn fetch_interaction_counts_batch(
    event_ids: Vec<EventId>,
    timeout: Duration,
) -> Result<HashMap<String, InteractionCounts>, String> {
    let batch = fetch_interaction_counts_batch_partitioned(event_ids, timeout, None).await?;
    Ok(batch.counts)
}

/// Fetch replies, reactions, reposts, and edits for `event_ids` while
/// excluding kind-9735 zap receipts (used for zap polls whose verified zap
/// totals are fetched via [`fetch_zap_poll_votes_batch`]).
pub async fn fetch_interaction_counts_batch_without_zaps(
    event_ids: Vec<EventId>,
    timeout: Duration,
) -> Result<HashMap<String, InteractionCounts>, String> {
    let (page_limit, max_pages, per_chunk_total) = interaction_backfill_limits();
    let n_chunks = event_ids.len().div_ceil(INTERACTION_EVENT_BATCH_SIZE).max(1);
    let union_total = (per_chunk_total * n_chunks).min(INTERACTION_UNION_ABS_MAX);
    let batch = fetch_interaction_counts_batch_with_limits(
        event_ids,
        timeout,
        &NON_ZAP_COUNT_KINDS,
        page_limit,
        max_pages,
        per_chunk_total,
        union_total,
        None,
    )
    .await?;
    Ok(batch.counts)
}

/// Flush the idle-deferred pagination count queue (3c-2/3c-3).
///
/// Same pipeline as [`fetch_interaction_counts_batch`] but with the
/// tighter pagination burst bounds ([`interaction_pagination_limits`]):
/// this runs while the user is reading the feed, where a 300-event
/// parse+verify+save burst was measured as a 2-4s main-thread stall
/// mid-scroll. The idle-deferred queue (see `engagement.rs`) coalesces
/// consecutive pages into one flush, so `event_ids` may span several
/// pagination pages; counts the cap truncates converge via the live
/// interaction stream.
pub async fn flush_paginated_interaction_counts(
    event_ids: Vec<EventId>,
    timeout: Duration,
) -> Result<HashMap<String, InteractionCounts>, String> {
    let (page_limit, max_pages, max_total) = interaction_pagination_limits();
    log::info!(
        "Flushing coalesced pagination counts for {} events (page {}, pages {}, total {})",
        event_ids.len(),
        page_limit,
        max_pages,
        max_total
    );
    let batch = fetch_interaction_counts_batch_with_limits(
        event_ids,
        timeout,
        &ALL_COUNT_KINDS,
        page_limit,
        max_pages,
        max_total,
        max_total, // background path: union budget NOT scaled by chunks
        None,
    )
    .await?;
    Ok(batch.counts)
}

/// Micro-path count backfill for the global interaction processor
/// (`use_global_interaction`): newly-mounted ids under the
/// `LARGE_INTERACTION_BATCH_SKIP` threshold, fetched with the tighter
/// pagination burst bounds instead of the shared 200x2x300 caps.
///
/// During boot, cards mount continuously and the processor drains small
/// batches on every 300ms tick — each shared-limits fetch could pull a
/// 300-event parse+verify burst while competing with flush rounds for the
/// `COUNT_FETCH_GATE` permits (observed: a 10-event batch firing beside the
/// first flush rounds). ≤30 anchors rarely need more than the 100-event
/// cap; whatever truncates converges via the live interaction stream.
pub async fn fetch_interaction_counts_batch_micro(
    event_ids: Vec<EventId>,
    timeout: Duration,
) -> Result<HashMap<String, InteractionCounts>, String> {
    let (page_limit, max_pages, max_total) = interaction_pagination_limits();
    let batch = fetch_interaction_counts_batch_with_limits(
        event_ids,
        timeout,
        &ALL_COUNT_KINDS,
        page_limit,
        max_pages,
        max_total,
        max_total, // background path: union budget NOT scaled by chunks
        None,
    )
    .await?;
    Ok(batch.counts)
}

/// First-load interaction backfill with a burst bound (phase 2 stall
/// mitigation): pagination is capped so a hot feed can't pull hundreds of
/// parse+verify-heavy events onto the main thread during boot. Counts for
/// whatever the cap truncates converge via the live stream and later loads.
pub async fn fetch_interaction_counts_batch_first_load(
    event_ids: Vec<EventId>,
    timeout: Duration,
) -> Result<HashMap<String, InteractionCounts>, String> {
    // Option B escalation (see const docs): local DB counts + live stream
    // only. Returns empty so the caller keeps the already-painted local
    // counts instead of overwriting them.
    if !COUNTS_FIRST_LOAD_BACKFILL {
        return Ok(HashMap::new());
    }
    let (page_limit, max_pages, max_total) = interaction_backfill_limits();
    let batch = fetch_interaction_counts_batch_with_limits(
        event_ids,
        timeout,
        &FIRST_LOAD_COUNT_KINDS,
        page_limit,
        max_pages,
        max_total,
        max_total,
        None,
    )
    .await?;
    Ok(batch.counts)
}

#[allow(clippy::too_many_arguments)] // bounds + partition inputs read best inline here
pub(super) async fn fetch_interaction_counts_batch_with_limits(
    event_ids: Vec<EventId>,
    timeout: Duration,
    kinds: &[Kind],
    page_limit: usize,
    max_pages: usize,
    max_total: usize,
    union_total: usize,
    until_ceiling: Option<Timestamp>,
) -> Result<InteractionCountsBatch, String> {
    if event_ids.is_empty() {
        return Ok(InteractionCountsBatch::default());
    }
    let session_gen = crate::stores::auth_store::session_generation();
    let (cached_counts, cache_hits, uncached_ids) = {
        let mut cache = get_counts_cache().lock().unwrap_or_else(|poisoned| {
            log::warn!("Counts cache mutex was poisoned, recovering");
            poisoned.into_inner()
        });
        let cached_counts = cache.get_batch(&event_ids);
        let cache_hits = cached_counts.len();
        let uncached_ids: Vec<EventId> = event_ids
            .iter()
            .filter(|id| !cached_counts.contains_key(&id.to_hex()))
            .cloned()
            .collect();
        (cached_counts, cache_hits, uncached_ids)
    };
    let cached_ids: HashSet<String> = cached_counts.keys().cloned().collect();
    log::info!(
        "Batch fetching interaction counts for {} events ({} cache hits, {} cache misses)",
        event_ids.len(),
        cache_hits,
        uncached_ids.len()
    );
    if uncached_ids.is_empty() {
        log::info!("All counts served from cache!");
        return Ok(InteractionCountsBatch {
            counts: cached_counts,
            cached_ids,
            complete: false, // nothing re-observed; callers max-merge
        });
    }
    let client = get_client().ok_or("Client not initialized")?;
    // Phase 1 attribution: this bulk backfill is a main-thread stall
    // suspect (every fetched event parses + verifies on the UI thread).
    let _span = crate::platform::perf::begin("count_fetch");
    // 3c-8: resolve anchor authors + NIP-57 zap split recipients once so every
    // chunk targets author-covering relays AND zap verification binds strictly
    // to each anchor's legitimate recipients.
    let anchor_recipients = resolve_anchor_recipients(&client, &uncached_ids).await;
    let anchor_authors: Vec<nostr::key::PublicKey> = {
        let mut seen = HashSet::new();
        anchor_recipients
            .values()
            .filter_map(|pks| pks.first().copied())
            .filter(|pk| seen.insert(*pk))
            .collect()
    };
    let mut event_map: HashMap<EventId, Event> = HashMap::new();
    // A chunk hitting its own budget, truncating at max_pages/max_total, or
    // falling back to local DB after a relay failure means the union is not a
    // complete relay observation (`E9`).
    let mut any_chunk_hit_cap = false;
    let mut any_relay_failed = false;
    let batch_futures: Vec<_> = uncached_ids
        .chunks(INTERACTION_EVENT_BATCH_SIZE)
        .map(|batch| {
            fetch_paginated_interaction_events(
                &client,
                batch,
                kinds,
                timeout,
                page_limit,
                max_pages,
                max_total,
                &anchor_authors,
                until_ceiling,
            )
        })
        .collect();
    let batch_results = futures::future::join_all(batch_futures).await;
    for batch_res in batch_results {
        let batch_res = batch_res?;
        if batch_res.truncated || batch_res.events.len() >= max_total {
            any_chunk_hit_cap = true;
        }
        any_relay_failed |= batch_res.relay_failed;
        for event in batch_res.events {
            event_map.insert(event.id, event);
        }
    }
    // NIP-18 `#q` quote pass: quotes are reshares — the
    // e-tag dimensions above can never see them. Same chunking + bounds;
    // serialized behind the e-tag pages by the COUNT_FETCH_GATE.
    let quote_futures: Vec<_> = uncached_ids
        .chunks(INTERACTION_EVENT_BATCH_SIZE)
        .map(|batch| {
            fetch_paginated_quote_events(
                &client,
                batch,
                timeout,
                page_limit,
                max_pages,
                max_total,
                &anchor_authors,
                until_ceiling,
            )
        })
        .collect();
    let quote_results = futures::future::join_all(quote_futures).await;
    for batch_res in quote_results {
        let batch_res = batch_res?;
        if batch_res.truncated || batch_res.events.len() >= max_total {
            any_chunk_hit_cap = true;
        }
        any_relay_failed |= batch_res.relay_failed;
        for event in batch_res.events {
            event_map.insert(event.id, event);
        }
    }
    let mut events: Vec<Event> = event_map.into_values().collect();
    events.sort_compact_by_key(|right| std::cmp::Reverse(right.created_at));
    // Batch-level cap (R2 review): the per-chunk budget above applies PER
    // `fetch_paginated_interaction_events` call, but uncached ids are
    // chunked (INTERACTION_EVENT_BATCH_SIZE) and the chunks joined — N
    // chunks could ingest N × max_total events. Enforce the UNION budget
    // on the deduped result before ingest, newest-wins (same truncation
    // rule the per-call loop uses). The union budget equals the per-chunk
    // budget for the background paths (flush ≤ 50 / micro < 30 anchors =
    // one chunk) and scales with the chunk count for the accuracy
    // surfaces (see `fetch_interaction_counts_batch_partitioned`), whose
    // id sets (note viewer threads) routinely span several chunks.
    let mut union_truncated = false;
    if events.len() > union_total {
        log::info!(
            "Interaction backfill batch capped: {} events across {} chunks truncated to the union budget of {} (newest-wins)",
            events.len(),
            uncached_ids.len().div_ceil(INTERACTION_EVENT_BATCH_SIZE),
            union_total
        );
        events.truncate(union_total);
        union_truncated = true;
    }
    // E9: Also require every uncached anchor to have locally resolved recipient
    // bindings (otherwise zap/scruple totals were dropped as unbound) and zero
    // relay fetch fallbacks before pinning counts into L2 for 5 minutes.
    let all_anchors_bound = uncached_ids
        .iter()
        .all(|id| anchor_recipients.contains_key(&id.to_hex()));
    let complete = !union_truncated && !any_chunk_hit_cap && !any_relay_failed && all_anchors_bound;
    // Phase 1 evidence: per-kind mix of the backfill batch — quantifies what
    // the kinds-trim lever actually removes (TextNote/Comment carry the
    // heavy bodies; reactions/zaps are tiny).
    if !events.is_empty() {
        let mut kind_mix = std::collections::BTreeMap::new();
        for event in &events {
            *kind_mix.entry(event.kind.as_u16()).or_insert(0usize) += 1;
        }
        log::info!("Interaction backfill kind mix: {:?}", kind_mix);
    }
    log::info!(
        "Processing {} total interaction events (DB + relay, deduplicated)",
        events.len()
    );
    // Zap receipts can only be verified once their recipients' LNURL
    // provider keys are known: prime ONLY legitimate anchor recipients
    // (avoiding attacker-triggered LNURL probe amplification).
    let allowed_recipients_union: HashSet<nostr::key::PublicKey> = anchor_recipients
        .values()
        .flat_map(|pks| pks.iter().copied())
        .collect();
    prime_zap_recipient_keys_filtered(&events, Some(&allowed_recipients_union)).await;
    let verified_onchain_zaps = OnchainZapVerifier::verify_events_batch(&events).await;
    let edit_events: Vec<Event> = events
        .iter()
        .filter(|e| e.kind.as_u16() == 1010)
        .cloned()
        .collect();
    let mut freshly_fetched: HashMap<String, InteractionCounts> = HashMap::new();
    let requested_ids: HashSet<String> = uncached_ids.iter().map(|id| id.to_hex()).collect();
    for event_id in &uncached_ids {
        freshly_fetched.insert(event_id.to_hex(), InteractionCounts::default());
    }
    let current_user_pk: Option<nostr::key::PublicKey> = SIGNER_INFO
        .read()
        .as_ref()
        .and_then(|info| nostr::key::PublicKey::from_hex(&info.public_key).ok());
    let mut reactions_seen: std::collections::HashSet<(String, nostr::key::PublicKey)> =
        std::collections::HashSet::new();
    let mut scruple_tips = ScrupleTipAccumulator::default();
    let mut bch_tips = BchTipAccumulator::default();
    let mut bolt12_zaps = Bolt12ZapAccumulator::default();
    let mut onchain_zaps = OnchainZapAccumulator::default();
    // R5b: yield to the event loop every INGEST_YIELD_EVERY events so a
    // 300-event parse+count burst cannot hold the single wasm thread for
    // its full duration (the browser gets paint/task opportunities
    // between chunks). Secondary to R5a: the SDK-side parse+save of
    // arriving events happens inside the fetch stream and only the
    // semaphore cap can bound that share.
    const INGEST_YIELD_EVERY: usize = 50;
    for (processed, event) in events.into_iter().enumerate() {
        if processed > 0 && processed % INGEST_YIELD_EVERY == 0 {
            crate::platform::timer::sleep_ms(0).await;
        }
        let refs = attribute_referenced_events(&event, &requested_ids);
        if refs.is_empty() {
            continue;
        }
        for referenced in refs {
            let event_key = referenced.id.to_hex();
            let allowed = anchor_recipients
                .get(&event_key)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let counts = freshly_fetched.entry(event_key.clone()).or_default();
            apply_count_for_reference(
                &event,
                referenced.quote,
                counts,
                &mut reactions_seen,
                &mut scruple_tips,
                &mut bch_tips,
                &mut bolt12_zaps,
                &mut onchain_zaps,
                &event_key,
                current_user_pk,
                allowed,
            );
        }
    }
    scruple_tips.finalize_into(&mut freshly_fetched, current_user_pk);
    bch_tips.finalize_into(&mut freshly_fetched, current_user_pk);
    bolt12_zaps.finalize_into(&mut freshly_fetched, current_user_pk);
    onchain_zaps.finalize_into(&mut freshly_fetched, current_user_pk, &verified_onchain_zaps);
    {
        if !edit_events.is_empty() {
            let mut event_map_for_edits: HashMap<String, Event> = HashMap::new();
            for id in &uncached_ids {
                if let Ok(Some(event)) = client.database().event_by_id(id).await {
                    event_map_for_edits.insert(id.to_hex(), event);
                }
            }
            crate::stores::edit_cache::apply_edits_to_event_map(&edit_events, &event_map_for_edits);
        }
    }
    {
        let mut cache = get_counts_cache().lock().unwrap_or_else(|poisoned| {
            log::warn!("Counts cache mutex was poisoned, recovering");
            poisoned.into_inner()
        });
        // R3 review: a truncated observation must not be pinned into the
        // L2 cache — the under-count would be served as-is for the whole
        // 5-min TTL. Skip the insert (rows stay uncached; the next caller
        // re-observes them) when any budget fired.
        if complete {
            cache.insert_batch_for_session(freshly_fetched.clone(), session_gen);
        } else {
            log::info!(
                "Skipping L2 counts-cache pinning for {} rows: the relay observation was truncated",
                freshly_fetched.len()
            );
        }
    }
    let mut final_counts = cached_counts;
    final_counts.extend(freshly_fetched);
    log::info!(
        "Returning {} interaction counts ({} from cache, {} freshly fetched, complete: {})",
        final_counts.len(),
        cache_hits,
        uncached_ids.len(),
        complete
    );
    Ok(InteractionCountsBatch {
        counts: final_counts,
        cached_ids,
        complete,
    })
}

