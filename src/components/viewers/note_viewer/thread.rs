#![allow(unused_imports)]
use dioxus::prelude::*;
use nostr_sdk::prelude::*;
use nostr::event::Event as NostrEvent;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

use crate::components::{ClientInitializing, EditProposalCard, NoteCard, ThreadedComment, VoiceMessageCard};
use crate::hooks::{use_mute_block_cache, use_relay_subscription};
use crate::routes::Route;
use crate::services::aggregation::{
    fetch_interaction_counts_batch_partitioned, fetch_local_db_counts,
    invalidate_interaction_counts_batch, merge_counts_batch_into, stream_interaction_counts_since,
    InteractionCounts, InteractionStreamHandle, StreamDeltaRecorder,
};
use crate::stores::back_navigation;
use crate::stores::nostr_client;
use crate::stores::nostr_client::fetching::fetch_event_targeted;
use crate::utils::nips::nip19::parse_event_id;
use crate::stores::relay;
use crate::stores::relay::coverage::RelayPurpose;
use crate::utils::{
    build_thread_tree, event::is_voice_message, filter_replies_to_descendants,
    resolve_thread_root_id, ThreadNode,
};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::hooks::use_stale_guard::StaleGuard;

use super::loader::*;
use super::replies::*;

pub(super) const MAX_EPHEMERAL_RELAYS: usize = 5;

/// Cap on how many thread authors' inbox relays the interaction sweep
/// resolves — each cache miss costs a kind 10002 lookup (memory → DB →
/// indexers), so the author list is bounded to keep the sweep's worst-case
/// latency bounded.
pub(super) const THREAD_COUNT_AUTHOR_CAP: usize = 10;

/// Concurrent resolution width + overall deadline for the sweep authors'
/// kind-10002 lists (R3 review): resolving serially awaited each author's
/// tier-3 indexer fetch (5s each) back-to-back — ~8 uncached authors ≈ 40s
/// before the sweep even connected, blocking the counts paint. An
/// inbox-relay lookup that is a pure cache read never blocks thread-open
/// on network resolution.
const SWEEP_RESOLVE_CONCURRENCY: usize = 4;
const SWEEP_RESOLVE_DEADLINE: Duration = Duration::from_secs(8);

/// R3 review: back-and-forth thread↔feed navigation re-ran the full
/// author-inbox sweep (≤5 ephemeral connects + two limit-500 REQs) and
/// unconditionally popped the L2 counts cache on EVERY mount. Sweep
/// results are persisted to the shared SDK database (the relay layer
/// saves every fetched event before emitting it), so a re-open within
/// the TTL only needs `fetch_local_db_counts` + the live stream + the
/// cache-served batch.
static RECENT_THREAD_SWEEPS: std::sync::OnceLock<
    std::sync::Mutex<HashMap<EventId, universal_time::Instant>>,
> = std::sync::OnceLock::new();
const THREAD_SWEEP_TTL_SECS: u64 = 90;
const THREAD_SWEEP_MAP_CAP: usize = 64;

/// Returns `true` when this thread root was swept within the TTL and the
/// sweep (plus its L2 pop) should be skipped. Marks the root as swept
/// when returning `false`, committing the caller to sweeping now.
pub(super) fn thread_sweep_cooldown_active(root: EventId) -> bool {
    let map = RECENT_THREAD_SWEEPS.get_or_init(Default::default);
    let mut guard = map.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let now = universal_time::Instant::now();
    if guard.len() >= THREAD_SWEEP_MAP_CAP {
        guard.retain(|_, swept_at| now.duration_since(*swept_at).as_secs() < THREAD_SWEEP_TTL_SECS);
    }
    match guard.get(&root) {
        Some(swept_at) if now.duration_since(*swept_at).as_secs() < THREAD_SWEEP_TTL_SECS => true,
        _ => {
            guard.insert(root, now);
            false
        }
    }
}

