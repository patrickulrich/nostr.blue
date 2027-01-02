use super::*;

// ---------------------------------------------------------------------------
// Syncing inbox wraps & kind-445 group events
// ---------------------------------------------------------------------------

/// Sync incoming NIP-59 Marmot inbox payloads (`442`/`444`/`461`/`1159`),
/// retry pending outbound Welcomes, sweep expired disappearing messages,
/// and sync kind-`445` group events for all joined MLS groups.
pub async fn sync_welcomes_and_messages() -> Result<usize, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let _ = sweep_expired_messages().await;
    flush_pending_outbound_fanouts(session_gen).await;
    flush_pending_outbound_welcomes(session_gen).await;
    let mut processed_count = 0usize;
    processed_count += sync_pending_welcomes().await.unwrap_or(0);
    processed_count += sync_group_messages().await.unwrap_or(0);
    run_maintenance_pass_if_due(session_gen, false).await;
    Ok(processed_count)
}
/// Process a live `kind 445` group event arriving over the always-on
/// subscription.
pub fn process_live_group_event(event: Event) {
    let session_gen = auth_store::session_generation();
    platform_spawn::spawn_forever_catch_unwind("marmot_live_group_event", async move {
        if !auth_store::session_current(session_gen) {
            return;
        }
        if let Err(e) = ensure_initialized_async().await {
            log::debug!("Deferring live kind-445 event while MLS engine initializes: {e}");
            return;
        }
        if !auth_store::session_current(session_gen) {
            return;
        }
        let _ = process_incoming_group_events_locked(vec![event], true, false, session_gen).await;
    });
}

pub(super) struct BatchIngestSummary {
    processed: usize,
    failed_groups: HashSet<String>,
    /// Outer `kind 445` event IDs proven cryptographically authenticated by MLS
    /// (either during this pass or recorded from prior authenticated delivery).
    authenticated_event_ids: HashSet<nostr::event::EventId>,
}

/// Clamp a sync cursor or watermark timestamp to `now_secs + MAX_SYNC_CURSOR_FUTURE_SKEW_SECS`
/// so future-skewed events or previously persisted future cursors cannot blind
/// subsequent replay windows (`P1-30`).
pub(super) fn clamp_sync_cursor_ts(ts: u64, now_secs: u64) -> u64 {
    ts.min(now_secs.saturating_add(MAX_SYNC_CURSOR_FUTURE_SKEW_SECS))
}

/// Returns `true` iff a group is eligible for background/active `kind 445`
/// relay syncing. Enforces the `P2-40` zero-fetch privacy wall by excluding
/// `pending_confirmation` groups (including blocked-inviter or PQ-conflicted
/// invitations), disbanded groups, and quarantined groups.
pub(super) fn should_sync_group(group: &MarmotGroupSummary) -> bool {
    !group.pending_confirmation
        && group.lifecycle != GroupLifecycle::Disbanded
        && group.quarantined_reason.is_none()
}

pub(super) fn should_sync_group_in_slice(
    group: &MarmotGroupSummary,
    all_groups: &[MarmotGroupSummary],
) -> bool {
    should_sync_group(group) && !is_group_pending_in_slice(all_groups, &group.mls_group_id_hex)
}

/// Returns `true` iff NIP-77 Negentropy down-sync should be attempted for this
/// relay pass (`P1-31`: always bypassed during `recovery_resync`).
pub(super) fn should_use_nip77(recovery_resync: bool, relay_supports_nip77: bool) -> bool {
    !recovery_resync && relay_supports_nip77
}

/// Returns `true` iff a `ProcessGroupEvent` outcome proves the outer `kind 445`
/// event was cryptographically authenticated by MLS and may advance per-relay
/// sync cursors (`P1-30`).
pub(super) fn is_mls_authenticated_outcome(
    outcome: &Result<nostrblue_protocol::marmot_types::MarmotProcessedEvent, String>,
) -> bool {
    matches!(
        outcome,
        Ok(
            nostrblue_protocol::marmot_types::MarmotProcessedEvent::ApplicationMessage(_)
                | nostrblue_protocol::marmot_types::MarmotProcessedEvent::EpochAdvanced { .. }
                | nostrblue_protocol::marmot_types::MarmotProcessedEvent::ProposalQueued { .. }
        )
    )
}

/// Returns `true` iff a NIP-77 Negentropy relay pass completed cleanly without
/// relay disconnect, local DB query failure, or unmaterialized `received_ids`
/// (`P1-31`).
pub(super) fn nip77_provenance_complete(
    prov_completed: bool,
    relay_still_connected: bool,
    db_query_ok: bool,
    missing_received_empty: bool,
) -> bool {
    prov_completed && relay_still_connected && db_query_ok && missing_received_empty
}

pub(super) struct PendingRelayCursorCandidate {
    group_id: String,
    norm_relay: String,
    prev_cursor: u64,
    fetched_events: Vec<(nostr::event::EventId, u64)>,
}

