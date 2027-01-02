use super::*;

/// Run MDK-aligned periodic maintenance (debounced to at most once every 5 min
/// unless `force` is true): schedules PCS `SelfUpdate` rotations honoring quiet
/// windows + group-size jitter + 24–36d periodic windows, sweeps expired
/// disappearing messages, and issues authenticated BUD-02 DELETE for condemned
/// outbound `0xF2E1` ratchet-tree blobs.
pub async fn run_maintenance_pass_if_due(session_gen: u64, force: bool) {
    if !auth_store::session_current(session_gen) {
        return;
    }
    let now = timestamp::now_secs();
    let last = LAST_MAINTENANCE_PASS_SECS.load(Ordering::Relaxed);
    if !force && last > 0 && now.saturating_sub(last) < MAINTENANCE_PASS_MIN_INTERVAL_SECS {
        return;
    }
    LAST_MAINTENANCE_PASS_SECS.store(now, Ordering::Relaxed);

    let Ok(pubkey_hex) = active_pubkey_hex() else {
        return;
    };
    flush_pending_outbound_fanouts(session_gen).await;
    if !auth_store::session_current(session_gen) {
        return;
    }
    let _ = sweep_expired_messages_with_cold_prune(true).await;

    let plan = match call_marmot_engine(MarmotWorkerRequest::RunMaintenancePass { now_secs: now })
        .await
    {
        Ok(MarmotWorkerResponse::MaintenancePlan(p)) => *p,
        _ => return,
    };
    if !auth_store::session_current(session_gen) {
        return;
    }
    if let Err(e) = commit_partition_ops(&pubkey_hex, &plan.partition_ops).await {
        log::error!("Failed persisting Marmot maintenance plan partitions: {e}");
        return;
    }
    Box::pin(apply_drained_effects(
        &pubkey_hex,
        plan.effects,
        false,
        session_gen,
    ))
    .await;

    // 1. Execute scheduled PCS SelfUpdate rotations for due active groups.
    for gid in plan.due_self_update_groups {
        if !auth_store::session_current(session_gen) {
            return;
        }
        // P0-27 defense-in-depth: never dial relays or publish commits for a
        // group awaiting explicit invitation confirmation.
        if is_group_pending_confirmation_resolved(&gid) {
            log::debug!(
                "Skipping scheduled PCS SelfUpdate for unaccepted Marmot invitation {gid}"
            );
            continue;
        }
        if rotate_group_keys(&gid).await.is_ok()
            && let Ok(MarmotWorkerResponse::Mutation(m)) =
                call_marmot_engine(MarmotWorkerRequest::MarkGroupMaintenanceRotated {
                    mls_group_id_hex: gid,
                    now_secs: timestamp::now_secs(),
                })
                .await
            && let Err(e) = commit_partition_ops(&pubkey_hex, &m.partition_ops).await
        {
            log::error!("Failed persisting MarkGroupMaintenanceRotated: {e}");
        }
    }

    // 2. Delete condemned outbound `0xF2E1` ratchet-tree blobs from Blossom
    //    using each blob's per-blob ephemeral secp256k1 upload key.
    for blob in plan.condemned_ratchet_tree_blobs {
        if !auth_store::session_current(session_gen) {
            return;
        }
        let Ok(sk) = SecretKey::from_hex(&blob.upload_secret_key_hex) else {
            continue;
        };
        let upload_keys = Keys::new(sk);
        let mut all_ok = true;
        for locator_url in &blob.locator_urls {
            if let Ok(parsed) = url::Url::parse(locator_url)
                && let Some(host) = parsed.host_str()
            {
                let origin = match parsed.port() {
                    Some(port) => format!("{}://{host}:{port}", parsed.scheme()),
                    None => format!("{}://{host}", parsed.scheme()),
                };
                if crate::stores::blossom_store::delete_blob_with_keys(
                    &blob.blob_sha256_hex,
                    &origin,
                    &upload_keys,
                )
                .await
                .is_err()
                {
                    all_ok = false;
                }
            }
        }
        if all_ok
            && let Ok(MarmotWorkerResponse::Mutation(m)) =
                call_marmot_engine(MarmotWorkerRequest::MarkRatchetTreeBlobDeleted {
                    blob_sha256_hex: blob.blob_sha256_hex,
                    now_secs: timestamp::now_secs(),
                })
                .await
            && let Err(e) = commit_partition_ops(&pubkey_hex, &m.partition_ops).await
        {
            log::error!("Failed persisting MarkRatchetTreeBlobDeleted: {e}");
        }
    }

    // 3. Publish validated Coordinator `kind 1159` group-recovery commits
    //    (`SendIntent::RecoverMembers`) and deliver replacement Welcomes.
    for (gid, staged_recovery) in plan.due_recovery_commits {
        if !auth_store::session_current(session_gen) {
            return;
        }
        let lock = group_commit_lock(&gid);
        let _guard = lock.lock().await;
        if !auth_store::session_current(session_gen) {
            return;
        }
        if let Err(e) = finish_staged_commit_flow(&pubkey_hex, &gid, staged_recovery, session_gen)
            .await
        {
            log::warn!("Coordinator recovery commit for {gid} deferred: {e}");
        }
    }

    // 4. Execute automatic Post-Quantum (`0x0020`) `ReInit` upgrade steps
    //    (paced to at most 1 action per pass by MDK maintenance planner).
    for gid in plan.due_reinit_request_groups {
        if !auth_store::session_current(session_gen) {
            return;
        }
        if let Err(e) = request_reinit_key_packages(&gid).await {
            log::debug!("Auto-ReInit kind-462 request for {gid} deferred: {e}");
        }
    }
    for gid in plan.due_reinit_commit_groups {
        if !auth_store::session_current(session_gen) {
            return;
        }
        if let Err(e) = upgrade_group_to_post_quantum(&gid).await {
            log::debug!("Auto-ReInit commit for {gid} deferred: {e}");
        }
    }

    // 5. Enforce canonical 6–7d KeyPackage periodic refresh, capability changes,
    //    and post-forget immediate rotation.
    if auth_store::session_current(session_gen)
        && let Err(e) = ensure_key_package_published().await
    {
        log::debug!("Maintenance KeyPackage health refresh skipped: {e}");
    }

    // 6. Inspect own `kind 30443` slots on relays against trusted `0x800e`
    //    roster to surface unrecognized sign-ins and compromise warnings.
    let has_device_group = MARMOT_GROUPS.peek().iter().any(|g| g.is_device_group);
    if auth_store::session_current(session_gen)
        && has_device_group
        && let Err(e) = check_sign_in_alerts().await
    {
        log::debug!("Maintenance sign-in slot check skipped: {e}");
    }
}

