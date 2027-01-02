use super::*;
use cgka_traits::group_recovery::{
    AuthenticatedGroupRecovery, GroupMemberRecovery, GroupRecoveryBody, GroupRecoveryMessage,
};
use transport_nostr_peeler::{
    GROUP_RECOVERY_PROTOCOL_TAG, GROUP_RECOVERY_PROTOCOL_VERSION, KIND_MDK_GROUP_RECOVERY_RUMOR,
};

use crate::mdk_storage::partitions::{
    StoredGroupRecoveryPhase as Phase, StoredGroupRecoveryRecord as Record,
    StoredGroupRecoveryRole as Role,
};

const REQUEST_LIFETIME_SECS: u64 = 10 * 60;
const MAX_RECIPIENT_JOBS: usize = 64;
const RECOVERY_RETRY_SECS: [u64; 5] = [5, 15, 30, 60, 120];
const MAX_RECIPIENT_ATTEMPTS: u32 = 32;
const COMMIT_COOLDOWN_SECS: u64 = 600;

fn random_u64() -> u64 {
    let mut buf = [0u8; 8];
    if getrandom::getrandom(&mut buf).is_ok() {
        u64::from_le_bytes(buf)
    } else {
        0
    }
}

fn random_request_id() -> [u8; 32] {
    let mut id = [0u8; 32];
    let _ = getrandom::getrandom(&mut id);
    id
}

/// Sample a ±25% jittered retry delay around [`RECOVERY_RETRY_SECS`] for
/// 1-indexed `attempts`, matching MDK `group_recovery.rs`.
pub(crate) fn jittered_recovery_retry_secs(attempts: u32, rand: u64) -> u64 {
    let index = usize::try_from(attempts.saturating_sub(1))
        .unwrap_or(usize::MAX)
        .min(RECOVERY_RETRY_SECS.len() - 1);
    let base = RECOVERY_RETRY_SECS[index];
    let delta = base.div_ceil(4);
    let min = base.saturating_sub(delta).max(1);
    let max = base.saturating_add(delta);
    let span = max.saturating_sub(min).saturating_add(1);
    min.saturating_add(rand % span)
}

fn fuzzed_rumor_ts(now_secs: u64) -> u64 {
    let jitter = random_u64() % 172_800;
    now_secs.saturating_sub(jitter)
}

impl MdkAccountSession {
    fn build_recovery_rumor(
        &self,
        recipient_pubkey_hex: &str,
        message: &GroupRecoveryMessage,
        now_secs: u64,
    ) -> Result<MarmotOutboundRecoveryRumor, String> {
        let receiver = PublicKey::parse(recipient_pubkey_hex)
            .map_err(|e| format!("invalid recovery recipient pubkey: {e}"))?;
        let encoded = message
            .encode()
            .map_err(|e| format!("failed encoding GroupRecoveryMessage: {e}"))?;
        let content = String::from_utf8(encoded)
            .map_err(|_| "GroupRecoveryMessage encoding was not valid UTF-8".to_string())?;
        let rumor = EventBuilder::new(Kind::Custom(KIND_MDK_GROUP_RECOVERY_RUMOR), content)
            .tags([
                Tag::custom(
                    GROUP_RECOVERY_PROTOCOL_TAG,
                    [GROUP_RECOVERY_PROTOCOL_VERSION],
                ),
                Tag::public_key(receiver),
            ])
            .custom_created_at(NostrTimestamp::from(fuzzed_rumor_ts(now_secs)))
            .finalize_unsigned(self.pubkey);
        Ok(MarmotOutboundRecoveryRumor {
            recipient_pubkey_hex: recipient_pubkey_hex.to_ascii_lowercase(),
            mls_group_id_hex: hex::encode(message.group_id.as_slice()),
            request_id_hex: hex::encode(message.request_id),
            rumor,
        })
    }

    fn candidate_coordinators_for_group(&self, gid: &GroupId) -> (Vec<String>, [u8; 32]) {
        let own_hex = self.pubkey_hex.to_ascii_lowercase();
        let mut admins: Vec<String> = self
            .engine()
            .ok()
            .and_then(|e| e.admin_pubkeys(gid).ok())
            .unwrap_or_default()
            .into_iter()
            .map(hex::encode)
            .filter(|pk| pk != &own_hex)
            .collect();
        if admins.is_empty()
            && let Ok(record) = self.storage.get_group(gid)
        {
            admins = record
                .members
                .iter()
                .map(|m| hex::encode(m.id.as_slice()))
                .filter(|pk| pk != &own_hex)
                .collect();
        }
        admins.sort();
        admins.dedup();
        let mut h = Sha256::new();
        h.update(b"marmot-recovery-candidates-v1\0");
        for c in &admins {
            h.update(c.as_bytes());
            h.update(b"\0");
        }
        (admins, h.finalize().into())
    }

