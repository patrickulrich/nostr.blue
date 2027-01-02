use super::*;

impl MdkAccountSession {
    /// Evaluate MDK-aligned periodic maintenance across all active groups:
    /// - Enrolls groups in `GroupMaintenanceState` (`MaintenanceStorage`) with
    ///   deterministic 24–36d periodic PCS rotation windows.
    /// - Enforces quiet window (>= 60s since last group activity / post-EOSE grace)
    ///   and group-size-scaled jitter (up to 15 minutes) so multi-member groups
    ///   never storm commits simultaneously on join or reconnect.
    /// - Reconciles `RatchetTreeCustodyStorage` and returns condemned outbound
    ///   `0xF2E1` blobs awaiting remote Blossom BUD-02 DELETE.
    pub fn run_maintenance_pass(
        &mut self,
        now_secs: u64,
    ) -> Result<MarmotMaintenancePlan, String> {
        const QUIET_WINDOW_SECS: u64 = 60;
        const PERIODIC_MIN_SECS: u64 = 24 * 24 * 60 * 60;
        const PERIODIC_SPAN_SECS: u64 = 12 * 24 * 60 * 60;
        const MAX_SIZE_JITTER_SECS: u64 = 15 * 60;

        self.last_known_now_secs = now_secs;
        // Heal any pre-existing future-skewed persisted sync cursors durably.
        let _ = self.storage.update_group_sync_cursors_clamped(&[], now_secs);
        // Hard-delete replaced KeyPackage private material + welcome_wrap_key once
        // its canonical 24h replacement grace window (`min(replaced_at + 86_400, not_after)`)
        // has elapsed.
        let _ = self.retire_expired_retained_key_packages(now_secs);
        let _ = self.engine()?.ratchet_tree_custody().reconcile(now_secs);
        let periodic_policy = self
            .storage
            .periodic_maintenance_policy()
            .unwrap_or_default();

        let mut due_self_update_groups = Vec::new();
        let mut due_reinit_request_groups = Vec::new();
        let mut due_reinit_commit_groups = Vec::new();
        let mut due_recovery_commits = Vec::new();
        let records = self.storage.list_group_records().unwrap_or_default();
        for record in records {
            let gid = &record.id;
            if record.disbanded.is_some() || record.removed || record.unrecoverable {
                // Terminal groups cannot rotate: close any open obligations cleanly.
                if let Ok(obligations) = self.storage.list_maintenance_obligations_for_group(gid) {
                    for mut ob in obligations {
                        if !matches!(ob.phase, MaintenancePhase::Complete | MaintenancePhase::Failed)
                        {
                            ob.phase = MaintenancePhase::Failed;
                            ob.last_failure_code = Some("group_terminal".to_string());
                            let _ = self.storage.put_maintenance_obligation(&ob);
                        }
                    }
                }
                continue;
            }
            // P0-27 zero-fetch privacy wall: NEVER enroll `GroupMaintenanceState`
            // (`enrolled_at`, `next_periodic_rotation_at`) or emit `SelfUpdate`
            // actions for unanswered (`pending_confirmation`) or declined groups
            // (resolved through `ReInit` lineage head).
            let head_gid = self.resolve_reinit_head(gid);
            if !self.is_device_group_id(gid)
                && !self.is_device_group_id(&head_gid)
                && (self.storage.get_group_confirmation(gid).is_unaccepted()
                    || self.storage.get_group_confirmation(&head_gid).is_unaccepted())
            {
                continue;
            }
            let gid_hex = hex::encode(gid.as_slice());
            if self
                .engine()
                .ok()
                .is_some_and(|e| e.quarantined_groups().iter().any(|(q, _)| q == gid))
            {
                continue;
            }
            if matches!(
                self.engine().ok().and_then(|e| e.epoch_state(gid)),
                Some(EpochState::PendingPublish(_))
            ) {
                continue;
            }

            let member_count = self
                .engine()
                .ok()
                .and_then(|e| e.members(gid).ok())
                .map(|m| m.len())
                .unwrap_or(record.members.len())
                .max(1);
            let max_jitter = ((member_count as u64).saturating_mul(15)).min(MAX_SIZE_JITTER_SECS);
            let mut h = Sha256::new();
            h.update(b"marmot-maintenance-jitter-v1");
            h.update(self.pubkey_hex.as_bytes());
            h.update(gid.as_slice());
            let digest = h.finalize();
            let seed = u64::from_be_bytes(digest[..8].try_into().unwrap_or([0; 8]));
            let group_jitter_secs = if max_jitter > 0 {
                seed % (max_jitter + 1)
            } else {
                0
            };

            let periodic_enabled = periodic_policy == PeriodicMaintenancePolicy::EnabledForNewGroups;
            let mut state = self
                .storage
                .group_maintenance(gid)
                .ok()
                .flatten()
                .unwrap_or_else(|| GroupMaintenanceState {
                    group_id: gid.clone(),
                    enrolled_at: Some(MdkTimestamp(now_secs)),
                    periodic_enrolled: periodic_enabled,
                    last_own_leaf_rotation_at: None,
                    next_periodic_rotation_at: None,
                    leaf_refresh_due_at: None,
                    post_join_history: None,
                    reinit_request: None,
                    reinit_candidates: Vec::new(),
                    reinit_auto_upgrade: None,
                });

            let mut state_dirty = false;
            if state.enrolled_at.is_none() {
                state.enrolled_at = Some(MdkTimestamp(now_secs));
                state.periodic_enrolled = periodic_enabled;
                state_dirty = true;
            }
            if periodic_enabled && state.periodic_enrolled && state.next_periodic_rotation_at.is_none()
            {
                let period = PERIODIC_MIN_SECS.saturating_add(seed % (PERIODIC_SPAN_SECS + 1));
                let anchor = state
                    .last_own_leaf_rotation_at
                    .or(state.enrolled_at)
                    .map(|t| t.0)
                    .unwrap_or(now_secs);
                state.next_periodic_rotation_at = Some(MdkTimestamp(anchor.saturating_add(period)));
                state_dirty = true;
            }
            // Stale own-leaf capability / component check (app components,
            // device tag, leaf instance, 0x8011 v3 proof, or ciphersuite
            // capabilities). Sample a deterministic jittered `leaf_refresh_due_at`
            // (up to 15 min) once per stale period so multi-member groups do
            // not commit simultaneously after a client upgrade.
            let leaf_needs_refresh = self.engine().ok().is_some_and(|e| {
                let missing_components = e
                    .own_leaf_missing_app_components(gid)
                    .ok()
                    .is_some_and(|m| !m.is_empty());
                let ciphersuites_stale = e
                    .own_leaf_ciphersuites_stale(gid)
                    .ok()
                    .unwrap_or(false);
                missing_components || ciphersuites_stale
            });
            if leaf_needs_refresh {
                if state.leaf_refresh_due_at.is_none() {
                    let delay = if self.is_device_group_id(gid) {
                        // Device group leaf capability advertisement should land
                        // promptly so the 15-minute secondary dwell can start.
                        0
                    } else {
                        seed % (MAX_SIZE_JITTER_SECS + 1)
                    };
                    state.leaf_refresh_due_at = Some(MdkTimestamp(now_secs.saturating_add(delay)));
                    state_dirty = true;
                }
            } else if state.leaf_refresh_due_at.is_some() {
                state.leaf_refresh_due_at = None;
                state_dirty = true;
            }
            if state_dirty {
                let _ = self.storage.put_group_maintenance(&state);
            }

            let last_act = self
                .last_group_activity_secs
                .get(gid.as_slice())
                .copied()
                .unwrap_or(0)
                .max(self.storage.get_group_last_activity_secs(gid));
            let quiet_elapsed = now_secs.saturating_sub(last_act) >= QUIET_WINDOW_SECS;
            if !quiet_elapsed {
                continue;
            }

            // Honor durable MDK `MaintenanceObligation` records first — especially
            // `MaintenanceTrigger::Manual` replay-rotation obligations created by
            // `cgka-engine` after checkpoint rewind (`require_replay_rotation`)!
            let open_obligations = self
                .storage
                .list_maintenance_obligations_for_group(gid)
                .unwrap_or_default();
            let obligation_due = open_obligations.iter().any(|ob| {
                if matches!(ob.phase, MaintenancePhase::Complete | MaintenancePhase::Failed) {
                    return false;
                }
                let not_before_ok = ob.not_before.is_none_or(|nb| now_secs >= nb.0);
                let grace_ok = ob.grace_until.is_none_or(|gu| now_secs >= gu.0);
                match ob.trigger {
                    MaintenanceTrigger::Manual => not_before_ok,
                    MaintenanceTrigger::PostJoin => not_before_ok && grace_ok,
                    MaintenanceTrigger::Periodic => periodic_enabled && not_before_ok,
                }
            });

            let enrolled_at = state.enrolled_at.map(|t| t.0).unwrap_or(now_secs);
            let post_join_due = state.last_own_leaf_rotation_at.is_none()
                && record.join_epoch.0 > 0
                && now_secs >= enrolled_at.saturating_add(QUIET_WINDOW_SECS + group_jitter_secs);
            let periodic_due = periodic_enabled
                && state.periodic_enrolled
                && state
                    .next_periodic_rotation_at
                    .is_some_and(|due| now_secs >= due.0.saturating_add(group_jitter_secs));
            let leaf_refresh_due = state
                .leaf_refresh_due_at
                .is_some_and(|due| now_secs >= due.0);

            if obligation_due || post_join_due || periodic_due || leaf_refresh_due {
                due_self_update_groups.push(gid_hex.clone());
            }

            // Pace automatic PQ `ReInit` upgrades to at most 1 send per pass.
            if due_reinit_request_groups.is_empty() && due_reinit_commit_groups.is_empty() {
                let (reinit_dirty, reinit_action) =
                    self.evaluate_reinit_auto_upgrade(gid, &mut state, seed, now_secs);
                if reinit_dirty {
                    let _ = self.storage.put_group_maintenance(&state);
                }
                match reinit_action {
                    Some(cgka_traits::maintenance::ReInitAutoUpgradeStep::RequestOffers) => {
                        due_reinit_request_groups.push(gid_hex);
                    }
                    Some(cgka_traits::maintenance::ReInitAutoUpgradeStep::Commit) => {
                        due_reinit_commit_groups.push(gid_hex);
                    }
                    None => {}
                }
            }
        }

        let condemned_ratchet_tree_blobs: Vec<MarmotCondemnedRatchetTreeBlob> = self
            .storage
            .list_outbound_ratchet_tree_blobs(None, Some(OutboundRatchetTreeBlobState::Condemned))
            .unwrap_or_default()
            .into_iter()
            .filter_map(|blob| {
                let locator_urls: Vec<String> = blob
                    .locators
                    .iter()
                    .map(|loc| loc.value.clone())
                    .collect();
                if locator_urls.is_empty() {
                    let _ = self
                        .storage
                        .delete_outbound_ratchet_tree_blob(&blob.blob_sha256);
                    return None;
                }
                Some(MarmotCondemnedRatchetTreeBlob {
                    blob_sha256_hex: hex::encode(blob.blob_sha256),
                    upload_secret_key_hex: hex::encode(blob.upload_secret_key),
                    locator_urls,
                })
            })
            .collect();

        let mut effects = self.drain_effects(now_secs)?;
        self.expire_stale_pairing_sessions(now_secs);
        self.retry_stashed_sibling_welcomes(now_secs, &mut effects);
        self.run_pq_seed_maintenance(now_secs, &mut effects);
        self.run_small_state_maintenance(now_secs, &mut effects);
        self.run_group_recovery_maintenance(now_secs, &mut effects, &mut due_recovery_commits);
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;

        Ok(MarmotMaintenancePlan {
            due_self_update_groups,
            condemned_ratchet_tree_blobs,
            due_reinit_request_groups,
            due_reinit_commit_groups,
            due_recovery_commits,
            partition_ops,
            effects,
        })
    }

