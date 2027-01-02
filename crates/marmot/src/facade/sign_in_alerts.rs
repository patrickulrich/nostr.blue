//! Unrecognized sign-in monitoring, high-severity compromise warnings,
//! device-group security diagnostics, and device-group repair reset (`P1-5`).
//!
//! Aligned with MDK `marmot-app/src/client/{sign_ins,compromise_warning,device_security}.rs`.

use super::*;
use crate::mdk_storage::partitions::{StoredCompromiseWarning, StoredUnrecognizedSignIn};
use nostrblue_protocol::marmot_types::{
    MarmotCompromiseWarningItem, MarmotDeviceSecuritySummary, MarmotSignInAlertsSnapshot,
    MarmotUnrecognizedSignIn,
};

fn extract_tag_value(ev: &Event, name: &str) -> Option<String> {
    ev.tags.iter().find_map(|t| {
        let s = t.as_slice();
        if s.first().map(String::as_str) == Some(name) {
            s.get(1).cloned()
        } else {
            None
        }
    })
}

impl MdkAccountSession {
    fn current_trusted_roster(&self) -> Option<(GroupId, DeviceRosterV1)> {
        let dg_gid = self.storage.trusted_device_group_id().ok().flatten()?;
        let bytes = self
            .engine()
            .ok()?
            .app_component(&dg_gid, DEVICE_ROSTER_COMPONENT_ID)
            .ok()
            .flatten()?;
        let roster = decode_device_roster_v1(&bytes).ok()?;
        Some((dg_gid, roster))
    }