/// Resolve the authors' read relays concurrently under one overall
/// deadline, preserving partial results when the deadline hits.
pub(super) async fn resolve_author_read_relays_concurrently(authors: &[PublicKey]) -> Vec<String> {
    use futures::StreamExt as _;

    // `buffer_unordered` keeps at most SWEEP_RESOLVE_CONCURRENCY resolves
    // in flight; `.next()` yields each author's result as it completes so
    // the deadline below keeps whatever resolved before it fired.
    let mut pending = futures::stream::iter(authors.iter().map(|author| {
        let hex = author.to_hex();
        async move { relay::coverage::resolve_user_relays(&hex, RelayPurpose::Read).await }
    }))
    .buffer_unordered(SWEEP_RESOLVE_CONCURRENCY);
    let deadline = universal_time::Instant::now() + SWEEP_RESOLVE_DEADLINE;
    let mut urls: Vec<String> = Vec::new();
    let mut authors_left = authors.len();
    while authors_left > 0 {
        let time_left = deadline.duration_since(universal_time::Instant::now());
        if time_left.is_zero() {
            log::warn!(
                "Thread sweep: relay resolution deadline hit with {} authors unresolved; \
                 proceeding with warm coverage + the connected pool",
                authors_left
            );
            break;
        }
        let timer = crate::platform::timer::sleep_ms(
            u32::try_from(time_left.as_millis()).unwrap_or(u32::MAX),
        );
        futures::pin_mut!(timer);
        match futures::future::select(pending.next(), timer).await {
            futures::future::Either::Left((Some(relays), _)) => {
                authors_left -= 1;
                for url in relays {
                    if !urls.contains(&url) {
                        urls.push(url);
                    }
                }
            }
            futures::future::Either::Left((None, _)) => break,
            futures::future::Either::Right((_, _)) => {
                log::warn!(
                    "Thread sweep: relay resolution deadline hit with {} authors unresolved; \
                     proceeding with warm coverage + the connected pool",
                    authors_left
                );
                break;
            }
        }
    }
    urls
}

/// Authors whose inbox relays the thread interaction sweep should ask, in
/// priority order: parent-chain authors first (`parent_events` is sorted
/// ascending by `created_at`, so the thread root leads — its relays hold
/// the thread's reactions), then the clicked note's author (first when the
/// clicked note IS the root), then reply authors. Deduped and capped.
pub(super) fn collect_thread_count_authors(
    clicked: Option<&NostrEvent>,
    parents: &[NostrEvent],
    replies: &[NostrEvent],
    cap: usize,
) -> Vec<PublicKey> {
    let mut seen = HashSet::new();
    let mut authors = Vec::new();
    for event in parents.iter().chain(clicked).chain(replies) {
        if seen.insert(event.pubkey) {
            authors.push(event.pubkey);
        }
    }
    authors.truncate(cap);
    authors
}

