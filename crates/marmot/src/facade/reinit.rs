use super::*;

impl MdkAccountSession {
    /// Follow any `ReInit` successor tombstones with cycle protection to
    /// resolve a possibly-superseded group ID to its live head group.
    pub(super) fn resolve_reinit_head(&self, gid: &GroupId) -> GroupId {
        let Ok(engine) = self.engine() else {
            return gid.clone();
        };
        let mut current = gid.clone();
        let mut visited: HashSet<Vec<u8>> = HashSet::new();
        while visited.insert(current.as_slice().to_vec()) {
            match engine.reinit_tombstone(&current) {
                Ok(Some(tomb)) => {
                    current = tomb.new_group_id;
                }
                _ => break,
            }
        }
        current
    }

    // -----------------------------------------------------------------------
    // Pre-compromise `0x8011` Peer Post-Quantum Key Pinning (`P2-7`)
    // -----------------------------------------------------------------------

    pub(super) fn peer_pq_leaves(
        &self,
        gid: &GroupId,
    ) -> Result<Vec<crate::mdk_storage::partitions::StoredGroupLeafPqKey>, String> {
        let own = MemberId::new(self.pubkey.to_bytes().to_vec());
        let leaves = self
            .engine()?
            .group_member_pq_keys(gid, None)
            .map_err(|e| format!("group_member_pq_keys failed: {e}"))?;
        Ok(leaves
            .into_iter()
            .filter(|leaf| leaf.member_id != own)
            .map(|leaf| {
                let pq_key_hash = leaf
                    .pq_pubkey
                    .as_deref()
                    .and_then(|raw| <[u8; ML_DSA_44_PUBLIC_KEY_LEN]>::try_from(raw).ok())
                    .map(|key| pq_pubkey_hash(&key));
                let sig_hash: [u8; 32] = Sha256::digest(&leaf.signature_key).into();
                crate::mdk_storage::partitions::StoredGroupLeafPqKey {
                    leaf_index: leaf.leaf_index,
                    account_id_hex: hex::encode(leaf.member_id.as_slice()),
                    pq_key_hash,
                    downgraded: false,
                    incarnation_epoch: leaf.incarnation_epoch,
                    held: true,
                    signature_key_hash: sig_hash,
                }
            })
            .collect())
    }

    pub(super) fn scan_peer_pq_keys_for_group(&self, gid: &GroupId, is_join: bool, now_secs: u64) -> bool {
        let gid_hex = hex::encode(gid.as_slice());
        let is_terminal = self
            .storage
            .get_group(gid)
            .ok()
            .is_some_and(|g| g.removed || g.disbanded.is_some() || g.unrecoverable)
            || self
                .engine()
                .ok()
                .and_then(|e| e.reinit_tombstone(gid).ok().flatten())
                .is_some();
        if is_terminal {
            return self
                .storage
                .forget_group_pq_keys(&gid_hex)
                .unwrap_or(false);
        }
        let Ok(leaves) = self.peer_pq_leaves(gid) else {
            return false;
        };
        self.storage
            .record_group_pq_keys(&gid_hex, &leaves, is_join, now_secs)
            .unwrap_or(false)
    }