    pub fn group_rejoin_status_snapshot(&self, gid: &GroupId) -> MarmotRejoinStatusSnapshot {
        let gid_hex = hex::encode(gid.as_slice());
        let is_unrecoverable = self
            .storage
            .get_group(gid)
            .ok()
            .is_some_and(|g| g.unrecoverable && !g.removed && g.disbanded.is_none());
        if !is_unrecoverable {
            return MarmotRejoinStatusSnapshot {
                mls_group_id_hex: gid_hex,
                state: "inactive".to_string(),
                attempts: 0,
            };
        }
        let rec = self
            .storage
            .list_group_recoveries()
            .unwrap_or_default()
            .into_iter()
            .find(|r| r.role == Role::Recipient && r.group_id_hex == gid_hex);
        match rec {
            Some(r) if r.phase == Phase::Parked => MarmotRejoinStatusSnapshot {
                mls_group_id_hex: gid_hex,
                state: "parked".to_string(),
                attempts: r.total_attempts,
            },
            Some(r) => MarmotRejoinStatusSnapshot {
                mls_group_id_hex: gid_hex,
                state: "pending".to_string(),
                attempts: r.total_attempts,
            },
            None => MarmotRejoinStatusSnapshot {
                mls_group_id_hex: gid_hex,
                state: "inactive".to_string(),
                attempts: 0,
            },
        }
    }

    /// Explicit user retry starting or renewing a bounded `kind 1159` recipient
    /// rejoin episode for an unrecoverable group copy.
    pub fn retry_group_rejoin(
        &mut self,
        mls_group_id_hex: &str,
        now_secs: u64,
    ) -> Result<(MarmotRejoinStatusSnapshot, Vec<StoragePartitionOp>, MarmotDrainedEffects), String>
    {
        let now = self.refresh_now(now_secs);
        let gid = parse_group_id(mls_group_id_hex)?;
        let gid_hex = hex::encode(gid.as_slice());
        let record = self
            .storage
            .get_group(&gid)
            .map_err(|e| format!("group not found for rejoin retry: {e}"))?;
        if !record.unrecoverable || record.removed || record.disbanded.is_some() {
            let _ = self
                .storage
                .delete_group_recoveries_for_group_role(&gid_hex, Role::Recipient);
            let partition_ops = self
                .storage
                .take_dirty_partition_ops()
                .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
            return Ok((
                MarmotRejoinStatusSnapshot {
                    mls_group_id_hex: gid_hex,
                    state: "inactive".to_string(),
                    attempts: 0,
                },
                partition_ops,
                MarmotDrainedEffects::default(),
            ));
        }
        let (coordinators, cand_hash) = self.candidate_coordinators_for_group(&gid);
        let Some(first_coord) = coordinators.first().cloned() else {
            return Err("No eligible admin coordinator found for automatic rejoin".to_string());
        };
        let device_key_hash = self
            .engine()?
            .own_recovery_key_hash(&gid)
            .map_err(|e| format!("own_recovery_key_hash failed: {e}"))?;
        let req_id = random_request_id();
        let expires_at = now.saturating_add(REQUEST_LIFETIME_SECS);
        let rec = Record {
            group_id_hex: gid_hex.clone(),
            role: Role::Recipient,
            request_id: req_id,
            peer_pubkey_hex: first_coord.clone(),
            phase: Phase::Request,
            expires_at,
            retry_at: now.saturating_add(jittered_recovery_retry_secs(1, random_u64())),
            attempts: 1,
            total_attempts: 1,
            native_epoch: Some(record.epoch.0),
            candidate_set_hash: Some(cand_hash),
            device_key_hash: Some(device_key_hash),
            source: None,
            grant: None,
            commit_cooldown_until: None,
            created_at: now,
        };
        let _ = self
            .storage
            .delete_group_recoveries_for_group_role(&gid_hex, Role::Recipient);
        self.storage
            .upsert_group_recovery(&rec)
            .map_err(|e| format!("failed persisting group recovery record: {e}"))?;
        let mut effects = self.drain_effects(now)?;
        let msg = GroupRecoveryMessage {
            group_id: gid.clone(),
            request_id: req_id,
            expires_at,
            body: GroupRecoveryBody::Request { device_key_hash },
        };
        if let Ok(rumor) = self.build_recovery_rumor(&first_coord, &msg, now) {
            effects.outbound_recovery_rumors.push(rumor);
        }
        let status = self.group_rejoin_status_snapshot(&gid);
        effects.rejoin_statuses.push(status.clone());
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
        Ok((status, partition_ops, effects))
    }