/// Retry hydration for a group that was quarantined during session open.
pub async fn retry_group_hydration(mls_group_id_hex: &str) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let lock = group_commit_lock(mls_group_id_hex);
    let _guard = lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let res = match call_marmot_engine(MarmotWorkerRequest::RetryGroupHydration {
        mls_group_id_hex: mls_group_id_hex.to_string(),
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::Mutation(m) => *m,
        _ => return Err("Unexpected response from Marmot RetryGroupHydration".to_string()),
    };
    commit_partition_ops(&pubkey_hex, &res.partition_ops).await?;
    if let Some(groups) = res.groups {
        refresh_group_signal(groups);
    }
    apply_drained_effects(&pubkey_hex, res.effects, false, session_gen).await;
    Ok(())
}
pub(super) fn spawn_refresh_peer_pq_key_alerts(session_gen: u64) {
    platform_spawn::spawn_forever_catch_unwind("marmot_refresh_pq_alerts", async move {
        if !auth_store::session_current(session_gen) {
            return;
        }
        if let Ok(alerts) = list_peer_pq_key_alerts().await
            && auth_store::session_current(session_gen)
            && dioxus::core::Runtime::try_current().is_some()
        {
            *MARMOT_PEER_PQ_ALERTS.write() = alerts;
        }
    });
}

pub async fn check_own_key_package_health() -> Result<MarmotOwnedKeyPackageHealth, String> {
    ensure_initialized_async().await?;
    match call_marmot_engine(MarmotWorkerRequest::CheckOwnKeyPackageHealth {
        now_secs: timestamp::now_secs(),
        current_relays: fallback_group_relays(),
    })
    .await?
    {
        MarmotWorkerResponse::KeyPackageHealth(h) => Ok(*h),
        _ => Err("Unexpected response from CheckOwnKeyPackageHealth".to_string()),
    }
}
pub async fn list_peer_pq_key_alerts() -> Result<Vec<MarmotPeerPqKeyAlert>, String> {
    ensure_initialized_async().await?;
    match call_marmot_engine(MarmotWorkerRequest::ListPeerPqKeyAlerts).await? {
        MarmotWorkerResponse::PeerPqKeyAlerts { alerts } => {
            if dioxus::core::Runtime::try_current().is_some() {
                *MARMOT_PEER_PQ_ALERTS.write() = alerts.clone();
            }
            Ok(alerts)
        }
        _ => Err("Unexpected response from ListPeerPqKeyAlerts".to_string()),
    }
}