    /// Enforce pre-compromise `0x8011` peer PQ identity key pinning on outbound
    /// KeyPackage selection (mirroring MDK `marmot-app::check_selected_pq_keys`).
    ///
    /// Pins first-contact peers, drops KeyPackages whose `0x8011` key conflicts
    /// with pinned keys (or lacks `0x8011` while pinned), records
    /// `PeerPqKeyAlertSource::KeyPackage` alerts, and fails closed atomically
    /// if any invited peer account is left with zero usable KeyPackages.
    pub(super) fn check_selected_pq_keys(
        &self,
        key_packages: &mut Vec<KeyPackage>,
        now_secs: u64,
    ) -> Result<bool, String> {
        if key_packages.is_empty() {
            return Ok(false);
        }
        let own = self.pubkey_hex.to_ascii_lowercase();
        let mut checked: Vec<(String, Option<[u8; 32]>)> = Vec::with_capacity(key_packages.len());
        for kp in key_packages.iter() {
            let meta = key_package_metadata(kp)
                .map_err(|e| format!("failed parsing KeyPackage metadata for 0x8011 check: {e}"))?;
            let account = meta.credential_identity_hex.to_ascii_lowercase();
            let key_hash = meta
                .pq_pubkey
                .as_deref()
                .and_then(|raw| <[u8; ML_DSA_44_PUBLIC_KEY_LEN]>::try_from(raw).ok())
                .map(|key| pq_pubkey_hash(&key));
            checked.push((account, key_hash));
        }
        let peers: Vec<(String, Option<[u8; 32]>)> = checked
            .iter()
            .filter(|(account, _)| *account != own)
            .cloned()
            .collect();
        if peers.is_empty() {
            return Ok(false);
        }
        let (accepted, alerts_changed) = self
            .storage
            .check_key_package_pq_keys(&peers, now_secs)
            .map_err(|e| format!("check_key_package_pq_keys failed: {e}"))?;
        let mut verdicts = accepted.into_iter();
        let keep: Vec<bool> = checked
            .iter()
            .map(|(account, _)| *account == own || verdicts.next().unwrap_or(false))
            .collect();

        let mut per_account_counts: BTreeMap<&str, (u32, u32)> = BTreeMap::new();
        for ((account, _), ok) in checked.iter().zip(&keep) {
            if *account == own {
                continue;
            }
            let counts = per_account_counts.entry(account.as_str()).or_default();
            if *ok {
                counts.0 += 1;
            } else {
                counts.1 += 1;
            }
        }
        let emptied = per_account_counts
            .values()
            .any(|&(kept, dropped)| dropped > 0 && kept == 0);
        let mut keep_iter = keep.into_iter();
        key_packages.retain(|_| keep_iter.next().unwrap_or(false));
        if emptied {
            return Err(
                "Peer post-quantum identity key changed or missing (0x8011) — review and confirm the peer's key before inviting them"
                    .to_string(),
            );
        }
        Ok(alerts_changed)
    }

    pub fn list_peer_pq_key_alerts(&self) -> Result<Vec<MarmotPeerPqKeyAlert>, String> {
        self.storage
            .list_peer_pq_key_alerts()
            .map_err(|e| format!("list_peer_pq_key_alerts failed: {e}"))
    }

    pub fn confirm_peer_pq_key(
        &mut self,
        account_id_hex: &str,
        observed_pq_key_hash_hex: Option<&str>,
        now_secs: u64,
    ) -> Result<MarmotMutationResult, String> {
        let now = self.refresh_now(now_secs);
        let observed = match observed_pq_key_hash_hex {
            Some(h) if !h.trim().is_empty() => Some(parse_hex_32("observed_pq_key_hash_hex", h)?),
            _ => None,
        };
        let changed = self
            .storage
            .confirm_peer_pq_key(account_id_hex, observed, now)
            .map_err(|e| format!("confirm_peer_pq_key failed: {e}"))?;
        let mut effects = self.drain_effects(now)?;
        effects.peer_pq_key_alerts_changed |= changed;
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
        Ok(MarmotMutationResult {
            identity_pubkey_hex: self.pubkey_hex.clone(),
            groups: None,
            pending_welcomes: None,
            partition_ops,
            effects,
        })
    }

    pub fn dismiss_peer_pq_key_alert(
        &mut self,
        account_id_hex: &str,
        observed_pq_key_hash_hex: Option<&str>,
        now_secs: u64,
    ) -> Result<MarmotMutationResult, String> {
        let now = self.refresh_now(now_secs);
        let observed = match observed_pq_key_hash_hex {
            Some(h) if !h.trim().is_empty() => Some(parse_hex_32("observed_pq_key_hash_hex", h)?),
            _ => None,
        };
        let changed = self
            .storage
            .dismiss_peer_pq_key_alert(account_id_hex, observed)
            .map_err(|e| format!("dismiss_peer_pq_key_alert failed: {e}"))?;
        let mut effects = self.drain_effects(now)?;
        effects.peer_pq_key_alerts_changed |= changed;
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
        Ok(MarmotMutationResult {
            identity_pubkey_hex: self.pubkey_hex.clone(),
            groups: None,
            pending_welcomes: None,
            partition_ops,
            effects,
        })
    }