    /// Inspect own `kind 30443` relay events against this device's slots and
    /// the trusted `0x800e` Device Roster to surface:
    /// - Unrecognized sign-ins (`"prompt"` / `"not_now"` / `"linked_elsewhere"` / `"rejected_elsewhere"`)
    /// - Foreign publications in our own KeyPackage slot (`foreign_own_slot_kp`)
    /// - Roster-rejected (`not_me`) slots (`rejected_sign_in`)
    pub fn inspect_own_key_package_slots(
        &mut self,
        observed_events: &[Event],
        complete: bool,
        now_secs: u64,
    ) -> Result<(MarmotSignInAlertsSnapshot, Vec<StoragePartitionOp>, MarmotDrainedEffects), String>
    {
        let now = self.refresh_now(now_secs);
        let trusted_roster = self.current_trusted_roster();
        let own_primary_hex = hex::encode(self.primary_kp_slot);
        let own_secondary_hex =
            derive_suite_slot_hex(&self.primary_kp_slot, CIPHERSUITE_PQ_0X0020);
        let own_pq_hash = self
            .engine()
            .ok()
            .and_then(|e| {
                let suite = trusted_roster
                    .as_ref()
                    .and_then(|(dg, _)| e.group_ciphersuite(dg).ok())
                    .unwrap_or(Ciphersuite::MLS_128_MLKEM768X25519_CHACHA20POLY1305_SHA384_MLDSA44);
                e.own_account_pq_pubkey(suite)
            })
            .map(|pk| pq_pubkey_hash(&pk));
        let is_pq_dg = trusted_roster
            .as_ref()
            .and_then(|(dg, _)| self.engine().ok()?.group_ciphersuite(dg).ok())
            .is_some_and(|s| is_post_quantum_ciphersuite_id(u16::from(s)));

        // Collect all known slots (own primary/secondary + roster primary/secondary).
        let mut known_slots: BTreeSet<String> = BTreeSet::new();
        known_slots.insert(own_primary_hex.clone());
        known_slots.insert(own_secondary_hex.clone());
        let mut roster_rejected_not_me: BTreeMap<String, u64> = BTreeMap::new();
        let mut roster_removed: BTreeMap<String, u64> = BTreeMap::new();
        if let Some((_, ref roster)) = trusted_roster {
            for slot in roster.devices.keys() {
                known_slots.insert(hex::encode(slot));
                known_slots.insert(derive_suite_slot_hex(slot, CIPHERSUITE_PQ_0X0020));
            }
            for (slot, rej) in &roster.rejected_slots {
                let sh = hex::encode(slot);
                match rej.reason {
                    RejectedSlotReasonV1::NotMe => {
                        roster_rejected_not_me.insert(sh, rej.rejected_at);
                    }
                    RejectedSlotReasonV1::Removed => {
                        roster_removed.insert(sh, rej.rejected_at);
                    }
                }
            }
        }

        // Own device leaf signature keys across operated ciphersuites.
        let mut own_sig_keys: Vec<Vec<u8>> = Vec::new();
        if let Ok(engine) = self.engine() {
            for suite_id in OPERATED_CIPHERSUITE_IDS {
                if let Ok(suite) = Ciphersuite::try_from(suite_id)
                    && let Ok(pk) = engine.own_signature_key_for_ciphersuite(suite)
                {
                    own_sig_keys.push(pk);
                }
            }
        }

        // Deduplicate observed kind-30443 events by `d` slot (newest per slot).
        let mut newest_by_slot: BTreeMap<String, Event> = BTreeMap::new();
        for ev in observed_events {
            if ev.kind.as_u16() != KIND_KEY_PACKAGE
                || !ev.pubkey.to_hex().eq_ignore_ascii_case(&self.pubkey_hex)
                || ev.verify().is_err()
            {
                continue;
            }
            let Some(slot_raw) = extract_tag_value(ev, "d") else {
                continue;
            };
            let slot = slot_raw.trim().to_string();
            if slot.is_empty() {
                continue;
            }
            let replace = newest_by_slot.get(&slot).is_none_or(|cur| {
                (ev.created_at.as_secs(), ev.id.to_hex())
                    > (cur.created_at.as_secs(), cur.id.to_hex())
            });
            if replace {
                newest_by_slot.insert(slot, ev.clone());
            }
        }

        // Also compute derived secondary slots of any observed primary slot so
        // a peer's paired 0x0020 slot does not create a duplicate alert.
        let mut paired_secondary_slots: BTreeSet<String> = BTreeSet::new();
        for slot in newest_by_slot.keys() {
            if let Ok(slot_bytes) = parse_hex_32("slot", slot) {
                paired_secondary_slots
                    .insert(derive_suite_slot_hex(&slot_bytes, CIPHERSUITE_PQ_0X0020));
            }
        }

        // Parse & validate each slot's newest KeyPackage.
        let mut observed_valid_slots: BTreeSet<String> = BTreeSet::new();
        let mut foreign_own_slot_findings: Vec<(String, String, u64)> = Vec::new();
        let mut unrecognized_findings: Vec<(String, String, u64, bool)> = Vec::new();

        for (slot, ev) in &newest_by_slot {
            let (parsed, _, _) =
                Self::parse_valid_peer_candidates(std::slice::from_ref(ev), &[], now);
            let Some((_kp, meta, _parsed_slot, created_at)) = parsed.into_iter().next() else {
                continue;
            };
            observed_valid_slots.insert(slot.clone());

            // Check our own primary or secondary slot for foreign KPs!
            if slot == &own_primary_hex || slot == &own_secondary_hex {
                let authored_by_us = own_sig_keys
                    .iter()
                    .any(|pk| pk.as_slice() == meta.leaf_signature_key.as_slice());
                if !authored_by_us {
                    foreign_own_slot_findings.push((
                        slot.clone(),
                        meta.key_package_ref_hex.clone(),
                        now,
                    ));
                }
                continue;
            }

            if known_slots.contains(slot) || paired_secondary_slots.contains(slot) {
                continue;
            }
            if roster_rejected_not_me.contains_key(slot) {
                continue;
            }
            if let Some(&removed_at) = roster_removed.get(slot)
                && created_at <= removed_at.saturating_add(600)
            {
                continue;
            }

            let client_label = extract_tag_value(ev, "client").unwrap_or_default();
            let other_pq_key = if is_pq_dg {
                let kp_pq_hash = meta
                    .pq_pubkey
                    .as_deref()
                    .and_then(|b| <[u8; ML_DSA_44_PUBLIC_KEY_LEN]>::try_from(b).ok())
                    .map(|arr| pq_pubkey_hash(&arr));
                kp_pq_hash != own_pq_hash
            } else {
                false
            };
            unrecognized_findings.push((slot.clone(), client_label, created_at, other_pq_key));
        }

        let _ = self.storage.with_sign_in_state_mut(|baseline_taken, sign_ins, warnings| {
            let is_baseline = !*baseline_taken;
            if complete || !observed_events.is_empty() {
                *baseline_taken = true;
            }

            for (slot, client, created_at, other_pq_key) in unrecognized_findings {
                match sign_ins.get_mut(&slot) {
                    Some(existing) => {
                        if !client.is_empty() {
                            existing.client = client;
                        }
                        existing.appeared_at = existing.appeared_at.min(created_at.min(now));
                        existing.last_seen_at = existing.last_seen_at.max(created_at);
                        existing.signed_in = true;
                        existing.other_pq_key = other_pq_key;
                    }
                    None => {
                        sign_ins.insert(
                            slot.clone(),
                            StoredUnrecognizedSignIn {
                                slot_id_hex: slot,
                                client,
                                appeared_at: created_at.min(now),
                                last_seen_at: created_at,
                                before_this_device: is_baseline,
                                signed_in: true,
                                answer: "prompt".to_string(),
                                answered_at: None,
                                other_pq_key,
                            },
                        );
                    }
                }
            }

            if complete {
                for (slot, rec) in sign_ins.iter_mut() {
                    if !observed_valid_slots.contains(slot) {
                        rec.signed_in = false;
                    }
                }
            }

            // Record foreign own-slot KeyPackage compromise warnings.
            for (slot, kp_ref, seen_at) in foreign_own_slot_findings {
                let already = warnings.iter().any(|w| {
                    w.reason == "foreign_own_slot_kp"
                        && w.slot_id_hex == slot
                        && w.key_package_ref_hex.as_deref() == Some(kp_ref.as_str())
                });
                if !already {
                    warnings.push(StoredCompromiseWarning {
                        reason: "foreign_own_slot_kp".to_string(),
                        slot_id_hex: slot,
                        key_package_ref_hex: Some(kp_ref),
                        occurred_at: seen_at,
                        seen: false,
                        detail: "A KeyPackage not created by this device was published in your device's KeyPackage slot. Someone else may hold your Nostr signing key.".to_string(),
                    });
                }
            }

            // Gather roster-level `not_me` rejections into compromise warnings.
            for (slot, rej_at) in &roster_rejected_not_me {
                let already = warnings.iter().any(|w| {
                    w.reason == "rejected_sign_in" && w.slot_id_hex == *slot
                });
                if !already {
                    warnings.push(StoredCompromiseWarning {
                        reason: "rejected_sign_in".to_string(),
                        slot_id_hex: slot.clone(),
                        key_package_ref_hex: None,
                        occurred_at: *rej_at,
                        seen: false,
                        detail: "An unrecognized sign-in was marked \"This wasn't me\". Someone else may have access to your Nostr private key.".to_string(),
                    });
                }
            }
        });

        let snapshot = self.get_sign_in_alerts(now)?;
        let effects = self.drain_effects(now)?;
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
        Ok((snapshot, partition_ops, effects))
    }

