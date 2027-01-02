use super::*;

/// Inspect a peer's published KeyPackages (`kind 30443` / fallback `443`) using
/// MDK TLS `key_package_metadata` parsing + NIP-09 `kind 5` deletion filtering
/// and summarize device/post-quantum readiness for the composer UI.
pub async fn fetch_peer_kp_status(pubkey_hex: &str) -> Result<MarmotPeerKpStatus, String> {
    let pk = PublicKey::parse(pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let client = nostr_client::get_client().ok_or_else(|| "Client not initialized".to_string())?;
    let now = timestamp::now_secs();
    let (kp_events, deletion_events, lookup_incomplete) =
        fetch_peer_key_packages_raw(&client, pk).await;
    let inspected = match call_marmot_engine(MarmotWorkerRequest::InspectPeerKeyPackages {
        candidates: kp_events,
        deletion_events,
        now_secs: now,
    })
    .await?
    {
        MarmotWorkerResponse::InspectedPeerKeyPackages(summary) => summary,
        _ => return Err("Unexpected response from Marmot InspectPeerKeyPackages".to_string()),
    };
    let availability = if inspected.valid_count > 0 {
        PeerKpAvailability::Ready
    } else if lookup_incomplete {
        PeerKpAvailability::LookupIncomplete
    } else if inspected.legacy_or_obsolete_count > 0 {
        PeerKpAvailability::ObsoleteOnly
    } else if inspected.incompatible_count > 0 {
        PeerKpAvailability::Incompatible
    } else {
        PeerKpAvailability::NotFound
    };
    Ok(MarmotPeerKpStatus {
        pubkey_hex: pk.to_hex(),
        valid_count: inspected.valid_count,
        has_post_quantum: inspected.has_post_quantum,
        has_classical: inspected.has_classical,
        device_count: inspected.device_count,
        all_devices_pq: inspected.all_devices_pq,
        availability,
    })
}
pub(super) async fn apply_drained_effects(
    pubkey_hex: &str,
    effects: MarmotDrainedEffects,
    notify_live: bool,
    session_gen: u64,
) {
    if !auth_store::session_current(session_gen) {
        return;
    }

    // Evict transport IDs released via `TransportObjectResourceRefused` so
    // history resync can re-deliver them into MDK once buffer pressure clears.
    if !effects.released_transport_ids.is_empty()
        && let Ok(mut seen) = seen_events_lock().lock()
    {
        for id in &effects.released_transport_ids {
            seen.remove(id);
        }
    }

    let mut changed_messages: Vec<DecryptedMarmotMessage> = Vec::new();

    // 1. Apply fork-selection invalidations on application messages and system rows.
    if !effects.app_invalidations.is_empty() || !effects.system_invalidations.is_empty() {
        let store = MARMOT_MESSAGES.resolve();
        let mut dirty_gids: HashSet<String> = HashSet::new();
        for inv in &effects.app_invalidations {
            dirty_gids.insert(inv.mls_group_id_hex.clone());
        }
        for inv in &effects.system_invalidations {
            dirty_gids.insert(inv.mls_group_id_hex.clone());
        }
        for gid in dirty_gids {
            if let Some(mut msgs) = store.peek_entry(&gid) {
                let mut modified = false;
                for m in &mut msgs {
                    if effects.app_invalidations.iter().any(|inv| {
                        inv.mls_group_id_hex == gid && inv.outer_event_id_hex == m.outer_event_id
                    }) && !m.invalidated
                    {
                        m.invalidated = true;
                        modified = true;
                        changed_messages.push(m.clone());
                    }
                    if let Some(ref commit_id) = m.origin_commit_id
                        && let Some(sys_inv) = effects.system_invalidations.iter().rev().find(|s| {
                            s.mls_group_id_hex == gid && s.commit_id_hex == *commit_id
                        })
                    {
                        let should_be_invalidated = !sys_inv.restored;
                        if m.invalidated != should_be_invalidated {
                            m.invalidated = should_be_invalidated;
                            modified = true;
                            changed_messages.push(m.clone());
                        }
                    }
                }
                if modified {
                    store.insert_entry(gid, msgs);
                    bump_marmot_messages_revision();
                }
            }
        }
    }

    // 2. Append decrypted application messages & synthesized kind-1210 system rows.
    if !effects.messages.is_empty() {
        let active_gid = ACTIVE_MLS_GROUP.peek().clone();
        let groups_snapshot = MARMOT_GROUPS.peek().clone();
        let mut active_groups_touched: HashSet<String> = HashSet::new();
        // Per-group latest inbound alert `(event_id, sender_pubkey_hex, created_at)`
        // so simultaneous activity in multiple groups never drops notifications
        // and canonical event IDs never collide within the same second.
        let mut notify_chat_by_group: HashMap<String, (String, String, u64)> = HashMap::new();
        let mut notify_calendar_by_group: HashMap<String, (String, String, u64)> = HashMap::new();

        for msg in effects.messages {
            // Handle opened Blossom overflow `kind 473` history delivery descriptors
            // emitted by the device-group control handler without polluting chat timelines.
            if msg.kind == 473
                && msg
                    .tags
                    .iter()
                    .any(|t| t.first().map(String::as_str) == Some("nb_blossom_history"))
            {
                let dg_gid = msg.mls_group_id_hex.clone();
                let desc_json = msg.content.clone();
                let pk_owned = pubkey_hex.to_string();
                platform_spawn::spawn_forever_catch_unwind(
                    "marmot_blossom_history_fetch",
                    async move {
                        if !auth_store::session_current(session_gen) {
                            return;
                        }
                        if let Err(e) = fetch_and_open_blossom_history_delivery(
                            &pk_owned,
                            &dg_gid,
                            &desc_json,
                            session_gen,
                        )
                        .await
                        {
                            log::warn!("Blossom kind-473 history delivery fetch failed: {e}");
                        }
                    },
                );
                continue;
            }
            let gid = msg.mls_group_id_hex.clone();
            let is_inbound = !pubkey_hex.is_empty()
                && !msg.sender_pubkey_hex.eq_ignore_ascii_case(pubkey_hex);
            let is_notifiable_chat = matches!(
                msg.kind,
                KIND_INNER_CHAT_RUMOR | KIND_INNER_THREAD_REPLY | KIND_INNER_POLL
            );
            let is_calendar = matches!(
                msg.kind,
                nostrblue_protocol::nip52::KIND_DATE_CALENDAR_EVENT
                    | nostrblue_protocol::nip52::KIND_TIME_CALENDAR_EVENT
            );
            let mentions_us = msg.tags.iter().any(|t| {
                t.first().map(String::as_str) == Some("p")
                    && t.get(1)
                        .is_some_and(|v| v.eq_ignore_ascii_case(pubkey_hex))
            });
            let is_pending_group = is_group_pending_in_slice(&groups_snapshot, &gid);
            if let Ok(mut seen) = seen_events_lock().lock() {
                seen.insert(msg.event_id.clone());
                if !msg.outer_event_id.is_empty() {
                    seen.insert(msg.outer_event_id.clone());
                }
            }
            let event_id_for_alert = msg.event_id.clone();
            let sender_for_alert = msg.sender_pubkey_hex.clone();
            let created_at_for_alert = msg.created_at;
            if append_decrypted_message(msg.clone()) {
                changed_messages.push(msg);
                if active_gid.as_deref() == Some(gid.as_str()) && !is_pending_group {
                    active_groups_touched.insert(gid);
                } else if notify_live && is_inbound && !is_pending_group {
                    let room_key = dms::mls_read_key(&gid);
                    let archived = dms::is_room_archived_peek(&room_key);
                    let mode = dms::room_notification_mode_peek(&room_key);
                    let allow_alert = !archived
                        && match mode {
                            ChatNotificationMode::All => true,
                            ChatNotificationMode::MentionsOnly => mentions_us,
                            ChatNotificationMode::Muted => false,
                        };
                    if allow_alert {
                        if is_calendar {
                            notify_calendar_by_group.insert(
                                gid,
                                (event_id_for_alert, sender_for_alert, created_at_for_alert),
                            );
                        } else if is_notifiable_chat {
                            notify_chat_by_group.insert(
                                gid,
                                (event_id_for_alert, sender_for_alert, created_at_for_alert),
                            );
                        }
                    }
                }
            }
        }

        for gid in active_groups_touched {
            dms::mark_mls_group_read(&gid);
        }

        for (target_gid, (event_id, sender_pk, created_at)) in notify_calendar_by_group {
            let route = format!("/marmot/{target_gid}");
            let author_opt = (!sender_pk.is_empty()).then_some(sender_pk.as_str());
            crate::stores::ui::notifications::dispatch_category_os_alert(
                nostrblue_protocol::notification_policy::AlertCategory::Calendar,
                os_notify::NotifyKind::Calendar,
                &format!("mls-cal-{event_id}"),
                author_opt,
                Some(&target_gid),
                created_at.max(1),
                None,
                "New private group event",
                "An event was scheduled in an encrypted MLS group",
                Some(&route),
                false,
                true,
                false,
            );
        }
        for (target_gid, (event_id, sender_pk, created_at)) in notify_chat_by_group {
            let route = format!("/marmot/{target_gid}");
            let author_opt = (!sender_pk.is_empty()).then_some(sender_pk.as_str());
            crate::stores::ui::notifications::dispatch_category_os_alert(
                nostrblue_protocol::notification_policy::AlertCategory::DirectMessage,
                os_notify::NotifyKind::DirectMessage,
                &format!("mls-dm-{event_id}"),
                author_opt,
                Some(&target_gid),
                created_at.max(1),
                None,
                "New encrypted group message",
                "You received a message in an encrypted group",
                Some(&route),
                false,
                true,
                false,
            );
        }
    }

    // 2b. Clear local archive standing ONLY for explicit consented rejoins.
    for unarchive_gid in effects.unarchive_group_ids {
        let room_key = dms::mls_read_key(&unarchive_gid);
        dms::set_room_archived(&room_key, false);
    }

    let messages_persisted = if !changed_messages.is_empty() {
        match persist_messages_change(pubkey_hex, changed_messages, None, None, None).await {
            Ok(()) => true,
            Err(e) => {
                log::error!("Failed persisting decrypted Marmot messages: {e}");
                false
            }
        }
    } else {
        true
    };

    // Acknowledge durable MDK `pending_application_events` ONLY after the host
    // has durably persisted every decrypted message / join row they produced.
    if messages_persisted
        && !effects.pending_app_event_ids.is_empty()
        && auth_store::session_current(session_gen)
    {
        match call_marmot_engine(MarmotWorkerRequest::AcknowledgePendingApplicationEvents {
            ids: effects.pending_app_event_ids,
        })
        .await
        {
            Ok(MarmotWorkerResponse::Mutation(m)) => {
                if let Err(e) = commit_partition_ops(pubkey_hex, &m.partition_ops).await {
                    log::error!(
                        "Failed persisting AcknowledgePendingApplicationEvents: {e}"
                    );
                }
            }
            Ok(_) => {
                log::warn!("Unexpected response from Marmot AcknowledgePendingApplicationEvents");
            }
            Err(e) => {
                log::warn!("Marmot AcknowledgePendingApplicationEvents failed: {e}");
            }
        }
    }

    // 3. Dispatch MDK auto-proposals (e.g., re-proposed SelfRemove).
    for prop in effects.auto_proposals {
        let mut relays = prop.group_relays;
        if relays.is_empty() {
            relays = fallback_group_relays();
        }
        let _ = publish_queue::enqueue_targeted(
            prop.proposal_event,
            QueueEventType::Group,
            relays,
            HashMap::new(),
        )
        .await;
    }

    // 3b. Dispatch protocol-level auto application messages (`460` private KP
    //     hand-off, `461` sibling Welcome, `463` ReInit KP offer).
    //     `461` sibling Welcomes require confirmed relay publication BEFORE
    //     calling `MarkSiblingWelcomeDelivered` (or `MarkSiblingWelcomeSendFailed`
    //     on publish failure so MDK immediately re-arms retry).
    let mut sibling_carriers: HashMap<
        String,
        nostrblue_protocol::marmot_types::MarmotSiblingWelcomeCarrierRef,
    > = effects
        .auto_sibling_welcome_carriers
        .into_iter()
        .map(|c| (c.outer_event_id_hex.clone(), c))
        .collect();
    for (outer_ev, mut relays) in effects.auto_app_messages {
        if relays.is_empty() {
            relays = fallback_group_relays();
        }
        let outer_id_hex = outer_ev.id.to_hex();
        if let Some(carrier_ref) = sibling_carriers.remove(&outer_id_hex) {
            let pk = pubkey_hex.to_string();
            platform_spawn::spawn_forever_catch_unwind("marmot_sibling_welcome_publish", async move {
                if !auth_store::session_current(session_gen) {
                    return;
                }
                let accepted = nostr_client::send_presigned_event_confirmed_classified(
                    outer_ev,
                    relays,
                    Duration::from_secs(10),
                    Duration::from_secs(10),
                    true,
                )
                .await
                .is_ok_and(|r| r.any_accepted());
                if !auth_store::session_current(session_gen) {
                    return;
                }
                if accepted {
                    if let Ok(mut seen) = seen_events_lock().lock() {
                        seen.insert(outer_id_hex);
                    }
                    match call_marmot_engine(MarmotWorkerRequest::MarkSiblingWelcomeDelivered {
                        owed_id_hex: carrier_ref.owed_id_hex,
                        carrier_hex: carrier_ref.carrier_hex,
                    })
                    .await
                    {
                        Ok(MarmotWorkerResponse::Mutation(m)) => {
                            SIBLING_WELCOME_RETRY_ATTEMPTS.store(0, Ordering::Relaxed);
                            if let Err(e) = commit_partition_ops(&pk, &m.partition_ops).await {
                                log::error!(
                                    "Failed persisting MarkSiblingWelcomeDelivered: {e}"
                                );
                            }
                        }
                        Ok(_) => {
                            log::warn!("Unexpected response from Marmot MarkSiblingWelcomeDelivered");
                        }
                        Err(e) => {
                            log::warn!("Marmot MarkSiblingWelcomeDelivered failed: {e}");
                        }
                    }
                } else {
                    match call_marmot_engine(MarmotWorkerRequest::MarkSiblingWelcomeSendFailed {
                        owed_id_hex: carrier_ref.owed_id_hex,
                        carrier_hex: carrier_ref.carrier_hex,
                    })
                    .await
                    {
                        Ok(MarmotWorkerResponse::Mutation(m)) => {
                            if let Err(e) = commit_partition_ops(&pk, &m.partition_ops).await {
                                log::error!(
                                    "Failed persisting MarkSiblingWelcomeSendFailed: {e}"
                                );
                            }
                            arm_sibling_welcome_retry_timer(session_gen);
                        }
                        Ok(_) => {
                            log::warn!("Unexpected response from Marmot MarkSiblingWelcomeSendFailed");
                        }
                        Err(e) => {
                            log::warn!("Marmot MarkSiblingWelcomeSendFailed failed: {e}");
                        }
                    }
                }
            });
        } else {
            if let Ok(mut seen) = seen_events_lock().lock() {
                seen.insert(outer_id_hex);
            }
            let _ = publish_queue::enqueue_targeted(
                outer_ev,
                QueueEventType::Group,
                relays,
                HashMap::new(),
            )
            .await;
        }
    }

    // 4. Dispatch MDK auto-publishes (SelfRemove auto-commits, Disband, StepDown) in background.
    for ap in effects.auto_publishes {
        let pk = pubkey_hex.to_string();
        platform_spawn::spawn_forever_catch_unwind("marmot_auto_publish", async move {
            if !auth_store::session_current(session_gen) {
                return;
            }
            let gid = ap.mls_group_id_hex.clone();
            let lock = group_commit_lock(&gid);
            let _guard = lock.lock().await;
            if !auth_store::session_current(session_gen) {
                return;
            }
            let mut relays = ap.group_relays;
            if relays.is_empty() {
                relays = fallback_group_relays();
            }
            if let Ok(Some(_summary)) = publish_staged_commit_classified(
                &pk,
                &gid,
                ap.pending_ref,
                ap.commit_event,
                relays,
                ap.welcomes,
                &HashMap::new(),
                session_gen,
            )
            .await
            {
                // Confirmed & drained inside `publish_staged_commit_classified`.
            }
        });
    }

    // 5. Log structured alerts, project into O(1) `MARMOT_GROUP_ALERTS`, and
    //    trigger targeted resyncs when MDK signals `PendingCommitRecovered`,
    //    `GroupHydrationRecovered`, or `TransportObjectResourceRefused`.
    for alert in effects.group_alerts {
        log::warn!(
            "Marmot group {} alert [{}]: {}",
            alert.mls_group_id_hex,
            alert.kind,
            alert.detail
        );
        push_group_alert(alert);
    }
    if !effects.needs_resync_group_ids.is_empty() {
        let resync_gids = effects.needs_resync_group_ids;
        platform_spawn::spawn_forever_catch_unwind("marmot_recovery_resync", async move {
            if !auth_store::session_current(session_gen) {
                return;
            }
            let _ = sync_group_messages_subset(Some(&resync_gids), true).await;
        });
    }

    // 6. Arm per-group convergence timers for groups with buffered/forked state.
    for gid in effects.pending_convergence_groups {
        arm_convergence_timer(pubkey_hex.to_string(), gid, session_gen);
    }

    if effects.peer_pq_key_alerts_changed {
        spawn_refresh_peer_pq_key_alerts(session_gen);
    }

    // 7. On fresh Welcome join, refresh KeyPackage lifecycle health & trigger
    //    post-join sync + MDK-aligned maintenance pass (replacing ad-hoc 10-30s SelfUpdate).
    //    If a freshly joined group is a `0x800e` Device Group, also run an immediate
    //    `SelfUpdate` so the new device's first Commit marks its device link `Made`.
    if !effects.joined_group_ids.is_empty() {
        let joined_device_groups: Vec<String> = MARMOT_GROUPS
            .peek()
            .iter()
            .filter(|g| g.is_device_group && effects.joined_group_ids.contains(&g.mls_group_id_hex))
            .map(|g| g.mls_group_id_hex.clone())
            .collect();
        platform_spawn::spawn_forever_catch_unwind("marmot_post_join_sync", async move {
            if !auth_store::session_current(session_gen) {
                return;
            }
            let _ = sync_group_messages().await;
            for dg_id in joined_device_groups {
                if !auth_store::session_current(session_gen) {
                    return;
                }
                if let Err(e) = rotate_group_keys(&dg_id).await {
                    log::warn!("Device group initial SelfUpdate for {dg_id} deferred: {e}");
                }
            }
            run_maintenance_pass_if_due(session_gen, true).await;
            // Canonical 5–25s anti-correlation jitter before replacing a
            // post-Welcome consumed KeyPackage.
            let mut rnd = [0u8; 8];
            let jitter_secs = if getrandom::getrandom(&mut rnd).is_ok() {
                5u64 + (u64::from_le_bytes(rnd) % 21)
            } else {
                12u64
            };
            crate::platform::timer::sleep(Duration::from_secs(jitter_secs)).await;
            if !auth_store::session_current(session_gen) {
                return;
            }
            if let Err(e) = ensure_key_package_published().await {
                log::warn!("Post-Welcome KeyPackage lifecycle refresh failed: {e}");
            }
        });
    }

    // 8. Execute Phase 2 of any settled `0x8010` ReInit where this device is
    //    `primary_creator` (creates Epoch-1 successor `G_new` and fans out Welcomes).
    for old_gid in effects.owed_reinit_phase2_group_ids {
        platform_spawn::spawn_forever_catch_unwind("marmot_reinit_phase2", async move {
            if !auth_store::session_current(session_gen) {
                return;
            }
            if let Err(e) = complete_reinit_phase2(&old_gid).await {
                log::warn!("Marmot ReInit Phase 2 for {old_gid} failed: {e}");
            }
        });
    }

    // 9. Complete any admitted `kind 461` sibling Welcomes carrying a `0xF2E1`
    //    external ratchet-tree reference via unauthenticated Blossom download.
    for sib in effects.pending_sibling_ratchet_tree_joins {
        let pk = pubkey_hex.to_string();
        platform_spawn::spawn_forever_catch_unwind("marmot_sibling_rt_join", async move {
            if !auth_store::session_current(session_gen) {
                return;
            }
            // Background automatic sibling `0xF2E1` fetches strictly contact
            // trusted Blossom servers only (`allow_untrusted_hosts = false`).
            let trusted_servers = trusted_blossom_servers_for_group(None);
            let blob_b64 = match download_ratchet_tree_blob_with_policy(
                &sib.ratchet_tree_urls,
                Some(&sib.ratchet_tree_sha256_hex),
                &trusted_servers,
                false,
            )
            .await
            {
                Ok(b64) => b64,
                Err(e) => {
                    log::warn!(
                        "Sibling Welcome {} 0xF2E1 ratchet-tree download failed: {e}",
                        sib.message_id_hex
                    );
                    return;
                }
            };
            if !auth_store::session_current(session_gen) {
                return;
            }
            match call_marmot_engine(MarmotWorkerRequest::CompleteSiblingRatchetTreeJoin {
                message_id_hex: sib.message_id_hex.clone(),
                ratchet_tree_blob_b64: blob_b64,
                now_secs: timestamp::now_secs(),
            })
            .await
            {
                Ok(MarmotWorkerResponse::Mutation(m)) => {
                    if !auth_store::session_current(session_gen) {
                        return;
                    }
                    if let Err(e) = commit_partition_ops(&pk, &m.partition_ops).await {
                        log::error!(
                            "Failed persisting CompleteSiblingRatchetTreeJoin for {}: {e}",
                            sib.message_id_hex
                        );
                        return;
                    }
                    if let Some(groups) = m.groups {
                        refresh_group_signal(groups);
                    }
                    Box::pin(apply_drained_effects(&pk, m.effects, notify_live, session_gen)).await;
                }
                Ok(_) => {
                    log::warn!("Unexpected response from Marmot CompleteSiblingRatchetTreeJoin");
                }
                Err(e) => {
                    log::warn!(
                        "Marmot CompleteSiblingRatchetTreeJoin failed for {}: {e}",
                        sib.message_id_hex
                    );
                }
            }
        });
    }

    // 10. Project `kind 1159` automatic group rejoin statuses and deliver
    //     outbound NIP-59 `kind 1159` recovery rumors (`Request` / `Challenge` / `Grant`).
    if !effects.rejoin_statuses.is_empty() {
        project_rejoin_statuses(&effects.rejoin_statuses);
    }
    if !effects.outbound_recovery_rumors.is_empty() {
        let rumors = effects.outbound_recovery_rumors;
        platform_spawn::spawn_forever_catch_unwind("marmot_recovery_rumors", async move {
            if auth_store::session_current(session_gen) {
                dispatch_outbound_recovery_rumors(rumors, session_gen).await;
            }
        });
    }

    // 11. Project imported `kind 473` history provenance batches.
    if !effects.imported_history_batches.is_empty() {
        project_imported_history_batches(&effects.imported_history_batches);
    }

    // 12. Bridge winning sibling `kind 475` small-state updates into local
    //     read cursors, pins/mutes/archives, and pending invitations.
    if !effects.applied_small_state_updates.is_empty() {
        let updates = effects.applied_small_state_updates;
        platform_spawn::spawn_forever_catch_unwind("marmot_small_state_bridge", async move {
            apply_small_state_updates_to_host(updates, session_gen).await;
        });
    }

    // 13. Complete two-phase `kind 478` account PQ seed adoption via main-thread
    //     `kind 490` proof signing (`BlueSigner`) -> `ApplyPqSeedProofs`.
    if !effects.needs_pq_proof_resign.is_empty() {
        let pk = pubkey_hex.to_string();
        let unsigned = effects.needs_pq_proof_resign;
        let created_at = effects.pq_proof_resign_created_at;
        platform_spawn::spawn_forever_catch_unwind("marmot_pq_seed_resign", async move {
            sign_and_apply_pq_seed_proofs(pk, unsigned, created_at, session_gen).await;
        });
    }

    // 14. Refresh sign-in / compromise alerts when state changed.
    if effects.sign_in_alerts_changed {
        platform_spawn::spawn_forever_catch_unwind("marmot_sign_in_alerts_refresh", async move {
            refresh_sign_in_alerts_store(session_gen).await;
        });
    }

    // 15. Project MIP-05 `marmot-push-v2` per-group gossip statuses.
    if !effects.push_gossip_statuses.is_empty() {
        project_push_gossip_statuses(&effects.push_gossip_statuses);
    }
}

/// Spawn anonymous non-NIP-42 MIP-05 `kind 446` trigger gift-wrap delivery for
/// all verified peer push tokens in `mls_group_id_hex`.
pub(super) fn spawn_dispatch_mip05_group_triggers(mls_group_id_hex: String, session_gen: u64) {
    platform_spawn::spawn_forever_catch_unwind("marmot_mip05_triggers", async move {
        if !auth_store::session_current(session_gen) {
            return;
        }
        let Ok(MarmotWorkerResponse::PushV2GroupTriggerBatches { batches }) = call_marmot_engine(
            MarmotWorkerRequest::PushV2BuildGroupTriggers {
                mls_group_id_hex: mls_group_id_hex.clone(),
                now_secs: timestamp::now_secs(),
            },
        )
        .await
        else {
            return;
        };
        for batch in batches {
            if !auth_store::session_current(session_gen) {
                return;
            }
            if batch.gift_wrap_events.is_empty() {
                continue;
            }
            if let Err(err) = crate::services::push_notifications::publish_mip05_trigger_gift_wraps(
                &batch.server_pubkey_hex,
                batch.relay_hint.as_deref(),
                &batch.gift_wrap_events,
            )
            .await
            {
                log::debug!(
                    "MIP-05 anonymous trigger batch for group {} server {} failed: {err}",
                    mls_group_id_hex,
                    &batch.server_pubkey_hex[..batch.server_pubkey_hex.len().min(8)]
                );
            }
        }
    });
}

/// Configure or disable this device's MIP-05 `marmot-push-v2` registration and
/// broadcast `kind 447` announces or `kind 449` removals across accepted groups.
#[allow(clippy::too_many_arguments)]
pub async fn configure_mip05_push_device(
    enabled: bool,
    platform: String,
    token_utf8: String,
    server_pubkey_hex: String,
    server_kem_pk_hex: String,
    relay_hint: Option<String>,
) -> Result<(), String> {
    if !auth_store::is_authenticated()
        || !dms::is_feed_enabled_peek(nostrblue_protocol::messaging_types::ChatFeedType::Marmot)
    {
        return Ok(());
    }
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let pubkey_hex = active_pubkey_hex()?;
    let mutation = match call_marmot_engine(MarmotWorkerRequest::PushV2SetLocalDeviceConfig {
        enabled,
        platform,
        token_utf8,
        server_pubkey_hex,
        server_kem_pk_hex,
        relay_hint,
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::Mutation(m) => *m,
        _ => return Err("Unexpected response from Marmot PushV2SetLocalDeviceConfig".to_string()),
    };
    commit_partition_ops(&pubkey_hex, &mutation.partition_ops).await?;
    apply_drained_effects(&pubkey_hex, mutation.effects, false, session_gen).await;
    Ok(())
}

/// Best-effort pre-sign-out / push-disable `kind 449` token removal broadcast
/// across all accepted Marmot groups (never blocks sign-out on errors).
pub async fn prepare_sign_out_push_removals() {
    let Ok(pubkey_hex) = active_pubkey_hex() else {
        return;
    };
    if !is_engine_loaded_for(&pubkey_hex) {
        return;
    }
    let session_gen = auth_store::session_generation();
    if let Ok(MarmotWorkerResponse::Mutation(m)) =
        call_marmot_engine(MarmotWorkerRequest::PushV2SetLocalDeviceConfig {
            enabled: false,
            platform: String::new(),
            token_utf8: String::new(),
            server_pubkey_hex: String::new(),
            server_kem_pk_hex: String::new(),
            relay_hint: None,
            now_secs: timestamp::now_secs(),
        })
        .await
    {
        let _ = commit_partition_ops(&pubkey_hex, &m.partition_ops).await;
        apply_drained_effects(&pubkey_hex, m.effects, false, session_gen).await;
    }
}

/// Publish a staged MLS Commit (`pending_ref`) via typed per-relay confirmation:
/// - Any relay `Accepted` → `ConfirmPublished` + deliver Welcomes.
/// - ALL relays deterministically `Rejected` → `PublishFailed` rollback.
/// - Any `Ambiguous` (`CompletionUnknown`) → perform a bounded relay read-back
///   (`Filter::new().id(commit_id).kind(Kind::MlsGroupMessage)`) before deciding
///   whether the commit landed (`ConfirmPublished`) or can safely roll back
///   (`PublishFailed`).
#[allow(clippy::too_many_arguments)]
pub(super) async fn publish_staged_commit_classified(
    pubkey_hex: &str,
    mls_group_id_hex: &str,
    pending_ref: u64,
    commit_event: Event,
    mut group_relays: Vec<String>,
    welcomes: Vec<MarmotOutboundWelcome>,
    inbox_overrides: &HashMap<String, Vec<String>>,
    session_gen: u64,
) -> Result<Option<MarmotGroupSummary>, String> {
    if group_relays.is_empty() {
        group_relays = fallback_group_relays();
    }
    let commit_event_id = commit_event.id;
    let commit_id_hex = commit_event_id.to_hex();
    let commit_event_for_unknown = commit_event.clone();

    for r in &group_relays {
        let upgraded = crate::utils::relay::upgrade_to_secure_relay_url(r);
        if relay::coverage::is_connectable_public_relay_url(&upgraded) {
            crate::services::admission_policy::record_relay_purpose(
                &upgraded,
                crate::services::admission_policy::AuthRelayPurpose::MarmotGroup,
            );
        }
    }

    let classified = nostr_client::send_presigned_event_confirmed_classified(
        commit_event,
        group_relays.clone(),
        Duration::from_secs(10),
        Duration::from_secs(10),
        true,
    )
    .await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed during MLS commit".to_string());
    }

    enum CommitDisposition {
        Confirmed {
            acked_relays: Vec<String>,
        },
        Rollback(String),
        Unknown {
            detail: String,
            failed_relays: Vec<(String, String, bool)>,
        },
    }

    let disposition = match classified {
        Ok(res) if res.any_accepted() => CommitDisposition::Confirmed {
            acked_relays: res.accepted_relays(),
        },
        Ok(res) if res.all_unexposed_failed_or_rejected() => {
            CommitDisposition::Rollback(res.summary_error())
        }
        Ok(res) => {
            // `CompletionUnknown` (at least one `PossiblyExposed` relay):
            // verify via bounded relay read-back; NEVER roll back if unconfirmed!
            let readback_found = verify_commit_present_on_relays(commit_event_id, &group_relays).await;
            if !auth_store::session_current(session_gen) {
                return Err("Account session changed during MLS commit read-back".to_string());
            }
            if readback_found {
                log::info!(
                    "MLS commit {commit_id_hex} recovered via relay read-back after uncertain publish"
                );
                CommitDisposition::Confirmed {
                    acked_relays: Vec::new(),
                }
            } else {
                let failed_relays: Vec<(String, String, bool)> = res
                    .per_relay
                    .iter()
                    .filter_map(|(url, outcome)| match outcome {
                        nostr_client::RelayDeliveryOutcome::Accepted => None,
                        nostr_client::RelayDeliveryOutcome::PossiblyExposed { reason } => {
                            Some((url.clone(), reason.clone(), true))
                        }
                        nostr_client::RelayDeliveryOutcome::Rejected { reason, .. }
                        | nostr_client::RelayDeliveryOutcome::UnexposedFailed { reason } => {
                            Some((url.clone(), reason.clone(), false))
                        }
                    })
                    .collect();
                CommitDisposition::Unknown {
                    detail: res.summary_error(),
                    failed_relays,
                }
            }
        }
        Err(e) => {
            // Pre-send validation/unblocked-target failure: zero wire frames left
            // the client, so rollback is sound.
            CommitDisposition::Rollback(e)
        }
    };

    match disposition {
        CommitDisposition::Confirmed { acked_relays } => {
            let needs_tail_replication =
                !group_relays.is_empty() && acked_relays.len() < group_relays.len();
            if let Ok(mut seen) = seen_events_lock().lock() {
                seen.insert(commit_id_hex);
            }
            let commit_res = match call_marmot_engine(MarmotWorkerRequest::ConfirmPublished {
                mls_group_id_hex: mls_group_id_hex.to_string(),
                pending_ref,
                acked_relays,
                target_relays: group_relays.clone(),
                commit_event: Some(commit_event_for_unknown),
                now_secs: timestamp::now_secs(),
            })
            .await?
            {
                MarmotWorkerResponse::GroupMutation(r) => *r,
                _ => return Err("Unexpected response from Marmot ConfirmPublished".to_string()),
            };
            commit_partition_ops(pubkey_hex, &commit_res.partition_ops).await?;
            refresh_group_signal(commit_res.groups);
            Box::pin(apply_drained_effects(
                pubkey_hex,
                commit_res.effects,
                false,
                session_gen,
            ))
            .await;
            if needs_tail_replication {
                wake_marmot_maintenance();
            }
            if !welcomes.is_empty() {
                // Deliver outbound Welcomes asynchronously outside `group_commit_lock`
                // so peer NIP-65/10050 lookups or NIP-13 PoW mining never block
                // subsequent commits or live kind-445 ingestion on this group.
                let gid_owned = mls_group_id_hex.to_string();
                let overrides_owned = inbox_overrides.clone();
                platform_spawn::spawn_forever_catch_unwind(
                    "marmot_deliver_outbound_welcomes",
                    async move {
                        if auth_store::session_current(session_gen) {
                            let _ = deliver_outbound_welcomes(
                                &gid_owned,
                                welcomes,
                                &overrides_owned,
                                session_gen,
                            )
                            .await;
                        }
                    },
                );
            }
            Ok(Some(commit_res.summary))
        }
        CommitDisposition::Rollback(detail) => {
            if let Ok(MarmotWorkerResponse::Mutation(m)) =
                call_marmot_engine(MarmotWorkerRequest::PublishFailed {
                    mls_group_id_hex: mls_group_id_hex.to_string(),
                    pending_ref,
                    now_secs: timestamp::now_secs(),
                })
                .await
            {
                if let Err(persist_err) = commit_partition_ops(pubkey_hex, &m.partition_ops).await {
                    log::error!(
                        "Failed persisting PublishFailed rollback for {mls_group_id_hex}: {persist_err}"
                    );
                    return Err(format!(
                        "Group relays rejected the MLS Commit ({detail}); rollback persistence failed: {persist_err}"
                    ));
                }
                if let Some(groups) = m.groups {
                    refresh_group_signal(groups);
                }
                Box::pin(apply_drained_effects(pubkey_hex, m.effects, false, session_gen)).await;
            }
            Err(format!("Group relays rejected the MLS Commit: {detail}"))
        }
        CommitDisposition::Unknown {
            detail,
            failed_relays,
        } => {
            // NEVER call `PublishFailed` on a possibly-exposed commit! Persist
            // `OutboundFanout` exposure + `post_confirmation_welcomes` in MDK
            // storage, surface `CompletionUnknown`, and run bounded background
            // reconciliation (`5s, 15s, 45s`) + durable maintenance recovery so
            // any late relay persistence confirms cleanly and delivers held Welcomes.
            if let Ok(MarmotWorkerResponse::Mutation(m)) =
                call_marmot_engine(MarmotWorkerRequest::RecordCommitUnknown {
                    mls_group_id_hex: mls_group_id_hex.to_string(),
                    pending_ref,
                    commit_event: commit_event_for_unknown.clone(),
                    target_relays: group_relays.clone(),
                    failed_relays,
                    post_confirmation_welcomes: welcomes.clone(),
                    now_secs: timestamp::now_secs(),
                })
                .await
                && let Err(persist_err) = commit_partition_ops(pubkey_hex, &m.partition_ops).await
            {
                log::error!(
                    "Failed persisting RecordCommitUnknown for {mls_group_id_hex}: {persist_err}"
                );
            }
            wake_marmot_maintenance();
            let gid_owned = mls_group_id_hex.to_string();
            let pending_send_id = format!("commit:{commit_id_hex}");
            upsert_pending_send(MarmotPendingSend {
                id: pending_send_id.clone(),
                mls_group_id_hex: gid_owned.clone(),
                kind: nostr::event::Kind::MlsGroupMessage.as_u16(),
                preview: "Pending group state update".to_string(),
                state: MarmotPendingSendState::CompletionUnknown,
                error: Some(detail.clone()),
                queued_intent_id_hex: None,
                created_at: timestamp::now_secs(),
            });
            push_group_alert(MarmotGroupAlert {
                mls_group_id_hex: gid_owned.clone(),
                kind: "completion_unknown".to_string(),
                detail: format!(
                    "Commit delivery could not be confirmed yet ({detail}); verifying with relays in the background."
                ),
                reference_id_hex: Some(commit_id_hex.clone()),
                created_at: timestamp::now_secs(),
            });
            let pk_owned = pubkey_hex.to_string();
            let relays_owned = group_relays.clone();
            let overrides_owned = inbox_overrides.clone();
            platform_spawn::spawn_forever_catch_unwind(
                "marmot_unknown_commit_reconcile",
                async move {
                    for delay_secs in [5u64, 15, 45] {
                        crate::platform::timer::sleep(Duration::from_secs(delay_secs)).await;
                        if !auth_store::session_current(session_gen) {
                            return;
                        }
                        if verify_commit_present_on_relays(commit_event_id, &relays_owned).await {
                            let lock = group_commit_lock(&gid_owned);
                            let _guard = lock.lock().await;
                            if !auth_store::session_current(session_gen) {
                                return;
                            }
                            if let Ok(mut seen) = seen_events_lock().lock() {
                                seen.insert(commit_id_hex.clone());
                            }
                            match call_marmot_engine(MarmotWorkerRequest::ConfirmPublished {
                                mls_group_id_hex: gid_owned.clone(),
                                pending_ref,
                                acked_relays: Vec::new(),
                                target_relays: relays_owned.clone(),
                                commit_event: Some(commit_event_for_unknown.clone()),
                                now_secs: timestamp::now_secs(),
                            })
                            .await
                            {
                                Ok(MarmotWorkerResponse::GroupMutation(commit_res)) => {
                                    let _ = commit_partition_ops(&pk_owned, &commit_res.partition_ops)
                                        .await;
                                    refresh_group_signal(commit_res.groups);
                                    remove_pending_send_by_intent(&gid_owned, &pending_send_id);
                                    Box::pin(apply_drained_effects(
                                        &pk_owned,
                                        commit_res.effects,
                                        false,
                                        session_gen,
                                    ))
                                    .await;
                                    drop(_guard);
                                    let to_deliver = if !commit_res.welcomes.is_empty() {
                                        commit_res.welcomes
                                    } else {
                                        welcomes
                                    };
                                    if !to_deliver.is_empty() {
                                        let _ = deliver_outbound_welcomes(
                                            &gid_owned,
                                            to_deliver,
                                            &overrides_owned,
                                            session_gen,
                                        )
                                        .await;
                                    }
                                    return;
                                }
                                Ok(_) | Err(_) => {
                                    remove_pending_send_by_intent(&gid_owned, &pending_send_id);
                                    drop(_guard);
                                    let _ = sync_group_messages_subset(
                                        Some(std::slice::from_ref(&gid_owned)),
                                        true,
                                    )
                                    .await;
                                    return;
                                }
                            }
                        }
                        let _ =
                            sync_group_messages_subset(Some(std::slice::from_ref(&gid_owned)), true)
                                .await;
                    }
                },
            );
            Err(format!(
                "MLS Commit delivery uncertain ({detail}); verifying with relays without rolling back"
            ))
        }
    }
}

/// Drive durable background tail replication & cold-restart recovery for any
/// persisted [`OutboundFanout`] rows (re-sending frozen commits to unacknowledged
/// secondary group relays and releasing held `post_confirmation_welcomes` once
/// a `CompletionUnknown` commit confirms).
pub async fn flush_pending_outbound_fanouts(session_gen: u64) {
    if !auth_store::session_current(session_gen) {
        return;
    }
    let Ok(pubkey_hex) = active_pubkey_hex() else {
        return;
    };
    let items = match call_marmot_engine(MarmotWorkerRequest::ListPendingOutboundFanouts {
        now_secs: timestamp::now_secs(),
    })
    .await
    {
        Ok(MarmotWorkerResponse::PendingOutboundFanouts {
            items,
            partition_ops,
        }) => {
            let _ = commit_partition_ops(&pubkey_hex, &partition_ops).await;
            items
        }
        _ => return,
    };
    for item in items {
        if !auth_store::session_current(session_gen) {
            return;
        }
        if item.remaining_relays.is_empty() {
            continue;
        }
        let lock = group_commit_lock(&item.mls_group_id_hex);
        let _guard = lock.lock().await;
        if !auth_store::session_current(session_gen) {
            return;
        }
        let classified = nostr_client::send_presigned_event_confirmed_classified(
            item.event.clone(),
            item.remaining_relays.clone(),
            Duration::from_secs(10),
            Duration::from_secs(10),
            true,
        )
        .await;
        if !auth_store::session_current(session_gen) {
            return;
        }
        let (acked_relays, rejected_relays, ambiguous_relays) = match classified {
            Ok(res) => {
                let acked = res.accepted_relays();
                let rejected: Vec<(String, String)> = res
                    .rejected_relays()
                    .into_iter()
                    .map(|(u, r, _)| (u, r))
                    .collect();
                let ambiguous = res.ambiguous_relays();
                (acked, rejected, ambiguous)
            }
            Err(e) => (
                Vec::new(),
                Vec::new(),
                item.remaining_relays
                    .iter()
                    .map(|u| (u.clone(), e.clone()))
                    .collect(),
            ),
        };
        if acked_relays.is_empty() && rejected_relays.is_empty() && ambiguous_relays.is_empty() {
            continue;
        }
        match call_marmot_engine(MarmotWorkerRequest::RecordOutboundFanoutAttempt {
            message_id_hex: item.message_id_hex.clone(),
            acked_relays,
            rejected_relays,
            ambiguous_relays,
            now_secs: timestamp::now_secs(),
        })
        .await
        {
            Ok(MarmotWorkerResponse::FanoutAttemptResult(res)) => {
                let res = *res;
                let _ = commit_partition_ops(&pubkey_hex, &res.partition_ops).await;
                if let Some(groups) = res.groups {
                    refresh_group_signal(groups);
                }
                if res.confirmed_now {
                    remove_pending_send_by_intent(
                        &item.mls_group_id_hex,
                        &format!("commit:{}", item.event.id.to_hex()),
                    );
                }
                Box::pin(apply_drained_effects(
                    &pubkey_hex,
                    res.effects,
                    false,
                    session_gen,
                ))
                .await;
                drop(_guard);
                if !res.released_welcomes.is_empty() {
                    let _ = deliver_outbound_welcomes(
                        &item.mls_group_id_hex,
                        res.released_welcomes,
                        &HashMap::new(),
                        session_gen,
                    )
                    .await;
                }
            }
            Ok(_) => {
                log::warn!("Unexpected response from RecordOutboundFanoutAttempt");
            }
            Err(e) => {
                log::warn!(
                    "RecordOutboundFanoutAttempt failed for {}: {e}",
                    item.message_id_hex
                );
            }
        }
    }
}

pub(super) async fn verify_commit_present_on_relays(
    commit_event_id: nostr::event::EventId,
    group_relays: &[String],
) -> bool {
    let Some(client) = nostr_client::get_client() else {
        return false;
    };
    let connected: Vec<String> =
        relay::coverage::ensure_gossip_relays_connected(&client, group_relays)
            .await
            .into_iter()
            .map(|u| u.to_string())
            .collect();
    if connected.is_empty() {
        return false;
    }
    let filter = Filter::new()
        .id(commit_event_id)
        .kind(Kind::MlsGroupMessage)
        .limit(1);
    relay::connection::fetch_events_from_relays(&client, filter, connected, Duration::from_secs(5))
        .await
        .is_ok_and(|events| events.iter().any(|ev| ev.id == commit_event_id))
}


pub(super) fn arm_convergence_timer(pubkey_hex: String, mls_group_id_hex: String, session_gen: u64) {
    let newly_armed = armed_convergence_timers_lock()
        .lock()
        .map(|mut set| set.insert(mls_group_id_hex.clone()))
        .unwrap_or(false);
    if !newly_armed {
        return;
    }
    platform_spawn::spawn_forever_catch_unwind("marmot_convergence_timer", async move {
        loop {
            if !auth_store::session_current(session_gen) {
                break;
            }
            let delay_ms = match call_marmot_engine(MarmotWorkerRequest::PrepareConvergenceDelay {
                mls_group_id_hex: mls_group_id_hex.clone(),
            })
            .await
            {
                Ok(MarmotWorkerResponse::ConvergenceDelay {
                    delay_ms,
                    partition_ops,
                }) => {
                    if let Err(e) = commit_partition_ops(&pubkey_hex, &partition_ops).await {
                        log::error!(
                            "Failed persisting PrepareConvergenceDelay for {mls_group_id_hex}: {e}"
                        );
                        break;
                    }
                    delay_ms
                }
                _ => None,
            };
            let Some(wait_ms) = delay_ms else {
                break;
            };
            let clamped = wait_ms.clamp(25, 30_000);
            crate::platform::timer::sleep(Duration::from_millis(clamped)).await;
            if !auth_store::session_current(session_gen) {
                break;
            }
            let lock = group_commit_lock(&mls_group_id_hex);
            let _guard = lock.lock().await;
            if !auth_store::session_current(session_gen) {
                break;
            }
            let Ok(MarmotWorkerResponse::Convergence(conv)) =
                call_marmot_engine(MarmotWorkerRequest::AdvanceConvergence {
                    mls_group_id_hex: Some(mls_group_id_hex.clone()),
                    now_secs: timestamp::now_secs(),
                })
                .await
            else {
                break;
            };
            if let Err(e) = commit_partition_ops(&pubkey_hex, &conv.partition_ops).await {
                log::error!(
                    "Failed persisting AdvanceConvergence for {mls_group_id_hex}: {e}"
                );
                break;
            }
            refresh_group_signal(conv.groups);
            apply_drained_effects(&pubkey_hex, conv.effects, true, session_gen).await;

            for rel in conv.releases {
                dispatch_convergence_release(&pubkey_hex, &mls_group_id_hex, rel, session_gen)
                    .await;
            }

            if conv.next_cutoff_delay_ms.is_none() {
                break;
            }
        }
        if let Ok(mut set) = armed_convergence_timers_lock().lock() {
            set.remove(&mls_group_id_hex);
        }
    });
}

pub(super) async fn dispatch_convergence_release(
    pubkey_hex: &str,
    mls_group_id_hex: &str,
    release: MarmotConvergenceRelease,
    session_gen: u64,
) {
    match release {
        MarmotConvergenceRelease::ApplicationMessage {
            outer_event,
            local_msg,
            mut group_relays,
            queued_intent_id_hex,
        } => {
            if group_relays.is_empty() {
                group_relays = fallback_group_relays();
            }
            let eid = outer_event.id.to_hex();
            let accepted = nostr_client::send_presigned_event_confirmed_classified(
                outer_event,
                group_relays,
                Duration::from_secs(10),
                Duration::from_secs(10),
                true,
            )
            .await
            .is_ok_and(|r| r.any_accepted());
            if !auth_store::session_current(session_gen) {
                return;
            }
            if accepted {
                if let Ok(mut seen) = seen_events_lock().lock() {
                    seen.insert(eid);
                    seen.insert(local_msg.event_id.clone());
                }
                let msg = *local_msg;
                append_decrypted_message(msg.clone());
                if let Err(e) =
                    persist_messages_change(pubkey_hex, vec![msg], None, None, None).await
                {
                    log::error!("Failed persisting released Marmot message: {e}");
                }
            }
            if let Some(intent_id) = queued_intent_id_hex {
                if accepted {
                    remove_pending_send_by_intent(mls_group_id_hex, &intent_id);
                } else {
                    mark_pending_send_state_by_intent(
                        mls_group_id_hex,
                        &intent_id,
                        MarmotPendingSendState::CompletionUnknown,
                        Some("Group relays did not confirm delivery yet".to_string()),
                    );
                }
                let req = if accepted {
                    MarmotWorkerRequest::ConfirmQueuedOutboundIntent {
                        intent_id_hex: intent_id,
                    }
                } else {
                    MarmotWorkerRequest::RetryQueuedOutboundIntent {
                        mls_group_id_hex: mls_group_id_hex.to_string(),
                        intent_id_hex: intent_id,
                    }
                };
                if let Ok(MarmotWorkerResponse::Mutation(m)) = call_marmot_engine(req).await
                    && let Err(e) = commit_partition_ops(pubkey_hex, &m.partition_ops).await
                {
                    log::error!(
                        "Failed persisting queued app intent settlement for {mls_group_id_hex}: {e}"
                    );
                }
            }
        }
        MarmotConvergenceRelease::Proposal {
            proposal_event,
            mut group_relays,
            queued_intent_id_hex,
        } => {
            if group_relays.is_empty() {
                group_relays = fallback_group_relays();
            }
            let accepted = nostr_client::send_presigned_event_confirmed_classified(
                proposal_event,
                group_relays,
                Duration::from_secs(10),
                Duration::from_secs(10),
                true,
            )
            .await
            .is_ok_and(|r| r.any_accepted());
            if !auth_store::session_current(session_gen) {
                return;
            }
            if let Some(intent_id) = queued_intent_id_hex {
                if accepted {
                    remove_pending_send_by_intent(mls_group_id_hex, &intent_id);
                } else {
                    mark_pending_send_state_by_intent(
                        mls_group_id_hex,
                        &intent_id,
                        MarmotPendingSendState::CompletionUnknown,
                        Some("Group relays did not confirm delivery yet".to_string()),
                    );
                }
                let req = if accepted {
                    MarmotWorkerRequest::ConfirmQueuedOutboundIntent {
                        intent_id_hex: intent_id,
                    }
                } else {
                    MarmotWorkerRequest::RetryQueuedOutboundIntent {
                        mls_group_id_hex: mls_group_id_hex.to_string(),
                        intent_id_hex: intent_id,
                    }
                };
                if let Ok(MarmotWorkerResponse::Mutation(m)) = call_marmot_engine(req).await
                    && let Err(e) = commit_partition_ops(pubkey_hex, &m.partition_ops).await
                {
                    log::error!(
                        "Failed persisting queued proposal intent settlement for {mls_group_id_hex}: {e}"
                    );
                }
            }
        }
        MarmotConvergenceRelease::GroupEvolution {
            commit_event,
            pending_ref,
            welcomes,
            group_relays,
        } => {
            let _ = publish_staged_commit_classified(
                pubkey_hex,
                mls_group_id_hex,
                pending_ref,
                commit_event,
                group_relays,
                welcomes,
                &HashMap::new(),
                session_gen,
            )
            .await;
        }
    }
}
// ---------------------------------------------------------------------------
// KeyPackage publishing (`[0x0001, 0x0020]` kind 30443, primary-first confirmed)
// ---------------------------------------------------------------------------

/// Publish a list of staged `kind 30443` KeyPackages primary-slot (`0x0001`)
/// FIRST with confirmed relay `OK`, followed by derived secondary (`0x0020`),
/// recording each confirmed ciphersuite in MDK `KeyPackageLifecycleState` and
/// deleting any unexposed private bundle if all relays deterministically reject it.
pub(super) async fn publish_staged_key_packages_confirmed(
    pubkey_hex: &str,
    mut packages: Vec<StagedKeyPackageData>,
    delete_on_definite_reject: bool,
    session_gen: u64,
) -> Result<String, String> {
    // Guarantee primary classical slot (`0x0001`) is published and confirmed FIRST.
    packages.sort_compact_by_key(|p| p.ciphersuite);
    let write_relays = fallback_group_relays();
    let now = timestamp::now_secs();

    // Check device-group slot announcement & 15m secondary dwell policy before
    // publishing any replacement KeyPackages (`slot_announcement.rs`).
    let kp_health = match call_marmot_engine(MarmotWorkerRequest::CheckOwnKeyPackageHealth {
        now_secs: now,
        current_relays: write_relays.clone(),
    })
    .await
    {
        Ok(MarmotWorkerResponse::KeyPackageHealth(h)) => Some(*h),
        _ => None,
    };

    let mut primary_ref_hex: Option<String> = None;
    let mut confirmed_any = false;

    for idx in 0..packages.len() {
        if !auth_store::session_current(session_gen) {
            return Err("Account session changed".to_string());
        }
        let staged = packages[idx].clone();
        let ciphersuite = staged.ciphersuite;
        let kp_ref = staged.kp_ref_hex.clone();
        let slot_id = staged.slot_id.clone();
        let is_primary = ciphersuite == CIPHERSUITE_CLASSICAL_0X0001;

        // Device-group slot announcement gate: while this device trusts a
        // `0x800e` device group, commit `entry.announced_key_package` to the
        // device roster BEFORE publishing the replacement primary `kind 30443`.
        if is_primary
            && let Some(dg_hex) = kp_health
                .as_ref()
                .and_then(|h| h.trusted_device_group_id_hex.clone())
        {
            match call_marmot_engine(MarmotWorkerRequest::StageAnnounceKeyPackage {
                kp_ref_hex: kp_ref.clone(),
                now_secs: timestamp::now_secs(),
            })
            .await
            {
                Ok(MarmotWorkerResponse::OptionalStagedCommit(Some(staged_announce))) => {
                    let lock = group_commit_lock(&dg_hex);
                    let _guard = lock.lock().await;
                    if !auth_store::session_current(session_gen) {
                        return Err("Account session changed".to_string());
                    }
                    if let Err(e) = finish_staged_commit_flow(
                        pubkey_hex,
                        &dg_hex,
                        *staged_announce,
                        session_gen,
                    )
                    .await
                    {
                        log::warn!(
                            "Deferring primary KeyPackage publication until device-group slot announcement commits: {e}"
                        );
                        wake_marmot_maintenance();
                        return Err(format!(
                            "Device-group KeyPackage slot announcement pending: {e}"
                        ));
                    }
                }
                Ok(MarmotWorkerResponse::OptionalStagedCommit(None)) => {}
                Ok(_) => {}
                Err(e) => {
                    log::warn!("StageAnnounceKeyPackage failed: {e}; deferring KP publish");
                    wake_marmot_maintenance();
                    return Err(format!("Device-group KeyPackage announcement failed: {e}"));
                }
            }
        }

        // Enforce 15-minute secondary `0x0020` advertisement dwell inside a
        // trusted device group before publishing the first derived PQ KP so
        // siblings never flag the derived slot as an unrecognized sign-in.
        if !is_primary
            && let Some(dwell_secs) = kp_health
                .as_ref()
                .and_then(|h| h.secondary_dwell_remaining_secs)
            && dwell_secs > 0
        {
            log::info!(
                "Holding first secondary 0x{ciphersuite:04x} KeyPackage publish for {dwell_secs}s device-group advertisement dwell"
            );
            continue;
        }

        let builder = staged.into_event_builder()?;
        let signed = publish_queue::signing::sign_event_builder(builder).await?;
        let event_id_hex = signed.id.to_hex();
        let classified = nostr_client::send_presigned_event_confirmed_classified(
            signed,
            write_relays.clone(),
            Duration::from_secs(10),
            Duration::from_secs(10),
            false,
        )
        .await;

        match classified {
            Ok(res) if res.any_accepted() => {
                confirmed_any = true;
                let accepted_relays = res.accepted_relays();
                record_owned_kp_slots_cache(pubkey_hex, std::slice::from_ref(&slot_id));
                if is_primary || primary_ref_hex.is_none() {
                    primary_ref_hex = Some(kp_ref.clone());
                }
                if let Ok(MarmotWorkerResponse::Mutation(m)) =
                    call_marmot_engine(MarmotWorkerRequest::RecordKeyPackagePublished {
                        ciphersuite,
                        event_id_hex,
                        kp_ref_hex: kp_ref,
                        published_at: now,
                        published_relays: accepted_relays,
                    })
                    .await
                {
                    commit_partition_ops(pubkey_hex, &m.partition_ops).await?;
                }
            }
            Ok(res) if res.all_unexposed_failed_or_rejected() => {
                let err_msg = res.summary_error();
                if delete_on_definite_reject {
                    if let Ok(MarmotWorkerResponse::Mutation(m)) =
                        call_marmot_engine(MarmotWorkerRequest::DeleteKeyPackage {
                            kp_ref_hex: kp_ref.clone(),
                        })
                        .await
                        && let Err(e) = commit_partition_ops(pubkey_hex, &m.partition_ops).await
                    {
                        log::error!("Failed persisting rejected KeyPackage deletion: {e}");
                    }
                    // If the primary 0x0001 slot failed before exposure, also clean
                    // up any unexposed secondary 0x0020 bundle from the same batch.
                    if is_primary {
                        for remaining in packages.iter().skip(idx + 1) {
                            if let Ok(MarmotWorkerResponse::Mutation(m)) =
                                call_marmot_engine(MarmotWorkerRequest::DeleteKeyPackage {
                                    kp_ref_hex: remaining.kp_ref_hex.clone(),
                                })
                                .await
                                && let Err(e) =
                                    commit_partition_ops(pubkey_hex, &m.partition_ops).await
                            {
                                log::error!(
                                    "Failed persisting secondary KeyPackage deletion: {e}"
                                );
                            }
                        }
                        return Err(format!(
                            "Primary KeyPackage (0x0001) rejected by all write relays: {err_msg}"
                        ));
                    }
                }
                log::warn!(
                    "KeyPackage 0x{ciphersuite:04x} rejected by all relays: {err_msg}"
                );
            }
            Ok(res) => {
                // Ambiguous delivery (timeout/disconnect): keep local private
                // bundle intact since a relay may have persisted it.
                log::warn!(
                    "KeyPackage 0x{ciphersuite:04x} delivery ambiguous: {}",
                    res.summary_error()
                );
                if is_primary || primary_ref_hex.is_none() {
                    primary_ref_hex = Some(kp_ref);
                }
            }
            Err(e) => {
                log::warn!("KeyPackage 0x{ciphersuite:04x} publish error: {e}");
                if is_primary && !confirmed_any {
                    return Err(format!("Failed publishing primary KeyPackage: {e}"));
                }
            }
        }
    }

    let kp_ref_hex = primary_ref_hex
        .ok_or_else(|| "No KeyPackages were confirmed or retained".to_string())?;
    let _ = secure_storage::set_secret(&kp_ref_storage_key(pubkey_hex), &kp_ref_hex);
    *MARMOT_KEY_PACKAGE_REF.write() = Some(kp_ref_hex.clone());
    Ok(kp_ref_hex)
}

/// Ensure this device has valid, published `kind 30443` KeyPackages for both
/// operated ciphersuites (`0x0001` primary + `0x0020` PQ). Reuses / republishes
/// valid owned KeyPackages per MDK `KeyPackageLifecycleState` and only mints a
/// fresh rotation when packages are missing, expiring, consumed, or withdrawn.
pub async fn ensure_key_package_published() -> Result<String, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let pubkey_hex = active_pubkey_hex()?;
    let now = timestamp::now_secs();
    let current_relays = fallback_group_relays();
    let health = match call_marmot_engine(MarmotWorkerRequest::CheckOwnKeyPackageHealth {
        now_secs: now,
        current_relays,
    })
    .await?
    {
        MarmotWorkerResponse::KeyPackageHealth(h) => *h,
        _ => return Err("Unexpected response from Marmot CheckOwnKeyPackageHealth".to_string()),
    };

    if !health.needs_rotation && !health.owned_packages.is_empty() {
        if let Some(primary) = health
            .primary_kp_ref_hex
            .clone()
            .or_else(|| health.owned_packages.first().map(|p| p.kp_ref_hex.clone()))
            && health.last_published_at.is_some()
            && !health.needs_republish_for_relay_change
            && health.primary_announced_in_device_group
            && health.secondary_dwell_remaining_secs.is_none()
        {
            let _ = secure_storage::set_secret(&kp_ref_storage_key(&pubkey_hex), &primary);
            *MARMOT_KEY_PACKAGE_REF.write() = Some(primary.clone());
            return Ok(primary);
        }
        // Valid bundles already exist locally but haven't been confirmed on relays,
        // need announcement, or NIP-65 write relays changed: republish existing
        // bundles primary-first without minting redundant keys.
        return publish_staged_key_packages_confirmed(
            &pubkey_hex,
            health.owned_packages,
            false,
            session_gen,
        )
        .await;
    }

    rotate_key_package().await
}