/// Compute clamped cursor updates strictly from MLS-authenticated events while
/// healing any pre-existing future-skewed persisted cursors (`P1-30`).
pub(super) fn compute_authenticated_cursor_updates(
    healed_cursors: Vec<(String, String, u64)>,
    candidates: Vec<PendingRelayCursorCandidate>,
    authenticated_event_ids: &HashSet<nostr::event::EventId>,
    failed_groups: &HashSet<String>,
    now_secs: u64,
) -> Vec<(String, String, u64)> {
    let mut merged: std::collections::BTreeMap<(String, String), u64> =
        std::collections::BTreeMap::new();
    for (gid, relay, ts) in healed_cursors {
        merged.insert((gid, relay), clamp_sync_cursor_ts(ts, now_secs));
    }

    let unknown_failed = failed_groups.contains("__unknown__");
    if !unknown_failed {
        for cand in candidates {
            if failed_groups.contains(&cand.group_id) {
                continue;
            }
            let mut max_auth_ts = cand.prev_cursor;
            for (eid, created_at) in cand.fetched_events {
                if authenticated_event_ids.contains(&eid) {
                    let clamped = clamp_sync_cursor_ts(created_at, now_secs);
                    if clamped > max_auth_ts {
                        max_auth_ts = clamped;
                    }
                }
            }
            if max_auth_ts > cand.prev_cursor {
                let key = (cand.group_id, cand.norm_relay);
                merged
                    .entry(key)
                    .and_modify(|existing| *existing = (*existing).max(max_auth_ts))
                    .or_insert(max_auth_ts);
            }
        }
    }

    merged
        .into_iter()
        .map(|((gid, relay), ts)| (gid, relay, ts))
        .collect()
}

pub(super) async fn process_incoming_group_events_locked(
    ordered: Vec<Event>,
    notify_live: bool,
    bypass_seen: bool,
    session_gen: u64,
) -> BatchIngestSummary {
    let mut summary = BatchIngestSummary {
        processed: 0,
        failed_groups: HashSet::new(),
        authenticated_event_ids: HashSet::new(),
    };
    if ordered.is_empty() || !auth_store::session_current(session_gen) {
        return summary;
    }
    let Ok(pubkey_hex) = active_pubkey_hex() else {
        return summary;
    };
    let mut h_to_mls: HashMap<String, String> = HashMap::new();
    for g in MARMOT_GROUPS.peek().iter() {
        for past_h in &g.past_nostr_group_ids {
            if !past_h.is_empty() {
                h_to_mls
                    .entry(past_h.clone())
                    .or_insert_with(|| g.mls_group_id_hex.clone());
            }
        }
        if !g.nostr_group_id_hex.is_empty() {
            h_to_mls.insert(g.nostr_group_id_hex.clone(), g.mls_group_id_hex.clone());
        }
    }
    let mut by_group: std::collections::BTreeMap<String, Vec<Event>> =
        std::collections::BTreeMap::new();
    for ev in ordered {
        let key = validate_kind_445_tags(&ev)
            .ok()
            .and_then(|h| h_to_mls.get(&h).cloned())
            .unwrap_or_else(|| "__unknown__".to_string());
        by_group.entry(key).or_default().push(ev);
    }

    for (group_key, mut events) in by_group {
        let lock = group_commit_lock(&group_key);
        let _guard = lock.lock().await;
        if !auth_store::session_current(session_gen) {
            return summary;
        }
        events.sort_compact_by_key(|e| (e.created_at, e.id));

        let mut all_ops: Vec<StoragePartitionOp> = Vec::new();
        let mut newly_seen_eids: Vec<String> = Vec::new();
        let mut newly_authenticated_eids: Vec<String> = Vec::new();
        let mut group_authenticated_ids: HashSet<nostr::event::EventId> = HashSet::new();
        let mut batch_effects: Vec<MarmotDrainedEffects> = Vec::new();
        let mut latest_groups: Option<Vec<MarmotGroupSummary>> = None;
        let mut group_processed = 0usize;
        let mut group_failed = false;

        for event in events {
            if !auth_store::session_current(session_gen) {
                return summary;
            }
            let eid = event.id.to_hex();
            if !bypass_seen {
                let already_seen = seen_events_lock()
                    .lock()
                    .map(|s| s.contains(&eid))
                    .unwrap_or(false);
                if already_seen {
                    let already_auth = authenticated_events_lock()
                        .lock()
                        .map(|s| s.contains(&eid))
                        .unwrap_or(false);
                    if already_auth {
                        summary.authenticated_event_ids.insert(event.id);
                    }
                    continue;
                }
            }
            let proc = match call_marmot_engine(MarmotWorkerRequest::ProcessGroupEvent {
                event: event.clone(),
                now_secs: timestamp::now_secs(),
            })
            .await
            {
                Ok(MarmotWorkerResponse::ProcessedEvent(p)) => *p,
                Ok(_) => {
                    log::warn!("Unexpected response from Marmot ProcessGroupEvent for {group_key}");
                    group_failed = true;
                    continue;
                }
                Err(e) => {
                    log::warn!("Marmot ProcessGroupEvent failed for {group_key}: {e}");
                    group_failed = true;
                    continue;
                }
            };
            all_ops.extend(proc.partition_ops);
            if let Some(groups) = proc.groups {
                latest_groups = Some(groups);
            }
            let mls_authenticated =
                is_mls_authenticated_outcome(&proc.outcome) || !proc.effects.messages.is_empty();
            if mls_authenticated {
                newly_authenticated_eids.push(eid.clone());
                group_authenticated_ids.insert(event.id);
            }
            match &proc.outcome {
                Ok(nostrblue_protocol::marmot_types::MarmotProcessedEvent::Retryable { .. })
                | Err(_) => {
                    group_failed = true;
                }
                Ok(nostrblue_protocol::marmot_types::MarmotProcessedEvent::PeelDeferred {
                    ..
                }) => {}
                _ => {
                    newly_seen_eids.push(eid);
                }
            }
            if !proc.effects.messages.is_empty()
                || matches!(
                    proc.outcome,
                    Ok(nostrblue_protocol::marmot_types::MarmotProcessedEvent::ApplicationMessage(_))
                        | Ok(nostrblue_protocol::marmot_types::MarmotProcessedEvent::EpochAdvanced { .. })
                )
            {
                group_processed += 1;
            }
            batch_effects.push(proc.effects);
        }

        if !all_ops.is_empty()
            && let Err(e) = commit_partition_ops(&pubkey_hex, &all_ops).await
        {
            log::error!(
                "Failed persisting Marmot batch partitions for {group_key}: {e}; skipping cursor advance"
            );
            summary.failed_groups.insert(group_key);
            continue;
        }

        if !newly_seen_eids.is_empty()
            && let Ok(mut seen) = seen_events_lock().lock()
        {
            for eid in newly_seen_eids {
                seen.insert(eid);
            }
        }
        if !newly_authenticated_eids.is_empty()
            && let Ok(mut auth_seen) = authenticated_events_lock().lock()
        {
            for eid in newly_authenticated_eids {
                auth_seen.insert(eid);
            }
        }
        summary
            .authenticated_event_ids
            .extend(group_authenticated_ids);
        if let Some(groups) = latest_groups {
            refresh_group_signal(groups);
        }
        summary.processed += group_processed;
        for eff in batch_effects {
            apply_drained_effects(&pubkey_hex, eff, notify_live, session_gen).await;
        }

        // Advance convergence once per group batch after ingest.
        if group_key != "__unknown__" && auth_store::session_current(session_gen) {
            match call_marmot_engine(MarmotWorkerRequest::AdvanceConvergence {
                mls_group_id_hex: Some(group_key.clone()),
                now_secs: timestamp::now_secs(),
            })
            .await
            {
                Ok(MarmotWorkerResponse::Convergence(conv)) => {
                    if let Err(e) = commit_partition_ops(&pubkey_hex, &conv.partition_ops).await {
                        log::error!(
                            "Failed persisting AdvanceConvergence for {group_key}: {e}"
                        );
                        group_failed = true;
                    } else {
                        for msg in &conv.effects.messages {
                            if !msg.outer_event_id.is_empty() {
                                if let Ok(mut auth_seen) = authenticated_events_lock().lock() {
                                    auth_seen.insert(msg.outer_event_id.clone());
                                }
                                if let Ok(ev_id) =
                                    nostr::event::EventId::from_hex(&msg.outer_event_id)
                                {
                                    summary.authenticated_event_ids.insert(ev_id);
                                }
                            }
                        }
                        refresh_group_signal(conv.groups);
                        apply_drained_effects(&pubkey_hex, conv.effects, notify_live, session_gen)
                            .await;
                        for rel in conv.releases {
                            dispatch_convergence_release(
                                &pubkey_hex,
                                &group_key,
                                rel,
                                session_gen,
                            )
                            .await;
                        }
                        if conv.next_cutoff_delay_ms.is_some() {
                            arm_convergence_timer(
                                pubkey_hex.clone(),
                                group_key.clone(),
                                session_gen,
                            );
                        }
                    }
                }
                Ok(_) => {
                    log::warn!("Unexpected response from Marmot AdvanceConvergence for {group_key}");
                    group_failed = true;
                }
                Err(e) => {
                    log::warn!("Marmot AdvanceConvergence failed for {group_key}: {e}");
                    group_failed = true;
                }
            }
        }

        if group_failed {
            summary.failed_groups.insert(group_key);
        }
    }

    summary
}

