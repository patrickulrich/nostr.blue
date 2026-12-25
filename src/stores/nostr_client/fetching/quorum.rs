use super::*;
use std::time::Duration;

/// Minimum collection window before an all-empty quorum may break the
/// fetch (see [`fetch_events_quorum`]).
const MIN_COLLECT_SECS: u64 = 2;

/// One-shot fetch with quorum-EOSE early-exit.
///
/// `Client::fetch_events` waits for EVERY read relay to EOSE (or the full
/// timeout) — one dead relay pins the whole fetch. This helper manually
/// subscribes, counts per-relay answers (EOSE or CLOSED, deduped by relay
/// URL: NIP-42 re-authentication can emit a second EOSE per relay), and
/// exits as soon as
/// [`crate::stores::nostr_client::eose::fetch_quorum_threshold`] of the relays
/// the REQ reached have EOSE'd — with two guards against the empty-relay race
/// (relays holding ZERO matching events EOSE instantly and would otherwise
/// beat content-heavy relays to the quorum):
///
/// 1. The early break only fires once the fetch has received at least one
///    event, or [`MIN_COLLECT_SECS`] have elapsed.
/// 2. The threshold is 50% of targets (vs. the 30% realtime-liveness
///    threshold in `eose::realtime_liveness_threshold`), so fast-but-empty
///    relays alone cannot close the fetch.
///
/// Interactive-tier semantics (no min-collect floor); use
/// [`fetch_events_quorum_multi`] directly for floored backfills.
///
/// The subscription is always closed before returning, and also when the
/// future is dropped mid-flight (see [`UnsubscribeOnDrop`]). Events that
/// arrive after the quorum break are still auto-persisted to the SDK database
/// by the pool, so follow-up DB queries see them.
pub async fn fetch_events_quorum(
    client: &Client,
    filter: Filter,
    timeout: Duration,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    fetch_events_quorum_multi(client, vec![filter], timeout, usize::MAX, Duration::ZERO).await
}

/// Closes a pool REQ when the fetch future is dropped before it completes
/// (R9). `fetch_events_quorum_multi` has half a dozen `await` points; if the
/// caller is cancelled at any of them (Dioxus task drop on unmount, resource
/// re-run, `select!` loser), the `client.unsubscribe` on the normal path
/// never runs and the REQ stays open on every relay it reached. The guard
/// disarms on normal completion; otherwise its `Drop` spawns the CLOSE.
///
/// Both quorum-EOSE collectors use this one guard: it used to exist twice,
/// once per collector.
pub(super) struct UnsubscribeOnDrop {
    client: Option<Client>,
    sub_id: SubscriptionId,
}

impl UnsubscribeOnDrop {
    pub(super) fn new(client: &Client, sub_id: SubscriptionId) -> Self {
        Self {
            client: Some(client.clone()),
            sub_id,
        }
    }

    /// The owner closed the REQ itself; do nothing on drop.
    pub(super) fn disarm(&mut self) {
        self.client = None;
    }

    /// Whether a drop would still send the CLOSE.
    #[cfg(test)]
    pub(super) fn armed(&self) -> bool {
        self.client.is_some()
    }
}

impl Drop for UnsubscribeOnDrop {
    fn drop(&mut self) {
        if let Some(client) = self.client.take() {
            let sub_id = self.sub_id.clone();
            log::debug!(
                "fetch_events_quorum: cancelled mid-flight, closing REQ {sub_id:?}"
            );
            crate::platform::spawn::spawn_cleanup_catch_unwind(
                "quorum_unsub_drop",
                async move {
                    let _ = client.unsubscribe(&sub_id).await;
                },
            );
        }
    }
}

/// R9: can the collector still be satisfied by waiting? `false` when the REQ
/// reached no relay (`target == 0`: `fetch_quorum_threshold(0)` is 1 and no
/// relay exists to answer it, so the fetch would park for the whole timeout)
/// and when every reached relay has already answered (`answered >= target`:
/// nothing more can arrive for this REQ).
pub(crate) fn quorum_reachable(target: usize, answered: usize) -> bool {
    target > 0 && answered < target
}

/// Whether a `CLOSED "auth-required:"` from `relay_url` should be deferred once
/// (waiting for the SDK's automatic NIP-42 AUTH + resubscribe) instead of
/// immediately marking the relay as answered. Only auto-approved relays with an
/// active signer defer; unapproved/prompted relays complete immediately so
/// feeds never stall waiting for user banner clicks.
pub(super) fn should_defer_closed_for_auth(
    relay_url: &RelayUrl,
    message: &str,
    deferred_once: &mut std::collections::HashSet<String>,
) -> bool {
    crate::stores::relay::refusal::is_auth_required_refusal(message)
        && crate::stores::relay::refusal::is_auth_available()
        && crate::services::admission_policy::is_auto_approved_for_auth(relay_url)
        && deferred_once.insert(relay_url.to_string())
}

/// R9: a `CLOSED` notice for our subscription completes the sending relay.
/// Merged into the answered set (deduped per relay, like EOSE), so a relay
/// that refuses the REQ — blocked, rate-limited, NIP-42 `auth-required` —
/// counts toward the quorum instead of holding the fetch until the deadline.
/// Returns `true` when this is the relay's first answer.
pub(crate) fn closed_completes_relay(
    relay_url: &RelayUrl,
    answered: &mut std::collections::HashSet<String>,
) -> bool {
    answered.insert(relay_url.to_string())
}