/// Explicitly mint and publish fresh replacement `kind 30443` KeyPackages for
/// BOTH operated ciphersuites (`0x0001` primary first, then `0x0020` PQ).
pub async fn rotate_key_package() -> Result<String, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let pubkey_hex = active_pubkey_hex()?;
    let now = timestamp::now_secs();

    let (packages, partition_ops) = match call_marmot_engine(
        MarmotWorkerRequest::GenerateKeyPackages {
            ciphersuite: None,
            now_secs: now,
        },
    )
    .await?
    {
        MarmotWorkerResponse::KeyPackages {
            packages,
            partition_ops,
        } => (packages, partition_ops),
        _ => return Err("Unexpected response from Marmot GenerateKeyPackages".to_string()),
    };

    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    // Persist private KeyPackage bundles BEFORE publishing public kind-30443 events
    // so an immediate Welcome from a peer can always be joined.
    commit_partition_ops(&pubkey_hex, &partition_ops).await?;

    publish_staged_key_packages_confirmed(&pubkey_hex, packages, true, session_gen).await
}

// ---------------------------------------------------------------------------
// Policy A (`0xF2E1`) external ratchet-tree sizing & Blossom upload helper
// ---------------------------------------------------------------------------

/// Policy A size heuristic: returns `true` when the projected inline Welcome
/// exceeds 64 KiB (`RATCHET_TREE_INLINE_THRESHOLD_BYTES`) or exceeds any
/// target inbox relay's cached NIP-11 `max_message_length` / `max_content_length`.
pub(super) fn should_use_external_ratchet_tree(
    projected_leaf_count: usize,
    is_post_quantum: bool,
    inbox_urls: &[String],
) -> bool {
    // Conservative NIP-59 double-wrapped base64 Welcome overhead + per-leaf
    // ratchet-tree estimate (PQ X-Wing + ML-DSA-44 leaves are ~2.4 KiB each;
    // classical X25519 + Ed25519 leaves are ~600 bytes each; base64 + NIP-44
    // adds ~1.5x inflation).
    let per_leaf_bytes = if is_post_quantum { 3_600 } else { 900 };
    let estimated_bytes = 2_048usize.saturating_add(projected_leaf_count.saturating_mul(per_leaf_bytes));
    if estimated_bytes > RATCHET_TREE_INLINE_THRESHOLD_BYTES {
        return true;
    }
    for raw in inbox_urls {
        let Ok(parsed) = nostr::types::url::RelayUrl::parse(raw) else {
            continue;
        };
        if let Some(max_msg) = relay::nip11_info::max_message_length_for(&parsed)
            && estimated_bytes > max_msg as usize
        {
            return true;
        }
        if let Some(max_content) = relay::nip11_info::max_content_length_for(&parsed)
            && estimated_bytes > max_content as usize
        {
            return true;
        }
    }
    false
}

