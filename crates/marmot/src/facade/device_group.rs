use super::*;

impl MdkAccountSession {
    pub(super) fn activate_joined_device_group_if_needed(&mut self, gid: &GroupId, now_secs: u64) {
        // Never overwrite an already-established trusted device group.
        if self
            .storage
            .trusted_device_group_id()
            .ok()
            .flatten()
            .is_some()
        {
            return;
        }
        // If a SAS pairing expectation named a specific device group ID, only
        // that exact group ID may become the trusted device group.
        if let Some(ref expected) = self.pending_pairing_device_group_id
            && expected != gid
        {
            return;
        }
        let self_id = MemberId::new(self.pubkey.to_bytes().to_vec());
        let is_valid_own_dg = self.storage.get_group(gid).ok().is_some_and(|g| {
            g.required_capabilities
                .app_components
                .contains(DEVICE_ROSTER_COMPONENT_ID)
                && !g.members.is_empty()
                && g.members.iter().all(|m| m.id == self_id)
        });
        if is_valid_own_dg {
            let _ = self.storage.set_trusted_device_group_id(Some(gid));
            if let Ok(engine) = self.engine_mut() {
                let _ = engine.set_device_tag_group(Some(gid.clone()));
            }
            self.pending_pairing_device_group_id = None;
            // Arm the 1h private-KP hold (`SEED_HOLD_SECS`) on newly linked PQ
            // devices until the linker delivers our account `0x8011` PQ seed.
            self.note_joined_device_group_for_pq_seed(gid, now_secs);
            // Queue initial `kind 476` small-state broadcast request.
            let _ = self.storage.with_small_state_mut(|_, _, schedule| {
                if !schedule.started {
                    schedule.started = true;
                    schedule.request_owed = true;
                }
            });
        }
    }