/// R9: may the collector break now that `answered` relays (EOSE ∪ CLOSED)
/// have responded? Once EVERY reached relay has answered (`answered >= target`),
/// nothing more can arrive on this REQ, so the fetch exits immediately without
/// waiting out the min-collect floor or the 2s empty-result guard. Otherwise
/// requires the quorum (`answered >= threshold`), the min-collect floor, and
/// either at least one event or `MIN_COLLECT_SECS` elapsed.
pub(crate) fn quorum_break(
    answered: usize,
    target: usize,
    threshold: usize,
    floor_elapsed: bool,
    has_events: bool,
    elapsed_ms: u64,
) -> bool {
    if target > 0 && answered >= target {
        return true;
    }
    if answered < threshold || !floor_elapsed {
        return false;
    }
    has_events || elapsed_ms >= MIN_COLLECT_SECS * 1_000
}

/// Multi-filter variant used by the facade: subscribes with the whole filter
/// list in one REQ and caps collection at `max_events` (the SDK's builder
/// path *errors* past its default 10,000 — this path stops collecting
/// instead, which is what the `Backfill` profile relies on).
///
/// `min_collect` is a floor on the quorum early-exit: the break may only
/// fire once it has elapsed. Broad fetches over sparse content (marketplace
/// browse: most pool relays hold zero matching events and EOSE instantly
/// while a few content-heavy relays stream for seconds) would otherwise
/// close at the first event + fast-empty quorum — measured at 1-of-843
/// marketplace products in the wild. EOSEs arriving *before* the floor never
/// re-check the break condition on their own, so a dedicated timer branch
/// re-evaluates the quorum when the floor elapses (without it the fetch
/// would always run to the full timeout). `Duration::ZERO` restores the
/// un-floored interactive-tier behavior.
///
/// Termination (R9): a relay is *answered* once it sent EOSE or CLOSED for
/// this REQ; the fetch breaks at the quorum of answered relays (subject to
/// the floor and [`quorum_break`]) and returns `Ok(vec![])` at once when the
/// REQ reached no relay. The REQ is closed on every exit path, including
/// cancellation ([`UnsubscribeOnDrop`]).
/// Clamp filter limits to any learned per-relay cap discovered from prior
/// `CLOSED "limit too high"` refusals.
fn clamp_filters_for_relay(relay_url: &RelayUrl, filters: Vec<Filter>) -> Vec<Filter> {
    let Some(max_lim) = crate::stores::relay::refusal::learned_max_limit(relay_url) else {
        return filters;
    };
    filters
        .into_iter()
        .map(|mut f| {
            if let Some(lim) = f.limit
                && lim > max_lim
            {
                f.limit = Some(max_lim);
            }
            f
        })
        .collect()
}

/// Per-relay terminal outcome observed by [`fetch_events_per_relay_report`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RelayPageOutcome {
    /// Relay completed the page normally with `EOSE`.
    Eose,
    /// Relay closed/refused the REQ with `CLOSED <message>`.
    Closed(String),
    /// Relay did not send `EOSE` or `CLOSED` before the page deadline.
    Timeout,
    /// Relay was disconnected or could not accept the `REQ`.
    Disconnected,
}

/// Events and cursor metadata returned by a single relay during
/// [`fetch_events_per_relay_report`].
#[derive(Clone, Debug)]
pub struct PerRelayPageResult {
    pub relay_url: RelayUrl,
    pub events: Vec<nostr::event::Event>,
    pub oldest_ts: Option<u64>,
    pub outcome: RelayPageOutcome,
}

/// Aggregate per-relay fetch report preserving exact per-relay outcomes and
/// oldest timestamps so backward pagination cursors never stall or falsely hit
/// EOF when relays overlap or one relay is unreachable.
#[derive(Clone, Debug, Default)]
pub struct PerRelayFetchReport {
    pub relays: Vec<PerRelayPageResult>,
}

impl PerRelayFetchReport {
    /// Collect all events across all relays deduplicated by `EventId`.
    pub fn all_events_deduped(&self) -> Vec<nostr::event::Event> {
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for relay in &self.relays {
            for ev in &relay.events {
                if seen.insert(ev.id) {
                    out.push(ev.clone());
                }
            }
        }
        out
    }

    /// True if at least one relay completed cleanly with `EOSE`.
    pub fn any_eose(&self) -> bool {
        self.relays
            .iter()
            .any(|r| matches!(r.outcome, RelayPageOutcome::Eose))
    }
}

