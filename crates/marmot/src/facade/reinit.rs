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
        let welcomes = self.convert_outbound_welcomes(out.welcomes, now_secs)?;
        let new_group = self.extract_group_summary(&out.new_group_id)?;
        let effects = self.drain_effects(now_secs)?;
        let groups = self.list_groups();
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
        Ok(MarmotReinitPhase2Result {
            old_group_id_hex: hex::encode(out.old_group_id.as_slice()),
            new_group,
            welcomes,
            groups,
            partition_ops,
            effects,
        })
    }
}