    /// Process one authenticated incoming NIP-59 `kind 1159` recovery control
    /// message (`Request`, `Challenge`, or `Grant`) for either Recipient or
    /// Coordinator role.
    pub(super) fn handle_incoming_group_recovery(
        &mut self,
        recovery: &AuthenticatedGroupRecovery,
        now_secs: u64,
        effects: &mut MarmotDrainedEffects,
    ) -> Result<String, String> {
        let now = self.refresh_now(now_secs);
        let msg = &recovery.message;
        if msg.expires_at <= now {
            return Ok("recovery_expired".to_string());
        }
        let gid = &msg.group_id;
        let gid_hex = hex::encode(gid.as_slice());
        let sender_hex = hex::encode(recovery.sender.as_slice());
        if sender_hex == self.pubkey_hex.to_ascii_lowercase() {
            return Ok("recovery_ignored_self".to_string());
        }
        if self.is_device_group_id(gid) {
            return Ok("recovery_ignored_device_group".to_string());
        }

        match &msg.body {
            // Coordinator receives a member's recovery Request -> validate & reply with Challenge.
            GroupRecoveryBody::Request { device_key_hash } => {
                // Enforce per-(group, sender) commit cooldown to prevent spam storms.
                let existing = self.storage.list_group_recoveries().unwrap_or_default();
                let in_cooldown = existing.iter().any(|r| {
                    r.role == Role::Coordinator
                        && r.group_id_hex == gid_hex
                        && r.peer_pubkey_hex == sender_hex
                        && r.commit_cooldown_until.is_some_and(|until| until > now)
                });
                if in_cooldown {
                    return Ok("recovery_coordinator_cooldown".to_string());
                }
                let Ok(source) = self.engine().and_then(|e| {
                    e.group_recovery_source(gid, &recovery.sender, device_key_hash)
                        .map_err(|err| err.to_string())
                }) else {
                    return Ok("recovery_source_ineligible".to_string());
                };
                let coord_rec = Record {
                    group_id_hex: gid_hex.clone(),
                    role: Role::Coordinator,
                    request_id: msg.request_id,
                    peer_pubkey_hex: sender_hex.clone(),
                    phase: Phase::Challenge,
                    expires_at: msg.expires_at,
                    retry_at: msg.expires_at,
                    attempts: 1,
                    total_attempts: 1,
                    native_epoch: Some(source.epoch.0),
                    candidate_set_hash: None,
                    device_key_hash: Some(*device_key_hash),
                    source: Some(source.clone()),
                    grant: None,
                    commit_cooldown_until: None,
                    created_at: now,
                };
                let _ = self.storage.upsert_group_recovery(&coord_rec);
                let challenge = GroupRecoveryMessage {
                    group_id: gid.clone(),
                    request_id: msg.request_id,
                    expires_at: msg.expires_at,
                    body: GroupRecoveryBody::Challenge { source },
                };
                if let Ok(rumor) = self.build_recovery_rumor(&sender_hex, &challenge, now) {
                    effects.outbound_recovery_rumors.push(rumor);
                }
                Ok("recovery_challenge_sent".to_string())
            }

            // Recipient receives coordinator Challenge -> sign Grant with fresh group-suite KP.
            GroupRecoveryBody::Challenge { source } => {
                let existing = self.storage.list_group_recoveries().unwrap_or_default();
                let Some(mut rec) = existing.into_iter().find(|r| {
                    r.role == Role::Recipient
                        && r.group_id_hex == gid_hex
                        && r.request_id == msg.request_id
                        && r.peer_pubkey_hex == sender_hex
                        && r.expires_at > now
                        && matches!(r.phase, Phase::Request | Phase::Challenge)
                }) else {
                    return Ok("recovery_challenge_unmatched".to_string());
                };
                let Ok(own_hash) = self.engine().and_then(|e| {
                    e.own_recovery_key_hash(gid).map_err(|err| err.to_string())
                }) else {
                    return Ok("recovery_challenge_no_own_key".to_string());
                };
                if source.device_key_hash != own_hash {
                    return Ok("recovery_challenge_key_mismatch".to_string());
                }
                let Ok(group_suite) = self.engine().and_then(|e| {
                    e.group_ciphersuite(gid).map_err(|err| err.to_string())
                }) else {
                    return Ok("recovery_challenge_no_suite".to_string());
                };
                let kp = self
                    .engine_mut()?
                    .fresh_key_package_for_ciphersuite(group_suite)
                    .map_err(|e| format!("failed generating recovery KeyPackage: {e}"))?;
                let unsigned_grant = GroupRecoveryMessage {
                    group_id: gid.clone(),
                    request_id: msg.request_id,
                    expires_at: msg.expires_at,
                    body: GroupRecoveryBody::Grant {
                        source: source.clone(),
                        key_package: kp.clone(),
                        device_signature: Vec::new(),
                    },
                };
                let device_signature = self
                    .engine()?
                    .sign_group_recovery(gid, &recovery.sender, &unsigned_grant)
                    .map_err(|e| format!("sign_group_recovery failed: {e}"))?;
                let signed_grant = GroupRecoveryMessage {
                    group_id: gid.clone(),
                    request_id: msg.request_id,
                    expires_at: msg.expires_at,
                    body: GroupRecoveryBody::Grant {
                        source: source.clone(),
                        key_package: kp,
                        device_signature,
                    },
                };
                rec.phase = Phase::AwaitWelcome;
                rec.source = Some(source.clone());
                rec.retry_at = now.saturating_add(jittered_recovery_retry_secs(
                    rec.attempts.saturating_add(1),
                    random_u64(),
                ));
                let _ = self.storage.upsert_group_recovery(&rec);
                if let Ok(rumor) = self.build_recovery_rumor(&sender_hex, &signed_grant, now) {
                    effects.outbound_recovery_rumors.push(rumor);
                }
                effects
                    .rejoin_statuses
                    .push(self.group_rejoin_status_snapshot(gid));
                Ok("recovery_grant_sent".to_string())
            }

            // Coordinator receives signed Grant -> validate & mark Publishing (staged in maintenance).
            GroupRecoveryBody::Grant {
                source,
                key_package,
                device_signature,
            } => {
                let existing = self.storage.list_group_recoveries().unwrap_or_default();
                let Some(mut rec) = existing.into_iter().find(|r| {
                    r.role == Role::Coordinator
                        && r.group_id_hex == gid_hex
                        && r.request_id == msg.request_id
                        && r.peer_pubkey_hex == sender_hex
                        && r.expires_at > now
                        && r.phase == Phase::Challenge
                }) else {
                    return Ok("recovery_grant_unmatched".to_string());
                };
                if rec.source.as_ref() != Some(source) {
                    return Ok("recovery_grant_source_mismatch".to_string());
                }
                let member_recovery = GroupMemberRecovery {
                    member: recovery.sender.clone(),
                    source: source.clone(),
                    key_package: key_package.clone(),
                    request_id: msg.request_id,
                    expires_at: msg.expires_at,
                    device_signature: device_signature.clone(),
                };
                if self
                    .engine()?
                    .validate_member_recovery(gid, &member_recovery)
                    .is_err()
                {
                    return Ok("recovery_grant_invalid".to_string());
                }
                rec.phase = Phase::Publishing;
                rec.grant = Some(member_recovery);
                rec.retry_at = now;
                let _ = self.storage.upsert_group_recovery(&rec);
                Ok("recovery_grant_validated".to_string())
            }
        }
    }