/// Fetch events from explicit per-relay `(RelayUrl, Vec<Filter>)` targets while
/// preserving exact per-relay event counts, oldest timestamps, and outcomes.
///
/// Uses **one distinct `SubscriptionId` per relay** fanned out concurrently via
/// `futures::future::join_all` (`ReqTarget::manual` with a single target per
/// subscription). This prevents `notification_dispatcher::RecentEvents` (keyed
/// by `(SubscriptionId, EventId)`) from dropping overlapping events on slower
/// relays while still deduplicating same-relay `Event` + `Message(Event)`
/// deliveries, and inherits `clamp_filters_for_relay`, NIP-42
/// `should_defer_closed_for_auth`, `record_learned_hint_from_message`, and
/// `UnsubscribeOnDrop`.
pub async fn fetch_events_per_relay_report(
    client: &Client,
    targets: Vec<(RelayUrl, Vec<Filter>)>,
    timeout: Duration,
) -> PerRelayFetchReport {
    use crate::stores::notification_dispatcher::{SubFrame, SubFrameStream};

    if targets.is_empty() {
        return PerRelayFetchReport::default();
    }

    let futs = targets.into_iter().map(|(relay_url, filters)| async move {
        if filters.is_empty() {
            return PerRelayPageResult {
                relay_url,
                events: Vec::new(),
                oldest_ts: None,
                outcome: RelayPageOutcome::Eose,
            };
        }
        let clamped = clamp_filters_for_relay(&relay_url, filters);
        let sub_id = SubscriptionId::generate();
        let mut frames = SubFrameStream::open(client, sub_id.clone());
        let sub_output = match client
            .subscribe(vec![(relay_url.clone(), clamped)])
            .with_id(sub_id.clone())
            .await
        {
            Ok(out) => out,
            Err(_) => {
                return PerRelayPageResult {
                    relay_url,
                    events: Vec::new(),
                    oldest_ts: None,
                    outcome: RelayPageOutcome::Disconnected,
                };
            }
        };
        let mut guard = UnsubscribeOnDrop::new(client, sub_id.clone());
        if sub_output.success.is_empty() {
            let _ = client.unsubscribe(&sub_id).await;
            guard.disarm();
            return PerRelayPageResult {
                relay_url,
                events: Vec::new(),
                oldest_ts: None,
                outcome: RelayPageOutcome::Disconnected,
            };
        }

        let mut events: Vec<nostr::event::Event> = Vec::new();
        let mut seen_ids: std::collections::HashSet<EventId> = std::collections::HashSet::new();
        let mut oldest_ts: Option<u64> = None;
        let mut deferred_auth: std::collections::HashSet<String> = std::collections::HashSet::new();

        let deadline = crate::platform::timer::sleep(timeout);
        tokio::pin!(deadline);

        let outcome = loop {
            tokio::select! {
                _ = &mut deadline => {
                    break RelayPageOutcome::Timeout;
                }
                recv = frames.next_frame() => {
                    match recv {
                        Some(SubFrame::Event(event)) => {
                            if seen_ids.insert(event.id) {
                                let ts = event.created_at.as_secs();
                                oldest_ts = Some(oldest_ts.map_or(ts, |m| m.min(ts)));
                                events.push((*event).clone());
                            }
                        }
                        Some(SubFrame::Eose(_)) => {
                            break RelayPageOutcome::Eose;
                        }
                        Some(SubFrame::Closed { relay_url: closed_url, message }) => {
                            crate::stores::relay::refusal::record_learned_hint_from_message(
                                &closed_url,
                                &message,
                            );
                            if !should_defer_closed_for_auth(
                                &closed_url,
                                &message,
                                &mut deferred_auth,
                            ) {
                                break RelayPageOutcome::Closed(message);
                            }
                        }
                        Some(SubFrame::Shutdown) | None => {
                            break RelayPageOutcome::Disconnected;
                        }
                    }
                }
            }
        };

        let _ = client.unsubscribe(&sub_id).await;
        guard.disarm();

        PerRelayPageResult {
            relay_url,
            events,
            oldest_ts,
            outcome,
        }
    });

    let relays = futures::future::join_all(futs).await;
    PerRelayFetchReport { relays }
}

/// Quorum-EOSE collection across explicit per-relay `(RelayUrl, Vec<Filter>)`
/// targets (used by outbox-planned following feeds so a single dead outbox
/// relay out of 25 never stalls the fetch for the full timeout).
pub async fn fetch_events_quorum_targeted(
    client: &Client,
    targets: Vec<(RelayUrl, Vec<Filter>)>,
    timeout: Duration,
    max_events: usize,
    min_collect: Duration,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    use crate::stores::notification_dispatcher::SubFrameStream;

    if targets.is_empty() {
        return Ok(Vec::new());
    }
    let candidate_urls: Vec<RelayUrl> = targets.iter().map(|(u, _)| u.clone()).collect();
    let allowed: std::collections::HashSet<RelayUrl> =
        crate::stores::relay::refusal::filter_available_relays(candidate_urls)
            .into_iter()
            .collect();
    let filtered_targets: Vec<(RelayUrl, Vec<Filter>)> = targets
        .into_iter()
        .filter(|(u, _)| allowed.is_empty() || allowed.contains(u))
        .map(|(u, fs)| {
            let clamped = clamp_filters_for_relay(&u, fs);
            (u, clamped)
        })
        .collect();
    if filtered_targets.is_empty() {
        return Ok(Vec::new());
    }

    let sub_id = SubscriptionId::generate();
    let frames = SubFrameStream::open(client, sub_id.clone());
    let sub_output = client
        .subscribe(filtered_targets)
        .with_id(sub_id.clone())
        .await
        .map_err(|e| format!("subscribe: {e}"))?;
    collect_events_quorum(client, sub_id, frames, sub_output.success.len(), timeout, max_events, min_collect).await
}