    /// Build the current host-facing [`MarmotSignInAlertsSnapshot`].
    pub fn get_sign_in_alerts(&self, _now_secs: u64) -> Result<MarmotSignInAlertsSnapshot, String> {
        let trusted_roster = self.current_trusted_roster();
        let (raw_sign_ins, raw_warnings) = self
            .storage
            .sign_in_alerts_raw()
            .map_err(|e| format!("failed reading sign-in alerts: {e}"))?;

        let mut unrecognized_sign_ins = Vec::new();
        for rec in raw_sign_ins {
            let mut state = rec.answer.clone();
            if let Some((_, ref roster)) = trusted_roster
                && let Ok(slot_bytes) = parse_hex_32("slot", &rec.slot_id_hex)
            {
                if roster.devices.contains_key(&slot_bytes) {
                    if state == "dismissed_elsewhere" {
                        continue;
                    }
                    state = "linked_elsewhere".to_string();
                } else if let Some(rej) = roster.rejected_slots.get(&slot_bytes) {
                    match rej.reason {
                        RejectedSlotReasonV1::Removed => continue,
                        RejectedSlotReasonV1::NotMe => {
                            if state == "rejected" || state == "dismissed_elsewhere" {
                                continue;
                            }
                            state = "rejected_elsewhere".to_string();
                        }
                    }
                }
            } else if state == "rejected" || state == "dismissed_elsewhere" {
                continue;
            }
            unrecognized_sign_ins.push(MarmotUnrecognizedSignIn {
                slot_id_hex: rec.slot_id_hex,
                client: rec.client,
                appeared_at: rec.appeared_at,
                last_seen_at: rec.last_seen_at,
                before_this_device: rec.before_this_device,
                signed_in: rec.signed_in,
                state,
                other_pq_key: rec.other_pq_key,
            });
        }
        unrecognized_sign_ins.sort_by_key(|s| s.appeared_at);

        let mut compromise_warnings: Vec<MarmotCompromiseWarningItem> = raw_warnings
            .into_iter()
            .filter(|w| !w.seen)
            .map(|w| MarmotCompromiseWarningItem {
                reason: w.reason,
                slot_id_hex: w.slot_id_hex,
                key_package_ref_hex: w.key_package_ref_hex,
                occurred_at: w.occurred_at,
                detail: w.detail,
            })
            .collect();
        compromise_warnings.sort_by_key(|w| w.occurred_at);

        Ok(MarmotSignInAlertsSnapshot {
            unrecognized_sign_ins,
            compromise_warnings,
        })
    }