    /// Drive Recipient & Coordinator `kind 1159` group-recovery jobs during
    /// periodic or wake-driven maintenance. Emits outbound `Request` rumors into
    /// `effects` and stages validated Coordinator `RecoverMembers` commits into
    /// `due_recovery_commits`.
    pub(super) fn run_group_recovery_maintenance(
        &mut self,
        now_secs: u64,
        effects: &mut MarmotDrainedEffects,
        due_recovery_commits: &mut Vec<(String, MarmotStagedCommitResult)>,
    ) {
        let mut records = self.storage.list_group_recoveries().unwrap_or_default();

        // 1. Clean up completed/recovered recipient records and expired coordinator records.
        let mut active_recipient_groups: HashSet<String> = HashSet::new();
        for rec in &records {
            let Ok(gid) = parse_group_id(&rec.group_id_hex) else {
                let _ = self
                    .storage
                    .delete_group_recovery(&rec.group_id_hex, rec.role, &rec.request_id);
                continue;
            };
            match rec.role {
                Role::Recipient => {
                    let still_unrecoverable = self
                        .storage
                        .get_group(&gid)
                        .ok()
                        .is_some_and(|g| g.unrecoverable && !g.removed && g.disbanded.is_none());
                    if !still_unrecoverable {
                        let _ = self.storage.delete_group_recovery(
                            &rec.group_id_hex,
                            rec.role,
                            &rec.request_id,
                        );
                        effects.rejoin_statuses.push(MarmotRejoinStatusSnapshot {
                            mls_group_id_hex: rec.group_id_hex.clone(),
                            state: "inactive".to_string(),
                            attempts: 0,
                        });
                    } else {
                        active_recipient_groups.insert(rec.group_id_hex.clone());
                    }
                }
                Role::Coordinator => {
                    let cooldown_done = rec
                        .commit_cooldown_until
                        .is_none_or(|until| now_secs >= until);
                    if rec.phase != Phase::Publishing && rec.expires_at <= now_secs && cooldown_done
                    {
                        let _ = self.storage.delete_group_recovery(
                            &rec.group_id_hex,
                            rec.role,
                            &rec.request_id,
                        );
                    }
                }
            }
        }

        // 2. Enroll newly unrecoverable active non-device groups into Recipient jobs.
        let group_records = self.storage.list_group_records().unwrap_or_default();
        for gr in group_records {
            if !gr.unrecoverable || gr.removed || gr.disbanded.is_some() {
                continue;
            }
            if self.is_device_group_id(&gr.id) {
                continue;
            }
            if self.storage.get_group_confirmation(&gr.id).is_unaccepted() {
                continue;
            }
            let gid_hex = hex::encode(gr.id.as_slice());
            if active_recipient_groups.contains(&gid_hex)
                || active_recipient_groups.len() >= MAX_RECIPIENT_JOBS
            {
                continue;
            }
            let (coordinators, cand_hash) = self.candidate_coordinators_for_group(&gr.id);
            let Some(coord) = coordinators.first().cloned() else {
                continue;
            };
            let Ok(device_key_hash) = self
                .engine()
                .and_then(|e| e.own_recovery_key_hash(&gr.id).map_err(|err| err.to_string()))
            else {
                continue;
            };
            let req_id = random_request_id();
            let expires_at = now_secs.saturating_add(REQUEST_LIFETIME_SECS);
            let new_rec = Record {
                group_id_hex: gid_hex.clone(),
                role: Role::Recipient,
                request_id: req_id,
                peer_pubkey_hex: coord.clone(),
                phase: Phase::Request,
                expires_at,
                retry_at: now_secs.saturating_add(jittered_recovery_retry_secs(1, random_u64())),
                attempts: 1,
                total_attempts: 1,
                native_epoch: Some(gr.epoch.0),
                candidate_set_hash: Some(cand_hash),
                device_key_hash: Some(device_key_hash),
                source: None,
                grant: None,
                commit_cooldown_until: None,
                created_at: now_secs,
            };
            if self.storage.upsert_group_recovery(&new_rec).is_ok() {
                active_recipient_groups.insert(gid_hex.clone());
                let msg = GroupRecoveryMessage {
                    group_id: gr.id.clone(),
                    request_id: req_id,
                    expires_at,
                    body: GroupRecoveryBody::Request { device_key_hash },
                };
                if let Ok(rumor) = self.build_recovery_rumor(&coord, &msg, now_secs) {
                    effects.outbound_recovery_rumors.push(rumor);
                }
                effects
                    .rejoin_statuses
                    .push(self.group_rejoin_status_snapshot(&gr.id));
            }
        }

        // Reload records after enrollment/cleanup and step due jobs.
        records = self.storage.list_group_recoveries().unwrap_or_default();
        for mut rec in records {
            let Ok(gid) = parse_group_id(&rec.group_id_hex) else {
                continue;
            };
            match rec.role {
                Role::Recipient => {
                    let Ok(gr) = self.storage.get_group(&gid) else {
                        continue;
                    };
                    let (coordinators, cand_hash) = self.candidate_coordinators_for_group(&gid);
                    let fresh_evidence = rec.candidate_set_hash != Some(cand_hash)
                        || rec.native_epoch.is_none_or(|ep| gr.epoch.0 > ep);

                    if rec.phase == Phase::Parked {
                        if fresh_evidence && !coordinators.is_empty() {
                            // Auto-unpark on fresh epoch or coordinator-set evidence.
                            rec.phase = Phase::Request;
                            rec.total_attempts = 0;
                            rec.attempts = 0;
                            rec.retry_at = now_secs;
                            rec.expires_at = now_secs;
                            rec.candidate_set_hash = Some(cand_hash);
                            rec.native_epoch = Some(gr.epoch.0);
                        } else {
                            continue;
                        }
                    }

                    if now_secs < rec.retry_at && rec.expires_at > now_secs && !fresh_evidence {
                        continue;
                    }

                    if rec.total_attempts >= MAX_RECIPIENT_ATTEMPTS {
                        rec.phase = Phase::Parked;
                        let _ = self.storage.upsert_group_recovery(&rec);
                        effects
                            .rejoin_statuses
                            .push(self.group_rejoin_status_snapshot(&gid));
                        continue;
                    }

                    let Some(device_key_hash) = rec.device_key_hash.or_else(|| {
                        self.engine()
                            .ok()
                            .and_then(|e| e.own_recovery_key_hash(&gid).ok())
                    }) else {
                        continue;
                    };
                    if coordinators.is_empty() {
                        continue;
                    }

                    let needs_new_request = rec.expires_at <= now_secs || fresh_evidence;
                    if needs_new_request {
                        let _ = self.storage.delete_group_recovery(
                            &rec.group_id_hex,
                            rec.role,
                            &rec.request_id,
                        );
                        let next_idx = (rec.total_attempts as usize) % coordinators.len();
                        let next_coord = coordinators[next_idx].clone();
                        rec.request_id = random_request_id();
                        rec.peer_pubkey_hex = next_coord;
                        rec.expires_at = now_secs.saturating_add(REQUEST_LIFETIME_SECS);
                        rec.phase = Phase::Request;
                        rec.attempts = 0;
                        rec.candidate_set_hash = Some(cand_hash);
                        rec.native_epoch = Some(gr.epoch.0);
                    }

                    rec.attempts = rec.attempts.saturating_add(1);
                    rec.total_attempts = rec.total_attempts.saturating_add(1);
                    rec.retry_at = now_secs.saturating_add(jittered_recovery_retry_secs(
                        rec.attempts,
                        random_u64(),
                    ));
                    let _ = self.storage.upsert_group_recovery(&rec);

                    if rec.phase == Phase::Request {
                        let msg = GroupRecoveryMessage {
                            group_id: gid.clone(),
                            request_id: rec.request_id,
                            expires_at: rec.expires_at,
                            body: GroupRecoveryBody::Request { device_key_hash },
                        };
                        if let Ok(rumor) =
                            self.build_recovery_rumor(&rec.peer_pubkey_hex, &msg, now_secs)
                        {
                            effects.outbound_recovery_rumors.push(rumor);
                        }
                    }
                    effects
                        .rejoin_statuses
                        .push(self.group_rejoin_status_snapshot(&gid));
                }

                Role::Coordinator => {
                    if rec.phase != Phase::Publishing {
                        continue;
                    }
                    let Some(grant) = rec.grant.clone() else {
                        let _ = self.storage.delete_group_recovery(
                            &rec.group_id_hex,
                            rec.role,
                            &rec.request_id,
                        );
                        continue;
                    };
                    if grant.expires_at <= now_secs {
                        let _ = self.storage.delete_group_recovery(
                            &rec.group_id_hex,
                            rec.role,
                            &rec.request_id,
                        );
                        continue;
                    }
                    if matches!(
                        self.engine().ok().and_then(|e| e.epoch_state(&gid)),
                        Some(EpochState::PendingPublish(_))
                    ) {
                        continue;
                    }
                    match self.engine_mut().and_then(|e| {
                        e.send(SendIntent::RecoverMembers {
                            group_id: gid.clone(),
                            members: vec![grant],
                        })
                        .map_err(|err| err.to_string())
                    }) {
                        Ok(send_res) => {
                            if let Ok(staged) =
                                self.send_result_to_staged_commit(&gid, send_res, now_secs)
                            {
                                rec.phase = Phase::Complete;
                                rec.grant = None;
                                rec.commit_cooldown_until =
                                    Some(now_secs.saturating_add(COMMIT_COOLDOWN_SECS));
                                let _ = self.storage.upsert_group_recovery(&rec);
                                due_recovery_commits.push((rec.group_id_hex.clone(), staged));
                            }
                        }
                        Err(_) => {
                            // Transient/unsettled: retry on next maintenance pass until expiry.
                        }
                    }
                }
            }
        }
    }
}