    // -----------------------------------------------------------------------
    // Post-Quantum `ReInit` (`0x8010`, inner `kind 462`/`463`, Phase 1 & Phase 2)
    // -----------------------------------------------------------------------

    pub fn get_reinit_readiness(
        &self,
        mls_group_id_hex: &str,
        target_ciphersuite: u16,
    ) -> Result<MarmotReinitReadiness, String> {
        let gid = parse_group_id(mls_group_id_hex)?;
        let suite = Ciphersuite::try_from(target_ciphersuite)
            .map_err(|_| format!("unsupported target ciphersuite 0x{target_ciphersuite:04x}"))?;
        let r = self
            .engine()?
            .reinit_readiness(&gid, suite)
            .map_err(|e| format!("reinit_readiness failed: {e}"))?;
        Ok(MarmotReinitReadiness {
            target_ciphersuite: u16::from(r.target_ciphersuite),
            total_leaves: r.total_leaves,
            capability_ready_leaves: r.capability_ready_leaves,
            offer_required_leaves: r.offer_required_leaves,
            offer_ready_leaves: r.offer_ready_leaves,
            all_capabilities_ready: r.all_capabilities_ready,
            all_offers_ready: r.all_offers_ready,
        })
    }

    pub fn request_reinit_key_packages(
        &mut self,
        mls_group_id_hex: &str,
        target_ciphersuite: u16,
        now_secs: u64,
    ) -> Result<MarmotEncryptedAppResult, String> {
        self.last_known_now_secs = now_secs;
        let gid = parse_group_id(mls_group_id_hex)?;
        self.ensure_group_accepted(&gid, "RequestReinitKeyPackages")?;
        let suite = Ciphersuite::try_from(target_ciphersuite)
            .map_err(|_| format!("unsupported target ciphersuite 0x{target_ciphersuite:04x}"))?;
        let send_res = self
            .engine_mut()?
            .send_reinit_key_package_request(&gid, suite, None)
            .map_err(|e| format!("send_reinit_key_package_request failed: {e}"))?;
        let group_relays = self
            .extract_group_summary(&gid)
            .map(|g| g.relays)
            .unwrap_or_default();
        let (outer_event, queued_intent_id_hex) = match send_res {
            SendResult::ApplicationMessage { msg, .. } => {
                (Some(transport_message_to_nostr_event(&msg)?), None)
            }
            SendResult::Queued { intent_id, .. } => (None, Some(hex::encode(intent_id.as_slice()))),
            other => {
                return Err(format!(
                    "unexpected SendResult for send_reinit_key_package_request: {other:?}"
                ));
            }
        };
        let effects = self.drain_effects(now_secs)?;
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
        Ok(MarmotEncryptedAppResult {
            outer_event,
            local_msg: None,
            queued_intent_id_hex,
            group_relays,
            identity_pubkey_hex: self.pubkey_hex.clone(),
            partition_ops,
            effects,
        })
    }

    pub fn stage_reinit_commit(
        &mut self,
        mls_group_id_hex: &str,
        target_ciphersuite: u16,
        now_secs: u64,
    ) -> Result<MarmotStagedCommitResult, String> {
        self.last_known_now_secs = now_secs;
        let gid = parse_group_id(mls_group_id_hex)?;
        self.ensure_group_accepted(&gid, "StageReinitCommit")?;
        let suite = Ciphersuite::try_from(target_ciphersuite)
            .map_err(|_| format!("unsupported target ciphersuite 0x{target_ciphersuite:04x}"))?;
        let transition = self
            .engine()?
            .reinit_upgrade_account_proof_transition(&gid, suite)
            .map_err(|e| format!("reinit_upgrade_account_proof_transition failed: {e}"))?;
        let send_res = self
            .engine_mut()?
            .prepare_reinit_commit_with_account_proof_transition(&gid, suite, None, transition)
            .map_err(|e| format!("prepare_reinit_commit failed: {e}"))?;
        self.send_result_to_staged_commit(&gid, send_res, now_secs)
    }