/// Upload an MDK-encrypted padded `0xF2E1` ratchet-tree blob to up to 2 valid
/// HTTPS Blossom endpoints using the blob's per-blob ephemeral secp256k1 key.
pub(super) async fn upload_ratchet_tree_blob_to_blossom(
    blob: &MarmotPreparedRatchetTreeBlob,
) -> Result<Vec<String>, String> {
    let ciphertext = BASE64_STD
        .decode(blob.ciphertext_b64.as_bytes())
        .map_err(|e| format!("invalid ratchet_tree ciphertext_b64: {e}"))?;
    let sk = SecretKey::from_hex(&blob.upload_secret_key_hex)
        .map_err(|e| format!("invalid ratchet_tree upload_secret_key_hex: {e}"))?;
    let upload_keys = Keys::new(sk);

    let mut candidate_servers: Vec<String> = Vec::new();
    let mut push_valid = |raw: &str| {
        if let Ok(valid) = nostrblue_protocol::validation::validate_blossom_server_url(raw)
            && !candidate_servers.contains(&valid)
        {
            candidate_servers.push(valid);
        }
    };
    for ep in &blob.endpoints {
        push_valid(ep);
    }
    for ep in crate::stores::blossom_store::get_servers() {
        push_valid(&ep);
    }
    if candidate_servers.is_empty() {
        return Err("No valid HTTPS Blossom servers configured for external ratchet tree".into());
    }

    let mut uploaded_urls: Vec<String> = Vec::new();
    let mut last_err = String::new();
    for server in candidate_servers {
        if uploaded_urls.len() >= MAX_RATCHET_TREE_UPLOAD_ENDPOINTS {
            break;
        }
        match crate::stores::blossom_store::upload_raw_blob_with_signer(
            ciphertext.clone(),
            "application/octet-stream".to_string(),
            Some(server.clone()),
            &upload_keys,
        )
        .await
        {
            Ok(url) if nostrblue_protocol::validation::is_public_media_url(&url) => {
                if !uploaded_urls.contains(&url) {
                    uploaded_urls.push(url);
                }
            }
            Ok(bad_url) => {
                last_err = format!("Blossom server {server} returned non-public URL: {bad_url}");
            }
            Err(e) => {
                last_err = e;
            }
        }
    }
    if uploaded_urls.is_empty() {
        return Err(format!(
            "External ratchet-tree Blossom upload failed on all endpoints: {last_err}"
        ));
    }
    Ok(uploaded_urls)
}