    /// Verify that the MLS leaf sending a device-group control message (`459`,
    /// `460`, or `461`) at `epoch` carries a valid `0x800f` device tag bound to
    /// `claimed_from`, and that `claimed_from` is another active/listed sibling
    /// slot in `roster` (never self, never untagged, never a removed slot).
    pub(super) fn verify_device_group_sender(
        &self,
        device_group_id: &GroupId,
        roster: &DeviceRosterV1,
        epoch: EpochId,
        sender_leaf_index: Option<u32>,
        claimed_from: &DeviceSlotId,
    ) -> bool {
        if *claimed_from == self.primary_kp_slot || !roster.devices.contains_key(claimed_from) {
            return false;
        }
        let Some(leaf_idx) = sender_leaf_index else {
            return false;
        };
        let claim = self.engine().ok().and_then(|e| {
            e.member_device_tag_claim_at(device_group_id, epoch, leaf_idx, roster)
                .ok()
                .flatten()
        });
        matches!(claim, Some(DeviceTagClaim::Device(slot)) if slot == *claimed_from)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn handle_device_group_control_message(
        &mut self,
        device_group_id: &GroupId,
        message_id: &MessageId,
        epoch: EpochId,
        sender_leaf_index: Option<u32>,
        inner_kind: u16,
        app_ev: &MarmotAppEvent,
        now_secs: u64,
        effects: &mut MarmotDrainedEffects,
    ) -> bool {
        let Ok((roster, dg_suite)) = self.engine().and_then(|e| {
            let bytes = e
                .app_component(device_group_id, DEVICE_ROSTER_COMPONENT_ID)
                .map_err(|err| err.to_string())?
                .ok_or_else(|| "missing device roster".to_string())?;
            let roster = decode_device_roster_v1(&bytes)?;
            let suite = e
                .group_ciphersuite(device_group_id)
                .map_err(|err| err.to_string())?;
            Ok((roster, suite))
        }) else {
            return false;
        };
        if !roster.devices.contains_key(&self.primary_kp_slot) {
            return true;
        }
        let group_relays = self
            .extract_group_summary(device_group_id)
            .map(|g| g.relays)
            .unwrap_or_default();
        match inner_kind {
            KIND_PRIVATE_KP_REQUEST => {
                // Hold private KeyPackage issuance for up to 1h on newly linked
                // devices in a PQ device group until `kind 478` transfers the
                // account's canonical `0x8011` PQ seed (preventing key-change alerts).
                if self.is_private_kp_held_for_pq_seed(now_secs) {
                    return true;
                }
                let Ok(req) = PrivateKeyPackageRequest::decode(&app_ev.content) else {
                    return true;
                };
                if req.to != self.primary_kp_slot
                    || !self.verify_device_group_sender(
                        device_group_id,
                        &roster,
                        epoch,
                        sender_leaf_index,
                        &req.from,
                    )
                {
                    return true;
                }
                let Ok(suite) = Ciphersuite::try_from(req.ciphersuite) else {
                    return true;
                };
                let issued_count = self
                    .engine_mut()
                    .and_then(|e| {
                        e.issue_private_key_packages_for_ciphersuite(
                            &req.from,
                            req.want as usize,
                            Some(message_id),
                            now_secs,
                            suite,
                        )
                        .map_err(|err| err.to_string())
                    })
                    .unwrap_or(0);
                if issued_count == 0 {
                    return true;
                }
                let Ok(all_issued) = self
                    .engine()
                    .and_then(|e| e.issued_private_key_packages().map_err(|err| err.to_string()))
                else {
                    return true;
                };
                let unqueued: Vec<_> = all_issued
                    .into_iter()
                    .filter(|r| {
                        r.recipient_slot == req.from
                            && !r.hand_off_queued
                            && r.not_after > now_secs
                            && cgka_engine::private_key_packages::private_key_package_ciphersuite_id(
                                &r.key_package,
                            ) == Some(req.ciphersuite)
                    })
                    .collect();
                if unqueued.is_empty() {
                    return true;
                }
                let batches = partition_hand_off_batches(&unqueued, |r| r.key_package.len());
                let mut queued_refs = Vec::new();
                for batch in batches {
                    let hand_off = PrivateKeyPackageHandOff {
                        from: self.primary_kp_slot,
                        to: req.from,
                        key_packages: batch
                            .iter()
                            .map(|r| {
                                KeyPackage::new(r.key_package.clone())
                                    .with_protocol_profile(ProtocolProfile::Current)
                            })
                            .collect(),
                    };
                    let Ok(encoded) = hand_off.encode() else {
                        continue;
                    };
                    let inner_ev = MarmotAppEvent::new(
                        self.pubkey_hex.clone(),
                        now_secs,
                        u64::from(KIND_PRIVATE_KP_HANDOFF),
                        Vec::new(),
                        BASE64_STANDARD.encode(&encoded),
                    );
                    let Ok(payload) = inner_ev.encode() else {
                        continue;
                    };
                    if let Ok(SendResult::ApplicationMessage { msg, .. }) =
                        self.engine_mut().and_then(|e| {
                            e.send(SendIntent::AppMessage {
                                group_id: device_group_id.clone(),
                                payload,
                                expected_epoch: None,
                                only_to_members: None,
                            })
                            .map_err(|err| err.to_string())
                        })
                        && let Ok(outer_ev) = transport_message_to_nostr_event(&msg)
                    {
                        effects
                            .auto_app_messages
                            .push((outer_ev, group_relays.clone()));
                        for rec in batch {
                            queued_refs.push(rec.key_package_ref.clone());
                        }
                    }
                }
                if !queued_refs.is_empty()
                    && let Ok(engine) = self.engine_mut()
                {
                    let _ = engine.set_private_key_package_hand_offs_queued(&queued_refs, true);
                }
                true
            }
            KIND_PRIVATE_KP_HANDOFF => {
                let Ok(raw) = BASE64_STANDARD.decode(app_ev.content.as_bytes()) else {
                    return true;
                };
                let Ok(hand_off) = PrivateKeyPackageHandOff::decode(&raw) else {
                    return true;
                };
                if hand_off.to != self.primary_kp_slot
                    || !self.verify_device_group_sender(
                        device_group_id,
                        &roster,
                        epoch,
                        sender_leaf_index,
                        &hand_off.from,
                    )
                {
                    return true;
                }
                let account_id = MemberId::new(self.pubkey.to_bytes().to_vec());
                let mut valid_items = Vec::new();
                for kp in &hand_off.key_packages {
                    if let Ok(meta) = validate_received_private_key_package_for_ciphersuite(
                        kp,
                        &account_id,
                        &roster,
                        &hand_off.from,
                        now_secs,
                        dg_suite,
                    ) && OPERATED_CIPHERSUITE_IDS.contains(&meta.ciphersuite)
                    {
                        valid_items.push(StoredSiblingKeyPackage {
                            ciphersuite: meta.ciphersuite,
                            kp_ref_hex: meta.key_package_ref_hex,
                            key_package_bytes: kp.bytes().to_vec(),
                            not_after: meta.not_after,
                        });
                    }
                }
                if !valid_items.is_empty() {
                    let _ = self.storage.store_received_sibling_key_packages(
                        &hex::encode(hand_off.from),
                        valid_items,
                        now_secs,
                    );
                }
                true
            }
            KIND_SIBLING_WELCOME => {
                let Ok(raw) = BASE64_STANDARD.decode(app_ev.content.as_bytes()) else {
                    return true;
                };
                let Ok(sw) = SiblingWelcome::decode(&raw) else {
                    return true;
                };
                if sw.to != self.primary_kp_slot
                    || !self.verify_device_group_sender(
                        device_group_id,
                        &roster,
                        epoch,
                        sender_leaf_index,
                        &sw.from,
                    )
                {
                    return true;
                }
                if !valid_sibling_welcome_relays(&sw.relays) {
                    return true;
                }
                let kp_issued_to_sender = self
                    .engine()
                    .ok()
                    .and_then(|e| e.issued_private_key_packages().ok())
                    .is_some_and(|issued| {
                        issued.iter().any(|rec| {
                            rec.key_package_ref == sw.key_package_ref
                                && rec.recipient_slot == sw.from
                        })
                    });
                if !kp_issued_to_sender {
                    return true;
                }
                let message_id_hex = hex::encode(message_id.as_slice());

                // External ratchet-tree (`0xF2E1`) sibling Welcome: inspect
                // non-consumingly and either stash as `Held` or queue unauth
                // Blossom fetch on the host before calling
                // `join_sibling_welcome_with_ratchet_tree`.
                if let Some(rt_ref) = sw.ratchet_tree.clone() {
                    if rt_ref.validate().is_err() {
                        if let Ok(engine) = self.engine_mut() {
                            let _ = engine.settle_rejected_sibling_welcome(
                                message_id,
                                EngineError::InvalidWelcome,
                            );
                        }
                        return true;
                    }
                    if is_ratchet_tree_deadline_expired(rt_ref.available_until, now_secs) {
                        return true;
                    }
                    let inspection = match self.engine().and_then(|e| {
                        e.inspect_sibling_welcome_for_ratchet_tree_fetch(
                            message_id,
                            &sw,
                            Some(MdkTimestamp(app_ev.created_at)),
                        )
                        .map_err(|err| err.to_string())
                    }) {
                        Ok(insp) => insp,
                        Err(_) => return false,
                    };
                    match inspection {
                        RatchetTreeFetchInspection::Ready { .. } => {
                            let stashed = self
                                .storage
                                .put_stashed_sibling_welcome(StoredStashedSiblingWelcome {
                                    message_id_hex: message_id_hex.clone(),
                                    raw_content: raw,
                                    created_at: app_ev.created_at,
                                    received_at: now_secs,
                                    held_group_id_hex: None,
                                })
                                .is_ok();
                            if stashed {
                                let urls: Vec<String> = rt_ref
                                    .locators
                                    .iter()
                                    .map(|loc| loc.value.clone())
                                    .collect();
                                if !effects
                                    .pending_sibling_ratchet_tree_joins
                                    .iter()
                                    .any(|p| p.message_id_hex == message_id_hex)
                                {
                                    effects.pending_sibling_ratchet_tree_joins.push(
                                        MarmotPendingSiblingRatchetTreeJoin {
                                            message_id_hex,
                                            ratchet_tree_urls: urls,
                                            ratchet_tree_sha256_hex: hex::encode(
                                                rt_ref.blob_sha256,
                                            ),
                                        },
                                    );
                                }
                            }
                            return stashed;
                        }
                        RatchetTreeFetchInspection::SiblingHeld { group_id } => {
                            return self
                                .storage
                                .put_stashed_sibling_welcome(StoredStashedSiblingWelcome {
                                    message_id_hex,
                                    raw_content: raw,
                                    created_at: app_ev.created_at,
                                    received_at: now_secs,
                                    held_group_id_hex: Some(hex::encode(group_id.as_slice())),
                                })
                                .is_ok();
                        }
                        RatchetTreeFetchInspection::AlreadyProcessed { .. } => return true,
                        RatchetTreeFetchInspection::Rejected(err) => {
                            if let Ok(engine) = self.engine_mut() {
                                let _ = engine.settle_rejected_sibling_welcome(message_id, err);
                            }
                            return true;
                        }
                    }
                }

                // Inline ratchet-tree sibling Welcome.
                let inline_join = match self.engine_mut() {
                    Ok(engine) => engine.join_sibling_welcome(
                        message_id,
                        &sw,
                        Some(MdkTimestamp(app_ev.created_at)),
                    ),
                    Err(_) => return false,
                };
                match inline_join {
                    Ok(SiblingWelcomeJoin::Settled(_)) => {
                        self.drain_nested_sibling_join_events(now_secs, effects);
                        true
                    }
                    Ok(SiblingWelcomeJoin::Held { group_id }) => self
                        .storage
                        .put_stashed_sibling_welcome(StoredStashedSiblingWelcome {
                            message_id_hex,
                            raw_content: raw,
                            created_at: app_ev.created_at,
                            received_at: now_secs,
                            held_group_id_hex: Some(hex::encode(group_id.as_slice())),
                        })
                        .is_ok(),
                    Err(err) if is_permanent_welcome_rejection(&err) => {
                        if let Ok(engine) = self.engine_mut() {
                            let _ = engine.settle_rejected_sibling_welcome(message_id, err);
                        }
                        true
                    }
                    Err(_) => self
                        .storage
                        .put_stashed_sibling_welcome(StoredStashedSiblingWelcome {
                            message_id_hex,
                            raw_content: raw,
                            created_at: app_ev.created_at,
                            received_at: now_secs,
                            held_group_id_hex: None,
                        })
                        .is_ok(),
                }
            }
            KIND_HISTORY_DELIVERY => self.handle_incoming_history_delivery(
                device_group_id,
                &roster,
                dg_suite,
                epoch,
                sender_leaf_index,
                app_ev,
                now_secs,
                effects,
            ),
            KIND_SMALL_STATE_UPDATE => self.handle_incoming_small_state_update(
                device_group_id,
                &roster,
                epoch,
                sender_leaf_index,
                app_ev,
                effects,
            ),
            KIND_SMALL_STATE_BROADCAST_REQUEST => {
                self.handle_incoming_small_state_broadcast_request(
                    device_group_id,
                    &roster,
                    epoch,
                    sender_leaf_index,
                    app_ev,
                )
            }
            KIND_ACCOUNT_PQ_SEED => self.handle_incoming_account_pq_seed(
                device_group_id,
                &roster,
                dg_suite,
                epoch,
                sender_leaf_index,
                app_ev,
                now_secs,
                effects,
            ),
            _ => true,
        }
    }

    pub(super) fn drain_nested_sibling_join_events(
        &mut self,
        now_secs: u64,
        effects: &mut MarmotDrainedEffects,
    ) {
        let nested = match self.engine_mut() {
            Ok(engine) => engine.drain_events(),
            Err(_) => return,
        };
        if nested.is_empty() {
            return;
        }
        let mut nested_acks: Vec<MessageId> = Vec::new();
        let mut pq_scans: Vec<(GroupId, bool)> = Vec::new();
        self.project_group_events(
            nested,
            now_secs,
            effects,
            &mut nested_acks,
            &mut pq_scans,
        );
        let pq_changed = self
            .storage
            .with_transaction(|tx| -> Result<bool, StorageError> {
                if !nested_acks.is_empty() {
                    tx.delete_pending_application_events(&nested_acks)?;
                }
                let mut alerts_changed = false;
                for (scan_gid, is_join) in &pq_scans {
                    if self.scan_peer_pq_keys_for_group(scan_gid, *is_join, now_secs) {
                        alerts_changed = true;
                    }
                }
                Ok(alerts_changed)
            })
            .unwrap_or(false);
        if pq_changed {
            effects.peer_pq_key_alerts_changed = true;
        }
    }

    /// Retry durable stashed `kind 461` sibling Welcomes (`Held` waiting for an
    /// active chat copy to become removed/unrecoverable, or awaiting `0xF2E1`
    /// ratchet-tree blob fetch).
    pub(super) fn retry_stashed_sibling_welcomes(
        &mut self,
        now_secs: u64,
        effects: &mut MarmotDrainedEffects,
    ) {
        let Ok(stashed) = self.storage.list_stashed_sibling_welcomes() else {
            return;
        };
        if stashed.is_empty() {
            return;
        }
        let issued = self
            .engine()
            .and_then(|e| e.issued_private_key_packages().map_err(|err| err.to_string()))
            .unwrap_or_default();

        for mut record in stashed {
            let (Ok(sw), Ok(carrier_bytes)) = (
                SiblingWelcome::decode(&record.raw_content),
                hex::decode(&record.message_id_hex),
            ) else {
                let _ = self
                    .storage
                    .remove_stashed_sibling_welcome(&record.message_id_hex);
                continue;
            };
            let carrier_id = MessageId::new(carrier_bytes);
            // Join only while the carrier message is still delivered (`Processed`).
            match self.storage.get_message(&carrier_id) {
                Ok(msg) if msg.state == MessageState::Processed => {}
                Ok(_) | Err(StorageError::NotFound) => {
                    let _ = self
                        .storage
                        .remove_stashed_sibling_welcome(&record.message_id_hex);
                    continue;
                }
                Err(_) => continue,
            }

            if let Some(ref held_gid_hex) = record.held_group_id_hex {
                let kp_held = issued.iter().any(|rec| {
                    rec.key_package_ref == sw.key_package_ref
                        && rec.recipient_slot == sw.from
                        && now_secs < rec.not_after
                });
                let Ok(held_gid_bytes) = hex::decode(held_gid_hex) else {
                    let _ = self
                        .storage
                        .remove_stashed_sibling_welcome(&record.message_id_hex);
                    continue;
                };
                let held_gid = GroupId::new(held_gid_bytes);
                if !kp_held || self.storage.is_group_forgotten(&held_gid).unwrap_or(false) {
                    let _ = self
                        .storage
                        .remove_stashed_sibling_welcome(&record.message_id_hex);
                    continue;
                }
                match self.storage.get_group(&held_gid) {
                    Ok(g) if g.disbanded.is_some() => {
                        let _ = self
                            .storage
                            .remove_stashed_sibling_welcome(&record.message_id_hex);
                        continue;
                    }
                    Ok(g) if g.removed || g.unrecoverable => {}
                    Ok(_) | Err(_) => continue,
                }
            }

            if let Some(rt_ref) = sw.ratchet_tree.clone() {
                if rt_ref.validate().is_err() {
                    if let Ok(engine) = self.engine_mut() {
                        let _ = engine.settle_rejected_sibling_welcome(
                            &carrier_id,
                            EngineError::InvalidWelcome,
                        );
                    }
                    let _ = self
                        .storage
                        .remove_stashed_sibling_welcome(&record.message_id_hex);
                    continue;
                }
                if is_ratchet_tree_deadline_expired(rt_ref.available_until, now_secs) {
                    let _ = self
                        .storage
                        .remove_stashed_sibling_welcome(&record.message_id_hex);
                    continue;
                }
                match self.engine().and_then(|e| {
                    e.inspect_sibling_welcome_for_ratchet_tree_fetch(
                        &carrier_id,
                        &sw,
                        Some(MdkTimestamp(record.created_at)),
                    )
                    .map_err(|err| err.to_string())
                }) {
                    Ok(RatchetTreeFetchInspection::Ready { .. }) => {
                        if record.held_group_id_hex.is_some() {
                            record.held_group_id_hex = None;
                            let _ = self.storage.put_stashed_sibling_welcome(record.clone());
                        }
                        if !effects
                            .pending_sibling_ratchet_tree_joins
                            .iter()
                            .any(|p| p.message_id_hex == record.message_id_hex)
                        {
                            effects.pending_sibling_ratchet_tree_joins.push(
                                MarmotPendingSiblingRatchetTreeJoin {
                                    message_id_hex: record.message_id_hex,
                                    ratchet_tree_urls: rt_ref
                                        .locators
                                        .iter()
                                        .map(|l| l.value.clone())
                                        .collect(),
                                    ratchet_tree_sha256_hex: hex::encode(rt_ref.blob_sha256),
                                },
                            );
                        }
                    }
                    Ok(RatchetTreeFetchInspection::SiblingHeld { group_id }) => {
                        record.held_group_id_hex = Some(hex::encode(group_id.as_slice()));
                        let _ = self.storage.put_stashed_sibling_welcome(record);
                    }
                    Ok(RatchetTreeFetchInspection::AlreadyProcessed { .. }) => {
                        let _ = self
                            .storage
                            .remove_stashed_sibling_welcome(&record.message_id_hex);
                    }
                    Ok(RatchetTreeFetchInspection::Rejected(err)) => {
                        if let Ok(engine) = self.engine_mut() {
                            let _ = engine.settle_rejected_sibling_welcome(&carrier_id, err);
                        }
                        let _ = self
                            .storage
                            .remove_stashed_sibling_welcome(&record.message_id_hex);
                    }
                    Err(_) => {}
                }
                continue;
            }

            let retry_inline = match self.engine_mut() {
                Ok(engine) => engine.join_sibling_welcome(
                    &carrier_id,
                    &sw,
                    Some(MdkTimestamp(record.created_at)),
                ),
                Err(_) => continue,
            };
            match retry_inline {
                Ok(SiblingWelcomeJoin::Settled(_)) => {
                    let _ = self
                        .storage
                        .remove_stashed_sibling_welcome(&record.message_id_hex);
                    self.drain_nested_sibling_join_events(now_secs, effects);
                }
                Ok(SiblingWelcomeJoin::Held { group_id }) => {
                    record.held_group_id_hex = Some(hex::encode(group_id.as_slice()));
                    let _ = self.storage.put_stashed_sibling_welcome(record);
                }
                Err(err) if is_permanent_welcome_rejection(&err) => {
                    if let Ok(engine) = self.engine_mut() {
                        let _ = engine.settle_rejected_sibling_welcome(&carrier_id, err);
                    }
                    let _ = self
                        .storage
                        .remove_stashed_sibling_welcome(&record.message_id_hex);
                }
                Err(_) => {}
            }
        }
    }

    /// Complete a stashed `0xF2E1` external ratchet-tree sibling Welcome join
    /// once the host fetches the encrypted ratchet-tree blob unauthenticated.
    pub fn complete_sibling_ratchet_tree_join(
        &mut self,
        message_id_hex: &str,
        ratchet_tree_blob_b64: &str,
        now_secs: u64,
    ) -> Result<MarmotMutationResult, String> {
        self.refresh_now(now_secs);
        let normalized = message_id_hex.trim().to_ascii_lowercase();
        let Some(mut stashed) = self
            .storage
            .get_stashed_sibling_welcome(&normalized)
            .map_err(|e| format!("failed reading stashed sibling Welcome: {e}"))?
        else {
            return Ok(MarmotMutationResult {
                identity_pubkey_hex: self.pubkey_hex.clone(),
                groups: None,
                pending_welcomes: None,
                partition_ops: Vec::new(),
                effects: MarmotDrainedEffects::default(),
            });
        };
        let carrier_bytes = hex::decode(&stashed.message_id_hex)
            .map_err(|e| format!("invalid stashed sibling message_id_hex: {e}"))?;
        let carrier_id = MessageId::new(carrier_bytes);

        match self.storage.get_message(&carrier_id) {
            Ok(msg) if msg.state == MessageState::Processed => {}
            Ok(_) | Err(StorageError::NotFound) => {
                let _ = self.storage.remove_stashed_sibling_welcome(&normalized);
                let partition_ops = self
                    .storage
                    .take_dirty_partition_ops()
                    .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
                return Ok(MarmotMutationResult {
                    identity_pubkey_hex: self.pubkey_hex.clone(),
                    groups: None,
                    pending_welcomes: None,
                    partition_ops,
                    effects: MarmotDrainedEffects::default(),
                });
            }
            Err(e) => return Err(format!("failed checking sibling Welcome carrier: {e}")),
        }

        let sw = SiblingWelcome::decode(&stashed.raw_content)
            .map_err(|e| format!("invalid stashed SiblingWelcome payload: {e}"))?;
        let rt_ref = sw
            .ratchet_tree
            .clone()
            .ok_or_else(|| "stashed SiblingWelcome missing 0xF2E1 ratchet_tree".to_string())?;
        if rt_ref.validate().is_err() {
            if let Ok(engine) = self.engine_mut() {
                let _ = engine
                    .settle_rejected_sibling_welcome(&carrier_id, EngineError::InvalidWelcome);
            }
            let _ = self.storage.remove_stashed_sibling_welcome(&normalized);
            let partition_ops = self
                .storage
                .take_dirty_partition_ops()
                .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
            return Ok(MarmotMutationResult {
                identity_pubkey_hex: self.pubkey_hex.clone(),
                groups: None,
                pending_welcomes: None,
                partition_ops,
                effects: MarmotDrainedEffects::default(),
            });
        }
        let now_secs = self.effective_now_secs();
        if is_ratchet_tree_deadline_expired(rt_ref.available_until, now_secs) {
            let _ = self.storage.remove_stashed_sibling_welcome(&normalized);
            let partition_ops = self
                .storage
                .take_dirty_partition_ops()
                .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
            return Ok(MarmotMutationResult {
                identity_pubkey_hex: self.pubkey_hex.clone(),
                groups: None,
                pending_welcomes: None,
                partition_ops,
                effects: MarmotDrainedEffects::default(),
            });
        }
        let inspection = self
            .engine()?
            .inspect_sibling_welcome_for_ratchet_tree_fetch(
                &carrier_id,
                &sw,
                Some(MdkTimestamp(stashed.created_at)),
            )
            .map_err(|e| format!("inspect_sibling_welcome_for_ratchet_tree_fetch failed: {e}"))?;
        let tree_key = match inspection {
            RatchetTreeFetchInspection::Ready { tree_key, .. } => tree_key,
            RatchetTreeFetchInspection::SiblingHeld { group_id } => {
                stashed.held_group_id_hex = Some(hex::encode(group_id.as_slice()));
                let _ = self.storage.put_stashed_sibling_welcome(stashed);
                let partition_ops = self
                    .storage
                    .take_dirty_partition_ops()
                    .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
                return Ok(MarmotMutationResult {
                    identity_pubkey_hex: self.pubkey_hex.clone(),
                    groups: None,
                    pending_welcomes: None,
                    partition_ops,
                    effects: MarmotDrainedEffects::default(),
                });
            }
            RatchetTreeFetchInspection::AlreadyProcessed { .. } => {
                let _ = self.storage.remove_stashed_sibling_welcome(&normalized);
                let partition_ops = self
                    .storage
                    .take_dirty_partition_ops()
                    .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
                return Ok(MarmotMutationResult {
                    identity_pubkey_hex: self.pubkey_hex.clone(),
                    groups: None,
                    pending_welcomes: None,
                    partition_ops,
                    effects: MarmotDrainedEffects::default(),
                });
            }
            RatchetTreeFetchInspection::Rejected(err) => {
                if let Ok(engine) = self.engine_mut() {
                    let _ = engine.settle_rejected_sibling_welcome(&carrier_id, err);
                }
                let _ = self.storage.remove_stashed_sibling_welcome(&normalized);
                let partition_ops = self
                    .storage
                    .take_dirty_partition_ops()
                    .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
                return Ok(MarmotMutationResult {
                    identity_pubkey_hex: self.pubkey_hex.clone(),
                    groups: None,
                    pending_welcomes: None,
                    partition_ops,
                    effects: MarmotDrainedEffects::default(),
                });
            }
        };

        let blob_bytes = BASE64_STANDARD
            .decode(ratchet_tree_blob_b64.as_bytes())
            .map_err(|e| format!("invalid sibling ratchet_tree_blob_b64: {e}"))?;
        let tree_tls = match decrypt_and_verify_ratchet_tree_blob(&blob_bytes, &rt_ref, &tree_key) {
            Ok(tls) => tls,
            Err(e) => {
                // If the downloaded bytes matched `rt_ref.blob_sha256` exactly yet
                // failed AEAD/TLS verification, the referenced blob is permanently
                // invalid for this carrier (Rule R4) — settle and discard.
                if Sha256::digest(&blob_bytes).as_slice() == rt_ref.blob_sha256.as_slice() {
                    if let Ok(engine) = self.engine_mut() {
                        let _ = engine.settle_rejected_sibling_welcome(
                            &carrier_id,
                            EngineError::InvalidWelcome,
                        );
                    }
                    let _ = self.storage.remove_stashed_sibling_welcome(&normalized);
                    let partition_ops = self
                        .storage
                        .take_dirty_partition_ops()
                        .map_err(|err| format!("failed exporting dirty partitions: {err}"))?;
                    return Ok(MarmotMutationResult {
                        identity_pubkey_hex: self.pubkey_hex.clone(),
                        groups: None,
                        pending_welcomes: None,
                        partition_ops,
                        effects: MarmotDrainedEffects::default(),
                    });
                }
                return Err(format!("sibling ratchet-tree blob verification failed: {e}"));
            }
        };

        let joined = match self.engine_mut()?.join_sibling_welcome_with_ratchet_tree(
            &carrier_id,
            &sw,
            Some(MdkTimestamp(stashed.created_at)),
            Some(&tree_tls),
        ) {
            Ok(j) => j,
            Err(err) if is_permanent_welcome_rejection(&err) => {
                if let Ok(engine) = self.engine_mut() {
                    let _ = engine.settle_rejected_sibling_welcome(&carrier_id, err);
                }
                let _ = self.storage.remove_stashed_sibling_welcome(&normalized);
                let partition_ops = self
                    .storage
                    .take_dirty_partition_ops()
                    .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
                return Ok(MarmotMutationResult {
                    identity_pubkey_hex: self.pubkey_hex.clone(),
                    groups: None,
                    pending_welcomes: None,
                    partition_ops,
                    effects: MarmotDrainedEffects::default(),
                });
            }
            Err(e) => {
                return Err(format!("join_sibling_welcome_with_ratchet_tree failed: {e}"));
            }
        };

        match joined {
            SiblingWelcomeJoin::Held { group_id } => {
                stashed.held_group_id_hex = Some(hex::encode(group_id.as_slice()));
                let _ = self.storage.put_stashed_sibling_welcome(stashed);
            }
            SiblingWelcomeJoin::Settled(_) => {
                let _ = self.storage.remove_stashed_sibling_welcome(&normalized);
            }
        }

        let effects = self.drain_effects(self.last_known_now_secs)?;
        let groups = Some(self.list_groups());
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
        Ok(MarmotMutationResult {
            identity_pubkey_hex: self.pubkey_hex.clone(),
            groups,
            pending_welcomes: None,
            partition_ops,
            effects,
        })
    }

    pub fn mark_sibling_welcome_delivered(
        &mut self,
        owed_id_hex: &str,
        carrier_hex: &str,
    ) -> Result<Vec<StoragePartitionOp>, String> {
        let owed_id = MessageId::new(
            hex::decode(owed_id_hex.trim())
                .map_err(|e| format!("invalid owed_id_hex `{owed_id_hex}`: {e}"))?,
        );
        let carrier = hex::decode(carrier_hex.trim())
            .map_err(|e| format!("invalid carrier_hex `{carrier_hex}`: {e}"))?;
        self.in_flight_sibling_welcome_carriers.remove(&carrier);
        self.engine()?
            .sibling_welcome_delivered(&owed_id, &carrier)
            .map_err(|e| format!("sibling_welcome_delivered failed: {e}"))?;
        self.storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))
    }

    pub fn mark_sibling_welcome_send_failed(
        &mut self,
        owed_id_hex: &str,
        carrier_hex: &str,
    ) -> Result<Vec<StoragePartitionOp>, String> {
        let owed_id = MessageId::new(
            hex::decode(owed_id_hex.trim())
                .map_err(|e| format!("invalid owed_id_hex `{owed_id_hex}`: {e}"))?,
        );
        let carrier = hex::decode(carrier_hex.trim())
            .map_err(|e| format!("invalid carrier_hex `{carrier_hex}`: {e}"))?;
        self.in_flight_sibling_welcome_carriers.remove(&carrier);
        self.engine()?
            .sibling_welcome_send_failed(&owed_id, &carrier)
            .map_err(|e| format!("sibling_welcome_send_failed failed: {e}"))?;
        self.storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))
    }

    pub(super) fn flush_owed_sibling_welcomes(&mut self, now_secs: u64, effects: &mut MarmotDrainedEffects) {
        let Ok(Some(device_group_id)) = self.storage.trusted_device_group_id() else {
            return;
        };
        let Ok(owed_list) = self.engine().and_then(|e| {
            e.owed_sibling_welcomes(MdkTimestamp(now_secs))
                .map_err(|err| err.to_string())
        }) else {
            return;
        };
        if owed_list.is_empty() {
            return;
        }
        let Ok(dg_record) = self.storage.get_group(&device_group_id) else {
            return;
        };
        let Ok(pin) = self.engine().and_then(|e| {
            let base_pin = e
                .epoch_pin(&device_group_id)
                .map_err(|err| err.to_string())?;
            Ok(EpochPin {
                epoch: dg_record.epoch,
                ..base_pin
            })
        }) else {
            return;
        };
        let group_relays = self
            .extract_group_summary(&device_group_id)
            .map(|g| g.relays)
            .unwrap_or_default();
        for owed in owed_list {
            if let Some(existing_carrier) = &owed.carrier {
                if self
                    .in_flight_sibling_welcome_carriers
                    .contains(existing_carrier)
                {
                    continue;
                }
                // Recover orphaned carrier left behind by a previous crashed or
                // interrupted session so the sibling Welcome is not stuck forever.
                let cleared = self
                    .engine()
                    .and_then(|e| {
                        e.sibling_welcome_send_failed(&owed.id, existing_carrier)
                            .map_err(|err| err.to_string())
                    })
                    .unwrap_or(false);
                if !cleared {
                    continue;
                }
            }
            let inner_ev = MarmotAppEvent::new(
                self.pubkey_hex.clone(),
                now_secs,
                u64::from(KIND_SIBLING_WELCOME),
                Vec::new(),
                BASE64_STANDARD.encode(&owed.content),
            );
            let Ok(carrier_bytes) = hex::decode(&inner_ev.id) else {
                continue;
            };
            let Ok(payload) = inner_ev.encode() else {
                continue;
            };
            let carried = self
                .engine()
                .and_then(|e| {
                    e.carry_sibling_welcome(&owed.id, &carrier_bytes)
                        .map_err(|err| err.to_string())
                })
                .unwrap_or(false);
            if !carried {
                continue;
            }
            match self.engine_mut().and_then(|e| {
                e.send(SendIntent::AppMessage {
                    group_id: device_group_id.clone(),
                    payload,
                    expected_epoch: Some(pin),
                    only_to_members: None,
                })
                .map_err(|err| err.to_string())
            }) {
                Ok(SendResult::ApplicationMessage { msg, .. }) => {
                    if let Ok(outer_ev) = transport_message_to_nostr_event(&msg) {
                        let outer_event_id_hex = outer_ev.id.to_hex();
                        self.in_flight_sibling_welcome_carriers
                            .insert(carrier_bytes.clone());
                        effects
                            .auto_app_messages
                            .push((outer_ev, group_relays.clone()));
                        effects
                            .auto_sibling_welcome_carriers
                            .push(MarmotSiblingWelcomeCarrierRef {
                                outer_event_id_hex,
                                owed_id_hex: hex::encode(owed.id.as_slice()),
                                carrier_hex: hex::encode(&carrier_bytes),
                            });
                    } else if let Ok(engine) = self.engine() {
                        let _ = engine.sibling_welcome_send_failed(&owed.id, &carrier_bytes);
                    }
                }
                _ => {
                    if let Ok(engine) = self.engine() {
                        let _ = engine.sibling_welcome_send_failed(&owed.id, &carrier_bytes);
                    }
                }
            }
        }
    }

    /// Encrypt and stage an inner `kind 459` `PrivateKeyPackageRequest` inside
    /// the trusted `0x800e` device group. When `target_slot_hex` is empty,
    /// selects the first active non-self sibling slot in the device roster.
    pub fn device_group_request_private_key_packages(
        &mut self,
        device_group_id_hex: &str,
        target_slot_hex: &str,
        ciphersuite: u16,
        want: u32,
        now_secs: u64,
    ) -> Result<MarmotEncryptedAppResult, String> {
        self.last_known_now_secs = now_secs;
        let to_slot: DeviceSlotId = if target_slot_hex.trim().is_empty() {
            let dg_gid = parse_group_id(device_group_id_hex)?;
            let bytes = self
                .engine()?
                .app_component(&dg_gid, DEVICE_ROSTER_COMPONENT_ID)
                .map_err(|e| format!("failed reading device roster: {e}"))?
                .ok_or_else(|| "device group is missing 0x800e DeviceRoster".to_string())?;
            let roster = decode_device_roster_v1(&bytes)?;
            roster
                .devices
                .iter()
                .find(|(slot, entry)| {
                    **slot != self.primary_kp_slot && entry.status == DeviceStatusV1::Active
                })
                .map(|(slot, _)| *slot)
                .ok_or_else(|| "no active sibling device found in device roster".to_string())?
        } else {
            parse_hex_32("target_slot_hex", target_slot_hex)?
        };
        let req = PrivateKeyPackageRequest {
            from: self.primary_kp_slot,
            to: to_slot,
            want: want.clamp(1, 100),
            ciphersuite,
        };
        self.encrypt_group_app_event(
            device_group_id_hex,
            KIND_PRIVATE_KP_REQUEST,
            req.encode(),
            Vec::new(),
            now_secs,
            None,
            None,
            None,
        )
    }

    /// Stage `SendIntent::AddOwnAccountDevices` on an existing `0x800d` chat
    /// group using validated sibling KeyPackages received over inner `kind 460`.
    pub fn device_group_add_own_devices_to_chat(
        &mut self,
        chat_group_id_hex: &str,
        now_secs: u64,
    ) -> Result<MarmotStagedCommitResult, String> {
        self.last_known_now_secs = now_secs;
        let gid = parse_group_id(chat_group_id_hex)?;
        let suite = u16::from(
            self.engine()?
                .group_ciphersuite(&gid)
                .map_err(|e| format!("failed reading chat ciphersuite: {e}"))?,
        );
        let taken = self
            .storage
            .take_received_sibling_key_packages_for_ciphersuite(suite, now_secs)
            .map_err(|e| format!("failed loading sibling KeyPackages: {e}"))?;
        if taken.is_empty() {
            return Err("no validated sibling private KeyPackages available for this chat's ciphersuite".to_string());
        }
        let mut eligible = Vec::new();
        let mut returned = Vec::new();
        for (slot_hex, stored_kp) in taken {
            let Ok(slot) = parse_hex_32("sibling_slot", &slot_hex) else {
                continue;
            };
            let sibling = SiblingKeyPackage {
                slot,
                key_package: KeyPackage::new(stored_kp.key_package_bytes.clone())
                    .with_protocol_profile(ProtocolProfile::Current),
            };
            let refusal = self
                .engine()?
                .sibling_add_refusal(&gid, &sibling)
                .map_err(|e| format!("sibling_add_refusal failed: {e}"))?;
            if refusal.is_none() {
                eligible.push((slot_hex, stored_kp, sibling));
            } else {
                returned.push((slot_hex, stored_kp));
            }
        }
        if !returned.is_empty() {
            let _ = self
                .storage
                .restore_received_sibling_key_packages(returned, now_secs);
        }
        if eligible.is_empty() {
            return Err("all linked sibling devices are already in this chat or not yet ready".to_string());
        }
        let siblings: Vec<SiblingKeyPackage> =
            eligible.iter().map(|(_, _, s)| s.clone()).collect();
        let forwarded = self.forwarded_invitation_for_group(&gid);
        match self.engine_mut()?.send(SendIntent::AddOwnAccountDevices {
            group_id: gid.clone(),
            siblings,
            forwarded,
        }) {
            Ok(send_res) => self.send_result_to_staged_commit(&gid, send_res, now_secs),
            Err(err) => {
                let restore: Vec<_> = eligible
                    .into_iter()
                    .map(|(slot_hex, kp, _)| (slot_hex, kp))
                    .collect();
                let _ = self
                    .storage
                    .restore_received_sibling_key_packages(restore, now_secs);
                Err(format!("AddOwnAccountDevices failed: {err}"))
            }
        }
    }

    /// Build [`ForwardedInvitation`] from this device's local confirmation state
    /// for `gid`, mirroring MDK `marmot-app` so sibling devices preserve the
    /// `pending_confirmation` privacy wall and external inviter identity (`P1-32`).
    pub(super) fn forwarded_invitation_for_group(&self, gid: &GroupId) -> ForwardedInvitation {
        let conf = self.storage.get_group_confirmation(gid);
        let own_bytes = self.pubkey.to_bytes();
        let inviter = conf
            .welcomer_account_id_hex
            .as_deref()
            .and_then(|hex_str| hex::decode(hex_str).ok())
            .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok())
            .filter(|welcomer| welcomer != &own_bytes);
        ForwardedInvitation {
            inviter,
            confirmed: !conf.is_unaccepted(),
        }
    }

    // -----------------------------------------------------------------------
    // Founding Sibling Auto-Inclusion, Linked Device Roster & Unlink (`P1-9`, `P3-7`)
    // -----------------------------------------------------------------------

    /// Collect validated private KeyPackages from linked sibling devices whose
    /// `0x800e` Device Roster entry is `Active` with `add_to_all_chats == true`
    /// and matches `chosen_suite` (plus `0xF2E1` when `require_external_tree` is
    /// set). Unselected KPs are restored immediately so nothing is leaked.
    pub(super) fn collect_founding_siblings(
        &self,
        chosen_suite: u16,
        require_external_tree: bool,
        now_secs: u64,
    ) -> (
        Vec<(String, crate::mdk_storage::partitions::StoredSiblingKeyPackage)>,
        Vec<SiblingKeyPackage>,
    ) {
        let Ok(Some(dg_gid)) = self.storage.trusted_device_group_id() else {
            return (Vec::new(), Vec::new());
        };
        let Ok(Some(roster_bytes)) = self
            .engine()
            .and_then(|e| {
                e.app_component(&dg_gid, DEVICE_ROSTER_COMPONENT_ID)
                    .map_err(|err| err.to_string())
            })
        else {
            return (Vec::new(), Vec::new());
        };
        let Ok(roster) = decode_device_roster_v1(&roster_bytes) else {
            return (Vec::new(), Vec::new());
        };
        let Ok(taken) = self
            .storage
            .take_received_sibling_key_packages_for_ciphersuite(chosen_suite, now_secs)
        else {
            return (Vec::new(), Vec::new());
        };
        let mut selected_raw = Vec::new();
        let mut selected_kps = Vec::new();
        let mut returned = Vec::new();
        for (slot_hex, stored_kp) in taken {
            let Ok(slot) = parse_hex_32("sibling_slot", &slot_hex) else {
                returned.push((slot_hex, stored_kp));
                continue;
            };
            let eligible_in_roster = slot != self.primary_kp_slot
                && roster.devices.get(&slot).is_some_and(|entry| {
                    entry.status == DeviceStatusV1::Active && entry.settings.add_to_all_chats
                });
            if !eligible_in_roster {
                returned.push((slot_hex, stored_kp));
                continue;
            }
            let kp = KeyPackage::new(stored_kp.key_package_bytes.clone())
                .with_protocol_profile(ProtocolProfile::Current);
            if require_external_tree
                && !self
                    .engine()
                    .ok()
                    .and_then(|e| e.key_package_supports_ratchet_tree_reference(&kp).ok())
                    .unwrap_or(false)
            {
                returned.push((slot_hex, stored_kp));
                continue;
            }
            selected_raw.push((slot_hex, stored_kp));
            selected_kps.push(SiblingKeyPackage {
                slot,
                key_package: kp,
            });
        }
        if !returned.is_empty() {
            let _ = self
                .storage
                .restore_received_sibling_key_packages(returned, now_secs);
        }
        (selected_raw, selected_kps)
    }

    /// List all devices registered in this account's trusted `0x800e` Device Group.
    pub fn list_linked_devices(&self) -> Result<Vec<MarmotLinkedDeviceInfo>, String> {
        let Some(dg_gid) = self
            .storage
            .trusted_device_group_id()
            .map_err(|e| format!("failed reading trusted device group: {e}"))?
        else {
            return Ok(Vec::new());
        };
        let Some(bytes) = self
            .engine()?
            .app_component(&dg_gid, DEVICE_ROSTER_COMPONENT_ID)
            .map_err(|e| format!("failed reading 0x800e device roster: {e}"))?
        else {
            return Ok(Vec::new());
        };
        let roster = decode_device_roster_v1(&bytes)
            .map_err(|e| format!("failed decoding 0x800e device roster: {e}"))?;
        let members = self.engine()?.members(&dg_gid).unwrap_or_default();
        let dg_hex = hex::encode(dg_gid.as_slice());

        let mut out: Vec<MarmotLinkedDeviceInfo> = roster
            .devices
            .iter()
            .map(|(slot, entry)| {
                let is_self = *slot == self.primary_kp_slot;
                let matched_leaf = entry.tag_signature_key.as_ref().and_then(|tag_sig| {
                    members
                        .iter()
                        .find(|m| &m.credential == tag_sig)
                        .map(|m| m.credential.clone())
                });
                let has_leaf = matched_leaf.is_some();
                let leaf_sig_hex = matched_leaf
                    .or_else(|| entry.tag_signature_key.clone())
                    .map(hex::encode);
                let status = match entry.status {
                    DeviceStatusV1::Active => "active",
                    DeviceStatusV1::Inactive => "inactive",
                    DeviceStatusV1::Leaving => "leaving",
                    DeviceStatusV1::Moved => "moved",
                }
                .to_string();
                MarmotLinkedDeviceInfo {
                    device_group_id_hex: dg_hex.clone(),
                    slot_id_hex: hex::encode(slot),
                    label: entry.label.clone(),
                    client: entry.client.clone(),
                    platform: entry.platform.clone(),
                    linked_at: entry.linked_at,
                    is_self,
                    add_to_all_chats: entry.settings.add_to_all_chats,
                    bring_history: entry.settings.bring_history,
                    keep_while_inactive: entry.settings.keep_while_inactive,
                    status,
                    has_leaf_in_device_group: has_leaf,
                    leaf_signature_key_hex: leaf_sig_hex,
                }
            })
            .collect();
        out.sort_by(|a, b| {
            (!a.is_self, a.linked_at, &a.slot_id_hex).cmp(&(!b.is_self, b.linked_at, &b.slot_id_hex))
        });
        Ok(out)
    }

    /// Stage `SendIntent::ReplaceDeviceEntry` to rename or update sync settings
    /// for a device in the trusted `0x800e` Device Group.
    #[allow(clippy::too_many_arguments)]
    pub fn update_linked_device_entry(
        &mut self,
        device_group_id_hex: &str,
        slot_id_hex: &str,
        label: String,
        add_to_all_chats: bool,
        bring_history: bool,
        keep_while_inactive: bool,
        now_secs: u64,
    ) -> Result<MarmotStagedCommitResult, String> {
        let now = self.refresh_now(now_secs);
        let gid = parse_group_id(device_group_id_hex)?;
        let slot: DeviceSlotId = parse_hex_32("slot_id_hex", slot_id_hex)?;
        let bytes = self
            .engine()?
            .app_component(&gid, DEVICE_ROSTER_COMPONENT_ID)
            .map_err(|e| format!("failed reading device roster: {e}"))?
            .ok_or_else(|| "device group is missing 0x800e DeviceRoster".to_string())?;
        let roster = decode_device_roster_v1(&bytes)
            .map_err(|e| format!("failed decoding device roster: {e}"))?;
        let current = roster
            .devices
            .get(&slot)
            .cloned()
            .ok_or_else(|| "device slot not found in device roster".to_string())?;
        let mut next = current.clone();
        let trimmed_label = label.trim().to_string();
        if !trimmed_label.is_empty() {
            next.label = trimmed_label;
        }
        next.settings = DeviceSettingsV1 {
            add_to_all_chats,
            bring_history,
            keep_while_inactive,
        };
        if slot == self.primary_kp_slot
            && next.history_key.is_none()
            && let Ok(dg_suite) = self.engine().and_then(|e| {
                e.group_ciphersuite(&gid).map_err(|err| err.to_string())
            })
            && let Ok(hk) = self.engine().and_then(|e| {
                e.history_public_key_for_ciphersuite(dg_suite)
                    .map_err(|err| err.to_string())
            })
        {
            next.history_key = Some(hk);
        }
        if next.label == current.label
            && next.settings == current.settings
            && next.history_key == current.history_key
        {
            return Err("No changes to device entry".to_string());
        }
        let mut fresh_rename_id = [0u8; 16];
        getrandom::getrandom(&mut fresh_rename_id)
            .map_err(|e| format!("entropy error generating rename_id: {e}"))?;
        next.rename_id = Some(fresh_rename_id);
        let send_res = self
            .engine_mut()?
            .send(SendIntent::ReplaceDeviceEntry {
                group_id: gid.clone(),
                slot,
                expected: Box::new(current),
                entry: Box::new(next),
            })
            .map_err(|e| format!("ReplaceDeviceEntry failed: {e}"))?;
        self.send_result_to_staged_commit(&gid, send_res, now)
    }

    /// Stage a `0x800e` Device Roster commit announcing `kp_ref_hex` in this
    /// device's own roster entry (`announced_key_package`) BEFORE publishing a
    /// replacement primary `kind 30443` KeyPackage (`slot_announcement.rs`).
    /// Returns `Ok(None)` when no trusted device group exists or `kp_ref_hex`
    /// is already committed in the roster.
    pub fn stage_announce_key_package(
        &mut self,
        kp_ref_hex: &str,
        now_secs: u64,
    ) -> Result<Option<MarmotStagedCommitResult>, String> {
        let now = self.refresh_now(now_secs);
        let Some(dg_gid) = self
            .storage
            .trusted_device_group_id()
            .map_err(|e| format!("failed reading trusted device group: {e}"))?
        else {
            return Ok(None);
        };
        let kp_ref_bytes = hex::decode(kp_ref_hex.trim())
            .map_err(|e| format!("invalid kp_ref_hex `{kp_ref_hex}`: {e}"))?;
        if kp_ref_bytes.is_empty() {
            return Err("kp_ref_hex must not be empty".to_string());
        }
        let Some(bytes) = self
            .engine()?
            .app_component(&dg_gid, DEVICE_ROSTER_COMPONENT_ID)
            .map_err(|e| format!("failed reading 0x800e device roster: {e}"))?
        else {
            return Ok(None);
        };
        let roster = decode_device_roster_v1(&bytes)
            .map_err(|e| format!("failed decoding 0x800e device roster: {e}"))?;
        let Some(current) = roster.devices.get(&self.primary_kp_slot).cloned() else {
            return Ok(None);
        };
        if current.announced_key_package.as_deref() == Some(kp_ref_bytes.as_slice()) {
            return Ok(None);
        }
        let mut next = current.clone();
        next.announced_key_package = Some(kp_ref_bytes);
        let slot = self.primary_kp_slot;
        let send_res = self
            .engine_mut()?
            .send(SendIntent::ReplaceDeviceEntry {
                group_id: dg_gid.clone(),
                slot,
                expected: Box::new(current),
                entry: Box::new(next),
            })
            .map_err(|e| format!("ReplaceDeviceEntry(announced_key_package) failed: {e}"))?;
        self.send_result_to_staged_commit(&dg_gid, send_res, now)
            .map(Some)
    }

    /// Stage `SendIntent::UnlinkDevice` to remove a linked sibling device from
    /// the trusted `0x800e` Device Group and its roster.
    pub fn unlink_device(
        &mut self,
        device_group_id_hex: &str,
        slot_id_hex: &str,
        now_secs: u64,
    ) -> Result<MarmotStagedCommitResult, String> {
        let now = self.refresh_now(now_secs);
        let gid = parse_group_id(device_group_id_hex)?;
        let slot: DeviceSlotId = parse_hex_32("slot_id_hex", slot_id_hex)?;
        if slot == self.primary_kp_slot {
            return Err("Cannot unlink the current active device; sign out or leave instead".to_string());
        }
        let bytes = self
            .engine()?
            .app_component(&gid, DEVICE_ROSTER_COMPONENT_ID)
            .map_err(|e| format!("failed reading device roster: {e}"))?
            .ok_or_else(|| "device group is missing 0x800e DeviceRoster".to_string())?;
        let roster = decode_device_roster_v1(&bytes)
            .map_err(|e| format!("failed decoding device roster: {e}"))?;
        let entry = roster
            .devices
            .get(&slot)
            .cloned()
            .ok_or_else(|| "device slot not found in device roster".to_string())?;
        let leaf_signature_key = entry
            .tag_signature_key
            .clone()
            .unwrap_or_default();

        // Record slot as `removed` with its bound `tag_signature_key` when
        // possible; if the sibling's leaf is still its initial Add KeyPackage
        // leaf (pending link), fall back to `RemoveDevice` alone per MDK rules.
        let send_res = if let Some(tag_sig) = entry.tag_signature_key.clone() {
            let ops_with_reject = vec![
                DeviceRosterOperationV1::RemoveDevice(slot),
                DeviceRosterOperationV1::SetRejectedSlot(
                    slot,
                    RejectedSlotV1 {
                        reason: RejectedSlotReasonV1::Removed,
                        rejected_at: now,
                        tag_signature_key: Some(tag_sig),
                    },
                ),
            ];
            let update_with_reject = DeviceRosterUpdateV1::new(ops_with_reject)
                .and_then(|u| encode_device_roster_update_v1(&u).map_err(|e| e.to_string()))
                .map_err(|e| format!("failed encoding unlink roster update: {e}"))?;
            match self.engine_mut()?.send(SendIntent::UnlinkDevice {
                group_id: gid.clone(),
                leaf_signature_key: leaf_signature_key.clone(),
                roster_update: update_with_reject,
            }) {
                Ok(res) => res,
                Err(err)
                    if err
                        .to_string()
                        .contains("still its link's KeyPackage leaf") =>
                {
                    let ops_remove_only = vec![DeviceRosterOperationV1::RemoveDevice(slot)];
                    let update_remove_only = DeviceRosterUpdateV1::new(ops_remove_only)
                        .and_then(|u| encode_device_roster_update_v1(&u).map_err(|e| e.to_string()))
                        .map_err(|e| format!("failed encoding fallback unlink update: {e}"))?;
                    self.engine_mut()?
                        .send(SendIntent::UnlinkDevice {
                            group_id: gid.clone(),
                            leaf_signature_key,
                            roster_update: update_remove_only,
                        })
                        .map_err(|e| format!("UnlinkDevice failed: {e}"))?
                }
                Err(err) => return Err(format!("UnlinkDevice failed: {err}")),
            }
        } else {
            let ops_remove_only = vec![DeviceRosterOperationV1::RemoveDevice(slot)];
            let update_remove_only = DeviceRosterUpdateV1::new(ops_remove_only)
                .and_then(|u| encode_device_roster_update_v1(&u).map_err(|e| e.to_string()))
                .map_err(|e| format!("failed encoding unlink roster update: {e}"))?;
            self.engine_mut()?
                .send(SendIntent::UnlinkDevice {
                    group_id: gid.clone(),
                    leaf_signature_key,
                    roster_update: update_remove_only,
                })
                .map_err(|e| format!("UnlinkDevice failed: {e}"))?
        };
        self.send_result_to_staged_commit(&gid, send_res, now)
    }

    /// Stage `SendIntent::RemoveOwnAccountDevices` on an existing chat group so
    /// an unlinked sibling leaf is also removed from active chats without admin.
    pub fn remove_own_account_devices(
        &mut self,
        chat_group_id_hex: &str,
        leaf_signature_keys_hex: Vec<String>,
        now_secs: u64,
    ) -> Result<MarmotStagedCommitResult, String> {
        let now = self.refresh_now(now_secs);
        let gid = parse_group_id(chat_group_id_hex)?;
        let mut keys = Vec::with_capacity(leaf_signature_keys_hex.len());
        for hex_key in leaf_signature_keys_hex {
            let bytes = hex::decode(hex_key.trim())
                .map_err(|e| format!("invalid leaf_signature_key hex: {e}"))?;
            if !bytes.is_empty() {
                keys.push(bytes);
            }
        }
        if keys.is_empty() {
            return Err("no leaf signature keys specified".to_string());
        }
        let send_res = self
            .engine_mut()?
            .send(SendIntent::RemoveOwnAccountDevices {
                group_id: gid.clone(),
                leaf_signature_keys: keys,
            })
            .map_err(|e| format!("RemoveOwnAccountDevices failed: {e}"))?;
        self.send_result_to_staged_commit(&gid, send_res, now)
    }

}