    fn finalize_reinit_phase2_projection(
        &mut self,
        old_gid_hex: &str,
        new_group_id: &GroupId,
        now_secs: u64,
        effects: &mut MarmotDrainedEffects,
    ) -> Result<(), String> {
        // `cgka-engine`'s `complete_reinit_phase2` / `commit_prepared_reinit_phase2`
        // does not emit `GroupEvent::GroupCreated`, so synthesize the exact
        // `GroupCreated` confirmation projection, peer PQ scan for `G_new`,
        // and PQ pin/alert retirement for superseded `G_old` atomically here.
        let pq_changed = self
            .storage
            .with_transaction(|tx| -> Result<bool, StorageError> {
                tx.apply_group_confirmation(
                    new_group_id,
                    crate::mdk_storage::partitions::GroupConfirmationProjection::Accepted,
                )?;
                if let Some(adm) = tx.invitation_admission(new_group_id)? {
                    tx.set_invitation_generation_decision(adm.generation, true)?;
                }
                let mut alerts_changed =
                    self.scan_peer_pq_keys_for_group(new_group_id, false, now_secs);
                alerts_changed |= tx.forget_group_pq_keys(old_gid_hex)?;
                Ok(alerts_changed)
            })
            .map_err(|e| format!("failed finalizing ReInit Phase 2 projection: {e}"))?;
        effects.peer_pq_key_alerts_changed |= pq_changed;
        effects.epoch_or_state_changed = true;
        Ok(())
    }

    pub fn complete_reinit_phase2(
        &mut self,
        old_group_id_hex: &str,
        now_secs: u64,
    ) -> Result<MarmotReinitPhase2Result, String> {
        self.last_known_now_secs = now_secs;
        let old_gid = parse_group_id(old_group_id_hex)?;
        let out = self
            .engine_mut()?
            .complete_reinit_phase2(&old_gid)
            .map_err(|e| format!("complete_reinit_phase2 failed: {e}"))?;
        let old_gid_hex = hex::encode(out.old_group_id.as_slice());
        let welcomes = self.convert_outbound_welcomes(out.welcomes, now_secs)?;
        // Drain effects and synthesize `GroupCreated` confirmation + PQ scan/forget
        // BEFORE `extract_group_summary` (`P2-39`).
        let mut effects = self.drain_effects(now_secs)?;
        self.finalize_reinit_phase2_projection(
            &old_gid_hex,
            &out.new_group_id,
            now_secs,
            &mut effects,
        )?;
        let new_group = self.extract_group_summary(&out.new_group_id)?;
        let groups = self.list_groups();
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
        Ok(MarmotReinitPhase2Result {
            old_group_id_hex: old_gid_hex,
            new_group,
            welcomes,
            groups,
            partition_ops,
            effects,
        })
    }

    /// Measure whether Phase 2 of a settled `0x8010` ReInit should use an
    /// external `0xF2E1` ratchet tree (`prepare_reinit_phase2_external_tree`)
    /// based on estimated **sealed** Welcome event size (Policy A `64 KiB`
    /// threshold, including base64 + NIP-59 wrap overhead) and full peer
    /// `0xF2E1` support, returning `(needs_external, max_sealed_welcome_bytes,
    /// predecessor_tombstone_blossom_endpoints)`.
    pub fn measure_reinit_phase2_external_tree_details(
        &mut self,
        old_group_id_hex: &str,
        inline_threshold_bytes: usize,
    ) -> Result<(bool, usize, Vec<String>), String> {
        let old_gid = parse_group_id(old_group_id_hex)?;
        let predecessor_endpoints: Vec<String> = self
            .engine()?
            .reinit_tombstone(&old_gid)
            .ok()
            .flatten()
            .map(|tomb| reinit_tombstone_encrypted_media_v2_blossom_endpoints(&tomb))
            .unwrap_or_default();
        let Some(measurement) = self
            .engine_mut()?
            .measure_reinit_phase2_inline_welcomes(&old_gid)
            .map_err(|e| format!("measure_reinit_phase2_inline_welcomes failed: {e}"))?
        else {
            return Ok((false, 0, predecessor_endpoints));
        };
        let max_sealed_welcome_bytes = measurement
            .welcomes
            .iter()
            .map(|w| {
                let sealed = sealed_welcome_event_len(w);
                if sealed > 0 {
                    // Add conservative 38-byte NIP-13 PoW nonce tag headroom so
                    // boundary Welcomes don't exceed relay limits when mined.
                    sealed.saturating_add(38)
                } else {
                    // Fallback estimate if metadata was absent: base64 + NIP-59
                    // double-wrap overhead (~1.8x raw ciphertext + framing).
                    w.payload
                        .ciphertext
                        .len()
                        .saturating_mul(2)
                        .saturating_add(2_048)
                }
            })
            .max()
            .unwrap_or(0);
        let needs_external = measurement.all_support_ratchet_tree_ref
            && max_sealed_welcome_bytes >= inline_threshold_bytes;
        Ok((needs_external, max_sealed_welcome_bytes, predecessor_endpoints))
    }