pub async fn fetch_events_quorum_multi(
    client: &Client,
    filters: Vec<Filter>,
    timeout: Duration,
    max_events: usize,
    min_collect: Duration,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    use crate::stores::notification_dispatcher::SubFrameStream;

    // Multi-author and multi-`#p` filters bypass `nostr-sdk 0.45.7`'s
    // `GossipRelayResolver` (whose `HashMap::extend` overwrites
    // `BTreeSet<PublicKey>` on relay collisions for BOTH `outbox` and `inbox`
    // hints — `resolver.rs:219-220`) by planning explicit per-relay `Manual`
    // targets (`E7`).
    let p_tag_key = SingleLetterTag::LOWERCASE_P;
    let extract_p_pubkeys = |f: &Filter| -> Vec<PublicKey> {
        f.generic_tags
            .get(&p_tag_key)
            .map(|vals| {
                vals.iter()
                    .filter_map(|v| PublicKey::from_hex(v).ok())
                    .collect()
            })
            .unwrap_or_default()
    };
    let has_multi_author = filters
        .iter()
        .any(|f| f.authors.as_ref().is_some_and(|a| a.len() > 1));
    let has_multi_p = filters.iter().any(|f| extract_p_pubkeys(f).len() > 1);
    if has_multi_author || has_multi_p {
        let mut all_authors: std::collections::BTreeSet<PublicKey> =
            std::collections::BTreeSet::new();
        let mut all_p_targets: std::collections::BTreeSet<PublicKey> =
            std::collections::BTreeSet::new();
        for f in &filters {
            if let Some(ref authors) = f.authors
                && authors.len() > 1
            {
                all_authors.extend(authors.iter().copied());
            }
            let pks = extract_p_pubkeys(f);
            if pks.len() > 1 {
                all_p_targets.extend(pks);
            }
        }
        let author_vec: Vec<PublicKey> = all_authors.into_iter().collect();
        let author_plan = if !author_vec.is_empty() {
            crate::stores::relay::coverage::plan_and_connect_outbox_relays(
                client,
                &author_vec,
                false,
            )
            .await
        } else {
            crate::stores::relay::coverage::FollowOutboxPlan::default()
        };

        // Plan inbox coverage for multi-`#p` targets from NIP-65 read relays
        // (falling back to connected READ relays for uncovered pubkeys).
        let mut p_relay_targets: std::collections::BTreeMap<
            RelayUrl,
            std::collections::BTreeSet<PublicKey>,
        > = std::collections::BTreeMap::new();
        if !all_p_targets.is_empty() {
            let mut inbox_urls_to_connect: Vec<String> = Vec::new();
            let mut seen_connect: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            let blocked: std::collections::HashSet<String> =
                crate::stores::relay::nip65::BLOCKED_RELAYS
                    .peek()
                    .iter()
                    .cloned()
                    .collect();
            {
                for pk in &all_p_targets {
                    let pk_hex = pk.to_hex();
                    let urls =
                        crate::stores::relay::coverage::get_known_inbox_relays_for_pubkey(&pk_hex);
                    for u in urls.into_iter().take(2) {
                        if blocked.contains(&u)
                            || !crate::stores::relay::coverage::is_connectable_relay_url(&u)
                        {
                            continue;
                        }
                        if let Ok(parsed) = RelayUrl::parse(&u) {
                            p_relay_targets.entry(parsed).or_default().insert(*pk);
                            if seen_connect.insert(u.clone()) {
                                inbox_urls_to_connect.push(u);
                            }
                        }
                    }
                }
            }
            // Keep ephemeral guard alive for the duration of the targeted fetch below.
            let _inbox_ephemeral = if !inbox_urls_to_connect.is_empty() {
                Some(
                    crate::stores::relay::coverage::connect_ephemeral_relays_guarded(
                        client,
                        &inbox_urls_to_connect,
                    )
                    .await,
                )
            } else {
                None
            };
            let pool_all = client.relays().all().await;
            p_relay_targets.retain(|url, _| {
                pool_all
                    .get(url)
                    .is_some_and(|r| r.status().is_connected())
            });

            let read_relays_map = client
                .relays()
                .with_capabilities(nostr_sdk::relay::RelayCapabilities::READ)
                .await;
            let connected_read: Vec<RelayUrl> = read_relays_map
                .iter()
                .filter(|(_, r)| r.status().is_connected())
                .map(|(u, _)| u.clone())
                .collect();
            let fallback_read: Vec<RelayUrl> = if !connected_read.is_empty() {
                connected_read
            } else {
                read_relays_map.into_keys().collect()
            };

            let mut by_relay: std::collections::BTreeMap<RelayUrl, Vec<Filter>> =
                std::collections::BTreeMap::new();
            for f in filters {
                if let Some(ref authors) = f.authors
                    && authors.len() > 1
                {
                    let mut covered: std::collections::HashSet<PublicKey> =
                        std::collections::HashSet::new();
                    for (url, assigned) in &author_plan.relay_authors {
                        let subset: Vec<PublicKey> = assigned
                            .iter()
                            .copied()
                            .filter(|pk| authors.contains(pk))
                            .collect();
                        if !subset.is_empty() {
                            covered.extend(subset.iter().copied());
                            let mut rf = f.clone();
                            rf.authors = Some(subset.into_iter().collect());
                            by_relay.entry(url.clone()).or_default().push(rf);
                        }
                    }
                    let uncovered: Vec<PublicKey> = authors
                        .iter()
                        .copied()
                        .filter(|pk| !covered.contains(pk))
                        .collect();
                    if !uncovered.is_empty() {
                        for url in &fallback_read {
                            let mut rf = f.clone();
                            rf.authors = Some(uncovered.iter().copied().collect());
                            by_relay.entry(url.clone()).or_default().push(rf);
                        }
                    }
                } else {
                    let pks = extract_p_pubkeys(&f);
                    if pks.len() > 1 {
                        let p_set: std::collections::HashSet<PublicKey> =
                            pks.iter().copied().collect();
                        let mut covered: std::collections::HashSet<PublicKey> =
                            std::collections::HashSet::new();
                        for (url, assigned) in &p_relay_targets {
                            let subset: Vec<PublicKey> = assigned
                                .iter()
                                .copied()
                                .filter(|pk| p_set.contains(pk))
                                .collect();
                            if !subset.is_empty() {
                                covered.extend(subset.iter().copied());
                                let mut rf = f.clone();
                                rf.generic_tags.insert(
                                    p_tag_key,
                                    subset.into_iter().map(|pk| pk.to_hex()).collect(),
                                );
                                by_relay.entry(url.clone()).or_default().push(rf);
                            }
                        }
                        let uncovered: Vec<PublicKey> = pks
                            .into_iter()
                            .filter(|pk| !covered.contains(pk))
                            .collect();
                        if !uncovered.is_empty() {
                            for url in &fallback_read {
                                let mut rf = f.clone();
                                rf.generic_tags.insert(
                                    p_tag_key,
                                    uncovered.iter().map(|pk| pk.to_hex()).collect(),
                                );
                                by_relay.entry(url.clone()).or_default().push(rf);
                            }
                        }
                    } else {
                        for url in &fallback_read {
                            by_relay.entry(url.clone()).or_default().push(f.clone());
                        }
                    }
                }
            }

            let targets: Vec<(RelayUrl, Vec<Filter>)> = by_relay.into_iter().collect();
            if !targets.is_empty() {
                return fetch_events_quorum_targeted(
                    client,
                    targets,
                    timeout,
                    max_events,
                    min_collect,
                )
                .await;
            }
            return Ok(Vec::new());
        }

        let read_relays_map = client
            .relays()
            .with_capabilities(nostr_sdk::relay::RelayCapabilities::READ)
            .await;
        let connected_read: Vec<RelayUrl> = read_relays_map
            .iter()
            .filter(|(_, r)| r.status().is_connected())
            .map(|(u, _)| u.clone())
            .collect();
        let fallback_read: Vec<RelayUrl> = if !connected_read.is_empty() {
            connected_read
        } else {
            read_relays_map.into_keys().collect()
        };

        let mut by_relay: std::collections::BTreeMap<RelayUrl, Vec<Filter>> =
            std::collections::BTreeMap::new();
        for f in filters {
            if let Some(ref authors) = f.authors
                && authors.len() > 1
            {
                let mut covered: std::collections::HashSet<PublicKey> =
                    std::collections::HashSet::new();
                for (url, assigned) in &author_plan.relay_authors {
                    let subset: Vec<PublicKey> = assigned
                        .iter()
                        .copied()
                        .filter(|pk| authors.contains(pk))
                        .collect();
                    if !subset.is_empty() {
                        covered.extend(subset.iter().copied());
                        let mut rf = f.clone();
                        rf.authors = Some(subset.into_iter().collect());
                        by_relay.entry(url.clone()).or_default().push(rf);
                    }
                }
                let uncovered: Vec<PublicKey> = authors
                    .iter()
                    .copied()
                    .filter(|pk| !covered.contains(pk))
                    .collect();
                if !uncovered.is_empty() {
                    for url in &fallback_read {
                        let mut rf = f.clone();
                        rf.authors = Some(uncovered.iter().copied().collect());
                        by_relay.entry(url.clone()).or_default().push(rf);
                    }
                }
            } else {
                for url in &fallback_read {
                    by_relay.entry(url.clone()).or_default().push(f.clone());
                }
            }
        }

        let targets: Vec<(RelayUrl, Vec<Filter>)> = by_relay.into_iter().collect();
        if !targets.is_empty() {
            return fetch_events_quorum_targeted(client, targets, timeout, max_events, min_collect)
                .await;
        }
        return Ok(Vec::new());
    }

    // Pre-generate the subscription ID and attach the frame stream BEFORE
    // issuing the REQ so fast relays answering in the same tick are never missed.
    let sub_id = SubscriptionId::generate();
    let frames = SubFrameStream::open(client, sub_id.clone());
    // E7: Restrict the manual READ-relay rewrite (`any_custom`) strictly to
    // non-gossip filters so single-author / single-`#p` filters never lose SDK
    // outbox/inbox gossip routing just because one READ relay has a learned
    // limit or temporary refusal.
    let any_gossip_filter = filters.iter().any(|f| {
        f.authors.as_ref().is_some_and(|a| !a.is_empty()) || !extract_p_pubkeys(f).is_empty()
    });
    // Skip currently rate-limited or refused READ relays (or clamp per-relay
    // learned max limits) when healthy READ relays are available.
    let read_relays: Vec<RelayUrl> = if any_gossip_filter {
        Vec::new()
    } else {
        client
            .relays()
            .with_capabilities(nostr_sdk::relay::RelayCapabilities::READ)
            .await
            .into_iter()
            .filter(|(_, r)| r.status().is_connected())
            .map(|(u, _)| u)
            .collect()
    };
    let any_custom = !any_gossip_filter
        && read_relays.iter().any(|u| {
            crate::stores::relay::refusal::is_rate_limited(u)
                || crate::stores::relay::refusal::is_recently_refused(u)
                || crate::stores::relay::refusal::learned_max_limit(u).is_some()
        });
    let sub_output = if any_custom && !read_relays.is_empty() {
        let filtered = crate::stores::relay::refusal::filter_available_relays(read_relays);
        if filtered.is_empty() {
            client
                .subscribe(filters)
                .with_id(sub_id.clone())
                .await
                .map_err(|e| format!("subscribe: {e}"))?
        } else {
            let targets: Vec<(RelayUrl, Vec<Filter>)> = filtered
                .into_iter()
                .map(|u| {
                    let clamped = clamp_filters_for_relay(&u, filters.clone());
                    (u, clamped)
                })
                .collect();
            client
                .subscribe(targets)
                .with_id(sub_id.clone())
                .await
                .map_err(|e| format!("subscribe: {e}"))?
        }
    } else {
        client
            .subscribe(filters)
            .with_id(sub_id.clone())
            .await
            .map_err(|e| format!("subscribe: {e}"))?
    };
    collect_events_quorum(client, sub_id, frames, sub_output.success.len(), timeout, max_events, min_collect).await
}