    /// Answer an unrecognized sign-in prompt (`"not_now"`, `"reject"`, `"dismiss"`).
    /// When `"reject"` is chosen and a trusted `0x800e` Device Group exists,
    /// stages a `SetRejectedSlot(NotMe)` roster update commit (strictly
    /// preserving `roster.account`).
    pub fn respond_to_unrecognized_sign_in(
        &mut self,
        slot_id_hex: &str,
        action: &str,
        now_secs: u64,
    ) -> Result<
        (
            MarmotSignInAlertsSnapshot,
            Option<MarmotStagedCommitResult>,
            Vec<StoragePartitionOp>,
            MarmotDrainedEffects,
        ),
        String,
    > {
        let now = self.refresh_now(now_secs);
        let slot_lower = slot_id_hex.trim().to_ascii_lowercase();
        let normalized_action = action.trim().to_ascii_lowercase();
        if !matches!(normalized_action.as_str(), "not_now" | "reject" | "dismiss") {
            return Err(format!("unsupported sign-in action `{action}`"));
        }

        let _ = self.storage.with_sign_in_state_mut(|_, sign_ins, warnings| {
            let entry = sign_ins.entry(slot_lower.clone()).or_insert_with(|| {
                StoredUnrecognizedSignIn {
                    slot_id_hex: slot_lower.clone(),
                    client: String::new(),
                    appeared_at: now,
                    last_seen_at: now,
                    before_this_device: false,
                    signed_in: true,
                    answer: "prompt".to_string(),
                    answered_at: None,
                    other_pq_key: false,
                }
            });
            match normalized_action.as_str() {
                "not_now" => {
                    entry.answer = "not_now".to_string();
                    entry.answered_at = Some(now);
                }
                "dismiss" => {
                    entry.answer = "dismissed_elsewhere".to_string();
                    entry.answered_at = Some(now);
                }
                "reject" => {
                    entry.answer = "rejected".to_string();
                    entry.answered_at = Some(now);
                    let already = warnings.iter().any(|w| {
                        w.reason == "rejected_sign_in" && w.slot_id_hex == slot_lower
                    });
                    if !already {
                        warnings.push(StoredCompromiseWarning {
                            reason: "rejected_sign_in".to_string(),
                            slot_id_hex: slot_lower.clone(),
                            key_package_ref_hex: None,
                            occurred_at: now,
                            seen: false,
                            detail: "You marked an unrecognized sign-in as \"This wasn't me\". Someone else may hold your Nostr private key — rotate keys or review active devices immediately.".to_string(),
                        });
                    }
                }
                _ => {}
            }
        });

        let mut staged_commit = None;
        if normalized_action == "reject"
            && let Some((dg_gid, roster)) = self.current_trusted_roster()
            && let Ok(slot_bytes) = parse_hex_32("slot_id_hex", &slot_lower)
            && !roster.devices.contains_key(&slot_bytes)
            && !roster.rejected_slots.contains_key(&slot_bytes)
        {
            // Commit `SetRejectedSlot(NotMe)` via `DeviceRosterUpdateV1`,
            // which applies strictly as a delta and preserves `roster.account`.
            let ops = vec![DeviceRosterOperationV1::SetRejectedSlot(
                slot_bytes,
                RejectedSlotV1 {
                    reason: RejectedSlotReasonV1::NotMe,
                    rejected_at: now,
                    tag_signature_key: None,
                },
            )];
            if let Ok(update) = DeviceRosterUpdateV1::new(ops)
                && let Ok(update_bytes) = encode_device_roster_update_v1(&update)
                && let Ok(send_res) = self.engine_mut()?.send(SendIntent::UpdateAppComponents {
                    group_id: dg_gid.clone(),
                    updates: vec![AppComponentData {
                        component_id: DEVICE_ROSTER_COMPONENT_ID,
                        data: update_bytes,
                    }],
                })
                && let Ok(staged) = self.send_result_to_staged_commit(&dg_gid, send_res, now)
            {
                staged_commit = Some(staged);
            }
        }

        let snapshot = self.get_sign_in_alerts(now)?;
        let effects = self.drain_effects(now)?;
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
        Ok((snapshot, staged_commit, partition_ops, effects))
    }