    /// Initialize `GroupMaintenanceState.enrolled_at` and Post-Join quiet/grace
    /// strictly upon explicit invitation acceptance (`P0-27`), so an unanswered
    /// invite never ages its enrollment clock or races with post-accept EOSE sync.
    pub(super) fn enroll_group_maintenance_on_accept(&mut self, gid: &GroupId, now_secs: u64) {
        const PERIODIC_MIN_SECS: u64 = 24 * 24 * 60 * 60;
        const PERIODIC_SPAN_SECS: u64 = 12 * 24 * 60 * 60;

        self.last_group_activity_secs
            .insert(gid.as_slice().to_vec(), now_secs);
        let _ = self.storage.record_group_activity_secs(gid, now_secs);
        let periodic_enabled = self
            .storage
            .periodic_maintenance_policy()
            .unwrap_or_default()
            == PeriodicMaintenancePolicy::EnabledForNewGroups;
        let mut h = Sha256::new();
        h.update(b"marmot-maintenance-jitter-v1");
        h.update(self.pubkey_hex.as_bytes());
        h.update(gid.as_slice());
        let digest = h.finalize();
        let seed = u64::from_be_bytes(digest[..8].try_into().unwrap_or([0; 8]));

        let mut state = self
            .storage
            .group_maintenance(gid)
            .ok()
            .flatten()
            .unwrap_or_else(|| GroupMaintenanceState {
                group_id: gid.clone(),
                enrolled_at: Some(MdkTimestamp(now_secs)),
                periodic_enrolled: periodic_enabled,
                last_own_leaf_rotation_at: None,
                next_periodic_rotation_at: None,
                leaf_refresh_due_at: None,
                post_join_history: None,
                reinit_request: None,
                reinit_candidates: Vec::new(),
                reinit_auto_upgrade: None,
            });
        state.enrolled_at = Some(MdkTimestamp(now_secs));
        state.periodic_enrolled = periodic_enabled;
        if periodic_enabled && state.next_periodic_rotation_at.is_none() {
            let period = PERIODIC_MIN_SECS.saturating_add(seed % (PERIODIC_SPAN_SECS + 1));
            state.next_periodic_rotation_at = Some(MdkTimestamp(now_secs.saturating_add(period)));
        }
        let _ = self.storage.put_group_maintenance(&state);
    }