// ---------------------------------------------------------------------------
// Group creation & member invitation
// ---------------------------------------------------------------------------

/// Create a new Marmot MLS group with explicit relays, co-admins, optional
/// founding invitees (`npub`/hex list), ciphersuite (`0x0020`/`0x0001`), and
/// disappearing-message retention timer (`0x8005`).
#[allow(clippy::too_many_arguments)]
pub async fn create_group_with_options(
    name: String,
    description: String,
    relays: Vec<String>,
    extra_admins: Vec<String>,
    founding_peers: Vec<String>,
    ciphersuite: Option<u16>,
    retention_secs: Option<u64>,
) -> Result<MarmotGroupSummary, String> {
    let trimmed = name.trim().to_string();
    if trimmed.is_empty() && founding_peers.is_empty() {
        return Err("Group name cannot be empty".to_string());
    }
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let pubkey_hex = active_pubkey_hex()?;
    let now = timestamp::now_secs();

    let mut founding_member_kps: Vec<Event> = Vec::new();
    let mut deletion_events: Vec<Event> = Vec::new();
    let mut inbox_cache: HashMap<String, Vec<String>> = HashMap::new();
    let mut all_inbox_urls: Vec<String> = Vec::new();
    let mut resolved_peer_hexes: Vec<String> = Vec::with_capacity(founding_peers.len());
    if !founding_peers.is_empty() {
        let client =
            nostr_client::get_client().ok_or_else(|| "Client not initialized".to_string())?;
        for peer_input in founding_peers {
            let peer_pk = PublicKey::parse(peer_input.trim())
                .map_err(|e| format!("Invalid peer npub/hex `{peer_input}`: {e}"))?;
            let peer_hex = peer_pk.to_hex();
            resolved_peer_hexes.push(peer_hex.clone());
            let inbox_urls: Vec<String> = dms::inbox_relay_urls_for(&client, peer_pk)
                .await
                .into_iter()
                .map(|u| u.to_string())
                .collect();
            if inbox_urls.is_empty() {
                return Err(format!(
                    "Peer {peer_hex} has no NIP-17 inbox relays (kind 10050) configured"
                ));
            }
            all_inbox_urls.extend(inbox_urls.iter().cloned());
            inbox_cache.insert(peer_hex, inbox_urls);
            let (kps, dels) = fetch_peer_key_packages(&client, peer_pk).await?;
            founding_member_kps.extend(kps);
            deletion_events.extend(dels);
        }
    }

    // Symmetric 1:1 direct conversations (unnamed 2-account chats): both
    // accounts are co-admins from epoch 0, matching MDK `start_direct_conversation`.
    let mut extra_admins = extra_admins;
    if trimmed.is_empty() && resolved_peer_hexes.len() == 1 {
        let peer_hex = &resolved_peer_hexes[0];
        if !extra_admins
            .iter()
            .any(|a| a.eq_ignore_ascii_case(peer_hex))
        {
            extra_admins.push(peer_hex.clone());
        }
    }

    let group_relays = if relays.is_empty() {
        fallback_group_relays()
    } else {
        relays
    };

    let blossom_endpoints = crate::stores::blossom_store::get_servers();
    let projected_is_pq = ciphersuite != Some(CIPHERSUITE_CLASSICAL_0X0001);
    let try_external = !founding_member_kps.is_empty()
        && !blossom_endpoints.is_empty()
        && should_use_external_ratchet_tree(
            founding_member_kps.len().saturating_add(1),
            projected_is_pq,
            &all_inbox_urls,
        );

    let res = if try_external {
        match call_marmot_engine(MarmotWorkerRequest::PrepareCreateGroupExternalTree {
            name: trimmed.clone(),
            description: description.trim().to_string(),
            relays: group_relays.clone(),
            extra_admins: extra_admins.clone(),
            founding_member_kps: founding_member_kps.clone(),
            deletion_events: deletion_events.clone(),
            ciphersuite,
            retention_secs,
            blossom_endpoints: blossom_endpoints.clone(),
            now_secs: now,
        })
        .await
        {
            Ok(MarmotWorkerResponse::PreparedCreateGroupExternalTree {
                blob,
                partition_ops,
            }) => {
                commit_partition_ops(&pubkey_hex, &partition_ops).await?;
                match upload_ratchet_tree_blob_to_blossom(&blob).await {
                    Ok(uploaded_locators) => {
                        match call_marmot_engine(
                            MarmotWorkerRequest::CommitCreateGroupExternalTree {
                                blob_sha256_hex: blob.blob_sha256_hex.clone(),
                                uploaded_locators,
                                now_secs: timestamp::now_secs(),
                            },
                        )
                        .await?
                        {
                            MarmotWorkerResponse::GroupMutation(r) => *r,
                            _ => {
                                return Err(
                                    "Unexpected response from CommitCreateGroupExternalTree"
                                        .to_string(),
                                );
                            }
                        }
                    }
                    Err(upload_err) => {
                        if let Ok(MarmotWorkerResponse::Mutation(m)) =
                            call_marmot_engine(MarmotWorkerRequest::AbortCreateGroupExternalTree {
                                blob_sha256_hex: blob.blob_sha256_hex,
                                reason: "upload_failed".to_string(),
                            })
                            .await
                            && let Err(e) = commit_partition_ops(&pubkey_hex, &m.partition_ops).await
                        {
                            log::error!(
                                "Failed persisting AbortCreateGroupExternalTree rollback: {e}"
                            );
                        }
                        return Err(upload_err);
                    }
                }
            }
            Err(e) if e.contains("0x8011") => {
                spawn_refresh_peer_pq_key_alerts(session_gen);
                return Err(e);
            }
            // If invitees don't advertise `0xF2E1`, fall back to inline create.
            _ => match call_marmot_engine(MarmotWorkerRequest::CreateGroup {
                name: trimmed,
                description: description.trim().to_string(),
                relays: group_relays,
                extra_admins,
                founding_member_kps,
                deletion_events,
                ciphersuite,
                retention_secs,
                blossom_endpoints,
                now_secs: now,
            })
            .await
            {
                Ok(MarmotWorkerResponse::GroupMutation(r)) => *r,
                Ok(_) => return Err("Unexpected response from Marmot CreateGroup".to_string()),
                Err(e) => {
                    if e.contains("0x8011") {
                        spawn_refresh_peer_pq_key_alerts(session_gen);
                    }
                    return Err(e);
                }
            },
        }
    } else {
        match call_marmot_engine(MarmotWorkerRequest::CreateGroup {
            name: trimmed,
            description: description.trim().to_string(),
            relays: group_relays,
            extra_admins,
            founding_member_kps,
            deletion_events,
            ciphersuite,
            retention_secs,
            blossom_endpoints,
            now_secs: now,
        })
        .await
        {
            Ok(MarmotWorkerResponse::GroupMutation(r)) => *r,
            Ok(_) => return Err("Unexpected response from Marmot CreateGroup".to_string()),
            Err(e) => {
                if e.contains("0x8011") {
                    spawn_refresh_peer_pq_key_alerts(session_gen);
                }
                return Err(e);
            }
        }
    };
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    commit_partition_ops(&pubkey_hex, &res.partition_ops).await?;
    refresh_group_signal(res.groups);
    apply_drained_effects(&pubkey_hex, res.effects, false, session_gen).await;

    if !res.welcomes.is_empty() {
        deliver_outbound_welcomes(
            &res.summary.mls_group_id_hex,
            res.welcomes,
            &inbox_cache,
            session_gen,
        )
        .await?;
    }

    Ok(res.summary)
}