/// Fast-path lookup for a single immutable event by `EventId` across explicit
/// target relays: returns `Some(event)` on the very first verified match
/// (`event.id == event_id`), immediately cancelling slower relays via CLOSE,
/// and exits cleanly on quorum/all-answered EOSE/CLOSED when none of the target
/// relays hold the event.
pub async fn fetch_single_event_by_id_from_relays(
    client: &Client,
    event_id: EventId,
    targets: Vec<(RelayUrl, Vec<Filter>)>,
    timeout: Duration,
) -> std::result::Result<Option<nostr::event::Event>, String> {
    use crate::stores::notification_dispatcher::{SubFrame, SubFrameStream};

    if targets.is_empty() {
        return Ok(None);
    }
    let candidate_urls: Vec<RelayUrl> = targets.iter().map(|(u, _)| u.clone()).collect();
    let allowed: std::collections::HashSet<RelayUrl> =
        crate::stores::relay::refusal::filter_available_relays(candidate_urls)
            .into_iter()
            .collect();
    let filtered_targets: Vec<(RelayUrl, Vec<Filter>)> = targets
        .into_iter()
        .filter(|(u, _)| allowed.is_empty() || allowed.contains(u))
        .collect();
    if filtered_targets.is_empty() {
        return Ok(None);
    }

    let sub_id = SubscriptionId::generate();
    let mut frames = SubFrameStream::open(client, sub_id.clone());
    let sub_output = client
        .subscribe(filtered_targets)
        .with_id(sub_id.clone())
        .await
        .map_err(|e| format!("subscribe: {e}"))?;
    let mut guard = UnsubscribeOnDrop::new(client, sub_id.clone());
    let target = sub_output.success.len();
    if !quorum_reachable(target, 0) {
        let _ = client.unsubscribe(&sub_id).await;
        guard.disarm();
        return Ok(None);
    }

    let threshold = super::super::eose::fetch_quorum_threshold(target);
    let start = now_ms();
    let mut found: Option<nostr::event::Event> = None;
    let mut answered_relays: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut deferred_auth_relays: std::collections::HashSet<String> =
        std::collections::HashSet::new();
    let deadline = crate::platform::timer::sleep(timeout);
    tokio::pin!(deadline);
    let mut collect_elapsed = false;
    let collect_timer =
        crate::platform::timer::sleep(std::time::Duration::from_secs(MIN_COLLECT_SECS));
    tokio::pin!(collect_timer);

    loop {
        tokio::select! {
            _ = &mut deadline => break,
            _ = &mut collect_timer, if !collect_elapsed => {
                collect_elapsed = true;
                if quorum_break(
                    answered_relays.len(),
                    target,
                    threshold,
                    true,
                    false,
                    now_ms().saturating_sub(start).max(MIN_COLLECT_SECS * 1_000),
                ) {
                    break;
                }
            }
            recv = frames.next_frame() => {
                match recv {
                    Some(SubFrame::Event(event)) => {
                        if event.id == event_id {
                            found = Some((*event).clone());
                            break;
                        }
                    }
                    Some(SubFrame::Eose(relay_url)) => {
                        if answered_relays.insert(relay_url.to_string())
                            && quorum_break(
                                answered_relays.len(),
                                target,
                                threshold,
                                true,
                                false,
                                now_ms().saturating_sub(start),
                            )
                        {
                            break;
                        }
                    }
                    Some(SubFrame::Closed { relay_url, message }) => {
                        crate::stores::relay::refusal::record_learned_hint_from_message(
                            &relay_url, &message,
                        );
                        if !should_defer_closed_for_auth(
                            &relay_url,
                            &message,
                            &mut deferred_auth_relays,
                        ) && closed_completes_relay(&relay_url, &mut answered_relays)
                            && quorum_break(
                                answered_relays.len(),
                                target,
                                threshold,
                                true,
                                false,
                                now_ms().saturating_sub(start),
                            )
                        {
                            break;
                        }
                    }
                    Some(SubFrame::Shutdown) | None => break,
                }
            }
        }
    }

    let _ = client.unsubscribe(&sub_id).await;
    guard.disarm();
    Ok(found)
}