pub async fn confirm_peer_pq_key(
    account_id_hex: &str,
    observed_pq_key_hash_hex: Option<String>,
) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let res = match call_marmot_engine(MarmotWorkerRequest::ConfirmPeerPqKey {
        account_id_hex: account_id_hex.to_string(),
        observed_pq_key_hash_hex,
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::Mutation(m) => *m,
        _ => return Err("Unexpected response from ConfirmPeerPqKey".to_string()),
    };
    commit_partition_ops(&pubkey_hex, &res.partition_ops).await?;
    apply_drained_effects(&pubkey_hex, res.effects, false, session_gen).await;
    let _ = list_peer_pq_key_alerts().await;
    Ok(())
}

pub async fn dismiss_peer_pq_key_alert(
    account_id_hex: &str,
    observed_pq_key_hash_hex: Option<String>,
) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let res = match call_marmot_engine(MarmotWorkerRequest::DismissPeerPqKeyAlert {
        account_id_hex: account_id_hex.to_string(),
        observed_pq_key_hash_hex,
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::Mutation(m) => *m,
        _ => return Err("Unexpected response from DismissPeerPqKeyAlert".to_string()),
    };
    commit_partition_ops(&pubkey_hex, &res.partition_ops).await?;
    apply_drained_effects(&pubkey_hex, res.effects, false, session_gen).await;
    let _ = list_peer_pq_key_alerts().await;
    Ok(())
}
/// Inspect aggregate privacy-safe readiness to upgrade a classical `0x0001`
/// group to Post-Quantum `0x0020` via `0x8010` `ReInit`.
pub async fn get_reinit_readiness(mls_group_id_hex: &str) -> Result<MarmotReinitReadiness, String> {
    ensure_initialized_async().await?;
    match call_marmot_engine(MarmotWorkerRequest::GetReinitReadiness {
        mls_group_id_hex: mls_group_id_hex.to_string(),
        target_ciphersuite: CIPHERSUITE_PQ_0X0020,
    })
    .await?
    {
        MarmotWorkerResponse::ReinitReadiness(r) => Ok(r),
        _ => Err("Unexpected response from Marmot GetReinitReadiness".to_string()),
    }
}

/// Broadcast an inner `kind 462` `ReInitKeyPackageRequest` inside a classical
/// group so member leaves automatically reply with fresh `0x0020` PQ offers (`463`).
pub async fn request_reinit_key_packages(mls_group_id_hex: &str) -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let lock = group_commit_lock(mls_group_id_hex);
    let _guard = lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let enc = match call_marmot_engine(MarmotWorkerRequest::RequestReinitKeyPackages {
        mls_group_id_hex: mls_group_id_hex.to_string(),
        target_ciphersuite: CIPHERSUITE_PQ_0X0020,
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::EncryptedApp(e) => *e,
        _ => return Err("Unexpected response from Marmot RequestReinitKeyPackages".to_string()),
    };
    commit_partition_ops(&pubkey_hex, &enc.partition_ops).await?;
    apply_drained_effects(&pubkey_hex, enc.effects, false, session_gen).await;
    drop(_guard);

    let mut relays = enc.group_relays;
    if relays.is_empty() {
        relays = fallback_group_relays();
    }
    if let Some(outer_ev) = enc.outer_event {
        if let Ok(mut seen) = seen_events_lock().lock() {
            seen.insert(outer_ev.id.to_hex());
        }
        publish_queue::enqueue_targeted(outer_ev, QueueEventType::Group, relays, HashMap::new())
            .await?;
    } else if enc.queued_intent_id_hex.is_some() {
        arm_convergence_timer(
            pubkey_hex,
            mls_group_id_hex.to_string(),
            session_gen,
        );
    }
    Ok(())
}