pub(super) async fn resolve_peer_key_package_relays(
    client: &nostr_sdk::client::Client,
    peer_pk: PublicKey,
) -> Vec<String> {
    let mut urls: Vec<String> = Vec::new();
    let filter = Filter::new()
        .author(peer_pk)
        .kinds([Kind::RelayList, Kind::Custom(LEGACY_KP_RELAY_LIST_KIND)])
        .limit(4);

    let mut relay_list_events: Vec<Event> = client
        .database()
        .query(filter.clone())
        .await
        .map(|es| es.into_iter().collect())
        .unwrap_or_default();

    if let Ok(fetched) =
        relay::nip65::fetch_events_from_indexers(client, filter, Duration::from_secs(5)).await
    {
        relay_list_events.extend(fetched);
    }

    if let Some(newest_10002) = relay_list_events
        .iter()
        .filter(|e| e.kind == Kind::RelayList)
        .max_by_key(|e| e.created_at)
    {
        for tag in newest_10002.tags.iter() {
            let slice = tag.as_slice();
            if slice.first().map(String::as_str) == Some("r") {
                let marker = slice.get(2).map(String::as_str);
                if matches!(marker, None | Some("write"))
                    && let Some(u) = slice.get(1)
                    && !u.is_empty()
                    && !urls.contains(u)
                {
                    urls.push(u.clone());
                }
            }
        }
    }

    if let Some(newest_10051) = relay_list_events
        .iter()
        .filter(|e| e.kind.as_u16() == LEGACY_KP_RELAY_LIST_KIND)
        .max_by_key(|e| e.created_at)
    {
        for tag in newest_10051.tags.iter() {
            let slice = tag.as_slice();
            if slice.first().map(String::as_str) == Some("relay")
                && let Some(u) = slice.get(1)
                && !u.is_empty()
                && !urls.contains(u)
            {
                urls.push(u.clone());
            }
        }
    }

    urls
}