    /// Measure whether Phase 2 of a settled `0x8010` ReInit should use an
    /// external `0xF2E1` ratchet tree (`prepare_reinit_phase2_external_tree`)
    /// based on estimated **sealed** Welcome size and full peer `0xF2E1` support.
    pub fn measure_reinit_phase2_needs_external_tree(
        &mut self,
        old_group_id_hex: &str,
        inline_threshold_bytes: usize,
    ) -> Result<bool, String> {
        let (needs, _, _) =
            self.measure_reinit_phase2_external_tree_details(old_group_id_hex, inline_threshold_bytes)?;
        Ok(needs)
    }

    /// Evaluate automatic Post-Quantum (`0x0020`) `ReInit` upgrade scheduling
    /// for one live non-device classical (`0x0001`) group (porting MDK
    /// `reinit_auto_upgrade.rs` tiered state machine).
    ///
    /// Returns `Some(ReInitAutoUpgradeStep::RequestOffers)` or
    /// `Some(ReInitAutoUpgradeStep::Commit)` when an action is due now.
    pub(super) fn evaluate_reinit_auto_upgrade(
        &self,
        gid: &GroupId,
        state: &mut GroupMaintenanceState,
        seed: u64,
        now_secs: u64,
    ) -> (bool, Option<cgka_traits::maintenance::ReInitAutoUpgradeStep>) {
        use cgka_traits::maintenance::{
            ReInitAutoUpgrade, ReInitAutoUpgradeRequest, ReInitAutoUpgradeStep,
        };
        const REINIT_OFFER_REREQUEST_SECS: u64 = 24 * 60 * 60;

        if self.is_device_group_id(gid) {
            return (false, None);
        }
        let Ok(engine) = self.engine() else {
            return (false, None);
        };
        let Ok(current_suite) = engine.group_ciphersuite(gid) else {
            return (false, None);
        };
        if u16::from(current_suite) != CIPHERSUITE_CLASSICAL_0X0001 {
            let changed = state.reinit_auto_upgrade.take().is_some();
            return (changed, None);
        }
        let own_bytes = self.pubkey.to_bytes();
        let is_admin = engine
            .admin_pubkeys(gid)
            .ok()
            .is_some_and(|admins| admins.iter().any(|a| a == &own_bytes));
        if !is_admin {
            let changed = state.reinit_auto_upgrade.take().is_some();
            return (changed, None);
        }
        let Ok(target_suite) = Ciphersuite::try_from(CIPHERSUITE_PQ_0X0020) else {
            return (false, None);
        };
        let Ok(readiness) = engine.reinit_readiness(gid, target_suite) else {
            return (false, None);
        };
        let Ok(record) = self.storage.get_group(gid) else {
            return (false, None);
        };
        let distinct_accounts: HashSet<&[u8]> = record
            .members
            .iter()
            .map(|m| m.id.as_slice())
            .collect();
        // Tier 1 (1:1 DMs + notes to self): 30–300s stagger; Tier 2 (multi-member): 120–600s.
        let (min_delay, span) = if distinct_accounts.len() <= 2 {
            (30u64, 271u64)
        } else {
            (120u64, 481u64)
        };
        let delay = min_delay.saturating_add(seed % span);

        let before = state.reinit_auto_upgrade.clone();
        let next = if !readiness.all_capabilities_ready {
            None
        } else {
            let cur = state
                .reinit_auto_upgrade
                .as_ref()
                .filter(|c| c.target_ciphersuite == CIPHERSUITE_PQ_0X0020);
            match cur {
                Some(c)
                    if readiness.all_offers_ready
                        && c.step == ReInitAutoUpgradeStep::Commit =>
                {
                    Some(c.clone())
                }
                Some(c) if readiness.all_offers_ready => Some(ReInitAutoUpgrade {
                    target_ciphersuite: CIPHERSUITE_PQ_0X0020,
                    step: ReInitAutoUpgradeStep::Commit,
                    due_at: MdkTimestamp(now_secs.saturating_add(delay)),
                    request: c.request.clone(),
                    undeliverable: None,
                }),
                None if readiness.all_offers_ready => Some(ReInitAutoUpgrade {
                    target_ciphersuite: CIPHERSUITE_PQ_0X0020,
                    step: ReInitAutoUpgradeStep::Commit,
                    due_at: MdkTimestamp(now_secs.saturating_add(delay)),
                    request: None,
                    undeliverable: None,
                }),
                Some(c) if c.step == ReInitAutoUpgradeStep::Commit => Some(ReInitAutoUpgrade {
                    target_ciphersuite: CIPHERSUITE_PQ_0X0020,
                    step: ReInitAutoUpgradeStep::RequestOffers,
                    due_at: MdkTimestamp(now_secs.saturating_add(delay)),
                    request: None,
                    undeliverable: None,
                }),
                Some(c)
                    if c.request.as_ref().is_some_and(|r| {
                        r.sent_at.is_some()
                            && (r.epoch != record.epoch
                                || now_secs.saturating_sub(r.sent_at.map(|t| t.0).unwrap_or(0))
                                    >= REINIT_OFFER_REREQUEST_SECS)
                    }) =>
                {
                    Some(ReInitAutoUpgrade {
                        target_ciphersuite: CIPHERSUITE_PQ_0X0020,
                        step: ReInitAutoUpgradeStep::RequestOffers,
                        due_at: MdkTimestamp(now_secs.saturating_add(delay)),
                        request: None,
                        undeliverable: None,
                    })
                }
                Some(c) => Some(c.clone()),
                None => Some(ReInitAutoUpgrade {
                    target_ciphersuite: CIPHERSUITE_PQ_0X0020,
                    step: ReInitAutoUpgradeStep::RequestOffers,
                    due_at: MdkTimestamp(now_secs.saturating_add(delay)),
                    request: None,
                    undeliverable: None,
                }),
            }
        };

        let mut action = None;
        state.reinit_auto_upgrade = next;
        if let Some(ref mut sched) = state.reinit_auto_upgrade
            && now_secs >= sched.due_at.0
        {
            match sched.step {
                ReInitAutoUpgradeStep::RequestOffers => {
                    let already_sent_recently = sched.request.as_ref().is_some_and(|r| {
                        r.epoch == record.epoch
                            && r.sent_at.is_some_and(|t| {
                                now_secs.saturating_sub(t.0) < REINIT_OFFER_REREQUEST_SECS
                            })
                    });
                    if !already_sent_recently {
                        sched.request = Some(ReInitAutoUpgradeRequest {
                            request_id: format!("auto-{}-{now_secs}", record.epoch.0),
                            epoch: record.epoch,
                            sent_at: Some(MdkTimestamp(now_secs)),
                        });
                        sched.due_at =
                            MdkTimestamp(now_secs.saturating_add(REINIT_OFFER_REREQUEST_SECS));
                        action = Some(ReInitAutoUpgradeStep::RequestOffers);
                    }
                }
                ReInitAutoUpgradeStep::Commit => {
                    // Pace retries if commit publish defers.
                    sched.due_at = MdkTimestamp(now_secs.saturating_add(300));
                    action = Some(ReInitAutoUpgradeStep::Commit);
                }
            }
        }
        (state.reinit_auto_upgrade != before, action)
    }