async fn collect_events_quorum(
    client: &Client,
    sub_id: SubscriptionId,
    mut frames: crate::stores::notification_dispatcher::SubFrameStream,
    target: usize,
    timeout: Duration,
    max_events: usize,
    min_collect: Duration,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    use crate::stores::notification_dispatcher::SubFrame;

    // From here on the REQ exists on the pool: every exit path must close it.
    let mut guard = UnsubscribeOnDrop::new(client, sub_id.clone());
    // `target` is the number of relays the REQ was queued to — the exact
    // quorum denominator (vs. counting pool members that are disconnected).
    let threshold = super::super::eose::fetch_quorum_threshold(target);
    // R9: no relay reached — the quorum is unreachable (threshold 1 with
    // nobody to answer it); don't park until the deadline.
    if !quorum_reachable(target, 0) {
        log::debug!("fetch_events_quorum: REQ reached no relay, returning empty");
        // CLOSE first, disarm after: cancelled mid-await, the guard still fires.
        let _ = client.unsubscribe(&sub_id).await;
        guard.disarm();
        return Ok(Vec::new());
    }
    let start = now_ms();
    let result = {
        let mut events: Vec<nostr::event::Event> = Vec::new();
        let mut seen_ids: std::collections::HashSet<nostr::event::EventId> =
            std::collections::HashSet::new();
        // Relays that answered this REQ: EOSE ∪ CLOSED (deduped by relay URL:
        // NIP-42 re-authentication can emit a second EOSE per relay).
        let mut answered_relays: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        let mut deferred_auth_relays: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        let deadline = crate::platform::timer::sleep(timeout);
        tokio::pin!(deadline);
        let mut floor_elapsed = min_collect.is_zero();
        let floor_timer = crate::platform::timer::sleep(min_collect);
        tokio::pin!(floor_timer);
        let mut collect_elapsed = false;
        let collect_timer = crate::platform::timer::sleep(std::time::Duration::from_secs(
            MIN_COLLECT_SECS,
        ));
        tokio::pin!(collect_timer);
        loop {
            tokio::select! {
                _ = &mut deadline => {
                    log::debug!(
                        "fetch_events_quorum: timeout (answered {}/{target} of threshold {threshold}, {} events)",
                        answered_relays.len(),
                        events.len()
                    );
                    break;
                }
                _ = &mut floor_timer, if !floor_elapsed => {
                    floor_elapsed = true;
                    if quorum_break(
                        answered_relays.len(),
                        target,
                        threshold,
                        floor_elapsed,
                        !events.is_empty(),
                        now_ms().saturating_sub(start),
                    ) {
                        log::debug!(
                            "fetch_events_quorum: min-collect floor elapsed with quorum met ({}/{target}), {} events",
                            answered_relays.len(),
                            events.len()
                        );
                        break;
                    }
                }
                _ = &mut collect_timer, if !collect_elapsed => {
                    collect_elapsed = true;
                    if quorum_break(
                        answered_relays.len(),
                        target,
                        threshold,
                        floor_elapsed,
                        !events.is_empty(),
                        now_ms().saturating_sub(start).max(MIN_COLLECT_SECS * 1_000),
                    ) {
                        log::debug!(
                            "fetch_events_quorum: min-collect window elapsed with quorum met ({}/{target}), {} events",
                            answered_relays.len(),
                            events.len()
                        );
                        break;
                    }
                }
                recv = frames.next_frame() => {
                    match recv {
                        Some(SubFrame::Event(event)) => {
                            if seen_ids.insert(event.id) {
                                events.push((*event).clone());
                            }
                            if events.len() >= max_events {
                                log::debug!(
                                    "fetch_events_quorum: hit max_events cap ({max_events}), stopping collection"
                                );
                                break;
                            }
                        }
                        Some(SubFrame::Eose(relay_url)) => {
                            if answered_relays.insert(relay_url.to_string())
                                && quorum_break(
                                    answered_relays.len(),
                                    target,
                                    threshold,
                                    floor_elapsed,
                                    !events.is_empty(),
                                    now_ms().saturating_sub(start),
                                )
                            {
                                log::debug!(
                                    "fetch_events_quorum: quorum reached ({}/{target}), {} events",
                                    answered_relays.len(),
                                    events.len()
                                );
                                break;
                            }
                        }
                        Some(SubFrame::Closed { relay_url, message }) => {
                            crate::stores::relay::refusal::record_learned_hint_from_message(
                                &relay_url, &message,
                            );
                            if should_defer_closed_for_auth(
                                &relay_url,
                                &message,
                                &mut deferred_auth_relays,
                            ) {
                                log::debug!(
                                    "fetch_events_quorum: deferring auth-required CLOSED on auto-approved relay {relay_url} while NIP-42 handshake completes"
                                );
                            } else {
                                if closed_completes_relay(&relay_url, &mut answered_relays) {
                                    log::debug!(
                                        "fetch_events_quorum: relay {relay_url} refused the REQ (\"{}\") — {}/{} answered",
                                        message.trim(),
                                        answered_relays.len(),
                                        target
                                    );
                                }
                                if quorum_break(
                                    answered_relays.len(),
                                    target,
                                    threshold,
                                    floor_elapsed,
                                    !events.is_empty(),
                                    now_ms().saturating_sub(start),
                                ) {
                                    log::debug!(
                                        "fetch_events_quorum: quorum reached after CLOSED ({}/{target}), {} events",
                                        answered_relays.len(),
                                        events.len()
                                    );
                                    break;
                                }
                            }
                        }
                        Some(SubFrame::Shutdown) | None => break,
                    }
                }
            }
        }
        Ok(events)
    };
    // CLOSE first, disarm after: cancelled mid-await, the guard still fires.
    let _ = client.unsubscribe(&sub_id).await;
    guard.disarm();
    result
}