/// Upgrade a classical `0x0001` group to Post-Quantum `0x0020`:
/// - Checks `reinit_readiness`.
/// - If peer `0x0020` KeyPackage offers (`463`) are still missing, broadcasts
///   inner `kind 462` to request them and returns a progress status message.
/// - Once all required offers are present, stages and publishes the Phase-1
///   `ReInit` Commit (`0x8010`). Phase 2 (`complete_reinit_phase2`) fires
///   automatically once the predecessor group settles.
pub async fn upgrade_group_to_post_quantum(mls_group_id_hex: &str) -> Result<String, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let readiness = get_reinit_readiness(mls_group_id_hex).await?;
    if !readiness.all_capabilities_ready {
        return Err(format!(
            "Cannot upgrade yet: {}/{} member devices advertise Post-Quantum (0x0020) support",
            readiness.capability_ready_leaves, readiness.total_leaves
        ));
    }
    if !readiness.all_offers_ready {
        request_reinit_key_packages(mls_group_id_hex).await?;
        return Ok(format!(
            "Requested post-quantum keys from peers ({}/{} offers ready). Try upgrading again once peers respond.",
            readiness.offer_ready_leaves, readiness.offer_required_leaves
        ));
    }
    let pubkey_hex = active_pubkey_hex()?;
    let lock = group_commit_lock(mls_group_id_hex);
    let _guard = lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let staged = match call_marmot_engine(MarmotWorkerRequest::StageReinitCommit {
        mls_group_id_hex: mls_group_id_hex.to_string(),
        target_ciphersuite: CIPHERSUITE_PQ_0X0020,
        now_secs: timestamp::now_secs(),
    })
    .await?
    {
        MarmotWorkerResponse::StagedCommit(s) => *s,
        _ => return Err("Unexpected response from Marmot StageReinitCommit".to_string()),
    };
    let _ = finish_staged_commit_flow(&pubkey_hex, mls_group_id_hex, staged, session_gen).await?;
    Ok("Post-quantum ReInit commit published; successor group will open once settled.".to_string())
}