    /// Dismiss the current compromise warning on this device only.
    pub fn dismiss_compromise_warning(&mut self, now_secs: u64) -> Result<MarmotMutationResult, String> {
        let now = self.refresh_now(now_secs);
        let _ = self.storage.with_sign_in_state_mut(|_, _, warnings| {
            for w in warnings.iter_mut() {
                w.seen = true;
            }
        });
        let mut effects = self.drain_effects(now)?;
        effects.sign_in_alerts_changed = true;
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

    /// Build the read-only device-group security & `0x8011` PQ key convergence
    /// summary for `/marmot/devices`.
    pub fn device_security_summary(&self, now_secs: u64) -> Result<MarmotDeviceSecuritySummary, String> {
        let trusted_roster = self.current_trusted_roster();
        let dg_suite = trusted_roster
            .as_ref()
            .and_then(|(dg, _)| self.engine().ok()?.group_ciphersuite(dg).ok());
        let dg_suite_id = dg_suite.map(u16::from);
        let dg_pq = dg_suite_id.is_some_and(is_post_quantum_ciphersuite_id);

        let account_pq_key_hash_hex = self
            .engine()
            .ok()
            .and_then(|e| {
                let suite = dg_suite.unwrap_or(
                    Ciphersuite::MLS_128_MLKEM768X25519_CHACHA20POLY1305_SHA384_MLDSA44,
                );
                e.own_account_pq_pubkey(suite)
                    .or_else(|| {
                        e.own_account_pq_pubkey(
                            Ciphersuite::MLS_128_DHKEMX25519_AES128GCM_SHA256_Ed25519,
                        )
                    })
            })
            .map(|pk| hex::encode(pq_pubkey_hash(&pk)));

        let mut device_pq_key_hashes = Vec::new();
        if let Some((ref dg_gid, ref roster)) = trusted_roster {
            for slot in roster.devices.keys() {
                let hash_hex = self
                    .device_group_leaf_pq_pubkey(dg_gid, roster, slot)
                    .map(|pk| hex::encode(pq_pubkey_hash(&pk)));
                device_pq_key_hashes.push((hex::encode(slot), hash_hex));
            }
        }

        let pq_state = self.storage.pq_seed_state().unwrap_or_default();
        let pq_seed_hold_remaining_secs = if pq_state.holds_account_key {
            0
        } else {
            pq_state
                .seed_hold_until
                .map(|until| until.saturating_sub(now_secs))
                .unwrap_or(0)
        };

        Ok(MarmotDeviceSecuritySummary {
            account_pq_key_hash_hex,
            device_group_ciphersuite: dg_suite_id,
            device_group_post_quantum: dg_pq,
            pq_seed_hold_active: pq_seed_hold_remaining_secs > 0,
            pq_seed_hold_remaining_secs,
            device_pq_key_hashes,
        })
    }

    /// Untrust and forget a broken/unrecoverable `0x800e` Device Group locally
    /// so the user can cleanly re-link or found a fresh device group.
    pub fn reset_device_group_for_repair(
        &mut self,
        now_secs: u64,
    ) -> Result<MarmotMutationResult, String> {
        let now = self.refresh_now(now_secs);
        if let Ok(Some(dg_gid)) = self.storage.trusted_device_group_id() {
            let _ = self.storage.set_trusted_device_group_id(None);
            if let Ok(engine) = self.engine_mut() {
                let _ = engine.set_device_tag_group(None);
                let _ = engine.forget_group_local(&dg_gid);
            }
        }
        let _ = self.storage.update_pq_seed_state(|st| {
            st.seed_hold_until = None;
            st.seed_sent_slots.clear();
        });
        let _ = self.storage.with_small_state_mut(|_, _, schedule| {
            *schedule = crate::mdk_storage::partitions::StoredSmallStateSchedule::default();
        });
        self.pq_seed_repeat_attempts.clear();

        let effects = self.drain_effects(now)?;
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
        Ok(MarmotMutationResult {
            identity_pubkey_hex: self.pubkey_hex.clone(),
            groups: Some(self.list_groups()),
            pending_welcomes: None,
            partition_ops,
            effects,
        })
    }
}