// ─── Newest replaceable event (liveness quorum + min-collect floor) ─────
//
// The other quorum-EOSE shape. [`fetch_events_quorum_multi`] answers "give
// me everything that matches" and may stop at the first event once its
// floor has elapsed. This one answers "give me the newest version of one
// replaceable event" — a preference blob, a settings record — where the
// cost of stopping early is different in kind: a relay that still holds the
// newest version has not answered, the older version from a faster relay is
// returned as the truth, and the next save overwrites the newer event with
// state derived from the older one. So it never breaks on an event, only on
// answers, and it keeps the newest version it saw.

/// Minimum time the fetch keeps collecting before a quorum may end it.
///
/// The quorum alone is `max(3, 30%)` of the relays the REQ reached, and
/// three fast relays that hold nothing EOSE within milliseconds — ending the
/// fetch before the relay that actually stores the event has answered, which
/// then reads as "nothing on relays" and lets the next save overwrite the
/// remote event. The floor gives slower relays a chance; a relay that
/// already answered is never waited for again (see [`newest_quorum_reached`]).
pub(super) const NEWEST_MIN_COLLECT_WINDOW: Duration = Duration::from_millis(800);

/// Fewest relays that must EOSE before the quorum exit is considered.
pub(super) const NEWEST_MIN_EOSE_RELAYS: usize = 3;

/// One-shot fetch: subscribe, collect events + EOSE, early-exit on quorum,
/// return the newest event (by `created_at`).
///
/// The frame stream is attached BEFORE subscribing (multiplexed through
/// `NotificationDispatcher` for the active global client, with direct
/// `client.notifications()` fallback for standalone/test clients), and the
/// subscription is closed on every exit path — including the future being
/// dropped mid-flight — via [`UnsubscribeOnDrop`].
pub async fn fetch_newest_with_quorum(
    client: &Client,
    filter: Filter,
    timeout: Duration,
) -> std::result::Result<Option<nostr::event::Event>, String> {
    use crate::stores::notification_dispatcher::SubFrameStream;

    let sub_id = SubscriptionId::generate();
    let frames = SubFrameStream::open(client, sub_id.clone());

    // Subscribe (no auto-close — the lifecycle is managed here).
    let sub_output = client
        .subscribe(filter)
        .with_id(sub_id.clone())
        .await
        .map_err(|e| format!("subscribe: {e}"))?;
    // From here on the REQ exists on the pool: every exit path must close it.
    let mut guard = UnsubscribeOnDrop::new(client, sub_id.clone());
    let reached = sub_output.success.len();
    if reached == 0 {
        log::debug!("fetch_newest_with_quorum: REQ reached no relay");
        let _ = client.unsubscribe(&sub_id).await;
        guard.disarm();
        return Err("subscribe: no relay reached".to_string());
    }

    let result = collect_newest_with_quorum(frames, reached, timeout).await;
    let _ = client.unsubscribe(&sub_id).await;
    guard.disarm();
    result
}