pub(super) async fn fetch_peer_key_packages_raw(
    client: &nostr_sdk::client::Client,
    peer_pk: PublicKey,
) -> (Vec<Event>, Vec<Event>, bool) {
    let kp_filter = Filter::new()
        .author(peer_pk)
        .kinds([
            Kind::Custom(KIND_KEY_PACKAGE),
            Kind::Custom(KIND_LEGACY_KEY_PACKAGE),
        ])
        .limit(40);
    let del_filter = Filter::new()
        .author(peer_pk)
        .kind(Kind::EventDeletion)
        .limit(50);

    let peer_kp_relays = resolve_peer_key_package_relays(client, peer_pk).await;
    let mut kp_events: Vec<Event> = Vec::new();
    let mut del_events: Vec<Event> = Vec::new();
    let mut lookup_incomplete = false;

    if !peer_kp_relays.is_empty() {
        let filtered_kp_relays: Vec<String> = peer_kp_relays
            .into_iter()
            .filter(|u| !relay::is_relay_blocked(u))
            .collect();
        if !filtered_kp_relays.is_empty() {
            let eph_guard =
                relay::coverage::connect_ephemeral_relays_guarded(client, &filtered_kp_relays)
                    .await;
            if eph_guard.connected.len() < filtered_kp_relays.len() {
                lookup_incomplete = true;
            }
            if !eph_guard.connected.is_empty() {
                let (kp_res, del_res) = futures::future::join(
                    relay::connection::fetch_events_from_relays(
                        client,
                        kp_filter.clone(),
                        eph_guard.connected.clone(),
                        Duration::from_secs(8),
                    ),
                    relay::connection::fetch_events_from_relays(
                        client,
                        del_filter.clone(),
                        eph_guard.connected.clone(),
                        Duration::from_secs(6),
                    ),
                )
                .await;
                match kp_res {
                    Ok(targeted) => kp_events.extend(targeted),
                    Err(_) => lookup_incomplete = true,
                }
                if let Ok(dels) = del_res {
                    del_events.extend(dels);
                }
            }
        }
    } else {
        lookup_incomplete = true;
    }
    if kp_events.is_empty() {
        let (pool_kps, pool_dels) = futures::future::join(
            nostr_client::fetch(kp_filter, nostr_client::FetchProfile::Std),
            nostr_client::fetch(del_filter, nostr_client::FetchProfile::Std),
        )
        .await;
        if let Ok(events) = pool_kps {
            kp_events.extend(events);
        }
        if let Ok(dels) = pool_dels {
            del_events.extend(dels);
        }
    }

    let mut seen_kp_ids = HashSet::new();
    kp_events.retain(|e| seen_kp_ids.insert(e.id));
    kp_events.sort_compact_by(|a, b| {
        let a_modern = a.kind.as_u16() == KIND_KEY_PACKAGE;
        let b_modern = b.kind.as_u16() == KIND_KEY_PACKAGE;
        b_modern
            .cmp(&a_modern)
            .then_with(|| b.created_at.cmp(&a.created_at))
    });

    let mut seen_del_ids = HashSet::new();
    del_events.retain(|e| seen_del_ids.insert(e.id));

    (kp_events, del_events, lookup_incomplete)
}

pub(super) async fn fetch_peer_key_packages(
    client: &nostr_sdk::client::Client,
    peer_pk: PublicKey,
) -> Result<(Vec<Event>, Vec<Event>), String> {
    let (kp_events, del_events, _) = fetch_peer_key_packages_raw(client, peer_pk).await;
    if kp_events.is_empty() {
        return Err(
            "Peer has not published a fresh Marmot MLS KeyPackage (kind 30443) yet".to_string(),
        );
    }
    Ok((kp_events, del_events))
}