    /// Step 1 of external ratchet-tree (`0xF2E1`) PQ ReInit Phase 2: calls
    /// `Engine::prepare_reinit_phase2_reference` so the caller can upload the
    /// encrypted padded ratchet-tree blob to Blossom before committing `G_new`.
    pub fn prepare_reinit_phase2_external_tree(
        &mut self,
        old_group_id_hex: &str,
        blossom_endpoints: Vec<String>,
        now_secs: u64,
    ) -> Result<(MarmotPreparedRatchetTreeBlob, Vec<StoragePartitionOp>), String> {
        self.last_known_now_secs = now_secs;
        let old_gid = parse_group_id(old_group_id_hex)?;
        let prepared = self
            .engine_mut()?
            .prepare_reinit_phase2_reference(&old_gid)
            .map_err(|e| format!("prepare_reinit_phase2_reference failed: {e}"))?;
        let blob_sha256 = *prepared.blob_sha256();
        let blob_sha256_hex = hex::encode(blob_sha256);
        let group_id_hex = hex::encode(prepared.old_group_id().as_slice());
        let blob = self
            .engine()?
            .ratchet_tree_custody()
            .outbound_blob(&blob_sha256)
            .map_err(|e| format!("failed reading staged ReInit ratchet_tree blob: {e}"))?
            .ok_or_else(|| "staged ReInit ratchet_tree blob missing from storage".to_string())?;
        let clean_blossom: Vec<String> = blossom_endpoints
            .into_iter()
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let attempted = RatchetTreeLocator::canonical_blossom_v1_list(&clean_blossom, &blob_sha256);
        if !attempted.is_empty() {
            let _ = self
                .engine()?
                .ratchet_tree_custody()
                .record_attempted_locators(&blob_sha256, &attempted);
        }
        self.prepared_reinit_phase2
            .insert(blob_sha256_hex.clone(), prepared);
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
        Ok((
            MarmotPreparedRatchetTreeBlob {
                group_id_hex,
                blob_sha256_hex,
                ciphertext_b64: BASE64_STANDARD.encode(&blob.ciphertext),
                upload_secret_key_hex: hex::encode(blob.upload_secret_key),
                blob_size: blob.blob_size,
                endpoints: clean_blossom,
                pending_ref: None,
            },
            partition_ops,
        ))
    }