    pub fn mark_group_maintenance_rotated(
        &mut self,
        mls_group_id_hex: &str,
        now_secs: u64,
    ) -> Result<Vec<StoragePartitionOp>, String> {
        const PERIODIC_MIN_SECS: u64 = 24 * 24 * 60 * 60;
        const PERIODIC_SPAN_SECS: u64 = 12 * 24 * 60 * 60;
        let gid = parse_group_id(mls_group_id_hex)?;
        let mut h = Sha256::new();
        h.update(b"marmot-periodic-next-v1");
        h.update(gid.as_slice());
        h.update(now_secs.to_be_bytes());
        let digest = h.finalize();
        let seed = u64::from_be_bytes(digest[..8].try_into().unwrap_or([0; 8]));
        let period = PERIODIC_MIN_SECS.saturating_add(seed % (PERIODIC_SPAN_SECS + 1));

        let periodic_enabled = self
            .storage
            .periodic_maintenance_policy()
            .unwrap_or_default()
            == PeriodicMaintenancePolicy::EnabledForNewGroups;
        let mut state = self
            .storage
            .group_maintenance(&gid)
            .ok()
            .flatten()
            .unwrap_or_else(|| GroupMaintenanceState {
                group_id: gid.clone(),
                enrolled_at: Some(MdkTimestamp(now_secs)),
                periodic_enrolled: periodic_enabled,
                last_own_leaf_rotation_at: None,
                next_periodic_rotation_at: None,
                leaf_refresh_due_at: None,
                post_join_history: None,
                reinit_request: None,
                reinit_candidates: Vec::new(),
                reinit_auto_upgrade: None,
            });
        self.last_known_now_secs = self.last_known_now_secs.max(now_secs);
        self.last_group_activity_secs
            .insert(gid.as_slice().to_vec(), now_secs);
        let _ = self.storage.record_group_activity_secs(&gid, now_secs);
        state.last_own_leaf_rotation_at = Some(MdkTimestamp(now_secs));
        if periodic_enabled {
            state.periodic_enrolled = true;
            state.next_periodic_rotation_at = Some(MdkTimestamp(now_secs.saturating_add(period)));
        }
        let leaf_still_stale = self.engine().ok().is_some_and(|e| {
            e.own_leaf_missing_app_components(&gid)
                .ok()
                .is_some_and(|m| !m.is_empty())
                || e.own_leaf_ciphersuites_stale(&gid).ok().unwrap_or(false)
        });
        if !leaf_still_stale {
            state.leaf_refresh_due_at = None;
        }
        self.storage
            .put_group_maintenance(&state)
            .map_err(|e| format!("failed saving GroupMaintenanceState: {e}"))?;

        // Complete ONLY obligations actually satisfied by the rotated leaf and
        // epoch (leaving replay-rotation markers for unrotated epochs or future
        // `not_before` obligations open).
        const REPLAY_ROTATION_PREFIX: &[u8] = b"marmot-replay-rotation-v1/";
        let current_leaf_hash = self.engine().ok().and_then(|e| e.own_leaf_hash(&gid).ok());
        let current_epoch = self
            .storage
            .get_group(&gid)
            .ok()
            .map(|g| g.epoch.0)
            .unwrap_or(0);
        if let Ok(obligations) = self.storage.list_maintenance_obligations_for_group(&gid) {
            for mut ob in obligations {
                if matches!(ob.phase, MaintenancePhase::Complete | MaintenancePhase::Failed) {
                    continue;
                }
                let leaf_changed = match (&ob.own_leaf_baseline_hash, &current_leaf_hash) {
                    (Some(base), Some(cur)) => base != cur,
                    _ => true,
                };
                if !leaf_changed {
                    continue;
                }
                let satisfied = if let Some(suffix) =
                    ob.id.as_slice().strip_prefix(REPLAY_ROTATION_PREFIX)
                    && suffix.len() == 8 + 32
                {
                    let mut epoch_bytes = [0u8; 8];
                    epoch_bytes.copy_from_slice(&suffix[..8]);
                    current_epoch > u64::from_be_bytes(epoch_bytes)
                } else {
                    match ob.trigger {
                        MaintenanceTrigger::Manual => {
                            ob.not_before.is_none_or(|nb| now_secs >= nb.0)
                        }
                        MaintenanceTrigger::PostJoin => {
                            ob.not_before.is_none_or(|nb| now_secs >= nb.0)
                        }
                        MaintenanceTrigger::Periodic => {
                            periodic_enabled && ob.not_before.is_none_or(|nb| now_secs >= nb.0)
                        }
                    }
                };
                if satisfied {
                    ob.phase = MaintenancePhase::Complete;
                    let _ = self.storage.put_maintenance_obligation(&ob);
                }
            }
        }
        self.storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))
    }

    pub fn mark_ratchet_tree_blob_deleted(
        &mut self,
        blob_sha256_hex: &str,
        now_secs: u64,
    ) -> Result<Vec<StoragePartitionOp>, String> {
        self.refresh_now(now_secs);
        let sha = parse_hex_32("blob_sha256_hex", blob_sha256_hex)?;
        self.storage
            .delete_outbound_ratchet_tree_blob(&sha)
            .map_err(|e| format!("delete_outbound_ratchet_tree_blob failed: {e}"))?;
        self.storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))
    }

    pub fn get_group_sync_cursors(&self) -> Result<Vec<(String, String, u64)>, String> {
        self.storage
            .get_group_sync_cursors_clamped(self.effective_now_secs())
            .map_err(|e| format!("get_group_sync_cursors failed: {e}"))
    }

    pub fn update_group_sync_cursors(
        &mut self,
        updates: &[(String, String, u64)],
    ) -> Result<Vec<StoragePartitionOp>, String> {
        let changed = self
            .storage
            .update_group_sync_cursors_clamped(updates, self.effective_now_secs())
            .map_err(|e| format!("update_group_sync_cursors failed: {e}"))?;
        if !changed {
            return Ok(Vec::new());
        }
        self.storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))
    }

}