/// Sweep the relays where a thread's interactions actually land: each
/// thread author's NIP-65 read/inbox relays (NIP-25/57 outbox — reactors
/// and zappers publish to the reacted-to author's read relays), plus
/// coverage-ranked seen-on relays for the same authors (the engagement
/// relay set: author inbox + seen-on).
///
/// The count backfill's pool leg (3c-8) only reaches ≤3 relays already in
/// the connected READ|WRITE pool and structurally cannot see these
/// targets: relays connected for the reply fetches are GOSSIP-only
/// ephemeral members — invisible to `client.relays()` snapshots — and torn
/// down before the count fetch runs. Fetched events are saved into the
/// shared SDK database on receipt, where the count legs pick them up (the
/// caller pops the L2 counts cache so the batch re-reads it).
///
/// `backfill_until` bounds the sweep REQs strictly below the caller's
/// live-stream partition (R3 review): the stream's +1 increments and this
/// set-recount must observe disjoint event sets or an interaction landing
/// on both would be counted twice.
pub(super) async fn fetch_thread_interactions_from_author_inbox(
    thread_event_ids: &[EventId],
    authors: &[PublicKey],
    backfill_until: Timestamp,
) {
    const SWEEP_FETCH_LIMIT: usize = 500;
    if thread_event_ids.is_empty() || authors.is_empty() {
        return;
    }
    let Some(client) = nostr_client::get_client() else {
        return;
    };

    let mut urls: Vec<String> = resolve_author_read_relays_concurrently(authors).await;
    // Fill remaining slots with coverage-ranked seen-on/NIP-65 relays for
    // the same authors (no extra network lookups — reads the live map).
    for url in relay::coverage::top_relays_by_author_coverage(
        authors,
        MAX_EPHEMERAL_RELAYS.saturating_mul(2),
    ) {
        if !urls.contains(&url) {
            urls.push(url);
        }
    }
    // Indexers are DISCOVERY-only profile directories — an ephemeral
    // connection there cannot serve interaction events.
    urls.retain(|url| {
        !relay::nip65::DEFAULT_INDEXER_RELAYS
            .iter()
            .any(|indexer| indexer.trim_end_matches('/') == url.trim_end_matches('/'))
    });
    urls.truncate(MAX_EPHEMERAL_RELAYS);

    let ephemeral = relay::coverage::connect_ephemeral_relays(&client, &urls).await;

    // Already-connected READ pool relays are free targets (no ephemeral
    // connect, one bounded REQ each) — the engagement set is author
    // inbox ∪ seen-on ∪ the user's own relays, and reshares/reactions by
    // third parties propagate on the user's pool (that's how the feed
    // received the note). The batch's 3c-8 pool leg only reaches ≤3
    // coverage-ranked members, so fold the pool in here.
    let pool_urls: Vec<String> = {
        use nostr_sdk::relay::RelayStatus as PoolRelayStatus;
        client
            .relays()
            .await
            .iter()
            .filter(|(_, r)| r.status() == PoolRelayStatus::Connected && r.capabilities().can_read())
            .map(|(url, _)| url.to_string())
            .collect()
    };
    let mut targets = ephemeral.connected.clone();
    for url in pool_urls {
        if !targets.contains(&url) {
            targets.push(url);
        }
    }

    if !targets.is_empty() {
        let interaction_filter = Filter::new()
            .kinds(vec![
                Kind::Reaction,
                Kind::Repost,
                Kind::GenericRepost,
                Kind::ZapReceipt,
                Kind::Custom(crate::stores::nostr_client::edits::KIND_NOTE_EDIT),
            ])
            .events(thread_event_ids.to_vec())
            .until(backfill_until)
            .limit(SWEEP_FETCH_LIMIT);
        // NIP-18 quote arm: `q`-tag quotes are reshares the `#e` filter can
        // never see (the engagement filter set carries the same second
        // filter).
        let quote_filter = Filter::new()
            .kinds(vec![Kind::TextNote, Kind::Comment])
            .custom_tags(
                SingleLetterTag::from_char('q').expect("valid single-letter tag"),
                thread_event_ids.iter().map(|id| id.to_hex()),
            )
            .until(backfill_until)
            .limit(SWEEP_FETCH_LIMIT);

        let mut fetched = 0usize;
        for filter in [interaction_filter, quote_filter] {
            match relay::connection::fetch_events_from_relays(
                &client,
                filter,
                targets.clone(),
                Duration::from_secs(5),
            )
            .await
            {
                Ok(events) => fetched += events.len(),
                Err(e) => log::warn!("Thread interaction sweep failed: {}", e),
            }
        }
        log::info!(
            "Thread interaction sweep: {} events from {} relays ({} ephemeral author-inbox)",
            fetched,
            targets.len(),
            ephemeral.connected.len()
        );
    }
    relay::coverage::cleanup_ephemeral_relays(&client, &ephemeral.newly_added).await;
}