    /// Step 2 of external ratchet-tree (`0xF2E1`) PQ ReInit Phase 2, always
    /// returning dirty `StoragePartitionOp`s even on error paths so Web IndexedDB
    /// persists blob condemnation and staged `G_new` cleanup (`W2-P1-15`).
    pub fn commit_reinit_phase2_external_tree_with_ops(
        &mut self,
        blob_sha256_hex: &str,
        uploaded_locators: Vec<String>,
        now_secs: u64,
    ) -> (Result<MarmotReinitPhase2Result, String>, Vec<StoragePartitionOp>) {
        match self.commit_reinit_phase2_external_tree_inner(
            blob_sha256_hex,
            uploaded_locators,
            now_secs,
        ) {
            Ok(res) => {
                let ops = res.partition_ops.clone();
                (Ok(res), ops)
            }
            Err(err) => {
                let dirty_ops = self.storage.take_dirty_partition_ops().unwrap_or_default();
                (Err(err), dirty_ops)
            }
        }
    }

    /// Step 2 of external ratchet-tree (`0xF2E1`) PQ ReInit Phase 2: attaches
    /// uploaded Blossom locators, commits `G_new` via
    /// `Engine::commit_prepared_reinit_phase2`, stamps the `0xF2E1` reference
    /// onto Epoch-1 Welcomes, and synthesizes `GroupCreated` + PQ scan/forget.
    pub fn commit_reinit_phase2_external_tree(
        &mut self,
        blob_sha256_hex: &str,
        uploaded_locators: Vec<String>,
        now_secs: u64,
    ) -> Result<MarmotReinitPhase2Result, String> {
        self.commit_reinit_phase2_external_tree_inner(blob_sha256_hex, uploaded_locators, now_secs)
    }