/// Invite a peer to an existing Marmot MLS group (publish-before-apply Commit,
/// optional Policy A `0xF2E1` Blossom upload, followed by PQ `442` or classical
/// `444` Welcome delivery to `kind 10050`).
pub async fn invite_member(mls_group_id_hex: &str, peer_input: &str) -> Result<String, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let peer_pk = PublicKey::parse(peer_input.trim())
        .map_err(|e| format!("Invalid peer npub or hex pubkey: {e}"))?;
    let client = nostr_client::get_client().ok_or_else(|| "Client not initialized".to_string())?;

    let inbox_urls: Vec<String> = dms::inbox_relay_urls_for(&client, peer_pk)
        .await
        .into_iter()
        .map(|u| u.to_string())
        .collect();
    if inbox_urls.is_empty() {
        return Err(
            "Peer has no NIP-17 inbox relays (kind 10050) configured, so their MLS Welcome cannot be delivered privately."
                .to_string(),
        );
    }

    let now = timestamp::now_secs();
    let (kp_events, deletion_events) = fetch_peer_key_packages(&client, peer_pk).await?;

    let (current_leaves, is_pq_group) = MARMOT_GROUPS
        .peek()
        .iter()
        .find(|g| g.mls_group_id_hex == mls_group_id_hex)
        .map(|g| {
            let leaves: usize = g
                .member_device_counts
                .iter()
                .map(|(_, c)| *c as usize)
                .sum::<usize>()
                .max(g.members.len());
            (leaves, g.is_post_quantum)
        })
        .unwrap_or((1, true));
    let use_external_ratchet_tree = should_use_external_ratchet_tree(
        current_leaves.saturating_add(kp_events.len().max(1)),
        is_pq_group,
        &inbox_urls,
    );

    let commit_lock = group_commit_lock(mls_group_id_hex);
    let _commit_guard = commit_lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed during MLS invite".to_string());
    }

    let (mut bundle, mut commit_relays, stage_ops, stage_effects) = match call_marmot_engine(
        MarmotWorkerRequest::StageAddMember {
            mls_group_id_hex: mls_group_id_hex.to_string(),
            candidates: kp_events,
            deletion_events,
            initial_admins: Vec::new(),
            use_external_ratchet_tree,
            now_secs: now,
        },
    )
    .await
    {
        Ok(MarmotWorkerResponse::StagedAddMember {
            bundle,
            group_relays,
            partition_ops,
            effects,
        }) => (*bundle, group_relays, partition_ops, *effects),
        Ok(_) => return Err("Unexpected response from Marmot StageAddMember".to_string()),
        Err(e) => {
            if e.contains("0x8011") {
                spawn_refresh_peer_pq_key_alerts(session_gen);
            }
            return Err(e);
        }
    };
    commit_partition_ops(&pubkey_hex, &stage_ops).await?;
    apply_drained_effects(&pubkey_hex, stage_effects, false, session_gen).await;

    // Policy A external ratchet-tree upload MUST complete and attach locators
    // BEFORE publishing the MLS Commit so Welcomes carry verified Blossom URLs.
    if let Some(ref ext_blob) = bundle.external_ratchet_tree {
        match upload_ratchet_tree_blob_to_blossom(ext_blob).await {
            Ok(uploaded_locators) => {
                match call_marmot_engine(
                    MarmotWorkerRequest::AttachRatchetTreeLocatorsAndFinalizeInvite {
                        mls_group_id_hex: mls_group_id_hex.to_string(),
                        blob_sha256_hex: ext_blob.blob_sha256_hex.clone(),
                        uploaded_locators,
                        pending_ref: bundle.pending_ref,
                        now_secs: timestamp::now_secs(),
                    },
                )
                .await
                {
                    Ok(MarmotWorkerResponse::FinalizedExternalInvite {
                        welcomes,
                        partition_ops,
                    }) => {
                        commit_partition_ops(&pubkey_hex, &partition_ops).await?;
                        bundle.welcomes = welcomes;
                    }
                    Ok(_) | Err(_) => {
                        if let Ok(MarmotWorkerResponse::Mutation(m)) =
                            call_marmot_engine(MarmotWorkerRequest::PublishFailed {
                                mls_group_id_hex: mls_group_id_hex.to_string(),
                                pending_ref: bundle.pending_ref,
                                now_secs: timestamp::now_secs(),
                            })
                            .await
                        {
                            if let Err(e) = commit_partition_ops(&pubkey_hex, &m.partition_ops).await
                            {
                                log::error!(
                                    "Failed persisting external-tree invite finalize rollback: {e}"
                                );
                            } else {
                                if let Some(groups) = m.groups {
                                    refresh_group_signal(groups);
                                }
                                apply_drained_effects(&pubkey_hex, m.effects, false, session_gen)
                                    .await;
                            }
                        }
                        return Err(
                            "Failed finalizing external ratchet-tree Welcomes; invite rolled back"
                                .to_string(),
                        );
                    }
                }
            }
            Err(upload_err) => {
                if let Ok(MarmotWorkerResponse::Mutation(m)) =
                    call_marmot_engine(MarmotWorkerRequest::PublishFailed {
                        mls_group_id_hex: mls_group_id_hex.to_string(),
                        pending_ref: bundle.pending_ref,
                        now_secs: timestamp::now_secs(),
                    })
                    .await
                {
                    if let Err(e) = commit_partition_ops(&pubkey_hex, &m.partition_ops).await {
                        log::error!(
                            "Failed persisting external-tree invite upload rollback: {e}"
                        );
                    } else {
                        if let Some(groups) = m.groups {
                            refresh_group_signal(groups);
                        }
                        apply_drained_effects(&pubkey_hex, m.effects, false, session_gen).await;
                    }
                }
                return Err(format!(
                    "Invite aborted before Commit publish (Blossom upload failed): {upload_err}"
                ));
            }
        }
    }

    if commit_relays.is_empty() {
        commit_relays = fallback_group_relays();
    }

    let pending_ref = bundle.pending_ref;
    let mut inbox_cache = HashMap::new();
    inbox_cache.insert(bundle.invited_pubkey_hex.clone(), inbox_urls);
    publish_staged_commit_classified(
        &pubkey_hex,
        mls_group_id_hex,
        pending_ref,
        bundle.commit_event_445,
        commit_relays,
        bundle.welcomes,
        &inbox_cache,
        session_gen,
    )
    .await
    .map_err(|e| format!("Invite aborted before epoch advance: {e}"))?;
    drop(_commit_guard);

    Ok(bundle.invited_pubkey_hex)
}

// ---------------------------------------------------------------------------
// Application messages, encrypted media, and 0x8002 encrypted group avatars
// ---------------------------------------------------------------------------

/// Encrypt and publish an inner application event (`kind 9`/`7`/`5`/`1009`/
/// `1111`/`1068`/`1018`/`1984`/`1985`/`4891`) to a Marmot MLS group.
pub async fn send_app_event(
    mls_group_id_hex: &str,
    inner_kind: u16,
    content: &str,
    tags: Vec<Vec<String>>,
) -> Result<DecryptedMarmotMessage, String> {
    send_app_event_pinned(mls_group_id_hex, inner_kind, content, tags, None, None, None).await
}

pub(super) async fn send_app_event_pinned(
    mls_group_id_hex: &str,
    inner_kind: u16,
    content: &str,
    tags: Vec<Vec<String>>,
    expected_epoch: Option<u64>,
    expected_epoch_identity_hex: Option<String>,
    only_to_members: Option<Vec<String>>,
) -> Result<DecryptedMarmotMessage, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let pubkey_hex = active_pubkey_hex()?;
    let commit_lock = group_commit_lock(mls_group_id_hex);
    let _commit_guard = commit_lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }

    let now = timestamp::now_secs();
    let enc = match call_marmot_engine(MarmotWorkerRequest::EncryptGroupAppEvent {
        mls_group_id_hex: mls_group_id_hex.to_string(),
        inner_kind,
        content: content.to_string(),
        tags,
        now_secs: now,
        expected_epoch,
        expected_epoch_identity_hex,
        only_to_members,
    })
    .await?
    {
        MarmotWorkerResponse::EncryptedApp(e) => *e,
        _ => return Err("Unexpected response from Marmot EncryptGroupAppEvent".to_string()),
    };

    commit_partition_ops(&pubkey_hex, &enc.partition_ops).await?;
    apply_drained_effects(&pubkey_hex, enc.effects, false, session_gen).await;
    drop(_commit_guard);

    let mut group_relays = enc.group_relays;
    if group_relays.is_empty() {
        group_relays = fallback_group_relays();
    }

    if let (Some(outer_event), Some(local_msg)) = (enc.outer_event, enc.local_msg.clone()) {
        let send_id = outer_event.id.to_hex();
        if let Ok(mut seen) = seen_events_lock().lock() {
            seen.insert(send_id.clone());
            seen.insert(local_msg.event_id.clone());
        }
        if let Ok(mut authed) = authenticated_events_lock().lock() {
            authed.insert(send_id.clone());
        }
        let preview = if local_msg.content.chars().count() > 64 {
            let s: String = local_msg.content.chars().take(64).collect();
            format!("{s}…")
        } else {
            local_msg.content.clone()
        };
        upsert_pending_send(MarmotPendingSend {
            id: send_id.clone(),
            mls_group_id_hex: mls_group_id_hex.to_string(),
            kind: local_msg.kind,
            preview,
            state: MarmotPendingSendState::AcceptedPending,
            error: None,
            queued_intent_id_hex: None,
            created_at: local_msg.created_at,
        });
        append_decrypted_message(local_msg.clone());
        if let Err(e) =
            persist_messages_change(&pubkey_hex, vec![local_msg.clone()], None, None, None).await
        {
            log::error!("Failed persisting outbound Marmot message: {e}");
        }
        let mut metadata = HashMap::new();
        metadata.insert("marmot_group_id".to_string(), mls_group_id_hex.to_string());
        metadata.insert("marmot_send_id".to_string(), send_id.clone());
        if let Err(e) = publish_queue::enqueue_targeted(
            outer_event,
            QueueEventType::Group,
            group_relays,
            metadata,
        )
        .await
        {
            mark_pending_send_state_by_intent(
                mls_group_id_hex,
                &send_id,
                MarmotPendingSendState::Failed,
                Some(e.clone()),
            );
            return Err(e);
        }
        // Dispatch anonymous non-NIP-42 MIP-05 `kind 446` push wake triggers
        // for verified peer tokens in this group after enqueuing user messages.
        let is_notifiable_outbound = matches!(
            inner_kind,
            KIND_INNER_CHAT_RUMOR
                | KIND_INNER_THREAD_REPLY
                | KIND_INNER_REACTION
                | KIND_INNER_POLL
                | KIND_INNER_EDIT
                | nostrblue_protocol::nip52::KIND_DATE_CALENDAR_EVENT
                | nostrblue_protocol::nip52::KIND_TIME_CALENDAR_EVENT
        );
        if is_notifiable_outbound {
            spawn_dispatch_mip05_group_triggers(mls_group_id_hex.to_string(), session_gen);
        }
        Ok(local_msg)
    } else if let Some(intent_id) = enc.queued_intent_id_hex
        && let Some(local_msg) = enc.local_msg
    {
        // Per MDK contract, `SendResult::Queued` is an accepted pending send
        // (`AcceptedPending`), not a failure. Project optimistically, record
        // in `MARMOT_PENDING_SENDS`, and arm convergence so it publishes &
        // retires cleanly once the group settles.
        let preview = if local_msg.content.chars().count() > 64 {
            let s: String = local_msg.content.chars().take(64).collect();
            format!("{s}…")
        } else {
            local_msg.content.clone()
        };
        upsert_pending_send(MarmotPendingSend {
            id: intent_id.clone(),
            mls_group_id_hex: mls_group_id_hex.to_string(),
            kind: local_msg.kind,
            preview,
            state: MarmotPendingSendState::AcceptedPending,
            error: None,
            queued_intent_id_hex: Some(intent_id),
            created_at: local_msg.created_at,
        });
        append_decrypted_message(local_msg.clone());
        if let Err(e) =
            persist_messages_change(&pubkey_hex, vec![local_msg.clone()], None, None, None).await
        {
            log::error!("Failed persisting queued outbound Marmot message: {e}");
        }
        arm_convergence_timer(
            pubkey_hex.clone(),
            mls_group_id_hex.to_string(),
            session_gen,
        );
        Ok(local_msg)
    } else {
        Err("MDK EncryptGroupAppEvent returned neither event nor queued intent".to_string())
    }
}

/// Encrypt and publish a plaintext chat message (`kind 9`) to a Marmot MLS group.
pub async fn send_message(
    mls_group_id_hex: &str,
    plaintext: &str,
) -> Result<DecryptedMarmotMessage, String> {
    let trimmed = plaintext.trim();
    if trimmed.is_empty() {
        return Err("Message cannot be empty".to_string());
    }
    send_app_event(
        mls_group_id_hex,
        KIND_INNER_CHAT_RUMOR,
        trimmed,
        Vec::new(),
    )
    .await
}

// ---------------------------------------------------------------------------
// Staged commits: SelfUpdate, RemoveMember, UpdateMetadata/Settings, Leave, Upgrade
// ---------------------------------------------------------------------------

/// Persist, apply drained effects, and publish a staged MLS commit or
/// standalone proposal, propagating ALL persistence, relay rejection/rollback,
/// and enqueue errors (`P2-41`). Returns `Ok(None)` only when the group is no
/// longer present in `MARMOT_GROUPS` after a valid leave/forget.
pub(super) async fn finish_staged_commit_delivery(
    pubkey_hex: &str,
    mls_group_id_hex: &str,
    staged: nostrblue_protocol::marmot_types::MarmotStagedCommitResult,
    session_gen: u64,
) -> Result<Option<MarmotGroupSummary>, String> {
    finish_staged_commit_delivery_inner(pubkey_hex, mls_group_id_hex, staged, session_gen, false)
        .await
}