/// Quorum threshold for a REQ that reached `reached` relays: the unified
/// realtime-liveness policy — `max(3, 30%)`, capped at `reached`.
pub(super) fn newest_quorum_threshold(reached: usize) -> usize {
    super::super::eose::realtime_liveness_threshold(reached, reached)
}

/// Exit policy evaluated whenever a relay answers (EOSE or CLOSED).
///
/// * Every reached relay answered → done: there is nothing left to collect.
/// * Otherwise the quorum (`max(threshold, NEWEST_MIN_EOSE_RELAYS)`) must be
///   met AND [`NEWEST_MIN_COLLECT_WINDOW`] must have elapsed.
pub(super) fn newest_quorum_reached(eose_relays: usize, reached: usize, elapsed: Duration) -> bool {
    if reached > 0 && eose_relays >= reached {
        return true;
    }
    eose_relays >= newest_quorum_threshold(reached).max(NEWEST_MIN_EOSE_RELAYS)
        && elapsed >= NEWEST_MIN_COLLECT_WINDOW
}

/// Keep the newest event (by `created_at`, NIP-01 tie-breaking equal
/// timestamps by lexicographically lowest `event.id`) seen for this subscription.
pub(super) fn keep_newest(best: &mut Option<nostr::event::Event>, event: nostr::event::Event) {
    match best {
        None => *best = Some(event),
        Some(current) => {
            if event.created_at > current.created_at
                || (event.created_at == current.created_at && event.id < current.id)
            {
                *best = Some(event);
            }
        }
    }
}

/// Collect events + EOSE for a subscription until quorum or timeout.
pub(super) async fn collect_newest_with_quorum(
    mut frames: crate::stores::notification_dispatcher::SubFrameStream,
    reached: usize,
    timeout: Duration,
) -> std::result::Result<Option<nostr::event::Event>, String> {
    use crate::stores::notification_dispatcher::SubFrame;

    let mut best: Option<nostr::event::Event> = None;
    let mut answered: std::collections::HashSet<RelayUrl> = std::collections::HashSet::new();
    let mut deferred_auth_relays: std::collections::HashSet<String> =
        std::collections::HashSet::new();
    let threshold = newest_quorum_threshold(reached);
    let min_quorum = threshold.max(NEWEST_MIN_EOSE_RELAYS);
    let started = universal_time::Instant::now();

    let deadline = crate::platform::timer::sleep(timeout);
    tokio::pin!(deadline);
    let floor_timer = crate::platform::timer::sleep(NEWEST_MIN_COLLECT_WINDOW);
    tokio::pin!(floor_timer);
    let mut floor_elapsed = false;

    loop {
        tokio::select! {
            _ = &mut deadline => {
                log::debug!(
                    "fetch_newest_with_quorum: timeout (answered={}/{reached}, threshold={threshold})",
                    answered.len()
                );
                break;
            }
            _ = &mut floor_timer, if !floor_elapsed => {
                floor_elapsed = true;
                if answered.len() >= min_quorum {
                    log::debug!(
                        "fetch_newest_with_quorum: floor elapsed with quorum (answered={}/{reached}, threshold={threshold})",
                        answered.len()
                    );
                    break;
                }
            }
            frame = frames.next_frame() => {
                match frame {
                    Some(SubFrame::Event(event)) => {
                        keep_newest(&mut best, (*event).clone());
                    }
                    Some(SubFrame::Eose(relay_url)) => {
                        if answered.insert(relay_url)
                            && newest_quorum_reached(
                                answered.len(),
                                reached,
                                started.elapsed(),
                            )
                        {
                            log::debug!(
                                "fetch_newest_with_quorum: quorum reached \
                                 (answered={}/{reached}, threshold={threshold}, {}ms)",
                                answered.len(),
                                started.elapsed().as_millis()
                            );
                            break;
                        }
                    }
                    Some(SubFrame::Closed { relay_url, message }) => {
                        crate::stores::relay::refusal::record_learned_hint_from_message(
                            &relay_url, &message,
                        );
                        if should_defer_closed_for_auth(
                            &relay_url,
                            &message,
                            &mut deferred_auth_relays,
                        ) {
                            log::debug!(
                                "fetch_newest_with_quorum: deferring auth-required CLOSED on auto-approved relay {relay_url}"
                            );
                        } else if answered.insert(relay_url)
                            && newest_quorum_reached(
                                answered.len(),
                                reached,
                                started.elapsed(),
                            )
                        {
                            break;
                        }
                    }
                    Some(SubFrame::Shutdown) | None => break,
                }
            }
        }
    }
    Ok(best)
}

/// Millisecond clock for fetch windows. `universal_time::Instant` panics on
/// non-wasm32 targets when its wasm-bindgen backend is compiled in (unit
/// tests run the `web` feature on a host), so use std on native and the JS
/// clock on wasm (every wasm32 build of this crate has the `web` feature).
#[allow(clippy::disallowed_methods, reason = "the platform clock split: this branch is cfg'd out of wasm32, which reads the JS clock")]
pub(super) fn now_ms() -> u64 {
    #[cfg(target_arch = "wasm32")]
    {
        js_sys::Date::now() as u64
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }
}