pub(super) async fn sync_group_messages() -> Result<usize, String> {
    sync_group_messages_subset(None, false).await
}

/// Trigger a targeted catch-up sync for Marmot groups routed over `relay_url`
/// (or all active groups when `relay_url` is `None`, e.g. on broadcast lag).
pub async fn sync_group_messages_for_relay(relay_url: Option<String>) -> Result<usize, String> {
    if !auth_store::AUTH_STATE.peek().is_authenticated || !*MARMOT_OPTED_IN.peek() {
        return Ok(0);
    }
    let Some(target_relay) = relay_url else {
        return sync_group_messages_subset(None, false).await;
    };
    let norm_target = target_relay.trim().trim_end_matches('/').to_ascii_lowercase();
    let default_relays = fallback_group_relays();
    let matching_gids: Vec<String> = MARMOT_GROUPS
        .peek()
        .iter()
        .filter(|g| {
            let relays = if g.relays.is_empty() {
                &default_relays
            } else {
                &g.relays
            };
            relays.iter().any(|r| {
                let upgraded = crate::utils::relay::upgrade_to_secure_relay_url(r);
                upgraded.trim().trim_end_matches('/').to_ascii_lowercase() == norm_target
            })
        })
        .map(|g| g.mls_group_id_hex.clone())
        .collect();
    if matching_gids.is_empty() {
        return Ok(0);
    }
    sync_group_messages_subset(Some(&matching_gids), false).await
}