    fn commit_reinit_phase2_external_tree_inner(
        &mut self,
        blob_sha256_hex: &str,
        uploaded_locators: Vec<String>,
        now_secs: u64,
    ) -> Result<MarmotReinitPhase2Result, String> {
        self.last_known_now_secs = now_secs;
        let normalized_sha = blob_sha256_hex.trim().to_ascii_lowercase();
        let blob_sha256 = parse_hex_32("blob_sha256_hex", &normalized_sha)?;
        let prepared = self
            .prepared_reinit_phase2
            .remove(&normalized_sha)
            .ok_or_else(|| {
                format!("no prepared external-tree ReInit Phase 2 for `{normalized_sha}`")
            })?;

        let locators: Vec<RatchetTreeLocator> = uploaded_locators
            .into_iter()
            .filter_map(|raw| {
                let trimmed = raw.trim().to_string();
                if trimmed.is_empty() {
                    return None;
                }
                if trimmed.contains(&normalized_sha) {
                    Some(RatchetTreeLocator {
                        kind: BLOSSOM_LOCATOR_KIND_V1.to_string(),
                        value: trimmed,
                    })
                } else {
                    RatchetTreeLocator::canonical_blossom_v1(&trimmed, &blob_sha256).ok()
                }
            })
            .collect();
        if locators.is_empty() {
            let _ = self.engine().map(|eng| {
                let _ = eng.abort_prepared_reinit_phase2(prepared, "no_valid_locators");
            });
            return Err("no valid Blossom locators provided for ReInit ratchet_tree blob".to_string());
        }

        if let Err(e) = self
            .engine()?
            .ratchet_tree_custody()
            .attach_locators(&blob_sha256, &locators)
        {
            let _ = self.engine().map(|eng| {
                let _ = eng.abort_prepared_reinit_phase2(prepared, "locator_attach_failed");
            });
            return Err(format!("attach_locators failed: {e}"));
        }

        let retention_secs = self
            .engine()?
            .ratchet_tree_custody()
            .policy()
            .retention_secs;
        let available_until = now_secs.saturating_add(retention_secs);

        let out = self
            .engine_mut()?
            .commit_prepared_reinit_phase2(prepared, None)
            .map_err(|e| format!("commit_prepared_reinit_phase2 failed: {e}"))?;

        let blob = self
            .storage
            .get_outbound_ratchet_tree_blob(&blob_sha256)
            .map_err(|e| format!("failed reading uploaded ReInit ratchet_tree blob: {e}"))?
            .ok_or_else(|| "uploaded ReInit ratchet_tree blob missing after commit".to_string())?;
        let rt_ref = blob
            .to_reference(available_until)
            .map_err(|e| format!("failed building ReInit RatchetTreeReference: {e}"))?;
        let stamped_welcomes: Vec<OutboundWelcome> = out
            .welcomes
            .into_iter()
            .map(|mut w| {
                if let Some(meta) = w.metadata.as_mut() {
                    meta.ratchet_tree_reference = Some(rt_ref.clone());
                }
                w
            })
            .collect();
        let old_gid_hex = hex::encode(out.old_group_id.as_slice());
        let welcomes = self.convert_outbound_welcomes(stamped_welcomes, now_secs)?;
        let mut effects = self.drain_effects(now_secs)?;
        self.finalize_reinit_phase2_projection(
            &old_gid_hex,
            &out.new_group_id,
            now_secs,
            &mut effects,
        )?;
        let new_group = self.extract_group_summary(&out.new_group_id)?;
        let groups = self.list_groups();
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
        Ok(MarmotReinitPhase2Result {
            old_group_id_hex: old_gid_hex,
            new_group,
            welcomes,
            groups,
            partition_ops,
            effects,
        })
    }

    /// Abort a prepared external ratchet-tree ReInit Phase 2 (condemning its
    /// staged blob and preserving `G_old`'s owed Phase 2 state), always
    /// exporting dirty `StoragePartitionOp`s even if engine abort returns an
    /// error (`W2-P1-15`).
    pub fn abort_reinit_phase2_external_tree(
        &mut self,
        blob_sha256_hex: &str,
        reason: &str,
    ) -> Result<Vec<StoragePartitionOp>, String> {
        let normalized = blob_sha256_hex.trim().to_ascii_lowercase();
        let mut abort_err: Option<String> = None;
        if let Some(prepared) = self.prepared_reinit_phase2.remove(&normalized) {
            match self.engine() {
                Ok(eng) => {
                    if let Err(e) = eng.abort_prepared_reinit_phase2(prepared, reason) {
                        abort_err = Some(format!("abort_prepared_reinit_phase2 failed: {e}"));
                    }
                }
                Err(e) => abort_err = Some(e),
            }
        }
        let ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
        if let Some(err) = abort_err
            && ops.is_empty()
        {
            return Err(err);
        }
        Ok(ops)
    }
}
