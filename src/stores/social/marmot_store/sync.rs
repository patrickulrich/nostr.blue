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

pub(super) async fn sync_group_messages_subset(
    only_groups: Option<&[String]>,
    recovery_resync: bool,
) -> Result<usize, String> {
    let session_gen = auth_store::session_generation();
    let groups: Vec<MarmotGroupSummary> = MARMOT_GROUPS
        .peek()
        .iter()
        .filter(|g| {
            only_groups
                .is_none_or(|list| list.iter().any(|id| id == &g.mls_group_id_hex))
        })
        .cloned()
        .collect();
    if groups.is_empty() {
        return Ok(0);
    }
    let client = nostr_client::get_client().ok_or_else(|| "Client not initialized".to_string())?;
    let pubkey_hex = active_pubkey_hex().ok();

    let mut cursor_map: HashMap<(String, String), u64> =
        match call_marmot_engine(MarmotWorkerRequest::GetGroupSyncCursors).await {
            Ok(MarmotWorkerResponse::GroupSyncCursors { cursors }) => cursors
                .into_iter()
                .map(|(gid, r, ts)| ((gid, r), ts))
                .collect(),
            _ => HashMap::new(),
        };

    let mut all_events: Vec<Event> = Vec::new();
    let mut seen_fetch_ids: HashSet<nostr::event::EventId> = HashSet::new();
    let mut cursor_updates: Vec<(String, String, u64)> = Vec::new();
    let default_relays = fallback_group_relays();

    for group in &groups {
        if !auth_store::session_current(session_gen) {
            return Ok(0);
        }
        // Keep removed (non-disbanded) groups synced so canonical branch
        // selection (`LocalGroupCopyRestored`) can restore active membership.
        if group.lifecycle == GroupLifecycle::Disbanded || group.quarantined_reason.is_some() {
            continue;
        }
        let target_relays = if group.relays.is_empty() {
            default_relays.clone()
        } else {
            group.relays.clone()
        };
        for r in &target_relays {
            crate::services::admission_policy::record_relay_purpose(
                r,
                crate::services::admission_policy::AuthRelayPurpose::MarmotGroup,
            );
        }
        relay::nip11_info::ensure_nip11_for(target_relays.clone());
        let connected_urls =
            relay::coverage::ensure_gossip_relays_connected(&client, &target_relays).await;
        if !auth_store::session_current(session_gen) {
            return Ok(0);
        }
        if connected_urls.is_empty() {
            continue;
        }
        let mut route_h_tags: Vec<String> = Vec::with_capacity(1 + group.past_nostr_group_ids.len());
        if !group.nostr_group_id_hex.is_empty() {
            route_h_tags.push(group.nostr_group_id_hex.clone());
        }
        for past_h in &group.past_nostr_group_ids {
            if !past_h.is_empty() && !route_h_tags.contains(past_h) {
                route_h_tags.push(past_h.clone());
            }
        }
        if route_h_tags.is_empty() {
            continue;
        }

        for parsed_relay in connected_urls {
            if !auth_store::session_current(session_gen) {
                return Ok(0);
            }
            let relay_str = parsed_relay.to_string();
            let norm_relay = relay_str.trim_end_matches('/').to_ascii_lowercase();
            let cursor_key = (group.mls_group_id_hex.clone(), norm_relay.clone());
            let prev_cursor = cursor_map.get(&cursor_key).copied();
            // On recovery resync, bypass stale high-water cursors so missed
            // commits/events prior to the cursor are actually re-fetched.
            let since_ts = if recovery_resync {
                None
            } else {
                prev_cursor.map(|c| Timestamp::from(c.saturating_sub(SYNC_CURSOR_OVERLAP_SECS)))
            };

            let mut max_seen_ts = prev_cursor.unwrap_or(0);
            let mut synced_via_nip77 = false;
            let mut relay_fetch_complete = false;

            // 1. Prefer NIP-77 Negentropy down-sync with per-relay provenance
            //    so `max_seen_ts` advances strictly from events actually
            //    received from THIS relay and `mark_nip77_unsupported` triggers
            //    only on typed `ErrorKind::Unsupported` / `NEG-ERR unsupported:`.
            if relay::nip11_info::supports_nip77(&parsed_relay) {
                let mut neg_filter = Filter::new()
                    .kind(Kind::MlsGroupMessage)
                    .custom_tags(SingleLetterTag::LOWERCASE_H, route_h_tags.clone());
                if let Some(since) = since_ts {
                    neg_filter = neg_filter.since(since);
                }
                let opts = nostr_sdk::relay::SyncOptions::new()
                    .direction(nostr_sdk::relay::SyncDirection::Down)
                    .initial_timeout(Duration::from_secs(8));
                match nostr_client::sync_filter_with_relays_provenance(
                    &client,
                    neg_filter,
                    vec![parsed_relay.clone()],
                    opts,
                    1,
                )
                .await
                {
                    Ok(outcomes) => {
                        if let Some((_, prov)) = outcomes.into_iter().next() {
                            if !prov.received_ids.is_empty() {
                                let ids_filter =
                                    Filter::new().ids(prov.received_ids.iter().copied());
                                match client.database().query(ids_filter).await {
                                    Ok(db_events) => {
                                        for ev in db_events {
                                            if prov.completed {
                                                max_seen_ts =
                                                    max_seen_ts.max(ev.created_at.as_secs());
                                            }
                                            if seen_fetch_ids.insert(ev.id) {
                                                all_events.push(ev);
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        log::warn!(
                                            "Local DB id-query after NIP-77 sync failed for group {} on {relay_str}: {e}",
                                            group.name
                                        );
                                    }
                                }
                            }
                            if prov.completed {
                                synced_via_nip77 = true;
                                relay_fetch_complete = true;
                            } else if prov.unsupported {
                                relay::nip11_info::mark_nip77_unsupported(&relay_str);
                            }
                        }
                    }
                    Err(e) => {
                        log::debug!("NIP-77 sync preflight failed for {relay_str}: {e}");
                    }
                }
            }

            // 2. Fallback (or standard) per-(group, relay) cursor-paginated
            //    REQ with 500-event clamp detection (`RELAY_REPLAY_PAGE_LIMIT`).
            if !synced_via_nip77 {
                let page_limit = relay::nip11_info::effective_max_limit(&parsed_relay)
                    .map(|l| l.clamp(50, RELAY_REPLAY_PAGE_LIMIT))
                    .unwrap_or(RELAY_REPLAY_PAGE_LIMIT);
                let mut until_ts: Option<Timestamp> = None;
                let mut seen_page_ids: HashSet<nostr::event::EventId> = HashSet::new();
                let mut fetch_errored = false;
                let mut reached_end = false;
                for _page in 0..MAX_SYNC_PAGES_PER_GROUP {
                    if !auth_store::session_current(session_gen) {
                        return Ok(0);
                    }
                    let mut filter = Filter::new()
                        .kind(Kind::MlsGroupMessage)
                        .custom_tags(SingleLetterTag::LOWERCASE_H, route_h_tags.clone())
                        .limit(page_limit);
                    if let Some(since) = since_ts {
                        filter = filter.since(since);
                    }
                    if let Some(u) = until_ts {
                        filter = filter.until(u);
                    }

                    match relay::connection::fetch_events_from_relays(
                        &client,
                        filter,
                        vec![relay_str.clone()],
                        Duration::from_secs(10),
                    )
                    .await
                    {
                        Ok(events) => {
                            if !auth_store::session_current(session_gen) {
                                return Ok(0);
                            }
                            let page_len = events.len();
                            let mut min_ts: Option<Timestamp> = None;
                            let mut new_in_page = 0usize;
                            for ev in events {
                                max_seen_ts = max_seen_ts.max(ev.created_at.as_secs());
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
                            // Detect relay page clamping (either `page_limit` or 500-event hard cap).
                            if page_len < page_limit && page_len < RELAY_REPLAY_PAGE_LIMIT {
                                reached_end = true;
                                break;
                            }
                            let Some(oldest) = min_ts else {
                                reached_end = true;
                                break;
                            };
                            if let Some(since) = since_ts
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
                        Err(e) => {
                            log::warn!(
                                "Failed to sync kind-445 events for group {} on {relay_str}: {e}",
                                group.name
                            );
                            fetch_errored = true;
                            break;
                        }
                    }
                }
                relay_fetch_complete = !fetch_errored && reached_end;
            }

            if relay_fetch_complete && max_seen_ts > prev_cursor.unwrap_or(0) {
                cursor_map.insert(cursor_key, max_seen_ts);
                cursor_updates.push((group.mls_group_id_hex.clone(), norm_relay, max_seen_ts));
            }
        }
    }

    let ingest = process_incoming_group_events_locked(
        all_events,
        false,
        recovery_resync,
        session_gen,
    )
    .await;

    // Never advance high-water cursors for groups whose ingestion or persistence
    // encountered an error/retryable failure.
    if ingest.failed_groups.contains("__unknown__") {
        cursor_updates.clear();
    } else if !ingest.failed_groups.is_empty() {
        cursor_updates.retain(|(gid, _, _)| !ingest.failed_groups.contains(gid));
    }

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