/// Complete Phase 2 of a settled `0x8010` `ReInit` as `primary_creator`:
/// creates the Epoch-1 `0x0020` successor group `G_new`, uploads an external
/// `0xF2E1` ratchet-tree blob via Policy A (`64 KiB` sealed Welcome threshold,
/// trying predecessor tombstone Blossom endpoints first, then user Blossom
/// servers up to 2 locators) when required, persists partitions (even on
/// `Commit`/`Abort` errors), updates `MARMOT_GROUPS`, and delivers Epoch-1 Welcomes.
pub async fn complete_reinit_phase2(old_group_id_hex: &str) -> Result<MarmotGroupSummary, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    let pubkey_hex = active_pubkey_hex()?;
    let lock = group_commit_lock(old_group_id_hex);
    let _guard = lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }

    // W2-P1-15: Measure Policy A (`64 KiB` sealed Welcome size) before choosing
    // inline vs external `0xF2E1` ratchet-tree upload.
    let (needs_external_tree, predecessor_endpoints) = match call_marmot_engine(
        MarmotWorkerRequest::MeasureReinitPhase2NeedsExternalTree {
            old_group_id_hex: old_group_id_hex.to_string(),
            inline_threshold_bytes: RATCHET_TREE_INLINE_THRESHOLD_BYTES,
        },
    )
    .await?
    {
        MarmotWorkerResponse::ReinitPhase2ExternalTreeMeasure {
            needs_external_tree,
            predecessor_blossom_endpoints,
            ..
        } => (needs_external_tree, predecessor_blossom_endpoints),
        _ => {
            return Err(
                "Unexpected response from Marmot MeasureReinitPhase2NeedsExternalTree".to_string(),
            );
        }
    };

    let res = if needs_external_tree {
        // Tier 1: predecessor tombstone `encrypted-media.v2` Blossom endpoints.
        // Tier 2: user/deployment Blossom servers (deduped).
        let mut ordered_endpoints: Vec<String> = Vec::new();
        for ep in predecessor_endpoints {
            let trimmed = ep.trim();
            if !trimmed.is_empty()
                && !ordered_endpoints.iter().any(|e| e.eq_ignore_ascii_case(trimmed))
            {
                ordered_endpoints.push(trimmed.to_string());
            }
        }
        for ep in crate::stores::blossom_store::get_servers() {
            let trimmed = ep.trim();
            if !trimmed.is_empty()
                && !ordered_endpoints.iter().any(|e| e.eq_ignore_ascii_case(trimmed))
            {
                ordered_endpoints.push(trimmed.to_string());
            }
        }
        let (blob, prep_ops) = match call_marmot_engine(
            MarmotWorkerRequest::PrepareReinitPhase2ExternalTree {
                old_group_id_hex: old_group_id_hex.to_string(),
                blossom_endpoints: ordered_endpoints,
                now_secs: timestamp::now_secs(),
            },
        )
        .await?
        {
            MarmotWorkerResponse::PreparedReinitPhase2ExternalTree {
                blob,
                partition_ops,
            } => (blob, partition_ops),
            _ => {
                return Err(
                    "Unexpected response from Marmot PrepareReinitPhase2ExternalTree".to_string(),
                );
            }
        };
        commit_partition_ops(&pubkey_hex, &prep_ops).await?;

        match upload_ratchet_tree_blob_to_blossom(&blob).await {
            Ok(uploaded_locators) => {
                let (result, commit_ops) = match call_marmot_engine(
                    MarmotWorkerRequest::CommitReinitPhase2ExternalTree {
                        blob_sha256_hex: blob.blob_sha256_hex.clone(),
                        uploaded_locators,
                        now_secs: timestamp::now_secs(),
                    },
                )
                .await?
                {
                    MarmotWorkerResponse::ReinitPhase2CommitOutcome {
                        result,
                        partition_ops,
                    } => (result, partition_ops),
                    _ => {
                        return Err(
                            "Unexpected response from Marmot CommitReinitPhase2ExternalTree"
                                .to_string(),
                        );
                    }
                };
                // Always persist dirty partitions even when Commit fails so blob
                // condemnation and staged `G_new` cleanup survive reloads.
                if let Err(e) = commit_partition_ops(&pubkey_hex, &commit_ops).await {
                    log::error!(
                        "Failed persisting CommitReinitPhase2ExternalTree partitions: {e}"
                    );
                }
                match result {
                    Ok(r) => *r,
                    Err(e) => return Err(e),
                }
            }
            Err(upload_err) => {
                if let Ok(MarmotWorkerResponse::Mutation(m)) = call_marmot_engine(
                    MarmotWorkerRequest::AbortReinitPhase2ExternalTree {
                        blob_sha256_hex: blob.blob_sha256_hex,
                        reason: "upload_failed".to_string(),
                    },
                )
                .await
                    && let Err(e) = commit_partition_ops(&pubkey_hex, &m.partition_ops).await
                {
                    log::error!(
                        "Failed persisting AbortReinitPhase2ExternalTree rollback: {e}"
                    );
                }
                return Err(upload_err);
            }
        }
    } else {
        let inline_res = match call_marmot_engine(MarmotWorkerRequest::CompleteReinitPhase2 {
            old_group_id_hex: old_group_id_hex.to_string(),
            now_secs: timestamp::now_secs(),
        })
        .await?
        {
            MarmotWorkerResponse::ReinitPhase2(r) => *r,
            _ => return Err("Unexpected response from Marmot CompleteReinitPhase2".to_string()),
        };
        commit_partition_ops(&pubkey_hex, &inline_res.partition_ops).await?;
        inline_res
    };

    refresh_group_signal(res.groups);
    Box::pin(apply_drained_effects(
        &pubkey_hex,
        res.effects,
        false,
        session_gen,
    ))
    .await;
    if !res.welcomes.is_empty() {
        deliver_outbound_welcomes(
            &res.new_group.mls_group_id_hex,
            res.welcomes,
            &HashMap::new(),
            session_gen,
        )
        .await?;
    }
    Ok(res.new_group)
}

/// Validate a MIP-05 push server configuration (including trial `XWingDraft06`
/// HPKE `seal` verifying `enc.len() == 1,120` and derived `server_key_id`)
/// through the native or Web Worker Marmot engine (`W2-P1-15` / `Phase 0.4`).
pub async fn validate_mip05_server_config(
    server_pubkey_hex: &str,
    server_kem_pk_hex: &str,
    server_key_id_hex: &str,
    relay_hint: Option<String>,
) -> Result<String, String> {
    match call_marmot_engine(MarmotWorkerRequest::ValidateMip05ServerConfig {
        server_pubkey_hex: server_pubkey_hex.trim().to_string(),
        server_kem_pk_hex: server_kem_pk_hex.trim().to_string(),
        server_key_id_hex: server_key_id_hex.trim().to_string(),
        relay_hint: relay_hint
            .map(|r| r.trim().to_string())
            .filter(|r| !r.is_empty()),
    })
    .await?
    {
        MarmotWorkerResponse::Mip05ServerConfigValidated {
            server_key_id_hex, ..
        } => Ok(server_key_id_hex),
        _ => Err("Unexpected response from Marmot ValidateMip05ServerConfig".to_string()),
    }
}