pub(super) async fn sync_group_messages_subset(
    only_groups: Option<&[String]>,
    recovery_resync: bool,
) -> Result<usize, String> {
    let session_gen = auth_store::session_generation();
    let all_groups = MARMOT_GROUPS.peek().clone();
    let groups: Vec<MarmotGroupSummary> = all_groups
        .iter()
        .filter(|g| {
            only_groups
                .is_none_or(|list| list.iter().any(|id| id == &g.mls_group_id_hex))
                && should_sync_group_in_slice(g, &all_groups)
        })
        .cloned()
        .collect();
    if groups.is_empty() {
        return Ok(0);
    }
    let client = nostr_client::get_client().ok_or_else(|| "Client not initialized".to_string())?;
    let pubkey_hex = active_pubkey_hex().ok();

    let sync_now_secs = timestamp::now_secs();
    let mut cursor_map: HashMap<(String, String), u64> = HashMap::new();
    let mut healed_cursor_updates: Vec<(String, String, u64)> = Vec::new();
    if let Ok(MarmotWorkerResponse::GroupSyncCursors { cursors }) =
        call_marmot_engine(MarmotWorkerRequest::GetGroupSyncCursors).await
    {
        for (gid, r, ts) in cursors {
            let clamped = clamp_sync_cursor_ts(ts, sync_now_secs);
            if clamped < ts {
                healed_cursor_updates.push((gid.clone(), r.clone(), clamped));
            }
            cursor_map.insert((gid, r), clamped);
        }
    }

    // 1. Collect and connect all unique safe group relays ONCE in parallel.
    let default_relays = fallback_group_relays();
    let mut all_safe_relays: BTreeSet<String> = BTreeSet::new();
    let mut group_routes: Vec<(MarmotGroupSummary, Vec<String>, Vec<String>)> =
        Vec::with_capacity(groups.len());
    for group in groups {
        let target_relays = if group.relays.is_empty() {
            default_relays.clone()
        } else {
            group.relays.clone()
        };
        let safe_target_relays: Vec<String> = target_relays
            .iter()
            .filter_map(|r| {
                let upgraded = crate::utils::relay::upgrade_to_secure_relay_url(r);
                relay::coverage::is_connectable_public_relay_url(&upgraded).then_some(upgraded)
            })
            .collect();
        let mut route_h_tags: Vec<String> = Vec::with_capacity(1 + group.past_nostr_group_ids.len());
        if !group.nostr_group_id_hex.is_empty() {
            route_h_tags.push(group.nostr_group_id_hex.clone());
        }
        for past_h in &group.past_nostr_group_ids {
            if !past_h.is_empty() && !route_h_tags.contains(past_h) {
                route_h_tags.push(past_h.clone());
            }
        }
        if safe_target_relays.is_empty() || route_h_tags.is_empty() {
            continue;
        }
        for r in &safe_target_relays {
            crate::services::admission_policy::record_relay_purpose(
                r,
                crate::services::admission_policy::AuthRelayPurpose::MarmotGroup,
            );
            all_safe_relays.insert(r.clone());
        }
        group_routes.push((group, safe_target_relays, route_h_tags));
    }
    if all_safe_relays.is_empty() || group_routes.is_empty() {
        return Ok(0);
    }
    let unique_relay_list: Vec<String> = all_safe_relays.into_iter().collect();
    relay::nip11_info::ensure_nip11_for(unique_relay_list.clone());
    let connected_urls =
        relay::coverage::ensure_gossip_relays_connected(&client, &unique_relay_list).await;
    if !auth_store::session_current(session_gen) || connected_urls.is_empty() {
        return Ok(0);
    }
    let connected_set: HashSet<nostr::types::url::RelayUrl> =
        connected_urls.into_iter().collect();

    // 2. Invert `group × relay` into `relay -> cursor-bucketed #h batches (<= 50)`.
    // Steady-state groups on the same relay whose cursors lie within 1h share
    // one batched `#h` filter; cold (zero-cursor) or `recovery_resync` groups
    // stay isolated so one cold group never widens `since` for steady-state groups.
    const CURSOR_BUCKET_WINDOW_SECS: u64 = 3_600;
    struct RelayBatchSpec {
        parsed_relay: nostr::types::url::RelayUrl,
        norm_relay: String,
        since_ts: Option<Timestamp>,
        h_tags: Vec<String>,
        h_to_group: HashMap<String, String>,
        group_prev_cursors: HashMap<String, u64>,
    }

    type RelaySyncEntry = (String, Vec<String>, Option<u64>);
    let mut per_relay_entries: std::collections::BTreeMap<
        nostr::types::url::RelayUrl,
        Vec<RelaySyncEntry>,
    > = std::collections::BTreeMap::new();
    for (group, safe_relays, route_h_tags) in &group_routes {
        for canonical in nostr_client::resolve_effective_relay_urls(safe_relays) {
            if !connected_set.contains(&canonical) {
                continue;
            }
            let norm_relay = canonical
                .to_string()
                .trim_end_matches('/')
                .to_ascii_lowercase();
            let prev_cursor = if recovery_resync {
                None
            } else {
                cursor_map
                    .get(&(group.mls_group_id_hex.clone(), norm_relay))
                    .copied()
                    .map(|c| clamp_sync_cursor_ts(c, sync_now_secs))
            };
            per_relay_entries.entry(canonical).or_default().push((
                group.mls_group_id_hex.clone(),
                route_h_tags.clone(),
                prev_cursor,
            ));
        }
    }

    let mut batches: Vec<RelayBatchSpec> = Vec::new();
    for (parsed_relay, mut entries) in per_relay_entries {
        let norm_relay = parsed_relay
            .to_string()
            .trim_end_matches('/')
            .to_ascii_lowercase();
        let max_h_per_filter = relay::nip11_info::effective_max_limit(&parsed_relay)
            .map(|l| (l / 10).clamp(10, GROUP_BATCH_ROUTES))
            .unwrap_or(GROUP_BATCH_ROUTES);
        // Isolate zero-cursor / recovery entries first; sort steady-state entries by cursor.
        entries.sort_compact_by_key(|(_, _, cur)| cur.unwrap_or(0));

        let mut cur_since: Option<u64> = None;
        let mut cur_bucket_anchor: Option<u64> = None;
        let mut cur_h_tags: Vec<String> = Vec::new();
        let mut cur_h_to_group: HashMap<String, String> = HashMap::new();
        let mut cur_prev_cursors: HashMap<String, u64> = HashMap::new();

        let flush_batch = |batches: &mut Vec<RelayBatchSpec>,
                           parsed_relay: &nostr::types::url::RelayUrl,
                           norm_relay: &str,
                           cur_since: &mut Option<u64>,
                           cur_bucket_anchor: &mut Option<u64>,
                           cur_h_tags: &mut Vec<String>,
                           cur_h_to_group: &mut HashMap<String, String>,
                           cur_prev_cursors: &mut HashMap<String, u64>| {
            if cur_h_tags.is_empty() {
                return;
            }
            batches.push(RelayBatchSpec {
                parsed_relay: parsed_relay.clone(),
                norm_relay: norm_relay.to_string(),
                since_ts: cur_since
                    .map(|c| Timestamp::from(c.saturating_sub(SYNC_CURSOR_OVERLAP_SECS))),
                h_tags: std::mem::take(cur_h_tags),
                h_to_group: std::mem::take(cur_h_to_group),
                group_prev_cursors: std::mem::take(cur_prev_cursors),
            });
            *cur_since = None;
            *cur_bucket_anchor = None;
        };

        for (gid, h_tags, prev_cur) in entries {
            let is_cold = prev_cur.is_none();
            let would_overflow = !cur_h_tags.is_empty()
                && cur_h_tags.len().saturating_add(h_tags.len()) > max_h_per_filter;
            let cursor_diverges = match (cur_bucket_anchor, prev_cur) {
                (Some(anchor), Some(c)) => c.saturating_sub(anchor) > CURSOR_BUCKET_WINDOW_SECS,
                (None, Some(_)) => !cur_h_tags.is_empty(),
                (Some(_), None) => true,
                (None, None) => !cur_h_tags.is_empty(),
            };
            if is_cold || would_overflow || cursor_diverges {
                flush_batch(
                    &mut batches,
                    &parsed_relay,
                    &norm_relay,
                    &mut cur_since,
                    &mut cur_bucket_anchor,
                    &mut cur_h_tags,
                    &mut cur_h_to_group,
                    &mut cur_prev_cursors,
                );
            }
            if let Some(c) = prev_cur {
                cur_bucket_anchor.get_or_insert(c);
                cur_since = Some(cur_since.map_or(c, |prev| prev.min(c)));
            }
            cur_prev_cursors.insert(gid.clone(), prev_cur.unwrap_or(0));
            for h in h_tags {
                cur_h_to_group.insert(h.clone(), gid.clone());
                if !cur_h_tags.contains(&h) {
                    cur_h_tags.push(h);
                }
            }
            if is_cold {
                flush_batch(
                    &mut batches,
                    &parsed_relay,
                    &norm_relay,
                    &mut cur_since,
                    &mut cur_bucket_anchor,
                    &mut cur_h_tags,
                    &mut cur_h_to_group,
                    &mut cur_prev_cursors,
                );
            }
        }
        flush_batch(
            &mut batches,
            &parsed_relay,
            &norm_relay,
            &mut cur_since,
            &mut cur_bucket_anchor,
            &mut cur_h_tags,
            &mut cur_h_to_group,
            &mut cur_prev_cursors,
        );
    }

    let mut all_events: Vec<Event> = Vec::new();
    let mut seen_fetch_ids: HashSet<nostr::event::EventId> = HashSet::new();
    let mut cursor_candidates: Vec<PendingRelayCursorCandidate> = Vec::new();
    let mut truncated_groups: HashSet<String> = HashSet::new();
    let mut clean_synced_groups: HashSet<String> = HashSet::new();

    // 3. Process each relay batch: NIP-77 down-sync (`max_concurrency = 4` across
    //    unique filters) or paginated streaming REQ fallback.
    let mut stream_fallback_batches: Vec<RelayBatchSpec> = Vec::new();
    for batch in batches {
        if !auth_store::session_current(session_gen) {
            return Ok(0);
        }
        let relay_str = batch.parsed_relay.to_string();
        let mut synced_via_nip77 = false;
        let mut batch_events_by_group: HashMap<String, Vec<(nostr::event::EventId, u64)>> =
            HashMap::new();

        if should_use_nip77(
            recovery_resync,
            relay::nip11_info::supports_nip77(&batch.parsed_relay),
        ) {
            let mut neg_filter = Filter::new()
                .kind(Kind::MlsGroupMessage)
                .custom_tags(SingleLetterTag::LOWERCASE_H, batch.h_tags.clone());
            if let Some(since) = batch.since_ts {
                neg_filter = neg_filter.since(since);
            }
            let opts = nostr_sdk::relay::SyncOptions::new()
                .direction(nostr_sdk::relay::SyncDirection::Down)
                .initial_timeout(Duration::from_secs(8));
            match nostr_client::sync_filter_with_relays_provenance(
                &client,
                neg_filter.clone(),
                vec![batch.parsed_relay.clone()],
                opts,
                4,
            )
            .await
            {
                Ok(outcomes) => {
                    if let Some((_, mut prov)) = outcomes.into_iter().next() {
                        if prov.unsupported {
                            relay::nip11_info::mark_nip77_unsupported(&relay_str);
                        }
                        let relay_still_connected = client
                            .relay(&batch.parsed_relay)
                            .await
                            .ok()
                            .flatten()
                            .is_some_and(|r| r.status() == nostr_sdk::relay::RelayStatus::Connected);
                        if !relay_still_connected {
                            prov.completed = false;
                        }
                        let mut db_query_ok = false;
                        let mut db_events: Vec<Event> = Vec::new();
                        let mut missing_received: HashSet<nostr::event::EventId> =
                            prov.received_ids.clone();
                        const NDB_INGEST_RETRY_DELAYS_MS: [u32; 3] = [40, 80, 160];
                        for attempt in 0..=NDB_INGEST_RETRY_DELAYS_MS.len() {
                            match client.database().query(neg_filter.clone()).await {
                                Ok(events) => {
                                    db_query_ok = true;
                                    if !missing_received.is_empty() {
                                        for ev in &events {
                                            missing_received.remove(&ev.id);
                                        }
                                    }
                                    db_events = events.into_iter().collect();
                                    if missing_received.is_empty() {
                                        break;
                                    }
                                }
                                Err(e) => {
                                    db_query_ok = false;
                                    log::warn!(
                                        "Local DB range-query after batched NIP-77 sync failed on {relay_str}: {e}"
                                    );
                                    break;
                                }
                            }
                            if let Some(&delay_ms) = NDB_INGEST_RETRY_DELAYS_MS.get(attempt) {
                                crate::platform::timer::sleep_ms(delay_ms).await;
                                if !auth_store::session_current(session_gen) {
                                    return Ok(0);
                                }
                            }
                        }

                        if db_query_ok && !missing_received.is_empty() {
                            let missing_ids: Vec<nostr::event::EventId> =
                                missing_received.iter().copied().collect();
                            let target = crate::stores::subscription_manager::SubTarget::Targeted(
                                vec![(
                                    batch.parsed_relay.clone(),
                                    vec![Filter::new().ids(missing_ids)],
                                )],
                            );
                            let mut streamed: Vec<Event> = Vec::new();
                            if nostr_client::streaming::stream_events_from(
                                &client,
                                target,
                                Duration::from_secs(6),
                                |_url, ev| {
                                    missing_received.remove(&ev.id);
                                    streamed.push(ev);
                                },
                            )
                            .await
                            .is_ok()
                            {
                                db_events.extend(streamed);
                            }
                        }

                        let completed = nip77_provenance_complete(
                            prov.completed,
                            relay_still_connected,
                            db_query_ok,
                            missing_received.is_empty(),
                        );
                        for ev in db_events {
                            if completed
                                && prov.received_ids.contains(&ev.id)
                                && let Ok(h) = validate_kind_445_tags(&ev)
                                && let Some(gid) = batch.h_to_group.get(&h)
                            {
                                batch_events_by_group
                                    .entry(gid.clone())
                                    .or_default()
                                    .push((ev.id, ev.created_at.as_secs()));
                            }
                            if seen_fetch_ids.insert(ev.id) {
                                all_events.push(ev);
                            }
                        }
                        if completed {
                            synced_via_nip77 = true;
                            for (gid, prev_cur) in &batch.group_prev_cursors {
                                clean_synced_groups.insert(gid.clone());
                                if let Some(ev_list) = batch_events_by_group.remove(gid) {
                                    cursor_candidates.push(PendingRelayCursorCandidate {
                                        group_id: gid.clone(),
                                        norm_relay: batch.norm_relay.clone(),
                                        prev_cursor: *prev_cur,
                                        fetched_events: ev_list,
                                    });
                                }
                            }
                        }
                    }
                }
                Err(e) => {
                    log::debug!("Batched NIP-77 sync preflight failed for {relay_str}: {e}");
                }
            }
        }

        if !synced_via_nip77 {
            stream_fallback_batches.push(batch);
        }
    }

    // 4. First streaming page across ALL fallback relays concurrently via
    //    `stream_events_from`'s built-in `FuturesUnordered` fan-out; only
    //    batches that hit `page_limit` paginate further.
    if !stream_fallback_batches.is_empty() && auth_store::session_current(session_gen) {
        let mut initial_targets: Vec<(nostr::types::url::RelayUrl, Vec<Filter>)> =
            Vec::with_capacity(stream_fallback_batches.len());
        let mut page_limits: Vec<usize> = Vec::with_capacity(stream_fallback_batches.len());
        let mut relay_to_batch_indices: HashMap<String, Vec<usize>> = HashMap::new();
        for (idx, batch) in stream_fallback_batches.iter().enumerate() {
            let page_limit = relay::nip11_info::effective_max_limit(&batch.parsed_relay)
                .map(|l| l.clamp(50, RELAY_REPLAY_PAGE_LIMIT))
                .unwrap_or(RELAY_REPLAY_PAGE_LIMIT);
            page_limits.push(page_limit);
            let mut filter = Filter::new()
                .kind(Kind::MlsGroupMessage)
                .custom_tags(SingleLetterTag::LOWERCASE_H, batch.h_tags.clone())
                .limit(page_limit);
            if let Some(since) = batch.since_ts {
                filter = filter.since(since);
            }
            initial_targets.push((batch.parsed_relay.clone(), vec![filter]));
            relay_to_batch_indices
                .entry(batch.norm_relay.clone())
                .or_default()
                .push(idx);
        }

        let mut first_page_events: Vec<Vec<Event>> =
            vec![Vec::new(); stream_fallback_batches.len()];
        let fanout_target =
            crate::stores::subscription_manager::SubTarget::Targeted(initial_targets);
        let fanout_ok = nostr_client::streaming::stream_events_from(
            &client,
            fanout_target,
            Duration::from_secs(10),
            |url, ev| {
                let norm = url.to_string().trim_end_matches('/').to_ascii_lowercase();
                if let Some(indices) = relay_to_batch_indices.get(&norm) {
                    if indices.len() == 1 {
                        first_page_events[indices[0]].push(ev);
                    } else if let Ok(h) = validate_kind_445_tags(&ev) {
                        for &idx in indices {
                            if stream_fallback_batches[idx].h_to_group.contains_key(&h) {
                                first_page_events[idx].push(ev.clone());
                            }
                        }
                    }
                }
            },
        )
        .await
        .is_ok();

        for (idx, batch) in stream_fallback_batches.into_iter().enumerate() {
            if !auth_store::session_current(session_gen) {
                return Ok(0);
            }
            let page_limit = page_limits[idx];
            let mut seen_page_ids: HashSet<nostr::event::EventId> = HashSet::new();
            let mut batch_events_by_group: HashMap<String, Vec<(nostr::event::EventId, u64)>> =
                HashMap::new();
            let mut fetch_errored = !fanout_ok;
            let mut reached_end = false;
            let mut until_ts: Option<Timestamp> = None;

            // Process page 0 from concurrent fan-out first.
            let mut current_page = std::mem::take(&mut first_page_events[idx]);
            for page in 0..MAX_SYNC_PAGES_PER_GROUP {
                if page > 0 {
                    if !auth_store::session_current(session_gen) {
                        return Ok(0);
                    }
                    let mut filter = Filter::new()
                        .kind(Kind::MlsGroupMessage)
                        .custom_tags(SingleLetterTag::LOWERCASE_H, batch.h_tags.clone())
                        .limit(page_limit);
                    if let Some(since) = batch.since_ts {
                        filter = filter.since(since);
                    }
                    if let Some(u) = until_ts {
                        filter = filter.until(u);
                    }
                    current_page.clear();
                    let target = crate::stores::subscription_manager::SubTarget::Targeted(vec![(
                        batch.parsed_relay.clone(),
                        vec![filter],
                    )]);
                    if let Err(e) = nostr_client::streaming::stream_events_from(
                        &client,
                        target,
                        Duration::from_secs(10),
                        |_url, ev| current_page.push(ev),
                    )
                    .await
                    {
                        log::warn!(
                            "Failed paginating kind-445 batch on {}: {e}",
                            batch.norm_relay
                        );
                        fetch_errored = true;
                        break;
                    }
                }
                if !auth_store::session_current(session_gen) {
                    return Ok(0);
                }
                let relay_still_connected = client
                    .relay(&batch.parsed_relay)
                    .await
                    .ok()
                    .flatten()
                    .is_some_and(|r| r.status() == nostr_sdk::relay::RelayStatus::Connected);
                let page_len = current_page.len();
                let mut min_ts: Option<Timestamp> = None;
                let mut new_in_page = 0usize;
                for ev in current_page.drain(..) {
                    if let Ok(h) = validate_kind_445_tags(&ev)
                        && let Some(gid) = batch.h_to_group.get(&h)
                    {
                        batch_events_by_group
                            .entry(gid.clone())
                            .or_default()
                            .push((ev.id, ev.created_at.as_secs()));
                    }
                    min_ts = Some(match min_ts {
                        Some(cur) if cur < ev.created_at => cur,
                        _ => ev.created_at,
                    });
                    if seen_page_ids.insert(ev.id) {
                        new_in_page += 1;
                        if seen_fetch_ids.insert(ev.id) {
                            all_events.push(ev);
                        }
                    }
                }
                if !relay_still_connected {
                    fetch_errored = true;
                    break;
                }
                if page_len < page_limit && page_len < RELAY_REPLAY_PAGE_LIMIT {
                    reached_end = true;
                    break;
                }
                let Some(oldest) = min_ts else {
                    reached_end = true;
                    break;
                };
                if let Some(since) = batch.since_ts
                    && oldest <= since
                {
                    reached_end = true;
                    break;
                }
                if new_in_page == 0 || until_ts == Some(oldest) {
                    if oldest.as_secs() == 0 {
                        reached_end = true;
                        break;
                    }
                    until_ts = Some(Timestamp::from(oldest.as_secs().saturating_sub(1)));
                } else {
                    until_ts = Some(oldest);
                }
            }

            if !fetch_errored && !reached_end {
                for gid in batch.group_prev_cursors.keys() {
                    truncated_groups.insert(gid.clone());
                }
            } else if !fetch_errored && reached_end {
                for (gid, prev_cur) in &batch.group_prev_cursors {
                    clean_synced_groups.insert(gid.clone());
                    if let Some(ev_list) = batch_events_by_group.remove(gid) {
                        cursor_candidates.push(PendingRelayCursorCandidate {
                            group_id: gid.clone(),
                            norm_relay: batch.norm_relay.clone(),
                            prev_cursor: *prev_cur,
                            fetched_events: ev_list,
                        });
                    }
                }
            }
        }
    }

    let now_notice = timestamp::now_secs();
    for gid in &truncated_groups {
        push_history_notice(MarmotHistoryNotice {
            mls_group_id_hex: gid.clone(),
            kind: "pagination_truncated".to_string(),
            detail: "Some older encrypted messages may not have loaded yet because relay replay hit the page limit.".to_string(),
            created_at: now_notice,
        });
    }
    for gid in &clean_synced_groups {
        if !truncated_groups.contains(gid) {
            clear_history_notices(gid);
        }
    }

    let ingest = process_incoming_group_events_locked(
        all_events,
        false,
        recovery_resync,
        session_gen,
    )
    .await;

    // Advance per-(group, relay) cursors STRICTLY from MLS-authenticated events
    // clamped to `now_secs + MAX_SYNC_CURSOR_FUTURE_SKEW_SECS`, never advancing
    // groups whose ingestion/persistence failed, while healing any pre-existing
    // future-skewed persisted cursors (`P1-30`).
    let cursor_updates = compute_authenticated_cursor_updates(
        healed_cursor_updates,
        cursor_candidates,
        &ingest.authenticated_event_ids,
        &ingest.failed_groups,
        timestamp::now_secs(),
    );

    if !cursor_updates.is_empty()
        && auth_store::session_current(session_gen)
        && let Some(ref pk) = pubkey_hex
        && let Ok(MarmotWorkerResponse::Mutation(m)) =
            call_marmot_engine(MarmotWorkerRequest::UpdateGroupSyncCursors {
                updates: cursor_updates,
            })
            .await
    {
        commit_partition_ops(pk, &m.partition_ops).await?;
    }

    Ok(ingest.processed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_group_summary(
        pending_confirmation: bool,
        lifecycle: GroupLifecycle,
        quarantined_reason: Option<String>,
    ) -> MarmotGroupSummary {
        MarmotGroupSummary {
            mls_group_id_hex: "aa".repeat(32),
            nostr_group_id_hex: "bb".repeat(32),
            past_nostr_group_ids: Vec::new(),
            name: "Group".to_string(),
            description: String::new(),
            admin_pubkeys: Vec::new(),
            relays: vec!["wss://relay.example.com".to_string()],
            epoch: 1,
            members: vec!["11".repeat(32), "22".repeat(32)],
            lifecycle,
            encrypted_media_v2: true,
            ciphersuite: CIPHERSUITE_PQ_0X0020,
            is_post_quantum: true,
            retention_secs: 0,
            avatar_url: None,
            avatar_dim: None,
            avatar_thumbhash: None,
            encrypted_avatar_hash_hex: None,
            encrypted_avatar_media_type: None,
            encrypted_avatar_nonce_hex: None,
            blossom_endpoints: Vec::new(),
            can_disband: false,
            can_reinit_to_pq: false,
            is_device_group: false,
            is_removed: false,
            is_unrecoverable: false,
            pending_confirmation,
            welcomer_pubkey_hex: None,
            quarantined_reason,
            has_pending_commit: false,
            reinit_successor_group_id_hex: None,
            member_device_counts: Vec::new(),
        }
    }

    #[test]
    fn p1_30_cursor_advances_strictly_on_mls_authenticated_clamped_and_heals_skew() {
        let now = 1_700_000_000u64;
        let forged_id = nostr::event::EventId::from_byte_array([0u8; 32]);
        let auth_id = nostr::event::EventId::from_byte_array([0x11; 32]);
        let skewed_auth_id = nostr::event::EventId::from_byte_array([0x22; 32]);

        let mut auth_set = HashSet::new();
        auth_set.insert(auth_id);
        auth_set.insert(skewed_auth_id);

        // Pre-existing future-skewed persisted cursor must be healed down to `now + 300`.
        let healed = vec![(
            "g-healed".to_string(),
            "wss://relay.a".to_string(),
            now + 99_999,
        )];

        let candidates = vec![
            // Forged/unauthenticated future event must NEVER advance cursor.
            PendingRelayCursorCandidate {
                group_id: "g-forged".to_string(),
                norm_relay: "wss://relay.a".to_string(),
                prev_cursor: now - 100,
                fetched_events: vec![(forged_id, now + 86_400)],
            },
            // Authenticated event advances normally; unauthenticated higher event ignored.
            PendingRelayCursorCandidate {
                group_id: "g-ok".to_string(),
                norm_relay: "wss://relay.a".to_string(),
                prev_cursor: now - 100,
                fetched_events: vec![(auth_id, now - 10), (forged_id, now + 10_000)],
            },
            // Authenticated event with future clock skew is clamped to `now + 300`.
            PendingRelayCursorCandidate {
                group_id: "g-skew".to_string(),
                norm_relay: "wss://relay.a".to_string(),
                prev_cursor: now - 100,
                fetched_events: vec![(skewed_auth_id, now + 50_000)],
            },
            // Failed group never advances cursor.
            PendingRelayCursorCandidate {
                group_id: "g-failed".to_string(),
                norm_relay: "wss://relay.a".to_string(),
                prev_cursor: now - 100,
                fetched_events: vec![(auth_id, now - 5)],
            },
        ];

        let mut failed = HashSet::new();
        failed.insert("g-failed".to_string());

        let updates =
            compute_authenticated_cursor_updates(healed, candidates, &auth_set, &failed, now);
        assert_eq!(
            updates,
            vec![
                ("g-healed".to_string(), "wss://relay.a".to_string(), now + 300),
                ("g-ok".to_string(), "wss://relay.a".to_string(), now - 10),
                ("g-skew".to_string(), "wss://relay.a".to_string(), now + 300),
            ]
        );
    }

    #[test]
    fn p1_31_nip77_bypasses_recovery_and_rejects_disconnect_or_missing_received_ids() {
        assert!(!should_use_nip77(true, true));
        assert!(should_use_nip77(false, true));
        assert!(!should_use_nip77(false, false));

        assert!(nip77_provenance_complete(true, true, true, true));
        // Relay disconnect must mark NIP-77 incomplete so streaming fallback runs.
        assert!(!nip77_provenance_complete(true, false, true, true));
        // DB query error or unmaterialized `nostr-ndb` received IDs must mark incomplete.
        assert!(!nip77_provenance_complete(true, true, false, true));
        assert!(!nip77_provenance_complete(true, true, true, false));
        assert!(!nip77_provenance_complete(false, true, true, true));
    }

    #[test]
    fn p2_40_should_sync_group_skips_pending_confirmation_disbanded_and_quarantined() {
        let active = test_group_summary(false, GroupLifecycle::Active, None);
        assert!(should_sync_group(&active));

        let pending = test_group_summary(true, GroupLifecycle::Active, None);
        assert!(
            !should_sync_group(&pending),
            "pending_confirmation groups must not NIP-11 probe or dial untrusted relays"
        );

        let disbanded = test_group_summary(false, GroupLifecycle::Disbanded, None);
        assert!(!should_sync_group(&disbanded));

        let quarantined = test_group_summary(
            false,
            GroupLifecycle::Active,
            Some("fork_quarantine".to_string()),
        );
        assert!(!should_sync_group(&quarantined));
    }
}