pub(super) async fn finish_staged_commit_delivery_confirmed(
    pubkey_hex: &str,
    mls_group_id_hex: &str,
    staged: nostrblue_protocol::marmot_types::MarmotStagedCommitResult,
    session_gen: u64,
) -> Result<Option<MarmotGroupSummary>, String> {
    finish_staged_commit_delivery_inner(pubkey_hex, mls_group_id_hex, staged, session_gen, true)
        .await
}

async fn finish_staged_commit_delivery_inner(
    pubkey_hex: &str,
    mls_group_id_hex: &str,
    staged: nostrblue_protocol::marmot_types::MarmotStagedCommitResult,
    session_gen: u64,
    confirm_standalone: bool,
) -> Result<Option<MarmotGroupSummary>, String> {
    commit_partition_ops(pubkey_hex, &staged.partition_ops).await?;
    apply_drained_effects(pubkey_hex, staged.effects, false, session_gen).await;

    let mut group_relays = staged.group_relays;
    if group_relays.is_empty() {
        group_relays = fallback_group_relays();
    }

    if let Some(commit_event) = staged.commit_event {
        if let Some(pending_ref) = staged.pending_ref {
            if let Some(summary) = publish_staged_commit_classified(
                pubkey_hex,
                mls_group_id_hex,
                pending_ref,
                commit_event,
                group_relays,
                staged.welcomes,
                &HashMap::new(),
                session_gen,
            )
            .await?
            {
                return Ok(Some(summary));
            }
        } else if confirm_standalone {
            // W2-P1-11: Standalone proposal (e.g. SelfRemove during invitation
            // decline) must await confirmed relay delivery before finalizing.
            let safe_relays: Vec<String> = group_relays
                .into_iter()
                .filter_map(|r| {
                    let upgraded = crate::utils::relay::upgrade_to_secure_relay_url(&r);
                    if relay::coverage::is_connectable_public_relay_url(&upgraded) {
                        crate::services::admission_policy::record_relay_purpose(
                            &upgraded,
                            crate::services::admission_policy::AuthRelayPurpose::MarmotGroup,
                        );
                        Some(upgraded)
                    } else {
                        None
                    }
                })
                .collect();
            if safe_relays.is_empty() {
                return Err(
                    "No reachable public group relays to publish Leave proposal".to_string(),
                );
            }
            let classified = nostr_client::send_presigned_event_confirmed_classified(
                commit_event,
                safe_relays,
                Duration::from_secs(10),
                Duration::from_secs(10),
                false,
            )
            .await?;
            if !classified.any_accepted() {
                return Err(format!(
                    "Leave proposal was not accepted by group relays: {}",
                    classified.summary_error()
                ));
            }
        } else {
            // Standalone proposal (e.g. SelfRemove).
            publish_queue::enqueue_targeted(
                commit_event,
                QueueEventType::Group,
                group_relays,
                HashMap::new(),
            )
            .await?;
        }
    } else if staged.queued_intent_id_hex.is_some() {
        arm_convergence_timer(
            pubkey_hex.to_string(),
            mls_group_id_hex.to_string(),
            session_gen,
        );
    }

    Ok(MARMOT_GROUPS
        .peek()
        .iter()
        .find(|g| g.mls_group_id_hex == mls_group_id_hex)
        .cloned())
}

pub(super) async fn finish_staged_commit_flow(
    pubkey_hex: &str,
    mls_group_id_hex: &str,
    staged: nostrblue_protocol::marmot_types::MarmotStagedCommitResult,
    session_gen: u64,
) -> Result<MarmotGroupSummary, String> {
    finish_staged_commit_delivery(pubkey_hex, mls_group_id_hex, staged, session_gen)
        .await?
        .ok_or_else(|| "MLS group summary unavailable after update".to_string())
}

/// Rotate group encryption keys via publish-before-apply MLS SelfUpdate (PCS).
pub async fn rotate_group_keys(mls_group_id_hex: &str) -> Result<u64, String> {
    if is_group_pending_confirmation_resolved(mls_group_id_hex) {
        return Err(
            "Accept this group invitation before rotating encryption keys".to_string(),
        );
    }
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let commit_lock = group_commit_lock(mls_group_id_hex);
    let _commit_guard = commit_lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let staged = match call_marmot_engine(MarmotWorkerRequest::StageSelfUpdate {
        mls_group_id_hex: mls_group_id_hex.to_string(),
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::StagedCommit(s) => *s,
        _ => return Err("Unexpected response from Marmot StageSelfUpdate".to_string()),
    };
    let summary =
        finish_staged_commit_flow(&pubkey_hex, mls_group_id_hex, staged, session_gen).await?;
    Ok(summary.epoch)
}

/// Remove a member (all of their leaves + admin seat) via publish-before-apply Commit.
pub async fn remove_member(
    mls_group_id_hex: &str,
    target_pubkey_hex: &str,
) -> Result<MarmotGroupSummary, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let commit_lock = group_commit_lock(mls_group_id_hex);
    let _commit_guard = commit_lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let staged = match call_marmot_engine(MarmotWorkerRequest::StageRemoveMember {
        mls_group_id_hex: mls_group_id_hex.to_string(),
        target_pubkey_hex: target_pubkey_hex.to_string(),
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::StagedCommit(s) => *s,
        _ => return Err("Unexpected response from Marmot StageRemoveMember".to_string()),
    };
    finish_staged_commit_flow(&pubkey_hex, mls_group_id_hex, staged, session_gen).await
}

/// Update group metadata (name, description, relays, admins, or irreversible disband).
pub async fn update_group_metadata(
    mls_group_id_hex: &str,
    name: Option<String>,
    description: Option<String>,
    relays: Option<Vec<String>>,
    admin_pubkeys: Option<Vec<String>>,
    disband: bool,
) -> Result<MarmotGroupSummary, String> {
    update_group_settings(
        mls_group_id_hex,
        name,
        description,
        relays,
        admin_pubkeys,
        None,
        None,
        None,
        None,
        None,
        disband,
    )
    .await
}

/// Extended group settings mutation supporting `0x8005` disappearing message
/// retention, `0x8007` avatar URL, `0x8002` encrypted Blossom avatar, `0x8004`
/// relays, `0x8003` admins, `0x8001` profile, and irreversible disband.
#[allow(clippy::too_many_arguments)]
pub async fn update_group_settings(
    mls_group_id_hex: &str,
    name: Option<String>,
    description: Option<String>,
    relays: Option<Vec<String>>,
    admin_pubkeys: Option<Vec<String>>,
    retention_secs: Option<u64>,
    avatar_url: Option<Option<String>>,
    avatar_dim: Option<String>,
    avatar_thumbhash: Option<String>,
    encrypted_avatar: Option<Option<MarmotPreparedGroupAvatar>>,
    disband: bool,
) -> Result<MarmotGroupSummary, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let commit_lock = group_commit_lock(mls_group_id_hex);
    let _commit_guard = commit_lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let staged = match call_marmot_engine(MarmotWorkerRequest::StageUpdateGroupMetadata {
        mls_group_id_hex: mls_group_id_hex.to_string(),
        name,
        description,
        relays,
        admin_pubkeys,
        retention_secs,
        avatar_url,
        avatar_dim,
        avatar_thumbhash,
        encrypted_avatar,
        blossom_endpoints: None,
        disband,
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::StagedCommit(s) => *s,
        _ => return Err("Unexpected response from Marmot StageUpdateGroupMetadata".to_string()),
    };
    finish_staged_commit_flow(&pubkey_hex, mls_group_id_hex, staged, session_gen).await
}

/// Update a group's `0x800b` `EncryptedMediaPolicyV2` Blossom upload endpoints.
pub async fn update_group_blossom_endpoints(
    mls_group_id_hex: &str,
    blossom_endpoints: Vec<String>,
) -> Result<MarmotGroupSummary, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let commit_lock = group_commit_lock(mls_group_id_hex);
    let _commit_guard = commit_lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let staged = match call_marmot_engine(MarmotWorkerRequest::StageUpdateGroupMetadata {
        mls_group_id_hex: mls_group_id_hex.to_string(),
        name: None,
        description: None,
        relays: None,
        admin_pubkeys: None,
        retention_secs: None,
        avatar_url: None,
        avatar_dim: None,
        avatar_thumbhash: None,
        encrypted_avatar: None,
        blossom_endpoints: Some(blossom_endpoints),
        disband: false,
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::StagedCommit(s) => *s,
        _ => return Err("Unexpected response from Marmot StageUpdateGroupMetadata".to_string()),
    };
    finish_staged_commit_flow(&pubkey_hex, mls_group_id_hex, staged, session_gen).await
}

/// Leave a Marmot MLS group via MDK `StepDownAndLeave` (for co-admins) or
/// `SelfRemove` (`Leave`), then forget local copy if requested.
pub async fn leave_group(mls_group_id_hex: &str) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let is_admin = MARMOT_GROUPS
        .peek()
        .iter()
        .find(|g| g.mls_group_id_hex == mls_group_id_hex)
        .is_some_and(|g| {
            g.admin_pubkeys
                .iter()
                .any(|a| a.eq_ignore_ascii_case(&pubkey_hex))
        });

    let commit_lock = group_commit_lock(mls_group_id_hex);
    let _commit_guard = commit_lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    // Best-effort pre-departure MIP-05 `kind 449` removal before staging SelfRemove.
    if let Ok(MarmotWorkerResponse::Mutation(rem)) =
        call_marmot_engine(MarmotWorkerRequest::PushV2PrepareDepartureRemovals {
            mls_group_id_hex: Some(mls_group_id_hex.to_string()),
            now_secs: timestamp::now_secs(),
        })
        .await
    {
        let _ = commit_partition_ops(&pubkey_hex, &rem.partition_ops).await;
        apply_drained_effects(&pubkey_hex, rem.effects, false, session_gen).await;
    }
    let staged = match call_marmot_engine(MarmotWorkerRequest::LeaveGroup {
        mls_group_id_hex: mls_group_id_hex.to_string(),
        step_down_if_admin: is_admin,
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::StagedCommit(s) => *s,
        _ => return Err("Unexpected response from Marmot LeaveGroup".to_string()),
    };
    finish_staged_commit_delivery(&pubkey_hex, mls_group_id_hex, staged, session_gen).await?;
    Ok(())
}

/// Drop local MLS state & cached messages for a group (records MDK local reset cutoff).
pub async fn reset_group_local_state(mls_group_id_hex: &str) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let commit_lock = group_commit_lock(mls_group_id_hex);
    let _commit_guard = commit_lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Ok(());
    }
    let mutation = match call_marmot_engine(MarmotWorkerRequest::ForgetLocalGroup {
        mls_group_id_hex: mls_group_id_hex.to_string(),
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::Mutation(m) => *m,
        _ => return Err("Unexpected response from Marmot ForgetLocalGroup".to_string()),
    };
    commit_partition_ops(&pubkey_hex, &mutation.partition_ops).await?;
    if let Some(groups) = mutation.groups {
        refresh_group_signal(groups);
    }
    if let Some(welcomes) = mutation.pending_welcomes {
        refresh_pending_welcomes_signal(welcomes).await;
    }
    MARMOT_MESSAGES.resolve().remove_entry(mls_group_id_hex);
    if ACTIVE_MLS_GROUP.peek().as_deref() == Some(mls_group_id_hex) {
        *ACTIVE_MLS_GROUP.write() = None;
    }
    persist_messages_change(
        &pubkey_hex,
        Vec::new(),
        None,
        Some(mls_group_id_hex.to_string()),
        None,
    )
    .await?;
    apply_drained_effects(&pubkey_hex, mutation.effects, false, session_gen).await;
    Ok(())
}

/// Fetch developer MLS diagnostics for a group (`/marmot/:group_id/info`).
pub async fn get_group_diagnostics(
    mls_group_id_hex: &str,
) -> Result<MarmotDiagnosticsSnapshot, String> {
    ensure_initialized_async().await?;
    match call_marmot_engine(MarmotWorkerRequest::GetGroupDiagnostics {
        mls_group_id_hex: mls_group_id_hex.to_string(),
    })
    .await?
    {
        MarmotWorkerResponse::Diagnostics(d) => Ok(*d),
        _ => Err("Unexpected response from Marmot GetGroupDiagnostics".to_string()),
    }
}

/// Upgrade a group's `RequiredCapabilities` to all currently supported capabilities.
pub async fn upgrade_group_capabilities(
    mls_group_id_hex: &str,
) -> Result<MarmotGroupSummary, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let commit_lock = group_commit_lock(mls_group_id_hex);
    let _commit_guard = commit_lock.lock().await;
    let staged = match call_marmot_engine(MarmotWorkerRequest::UpgradeGroupCapabilities {
        mls_group_id_hex: mls_group_id_hex.to_string(),
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::StagedCommit(s) => *s,
        _ => return Err("Unexpected response from Marmot UpgradeGroupCapabilities".to_string()),
    };
    finish_staged_commit_flow(&pubkey_hex, mls_group_id_hex, staged, session_gen).await
}

