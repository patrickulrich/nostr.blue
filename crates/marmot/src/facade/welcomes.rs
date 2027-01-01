use super::*;

impl MdkAccountSession {
    // -----------------------------------------------------------------------
    // Outbound Welcome conversion (PQ kind 442 pre-wrapped vs classical 444)
    // -----------------------------------------------------------------------

    pub(super) fn convert_outbound_welcomes(
        &mut self,
        welcomes: Vec<OutboundWelcome>,
        now_secs: u64,
    ) -> Result<Vec<MarmotOutboundWelcome>, String> {
        let mut out = Vec::with_capacity(welcomes.len());
        let mut sealed_to_bind: Vec<SealedWelcome> = Vec::new();
        let mut release_bounds: BTreeMap<[u8; 32], (u64, u64)> = BTreeMap::new();
        let retention_secs = self
            .engine()
            .map(|e| e.ratchet_tree_custody().policy().retention_secs)
            .unwrap_or(7 * 24 * 60 * 60);
        let clock: Arc<dyn WallClock> = Arc::new(PinnableWallClock::pinned(now_secs));
        let sealer = NostrInboxSealer::new(
            Arc::new(PreDecryptedMarmotSigner::pubkey_only(self.pubkey)),
            clock,
        );

        for welcome in welcomes {
            let recipient_pubkey_hex = hex::encode(welcome.recipient.as_slice());
            let local_id_hex = hex::encode(welcome.local_id.as_slice());
            let metadata = welcome
                .metadata
                .as_ref()
                .ok_or_else(|| "MDK OutboundWelcome missing WelcomeMetadata".to_string())?;

            if metadata.pq_wrap.is_some() {
                let (mut transport_msg, rewrap_material) =
                    futures::executor::block_on(sealer.seal_welcome_for_pow(&welcome, 0))
                        .map_err(|e| format!("failed sealing PQ kind-442 Welcome: {e}"))?;
                transport_msg.envelope = TransportEnvelope::Welcome {
                    recipient: welcome.recipient.clone(),
                };
                let gift_wrap_event = transport_message_to_nostr_event(&transport_msg)?;
                if let Ok(record) = self.storage.get_message(&welcome.local_id)
                    && let Ok(StoredMessagePayload::UnsealedWelcome {
                        ratchet_tree_pending,
                        ..
                    }) = StoredMessagePayload::decode(&record.payload)
                {
                    if let Some(pending) = ratchet_tree_pending {
                        let available_until = metadata
                            .ratchet_tree_reference
                            .as_ref()
                            .map(|r| r.available_until)
                            .unwrap_or_else(|| now_secs.saturating_add(retention_secs));
                        release_bounds
                            .entry(pending.blob_sha256)
                            .and_modify(|(min_rel, max_until)| {
                                *min_rel = (*min_rel).min(now_secs);
                                *max_until = (*max_until).max(available_until);
                            })
                            .or_insert((now_secs, available_until));
                    }
                    sealed_to_bind.push(SealedWelcome {
                        local_id: welcome.local_id.clone(),
                        message: transport_msg,
                        rewrap_material: rewrap_material.clone(),
                    });
                }
                out.push(MarmotOutboundWelcome::PreWrapped {
                    recipient_pubkey_hex,
                    gift_wrap_event,
                    local_id_hex,
                    rewrap_material_b64: rewrap_material.map(|b| BASE64_STANDARD.encode(&b)),
                });
            } else {
                let rumor_444 = self.build_classical_welcome_rumor(&welcome, now_secs)?;
                out.push(MarmotOutboundWelcome::ClassicalRumor {
                    recipient_pubkey_hex,
                    rumor_444,
                    local_id_hex,
                });
            }
        }

        if !sealed_to_bind.is_empty() {
            let releases: Vec<([u8; 32], u64, u64)> = release_bounds
                .into_iter()
                .map(|(sha, (released_at, available_until))| (sha, released_at, available_until))
                .collect();
            self.engine_mut()?
                .bind_sealed_ratchet_tree_welcomes(&sealed_to_bind, &releases, None)
                .map_err(|e| format!("bind_sealed_ratchet_tree_welcomes failed: {e}"))?;
        }

        Ok(out)
    }

    /// Bind a main-thread-sealed classical (`kind 444`) NIP-59 gift-wrap
    /// Welcome onto its MDK `UnsealedWelcome` row, atomically releasing any
    /// attached `0xF2E1` external ratchet-tree blob to `Released`.
    pub fn bind_sealed_welcome(
        &mut self,
        local_id_hex: &str,
        recipient_pubkey_hex: &str,
        gift_wrap_event: &Event,
        rewrap_material_b64: Option<&str>,
        now_secs: u64,
    ) -> Result<Vec<StoragePartitionOp>, String> {
        self.last_known_now_secs = now_secs.max(self.last_known_now_secs);
        let local_id_bytes = hex::decode(local_id_hex.trim())
            .map_err(|e| format!("invalid local_id_hex `{local_id_hex}`: {e}"))?;
        let local_id = MessageId::new(local_id_bytes);
        let recipient = parse_member_id(recipient_pubkey_hex)?;

        let record = match self.storage.get_message(&local_id) {
            Ok(rec) => rec,
            Err(StorageError::NotFound) => {
                // Idempotent when already bound under the sealed transport ID.
                return Ok(Vec::new());
            }
            Err(e) => return Err(format!("failed reading unsealed Welcome row: {e}")),
        };
        let Ok(StoredMessagePayload::UnsealedWelcome {
            ratchet_tree_pending,
            ..
        }) = StoredMessagePayload::decode(&record.payload)
        else {
            return Ok(Vec::new());
        };

        let mut transport_msg = nostr_event_to_transport_message(gift_wrap_event)?;
        transport_msg.envelope = TransportEnvelope::Welcome { recipient };
        let rewrap_material = match rewrap_material_b64 {
            Some(b64) if !b64.is_empty() => Some(
                BASE64_STANDARD
                    .decode(b64.as_bytes())
                    .map_err(|e| format!("invalid rewrap_material_b64: {e}"))?,
            ),
            _ => None,
        };

        let mut releases = Vec::new();
        if let Some(pending) = ratchet_tree_pending {
            let retention_secs = self
                .engine()?
                .ratchet_tree_custody()
                .policy()
                .retention_secs;
            let available_until = self
                .storage
                .get_outbound_ratchet_tree_blob(&pending.blob_sha256)
                .ok()
                .flatten()
                .and_then(|b| b.available_until)
                .unwrap_or_else(|| now_secs.saturating_add(retention_secs));
            releases.push((pending.blob_sha256, now_secs, available_until));
        }

        let sealed = SealedWelcome {
            local_id,
            message: transport_msg,
            rewrap_material,
        };
        self.engine_mut()?
            .bind_sealed_ratchet_tree_welcomes(&[sealed], &releases, None)
            .map_err(|e| format!("bind_sealed_ratchet_tree_welcomes failed: {e}"))?;
        self.storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))
    }

    /// Mark a bound outbound Welcome as delivered in MDK (`MessageState::Processed`).
    pub fn mark_outbound_welcome_delivered(
        &mut self,
        welcome_id_hex: &str,
    ) -> Result<Vec<StoragePartitionOp>, String> {
        let id_bytes = hex::decode(welcome_id_hex.trim())
            .map_err(|e| format!("invalid welcome_id_hex `{welcome_id_hex}`: {e}"))?;
        let wid = MessageId::new(id_bytes);
        if let Err(err) = self.engine()?.mark_sent_welcome_delivered(&wid) {
            // Idempotent if already marked delivered, superseded, or untracked.
            let settled_or_missing = matches!(
                err,
                EngineError::Storage(StorageError::NotFound) | EngineError::Backend(_)
            );
            if !settled_or_missing {
                return Err(format!("mark_sent_welcome_delivered failed: {err}"));
            }
        }
        self.storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))
    }

    /// List retained sealed outbound Welcomes owed by MDK for cold-restart
    /// delivery recovery, first sealing/binding any stranded PQ unsealed rows
    /// AND returning any stranded classical (`kind 444`) unsealed owed rows so
    /// the host seals and binds them via `BlueSigner`.
    #[allow(clippy::type_complexity)]
    pub fn list_outstanding_sent_welcomes(
        &mut self,
        now_secs: u64,
    ) -> Result<
        (
            Vec<MarmotOutstandingSentWelcome>,
            Vec<(String, MarmotOutboundWelcome)>,
            Vec<StoragePartitionOp>,
        ),
        String,
    > {
        self.last_known_now_secs = now_secs.max(self.last_known_now_secs);
        let mut unsealed_classical: Vec<(String, MarmotOutboundWelcome)> = Vec::new();
        // Best-effort seal & bind of any stranded PQ unsealed owed Welcomes,
        // and collect any stranded classical (`kind 444`) unsealed owed Welcomes
        // for main-thread NIP-59 sealing + `BindSealedWelcome`.
        if let Ok((unsealed, _)) = self
            .engine()
            .and_then(|e| e.unsealed_owed_welcomes_with_refs().map_err(|err| err.to_string()))
        {
            let mut pq_unsealed: Vec<OutboundWelcome> = Vec::new();
            for (mut welcome, pending_rt) in unsealed {
                if let Some(pending) = pending_rt {
                    let Some(blob) = self
                        .storage
                        .get_outbound_ratchet_tree_blob(&pending.blob_sha256)
                        .ok()
                        .flatten()
                    else {
                        continue;
                    };
                    if blob.locators.is_empty()
                        || blob.state == OutboundRatchetTreeBlobState::Condemned
                    {
                        continue;
                    }
                    let retention_secs = self
                        .engine()
                        .ok()
                        .map(|e| e.ratchet_tree_custody().policy().retention_secs)
                        .unwrap_or(7 * 24 * 60 * 60);
                    let until = blob
                        .available_until
                        .unwrap_or_else(|| now_secs.saturating_add(retention_secs));
                    let Ok(rt_ref) = blob.to_reference(until) else {
                        continue;
                    };
                    if let Some(meta) = welcome.metadata.as_mut() {
                        meta.ratchet_tree_reference = Some(rt_ref);
                    }
                }
                let is_pq = welcome
                    .metadata
                    .as_ref()
                    .is_some_and(|m| m.pq_wrap.is_some());
                if is_pq {
                    pq_unsealed.push(welcome);
                } else if let Ok(rec) = self.storage.get_message(&welcome.local_id)
                    && let Ok(rumor_444) = self.build_classical_welcome_rumor(&welcome, now_secs)
                {
                    let gid_hex = hex::encode(rec.group_id.as_slice());
                    unsealed_classical.push((
                        gid_hex,
                        MarmotOutboundWelcome::ClassicalRumor {
                            recipient_pubkey_hex: hex::encode(welcome.recipient.as_slice()),
                            rumor_444,
                            local_id_hex: hex::encode(welcome.local_id.as_slice()),
                        },
                    ));
                }
            }
            if !pq_unsealed.is_empty() {
                let _ = self.convert_outbound_welcomes(pq_unsealed, now_secs);
            }
        }

        let outstanding = self
            .engine()?
            .outstanding_sent_welcomes()
            .map_err(|e| format!("outstanding_sent_welcomes failed: {e}"))?;
        let mut out = Vec::with_capacity(outstanding.len());
        for (gid, msg) in outstanding {
            let TransportEnvelope::Welcome { recipient } = &msg.envelope else {
                continue;
            };
            let Ok(gift_wrap_event) = transport_message_to_nostr_event(&msg) else {
                continue;
            };
            let rewrap_material_b64 = self
                .engine()
                .ok()
                .and_then(|e| e.outbound_welcome_rewrap_material(&msg.id).ok().flatten())
                .map(|bytes| BASE64_STANDARD.encode(&bytes));
            out.push(MarmotOutstandingSentWelcome {
                mls_group_id_hex: hex::encode(gid.as_slice()),
                welcome_id_hex: hex::encode(msg.id.as_slice()),
                recipient_pubkey_hex: hex::encode(recipient.as_slice()),
                gift_wrap_event,
                rewrap_material_b64,
            });
        }
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
        Ok((out, unsealed_classical, partition_ops))
    }

    /// Re-wrap an outbound PQ (`kind 442`) or classical (`kind 13` seal) Welcome
    /// with NIP-13 proof-of-work off the UI thread using MDK's
    /// `NostrInboxSealer::rewrap_welcome_with_pow` (capped at MDK's
    /// `MAX_GIFT_WRAP_POW_DIFFICULTY = 22`).
    pub fn rewrap_welcome_with_pow(
        &self,
        recipient_pubkey_hex: &str,
        base_gift_wrap_json: &str,
        rewrap_material_b64: &str,
        pow_difficulty: u8,
        now_secs: u64,
    ) -> Result<Event, String> {
        let capped_pow = pow_difficulty.min(transport_nostr_peeler::MAX_GIFT_WRAP_POW_DIFFICULTY);
        if capped_pow == 0 {
            return Event::from_json(base_gift_wrap_json)
                .map_err(|e| format!("invalid base_gift_wrap_json: {e}"));
        }
        let recipient = parse_member_id(recipient_pubkey_hex)?;
        let material = BASE64_STANDARD
            .decode(rewrap_material_b64.as_bytes())
            .map_err(|e| format!("invalid rewrap_material_b64: {e}"))?;
        let base_ev = Event::from_json(base_gift_wrap_json)
            .map_err(|e| format!("invalid base_gift_wrap_json: {e}"))?;
        let mut transport_msg = nostr_event_to_transport_message(&base_ev)?;
        transport_msg.envelope = TransportEnvelope::Welcome { recipient };

        let clock: Arc<dyn WallClock> = Arc::new(PinnableWallClock::pinned(now_secs));
        let sealer = NostrInboxSealer::new(
            Arc::new(PreDecryptedMarmotSigner::pubkey_only(self.pubkey)),
            clock,
        );
        let rewrapped = futures::executor::block_on(sealer.rewrap_welcome_with_pow(
            &transport_msg,
            Some(&material),
            capped_pow,
        ))
        .map_err(|e| format!("MDK rewrap_welcome_with_pow({capped_pow}) failed: {e}"))?
        .ok_or_else(|| "MDK rewrap_welcome_with_pow returned None".to_string())?;
        transport_message_to_nostr_event(&rewrapped)
    }

    pub(super) fn build_classical_welcome_rumor(
        &self,
        welcome: &OutboundWelcome,
        now_secs: u64,
    ) -> Result<UnsignedEvent, String> {
        let metadata = welcome
            .metadata
            .as_ref()
            .ok_or_else(|| "classical Welcome missing metadata".to_string())?;
        let key_package_tag = match (
            metadata.key_package_event_id.as_slice().is_empty(),
            metadata.key_package_ref.as_deref(),
        ) {
            (true, Some(kp_ref)) => Tag::custom("i", [hex::encode(kp_ref)]),
            (false, None) => Tag::custom("e", [hex::encode(metadata.key_package_event_id.as_slice())]),
            (false, Some(_)) => {
                return Err("Welcome metadata cannot carry both e and i".to_string());
            }
            (true, None) => {
                return Err("Welcome metadata must carry either e or i".to_string());
            }
        };
        let mut tags = vec![
            key_package_tag,
            Tag::custom(
                "relays",
                metadata.relays.iter().map(|r| r.as_str().to_string()),
            ),
        ];
        if let Some(reference) = &metadata.ratchet_tree_reference {
            let fields = reference
                .to_tag_fields()
                .map_err(|e| format!("invalid ratchet_tree reference: {e}"))?;
            tags.push(Tag::custom("ratchet_tree", fields));
        }
        let mut rumor = EventBuilder::new(
            Kind::Custom(KIND_WELCOME_RUMOR),
            BASE64_STANDARD.encode(&welcome.payload.ciphertext),
        )
        .tags(tags)
        .custom_created_at(NostrTimestamp::from(now_secs))
        .finalize_unsigned(self.pubkey);
        rumor.ensure_id();
        Ok(rumor)
    }

    /// Explicitly accept a pending unsolicited MLS group invitation
    /// (`pending_confirmation == true`), matching MDK `marmot-app`'s
    /// `accept_group_invite`: preserves archive standing, records the local
    /// invitation generation decision, and exposes the group in Known chats.
    pub fn accept_pending_group_invitation(
        &mut self,
        mls_group_id_hex: &str,
        now_secs: u64,
    ) -> Result<MarmotGroupMutationResult, String> {
        let now = self.refresh_now(now_secs);
        let requested_gid = parse_group_id(mls_group_id_hex)?;
        let gid = self.resolve_reinit_head(&requested_gid);
        let group = self
            .storage
            .get_group(&gid)
            .map_err(|_| format!("MLS group `{mls_group_id_hex}` not found"))?;
        if group.removed || group.disbanded.is_some() {
            return Err("Cannot accept invitation for a removed or disbanded group".to_string());
        }
        let conf = self.storage.get_group_confirmation(&gid);
        if !conf.pending_confirmation {
            return Err("Group invitation is not pending confirmation".to_string());
        }
        // Mirror MDK `marmot-app::refuse_invite_with_pq_key_conflicts`: never
        // accept a pending invitation while any peer leaf conflicts with pinned
        // `0x8011` ML-DSA-44 keys until the user explicitly confirms the key.
        let leaves = self.peer_pq_leaves(&gid)?;
        let conflicts = self
            .storage
            .pq_key_conflicts_for_leaves(&leaves)
            .map_err(|e| format!("failed checking peer PQ key pins: {e}"))?;
        if !conflicts.is_empty() {
            let gid_hex = hex::encode(gid.as_slice());
            let _ = self
                .storage
                .record_group_pq_keys(&gid_hex, &leaves, true, now);
            return Err(
                "Peer post-quantum identity key changed or missing (0x8011) — review and confirm the peer's key before accepting this invitation"
                    .to_string(),
            );
        }
        self.storage
            .with_transaction(|tx| {
                tx.apply_group_confirmation(
                    &gid,
                    crate::mdk_storage::partitions::GroupConfirmationProjection::Accepted,
                )?;
                if let Some(adm) = tx.invitation_admission(&gid)? {
                    tx.set_invitation_generation_decision(adm.generation, true)?;
                }
                Ok::<(), StorageError>(())
            })
            .map_err(|e| format!("failed clearing pending_confirmation: {e}"))?;
        let effects = self.drain_effects(now)?;
        let summary = self.extract_group_summary(&gid)?;
        let groups = self.list_groups();
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
        Ok(MarmotGroupMutationResult {
            summary,
            identity_pubkey_hex: self.pubkey_hex.clone(),
            groups,
            welcomes: Vec::new(),
            partition_ops,
            effects,
        })
    }

    /// Decline a pending unsolicited MLS group invitation
    /// (`pending_confirmation == true`), matching MDK `marmot-app`'s
    /// `decline_group_invite`: verifies the resolved head group is STILL
    /// pending (never leaving an already-accepted chat), stages MLS `Leave` /
    /// `StepDownAndLeave`, clears `pending_confirmation` while preserving
    /// `via_welcome_message_id_hex` for the replay guard, and records the
    /// declined generation decision.
    pub fn decline_pending_group_invitation(
        &mut self,
        mls_group_id_hex: &str,
        now_secs: u64,
    ) -> Result<MarmotStagedCommitResult, String> {
        let now = self.refresh_now(now_secs);
        let requested_gid = parse_group_id(mls_group_id_hex)?;
        let gid = self.resolve_reinit_head(&requested_gid);
        let conf = self.storage.get_group_confirmation(&gid);
        if !conf.pending_confirmation {
            return Err(
                "Refusing to decline: group invitation is not pending confirmation".to_string(),
            );
        }
        let resolved_hex = hex::encode(gid.as_slice());
        let summary_before = self.extract_group_summary(&gid)?;
        let is_admin = summary_before
            .admin_pubkeys
            .iter()
            .any(|a| a.eq_ignore_ascii_case(&self.pubkey_hex));
        let step_down_if_admin = is_admin && summary_before.admin_pubkeys.len() > 1;

        self.storage
            .with_transaction(|tx| {
                tx.apply_group_confirmation(
                    &gid,
                    crate::mdk_storage::partitions::GroupConfirmationProjection::Accepted,
                )?;
                if let Some(adm) = tx.invitation_admission(&gid)? {
                    tx.set_invitation_generation_decision(adm.generation, false)?;
                }
                Ok::<(), StorageError>(())
            })
            .map_err(|e| format!("failed clearing pending_confirmation on decline: {e}"))?;

        match self.leave_group(&resolved_hex, step_down_if_admin, now) {
            Ok(staged) => Ok(staged),
            Err(_leave_err) => {
                // Even if the group cannot stage an MLS Leave (e.g. already
                // removed or sole-admin constraint), forget locally so the
                // declined unsolicited invite cannot resurface.
                let _ = self.engine_mut().and_then(|e| {
                    e.forget_group_local(&gid).map_err(|err| err.to_string())
                });
                let effects = self.drain_effects(now)?;
                let partition_ops = self
                    .storage
                    .take_dirty_partition_ops()
                    .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
                Ok(MarmotStagedCommitResult {
                    commit_event: None,
                    pending_ref: None,
                    queued_intent_id_hex: None,
                    no_change: false,
                    target_epoch: summary_before.epoch,
                    group_relays: summary_before.relays,
                    welcomes: Vec::new(),
                    partition_ops,
                    effects,
                })
            }
        }
    }

    pub fn mark_welcome_handled(
        &mut self,
        welcome_id_hex: &str,
    ) -> Result<MarmotMutationResult, String> {
        let normalized = welcome_id_hex.trim().to_ascii_lowercase();
        let pending_rt = self
            .pending_ratchet_tree_welcomes
            .remove(&normalized)
            .or_else(|| {
                let stored = self
                    .storage
                    .get_pending_ratchet_tree_welcome(&normalized)
                    .ok()
                    .flatten()?;
                let gift_wrap = Event::from_json(&stored.gift_wrap_json).ok()?;
                let seal_content = Event::from_json(&stored.seal_json).ok().map(|ev| ev.content);
                let msg = nostr_event_to_transport_message(&gift_wrap).ok()?;
                let pre_signer = Arc::new(PreDecryptedMarmotSigner::for_gift_wrap(
                    self.pubkey,
                    gift_wrap.content.clone(),
                    stored.seal_json.clone(),
                    seal_content,
                    stored.rumor_json.clone(),
                ));
                let clock: Arc<dyn WallClock> =
                    Arc::new(PinnableWallClock::pinned(self.effective_now_secs()));
                let sealer = NostrInboxSealer::new(pre_signer, clock)
                    .with_welcome_wrap_key_source(Arc::new(self.storage.clone()))
                    .with_welcome_receive_policy(WelcomeReceivePolicy::Transitional);
                let opened = futures::executor::block_on(sealer.open_account_gift_wrap(&msg)).ok()?;
                let AccountGiftWrap::Welcome(peeled, _) = opened else {
                    return None;
                };
                Some(PendingRatchetTreeWelcome {
                    msg,
                    peeled: *peeled,
                    tree_key: RatchetTreeBlobKey::from_bytes(stored.tree_key),
                    reference: stored.reference.clone(),
                    info: stored.info.clone(),
                })
            });
        if let Some(pending) = pending_rt
            && let Ok(engine) = self.engine_mut()
        {
            let _ = engine.settle_rejected_welcome_delivery(
                &pending.msg,
                Some(&pending.peeled),
                EngineError::WelcomeAuthorBlocked,
            );
        }
        let _ = self.storage.remove_pending_ratchet_tree_welcome(&normalized);
        if let Ok(bytes) = hex::decode(&normalized)
            && !bytes.is_empty()
            && let Ok(engine) = self.engine_mut()
        {
            let _ = engine.decline_group_rejoin(&MessageId::new(bytes));
        }
        let _ = self.storage.mark_welcome_handled(normalized);
        let effects = self.drain_effects(self.last_known_now_secs)?;
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
        Ok(MarmotMutationResult {
            identity_pubkey_hex: self.pubkey_hex.clone(),
            groups: None,
            pending_welcomes: Some(self.list_pending_welcomes()),
            partition_ops,
            effects,
        })
    }

    // -----------------------------------------------------------------------
    // Inbound NIP-59 account inbox (kind 442 / 444 / 461 / 1159)
    // -----------------------------------------------------------------------

    pub fn ingest_inbox_gift_wrap(
        &mut self,
        gift_wrap_json: &str,
        seal_json: &str,
        rumor_json: &str,
        now_secs: u64,
    ) -> Result<MarmotInboxIngestResult, String> {
        self.last_known_now_secs = now_secs;
        let gift_wrap = Event::from_json(gift_wrap_json)
            .map_err(|e| format!("invalid gift_wrap_json: {e}"))?;
        let seal_content = Event::from_json(seal_json).ok().map(|ev| ev.content);

        let transport_msg = nostr_event_to_transport_message(&gift_wrap)?;
        let welcome_id_hex = hex::encode(transport_msg.id.as_slice());

        let pre_signer = Arc::new(PreDecryptedMarmotSigner::for_gift_wrap(
            self.pubkey,
            gift_wrap.content.clone(),
            seal_json.to_string(),
            seal_content,
            rumor_json.to_string(),
        ));
        let clock: Arc<dyn WallClock> = Arc::new(PinnableWallClock::pinned(now_secs));
        let sealer = NostrInboxSealer::new(pre_signer, clock)
            .with_welcome_wrap_key_source(Arc::new(self.storage.clone()))
            .with_welcome_receive_policy(WelcomeReceivePolicy::Transitional);

        let opened = futures::executor::block_on(sealer.open_account_gift_wrap(&transport_msg))
            .map_err(|e| format!("MDK open_account_gift_wrap failed: {e}"))?;

        match opened {
            AccountGiftWrap::Other(unwrapped) => {
                let kind_u16 = unwrapped.rumor.kind.as_u16();
                Ok(MarmotInboxIngestResult {
                    outcome: format!("ignored_non_marmot_kind_{kind_u16}"),
                    welcome: None,
                    auto_joined_group: None,
                    groups: None,
                    pending_welcomes: self.list_pending_welcomes(),
                    partition_ops: Vec::new(),
                    effects: MarmotDrainedEffects::default(),
                })
            }
            AccountGiftWrap::GroupRecovery(peeled) => {
                let outcome = self
                    .engine_mut()?
                    .ingest_unsealed(transport_msg, Ok(*peeled))
                    .map_err(|e| format!("MDK group recovery ingest failed: {e}"))?;
                let effects = self.drain_effects(now_secs)?;
                let groups = Some(self.list_groups());
                let partition_ops = self
                    .storage
                    .take_dirty_partition_ops()
                    .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
                Ok(MarmotInboxIngestResult {
                    outcome: format!("recovery_{outcome:?}"),
                    welcome: None,
                    auto_joined_group: None,
                    groups,
                    pending_welcomes: self.list_pending_welcomes(),
                    partition_ops,
                    effects,
                })
            }
            AccountGiftWrap::Welcome(peeled, _prov) => {
                // Check whether the Welcome requires fetching an external ratchet tree blob (0xF2E1).
                let rt_ref_opt = match &peeled.content {
                    PeeledContent::Welcome {
                        ratchet_tree_reference,
                        ..
                    } => ratchet_tree_reference.clone(),
                    _ => None,
                };
                if let Some(rt_ref) = rt_ref_opt {
                    if rt_ref.validate().is_err() {
                        if let Ok(engine) = self.engine_mut() {
                            let _ = engine.settle_rejected_welcome_delivery(
                                &transport_msg,
                                Some(&peeled),
                                EngineError::InvalidWelcome,
                            );
                        }
                        let effects = self.drain_effects(now_secs)?;
                        let partition_ops =
                            self.storage.take_dirty_partition_ops().unwrap_or_default();
                        return Ok(MarmotInboxIngestResult {
                            outcome: "rejected_invalid_welcome".to_string(),
                            welcome: None,
                            auto_joined_group: None,
                            groups: None,
                            pending_welcomes: self.list_pending_welcomes(),
                            partition_ops,
                            effects,
                        });
                    }
                    let inspection = match self
                        .engine()?
                        .inspect_welcome_for_ratchet_tree_fetch(&transport_msg, &peeled)
                    {
                        Ok(insp) => insp,
                        Err(EngineError::ReInitDeferred) => {
                            if is_ratchet_tree_deadline_expired(rt_ref.available_until, now_secs) {
                                return Ok(MarmotInboxIngestResult {
                                    outcome: "expired_ratchet_tree_welcome".to_string(),
                                    welcome: None,
                                    auto_joined_group: None,
                                    groups: None,
                                    pending_welcomes: self.list_pending_welcomes(),
                                    partition_ops: Vec::new(),
                                    effects: MarmotDrainedEffects::default(),
                                });
                            }
                            return Ok(MarmotInboxIngestResult {
                                outcome: "reinit_deferred".to_string(),
                                welcome: None,
                                auto_joined_group: None,
                                groups: None,
                                pending_welcomes: self.list_pending_welcomes(),
                                partition_ops: Vec::new(),
                                effects: MarmotDrainedEffects::default(),
                            });
                        }
                        Err(e) => {
                            return Err(format!(
                                "inspect_welcome_for_ratchet_tree_fetch failed: {e}"
                            ));
                        }
                    };
                    match inspection {
                        RatchetTreeFetchInspection::Ready {
                            group_id,
                            tree_key,
                            unverified_group_name,
                            unverified_group_description,
                            ..
                        } => {
                            if is_ratchet_tree_deadline_expired(rt_ref.available_until, now_secs) {
                                return Ok(MarmotInboxIngestResult {
                                    outcome: "expired_ratchet_tree_welcome".to_string(),
                                    welcome: None,
                                    auto_joined_group: None,
                                    groups: None,
                                    pending_welcomes: self.list_pending_welcomes(),
                                    partition_ops: Vec::new(),
                                    effects: MarmotDrainedEffects::default(),
                                });
                            }
                            let is_pq = matches!(
                                &peeled.content,
                                PeeledContent::Welcome {
                                    pq_welcome: Some(_),
                                    ..
                                }
                            );
                            let urls: Vec<String> = rt_ref
                                .locators
                                .iter()
                                .map(|loc| loc.value.clone())
                                .collect();
                            let relays = extract_relays_from_rumor_json(rumor_json);
                            let info = MarmotPendingWelcomeInfo {
                                welcome_id_hex: welcome_id_hex.clone(),
                                mls_group_id_hex: hex::encode(group_id.as_slice()),
                                group_name: unverified_group_name
                                    .unwrap_or_else(|| "Encrypted Group".to_string()),
                                group_description: unverified_group_description
                                    .unwrap_or_default(),
                                welcomer_pubkey_hex: peeled
                                    .sender
                                    .as_ref()
                                    .map(|m| hex::encode(m.as_slice())),
                                relays,
                                ciphersuite: if is_pq {
                                    CIPHERSUITE_PQ_0X0020
                                } else {
                                    CIPHERSUITE_CLASSICAL_0X0001
                                },
                                is_post_quantum: is_pq,
                                requires_ratchet_tree_fetch: true,
                                ratchet_tree_urls: urls,
                                ratchet_tree_sha256_hex: Some(hex::encode(rt_ref.blob_sha256)),
                                ratchet_tree_size: Some(rt_ref.blob_size),
                                is_rejoin: self.storage.get_group(&group_id).is_ok(),
                                created_at: now_secs,
                            };
                            let persisted = StoredPendingRatchetTreeWelcome {
                                welcome_id_hex: welcome_id_hex.clone(),
                                gift_wrap_json: gift_wrap_json.to_string(),
                                seal_json: seal_json.to_string(),
                                rumor_json: rumor_json.to_string(),
                                tree_key: *tree_key.as_bytes(),
                                reference: rt_ref.clone(),
                                info: info.clone(),
                            };
                            let _ = self.storage.put_pending_ratchet_tree_welcome(persisted);
                            self.pending_ratchet_tree_welcomes.insert(
                                welcome_id_hex.clone(),
                                PendingRatchetTreeWelcome {
                                    msg: transport_msg,
                                    peeled: *peeled,
                                    tree_key,
                                    reference: rt_ref,
                                    info: info.clone(),
                                },
                            );
                            let partition_ops = self
                                .storage
                                .take_dirty_partition_ops()
                                .unwrap_or_default();
                            return Ok(MarmotInboxIngestResult {
                                outcome: "needs_ratchet_tree_fetch".to_string(),
                                welcome: Some(info),
                                auto_joined_group: None,
                                groups: None,
                                pending_welcomes: self.list_pending_welcomes(),
                                partition_ops,
                                effects: MarmotDrainedEffects::default(),
                            });
                        }
                        RatchetTreeFetchInspection::AlreadyProcessed { .. } => {
                            let _ = self.storage.mark_welcome_handled(welcome_id_hex);
                            let partition_ops =
                                self.storage.take_dirty_partition_ops().unwrap_or_default();
                            return Ok(MarmotInboxIngestResult {
                                outcome: "already_processed".to_string(),
                                welcome: None,
                                auto_joined_group: None,
                                groups: None,
                                pending_welcomes: self.list_pending_welcomes(),
                                partition_ops,
                                effects: MarmotDrainedEffects::default(),
                            });
                        }
                        RatchetTreeFetchInspection::SiblingHeld { .. } => {
                            return Ok(MarmotInboxIngestResult {
                                outcome: "sibling_held".to_string(),
                                welcome: None,
                                auto_joined_group: None,
                                groups: None,
                                pending_welcomes: self.list_pending_welcomes(),
                                partition_ops: Vec::new(),
                                effects: MarmotDrainedEffects::default(),
                            });
                        }
                        RatchetTreeFetchInspection::Rejected(err) => {
                            if let Ok(engine) = self.engine_mut() {
                                let _ = engine.settle_rejected_welcome_delivery(
                                    &transport_msg,
                                    Some(&peeled),
                                    err,
                                );
                            }
                            let effects = self.drain_effects(now_secs)?;
                            let partition_ops =
                                self.storage.take_dirty_partition_ops().unwrap_or_default();
                            return Ok(MarmotInboxIngestResult {
                                outcome: "rejected_welcome".to_string(),
                                welcome: None,
                                auto_joined_group: None,
                                groups: None,
                                pending_welcomes: self.list_pending_welcomes(),
                                partition_ops,
                                effects,
                            });
                        }
                    }
                }

                // Inline ratchet tree: let MDK ingest & join (or park rejoin for confirmation).
                let ingest_outcome = match self
                    .engine_mut()?
                    .ingest_unsealed(transport_msg, Ok(*peeled))
                {
                    Ok(outcome) => outcome,
                    Err(EngineError::ReInitDeferred) => {
                        return Ok(MarmotInboxIngestResult {
                            outcome: "reinit_deferred".to_string(),
                            welcome: None,
                            auto_joined_group: None,
                            groups: None,
                            pending_welcomes: self.list_pending_welcomes(),
                            partition_ops: Vec::new(),
                            effects: MarmotDrainedEffects::default(),
                        });
                    }
                    Err(e) => return Err(format!("MDK Welcome ingest failed: {e}")),
                };

                let effects = self.drain_effects(now_secs)?;
                let auto_joined_group = effects
                    .joined_group_ids
                    .first()
                    .and_then(|gid_hex| self.group_summary(gid_hex).ok());
                if auto_joined_group.is_some()
                    || matches!(ingest_outcome, IngestOutcome::Ignored { .. })
                {
                    let _ = self.storage.mark_welcome_handled(welcome_id_hex.clone());
                }

                let pending_welcomes = self.list_pending_welcomes();
                let welcome = pending_welcomes
                    .iter()
                    .find(|w| w.welcome_id_hex == welcome_id_hex)
                    .cloned();
                let groups = if auto_joined_group.is_some() {
                    Some(self.list_groups())
                } else {
                    None
                };
                let partition_ops = self
                    .storage
                    .take_dirty_partition_ops()
                    .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;

                let outcome_label = match ingest_outcome {
                    IngestOutcome::Processed => "joined".to_string(),
                    IngestOutcome::LocalState {
                        state: LocalIngestState::RejoinConfirmationRequired,
                    } => "rejoin_confirmation_required".to_string(),
                    IngestOutcome::Ignored { category } => format!("ignored_{category:?}"),
                    other => format!("{other:?}"),
                };

                Ok(MarmotInboxIngestResult {
                    outcome: outcome_label,
                    welcome,
                    auto_joined_group,
                    groups,
                    pending_welcomes,
                    partition_ops,
                    effects,
                })
            }
        }
    }

    pub fn load_stored_rejoin_welcome(
        &self,
        welcome_id_hex: &str,
    ) -> Result<(String, String, String), String> {
        let normalized = welcome_id_hex.trim().to_ascii_lowercase();
        let wid_bytes = hex::decode(&normalized)
            .map_err(|e| format!("invalid welcome_id_hex `{normalized}`: {e}"))?;
        let wid = MessageId::new(wid_bytes);
        let stored = self
            .storage
            .list_welcomes()
            .map_err(|e| format!("failed listing stored welcomes: {e}"))?
            .into_iter()
            .find(|w| w.message_id == wid)
            .ok_or_else(|| format!("pending welcome `{normalized}` not found"))?;
        let rejoin = stored
            .rejoin
            .ok_or_else(|| "stored welcome is not a rejoin offer".to_string())?;
        let msg = self
            .engine()?
            .stored_welcome(&wid, &rejoin.local_state_token)
            .map_err(|e| format!("stored_welcome failed: {e}"))?;
        let gift_wrap_json = transport_message_to_nostr_event(&msg)?.as_json();
        let token_b64 = BASE64_STANDARD.encode(&rejoin.local_state_token);
        Ok((normalized, gift_wrap_json, token_b64))
    }

    /// Inspect an unwrapped stored rejoin Welcome using
    /// `Engine::inspect_rejoin_welcome_for_ratchet_tree_fetch` so the host can
    /// fetch any `0xF2E1` external ratchet-tree blob before confirming rejoin.
    pub fn inspect_rejoin_welcome_ratchet_tree(
        &self,
        welcome_id_hex: &str,
        rejoin_unwrapped: MarmotRejoinUnwrapped,
    ) -> Result<(bool, Vec<String>, Option<String>), String> {
        let normalized = welcome_id_hex.trim().to_ascii_lowercase();
        let wid_bytes = hex::decode(&normalized)
            .map_err(|e| format!("invalid welcome_id_hex `{normalized}`: {e}"))?;
        let wid = MessageId::new(wid_bytes);
        let token_bytes = BASE64_STANDARD
            .decode(rejoin_unwrapped.local_state_token_b64.as_bytes())
            .map_err(|e| format!("invalid local_state_token_b64: {e}"))?;
        let stored_msg = self
            .engine()?
            .stored_welcome(&wid, &token_bytes)
            .map_err(|e| format!("stored_welcome failed: {e}"))?;
        let gift_wrap = Event::from_json(&rejoin_unwrapped.gift_wrap_json)
            .map_err(|e| format!("invalid rejoin gift_wrap_json: {e}"))?;
        let seal_content = Event::from_json(&rejoin_unwrapped.seal_json)
            .ok()
            .map(|ev| ev.content);
        let pre_signer = Arc::new(PreDecryptedMarmotSigner::for_gift_wrap(
            self.pubkey,
            gift_wrap.content.clone(),
            rejoin_unwrapped.seal_json,
            seal_content,
            rejoin_unwrapped.rumor_json,
        ));
        let clock: Arc<dyn WallClock> =
            Arc::new(PinnableWallClock::pinned(self.last_known_now_secs));
        let sealer = NostrInboxSealer::new(pre_signer, clock)
            .with_welcome_wrap_key_source(Arc::new(self.storage.clone()))
            .with_welcome_receive_policy(WelcomeReceivePolicy::Transitional);
        let opened = futures::executor::block_on(sealer.open_account_gift_wrap(&stored_msg))
            .map_err(|e| format!("MDK open_account_gift_wrap for rejoin inspect failed: {e}"))?;
        let peeled = match opened {
            AccountGiftWrap::Welcome(peeled, _) => *peeled,
            _ => return Err("stored rejoin gift wrap did not unseal as a Welcome".to_string()),
        };
        let rt_ref_opt = match &peeled.content {
            PeeledContent::Welcome {
                ratchet_tree_reference,
                ..
            } => ratchet_tree_reference.clone(),
            _ => None,
        };
        let Some(rt_ref) = rt_ref_opt else {
            return Ok((false, Vec::new(), None));
        };
        let inspection = self
            .engine()?
            .inspect_rejoin_welcome_for_ratchet_tree_fetch(&stored_msg, &peeled)
            .map_err(|e| format!("inspect_rejoin_welcome_for_ratchet_tree_fetch failed: {e}"))?;
        match inspection {
            RatchetTreeFetchInspection::Ready { .. } => {
                let urls: Vec<String> = rt_ref
                    .locators
                    .iter()
                    .map(|loc| loc.value.clone())
                    .collect();
                Ok((true, urls, Some(hex::encode(rt_ref.blob_sha256))))
            }
            other => Err(format!(
                "rejoin external ratchet-tree Welcome not ready: {other:?}"
            )),
        }
    }

    pub fn accept_pending_welcome(
        &mut self,
        welcome_id_hex: &str,
        ratchet_tree_blob_b64: Option<String>,
        rejoin_unwrapped: Option<MarmotRejoinUnwrapped>,
    ) -> Result<MarmotGroupMutationResult, String> {
        let normalized = welcome_id_hex.trim().to_ascii_lowercase();

        // Case 1: External ratchet-tree Welcome staged in memory OR persisted in
        // `AccountPartition` across page reloads / worker restarts. Keep both
        // intact until `join_welcome_with_ratchet_tree` succeeds so transient
        // fetch/decrypt errors never destroy the invitation.
        let pending_rt_opt = if let Some(cached) = self.pending_ratchet_tree_welcomes.get(&normalized).cloned() {
            Some(cached)
        } else if let Ok(Some(stored)) = self.storage.get_pending_ratchet_tree_welcome(&normalized) {
            let gift_wrap = Event::from_json(&stored.gift_wrap_json)
                .map_err(|e| format!("invalid persisted 0xF2E1 gift_wrap_json: {e}"))?;
            let seal_content = Event::from_json(&stored.seal_json).ok().map(|ev| ev.content);
            let msg = nostr_event_to_transport_message(&gift_wrap)?;
            let pre_signer = Arc::new(PreDecryptedMarmotSigner::for_gift_wrap(
                self.pubkey,
                gift_wrap.content.clone(),
                stored.seal_json.clone(),
                seal_content,
                stored.rumor_json.clone(),
            ));
            let clock: Arc<dyn WallClock> =
                Arc::new(PinnableWallClock::pinned(self.last_known_now_secs));
            let sealer = NostrInboxSealer::new(pre_signer, clock)
                .with_welcome_wrap_key_source(Arc::new(self.storage.clone()))
                .with_welcome_receive_policy(WelcomeReceivePolicy::Transitional);
            let opened = futures::executor::block_on(sealer.open_account_gift_wrap(&msg))
                .map_err(|e| format!("re-opening persisted 0xF2E1 Welcome failed: {e}"))?;
            let peeled = match opened {
                AccountGiftWrap::Welcome(peeled, _) => *peeled,
                _ => {
                    return Err(
                        "persisted 0xF2E1 gift wrap did not unseal as a Welcome".to_string()
                    );
                }
            };
            Some(PendingRatchetTreeWelcome {
                msg,
                peeled,
                tree_key: RatchetTreeBlobKey::from_bytes(stored.tree_key),
                reference: stored.reference.clone(),
                info: stored.info.clone(),
            })
        } else {
            None
        };

        if let Some(pending) = pending_rt_opt {
            let now = self.effective_now_secs();
            if pending.reference.validate().is_err() {
                if let Ok(engine) = self.engine_mut() {
                    let _ = engine.settle_rejected_welcome_delivery(
                        &pending.msg,
                        Some(&pending.peeled),
                        EngineError::InvalidWelcome,
                    );
                }
                self.pending_ratchet_tree_welcomes.remove(&normalized);
                let _ = self.storage.remove_pending_ratchet_tree_welcome(&normalized);
                return Err("External ratchet-tree Welcome reference is invalid".to_string());
            }
            if is_ratchet_tree_deadline_expired(pending.reference.available_until, now) {
                self.pending_ratchet_tree_welcomes.remove(&normalized);
                let _ = self.storage.remove_pending_ratchet_tree_welcome(&normalized);
                return Err("External ratchet-tree Welcome expired past available_until".to_string());
            }
            let blob_b64 = ratchet_tree_blob_b64.ok_or_else(|| {
                "ratchet_tree_blob_b64 is required for external ratchet-tree Welcome".to_string()
            })?;
            let blob_bytes = BASE64_STANDARD
                .decode(blob_b64.as_bytes())
                .map_err(|e| format!("invalid ratchet_tree_blob_b64: {e}"))?;
            let tree_tls = match decrypt_and_verify_ratchet_tree_blob(
                &blob_bytes,
                &pending.reference,
                &pending.tree_key,
            ) {
                Ok(tls) => tls,
                Err(e) => {
                    if Sha256::digest(&blob_bytes).as_slice()
                        == pending.reference.blob_sha256.as_slice()
                    {
                        if let Ok(engine) = self.engine_mut() {
                            let _ = engine.settle_rejected_welcome_delivery(
                                &pending.msg,
                                Some(&pending.peeled),
                                EngineError::InvalidWelcome,
                            );
                        }
                        self.pending_ratchet_tree_welcomes.remove(&normalized);
                        let _ = self.storage.remove_pending_ratchet_tree_welcome(&normalized);
                    }
                    return Err(format!("ratchet-tree blob verification failed: {e}"));
                }
            };

            let join_res = self.engine_mut()?.join_welcome_with_ratchet_tree(
                pending.msg.clone(),
                pending.peeled.clone(),
                Some(&tree_tls),
            );
            let gid = match join_res {
                Ok(gid) => gid,
                Err(EngineError::ReInitDeferred) => {
                    return Err(
                        "reinit_deferred: external ratchet-tree Welcome is waiting for its predecessor group to settle"
                            .to_string(),
                    );
                }
                Err(EngineError::InvalidTransition(ref t))
                    if t.from == "ActiveMember" && t.to == "JoinWelcome" =>
                {
                    // Explicit user acceptance of a `0xF2E1` Welcome targeting an
                    // existing group: MDK just recorded the rejoin offer token, so
                    // complete the consented rejoin immediately with the verified tree.
                    let token = self
                        .storage
                        .list_welcomes()
                        .map_err(|e| format!("failed listing rejoin offer: {e}"))?
                        .into_iter()
                        .find(|w| w.message_id == pending.msg.id)
                        .and_then(|w| w.rejoin.map(|r| r.local_state_token))
                        .ok_or_else(|| {
                            "rejoin confirmation required but stored offer missing".to_string()
                        })?;
                    self.engine_mut()?
                        .confirm_group_rejoin_with_ratchet_tree(
                            &pending.msg.id,
                            &token,
                            pending.peeled,
                            Some(&tree_tls),
                        )
                        .map_err(|e| format!("confirm_group_rejoin_with_ratchet_tree failed: {e}"))?
                }
                Err(e) => {
                    let msg = format!("join_welcome_with_ratchet_tree failed: {e}");
                    if is_permanent_welcome_rejection(&e) {
                        if let Ok(engine) = self.engine_mut() {
                            let _ = engine.settle_rejected_welcome_delivery(
                                &pending.msg,
                                Some(&pending.peeled),
                                e,
                            );
                        }
                        self.pending_ratchet_tree_welcomes.remove(&normalized);
                        let _ = self.storage.remove_pending_ratchet_tree_welcome(&normalized);
                    }
                    return Err(msg);
                }
            };
            self.pending_ratchet_tree_welcomes.remove(&normalized);
            let _ = self.storage.remove_pending_ratchet_tree_welcome(&normalized);
            let _ = self.storage.mark_welcome_handled(normalized);
            let mut effects = self.drain_effects(now)?;

            // Enforce `0x8011` PQ key pinning (Hole 1): even though the user
            // tapped Accept on this `0xF2E1` Welcome, keep `pending_confirmation = true`
            // and raise conflict alerts whenever any peer leaf conflicts with its
            // pinned ML-DSA-44 key until explicitly confirmed.
            let is_device_group = self
                .storage
                .trusted_device_group_id()
                .ok()
                .flatten()
                .as_ref()
                == Some(&gid)
                || self.storage.get_group(&gid).ok().is_some_and(|g| {
                    g.required_capabilities
                        .app_components
                        .contains(DEVICE_ROSTER_COMPONENT_ID)
                });
            let leaves_res = self.peer_pq_leaves(&gid);
            let has_pq_conflict = if is_device_group {
                false
            } else {
                match &leaves_res {
                    Ok(leaves) => self
                        .storage
                        .pq_key_conflicts_for_leaves(leaves)
                        .map(|c| !c.is_empty())
                        .unwrap_or(true),
                    Err(_) => true,
                }
            };
            if has_pq_conflict {
                let gid_hex = hex::encode(gid.as_slice());
                let _ = self.storage.apply_group_confirmation(
                    &gid,
                    crate::mdk_storage::partitions::GroupConfirmationProjection::PendingWithoutWelcome,
                );
                if let Ok(leaves) = leaves_res
                    && self
                        .storage
                        .record_group_pq_keys(&gid_hex, &leaves, true, now)
                        .unwrap_or(false)
                {
                    effects.peer_pq_key_alerts_changed = true;
                }
            } else {
                let _ = self.storage.with_transaction(|tx| {
                    tx.apply_group_confirmation(
                        &gid,
                        crate::mdk_storage::partitions::GroupConfirmationProjection::Accepted,
                    )?;
                    if let Some(adm) = tx.invitation_admission(&gid)? {
                        tx.set_invitation_generation_decision(adm.generation, true)?;
                    }
                    Ok::<(), StorageError>(())
                });
            }
            let summary = self.extract_group_summary(&gid)?;
            let groups = self.list_groups();
            let partition_ops = self
                .storage
                .take_dirty_partition_ops()
                .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
            return Ok(MarmotGroupMutationResult {
                summary,
                identity_pubkey_hex: self.pubkey_hex.clone(),
                groups,
                welcomes: Vec::new(),
                partition_ops,
                effects,
            });
        }

        // Case 2: Persisted rejoin Welcome in MDK WelcomeStorage awaiting user consent.
        let wid_bytes = hex::decode(&normalized)
            .map_err(|e| format!("invalid welcome_id_hex `{normalized}`: {e}"))?;
        let wid = MessageId::new(wid_bytes);
        let stored = self
            .storage
            .list_welcomes()
            .map_err(|e| format!("failed listing stored welcomes: {e}"))?
            .into_iter()
            .find(|w| w.message_id == wid)
            .ok_or_else(|| format!("pending welcome `{normalized}` not found"))?;
        let rejoin = stored
            .rejoin
            .ok_or_else(|| "stored welcome is not a rejoin offer".to_string())?;
        let unwrapped = rejoin_unwrapped.ok_or_else(|| {
            "rejoin welcome requires unwrapped gift-wrap material (call LoadStoredRejoinWelcome first)"
                .to_string()
        })?;
        let token_bytes = BASE64_STANDARD
            .decode(unwrapped.local_state_token_b64.as_bytes())
            .map_err(|e| format!("invalid local_state_token_b64: {e}"))?;
        if token_bytes != rejoin.local_state_token {
            return Err("rejoin local_state_token is stale; refresh pending welcomes".to_string());
        }
        // Re-verify the stored welcome matches the live branch token.
        let stored_msg = self
            .engine()?
            .stored_welcome(&wid, &token_bytes)
            .map_err(|e| format!("stored_welcome failed: {e}"))?;
        let gift_wrap = Event::from_json(&unwrapped.gift_wrap_json)
            .map_err(|e| format!("invalid rejoin gift_wrap_json: {e}"))?;
        let seal_content = Event::from_json(&unwrapped.seal_json)
            .ok()
            .map(|ev| ev.content);
        let pre_signer = Arc::new(PreDecryptedMarmotSigner::for_gift_wrap(
            self.pubkey,
            gift_wrap.content.clone(),
            unwrapped.seal_json,
            seal_content,
            unwrapped.rumor_json,
        ));
        let clock: Arc<dyn WallClock> =
            Arc::new(PinnableWallClock::pinned(self.last_known_now_secs));
        let sealer = NostrInboxSealer::new(pre_signer, clock)
            .with_welcome_wrap_key_source(Arc::new(self.storage.clone()))
            .with_welcome_receive_policy(WelcomeReceivePolicy::Transitional);
        let opened = futures::executor::block_on(sealer.open_account_gift_wrap(&stored_msg))
            .map_err(|e| format!("MDK open_account_gift_wrap for rejoin failed: {e}"))?;
        let peeled = match opened {
            AccountGiftWrap::Welcome(peeled, _) => *peeled,
            _ => return Err("stored rejoin gift wrap did not unseal as a Welcome".to_string()),
        };

        let now = self.effective_now_secs();
        let tree_tls_opt = if let Some(blob_b64) = ratchet_tree_blob_b64 {
            let rt_ref = match &peeled.content {
                PeeledContent::Welcome {
                    ratchet_tree_reference: Some(rt),
                    ..
                } => rt.clone(),
                _ => {
                    return Err(
                        "ratchet_tree_blob_b64 provided for rejoin Welcome without 0xF2E1 reference"
                            .to_string(),
                    );
                }
            };
            if rt_ref.validate().is_err() {
                return Err("Rejoin external ratchet-tree reference is invalid".to_string());
            }
            if is_ratchet_tree_deadline_expired(rt_ref.available_until, now) {
                return Err("Rejoin external ratchet-tree Welcome expired past available_until".to_string());
            }
            let inspection = self
                .engine()?
                .inspect_rejoin_welcome_for_ratchet_tree_fetch(&stored_msg, &peeled)
                .map_err(|e| {
                    format!("rejoin inspect_rejoin_welcome_for_ratchet_tree_fetch failed: {e}")
                })?;
            let tree_key = match inspection {
                RatchetTreeFetchInspection::Ready { tree_key, .. } => tree_key,
                other => {
                    return Err(format!(
                        "rejoin external ratchet-tree Welcome not ready: {other:?}"
                    ));
                }
            };
            let blob_bytes = BASE64_STANDARD
                .decode(blob_b64.as_bytes())
                .map_err(|e| format!("invalid ratchet_tree_blob_b64: {e}"))?;
            Some(
                decrypt_and_verify_ratchet_tree_blob(&blob_bytes, &rt_ref, &tree_key)
                    .map_err(|e| format!("rejoin ratchet-tree blob verification failed: {e}"))?,
            )
        } else {
            None
        };

        let gid = self
            .engine_mut()?
            .confirm_group_rejoin_with_ratchet_tree(
                &wid,
                &token_bytes,
                peeled,
                tree_tls_opt.as_deref(),
            )
            .map_err(|e| format!("confirm_group_rejoin failed: {e}"))?;
        let _ = self.storage.mark_welcome_handled(normalized);
        // Drain effects BEFORE `extract_group_summary` (`P2-39`) so device-group
        // activation, confirmation projection, and `0x8011` PQ key conflict gating
        // (Hole 2) are applied before the returned summary is materialized.
        let mut effects = self.drain_effects(now)?;
        let is_device_group = self
            .storage
            .trusted_device_group_id()
            .ok()
            .flatten()
            .as_ref()
            == Some(&gid)
            || self.storage.get_group(&gid).ok().is_some_and(|g| {
                g.required_capabilities
                    .app_components
                    .contains(DEVICE_ROSTER_COMPONENT_ID)
            });
        if !is_device_group {
            let leaves_res = self.peer_pq_leaves(&gid);
            let has_pq_conflict = match &leaves_res {
                Ok(leaves) => self
                    .storage
                    .pq_key_conflicts_for_leaves(leaves)
                    .map(|c| !c.is_empty())
                    .unwrap_or(true),
                Err(_) => true,
            };
            if has_pq_conflict {
                let gid_hex = hex::encode(gid.as_slice());
                let _ = self.storage.apply_group_confirmation(
                    &gid,
                    crate::mdk_storage::partitions::GroupConfirmationProjection::PendingWithoutWelcome,
                );
                if let Ok(leaves) = leaves_res
                    && self
                        .storage
                        .record_group_pq_keys(&gid_hex, &leaves, true, now)
                        .unwrap_or(false)
                {
                    effects.peer_pq_key_alerts_changed = true;
                }
            }
        }
        let summary = self.extract_group_summary(&gid)?;
        let groups = self.list_groups();
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
        Ok(MarmotGroupMutationResult {
            summary,
            identity_pubkey_hex: self.pubkey_hex.clone(),
            groups,
            welcomes: Vec::new(),
            partition_ops,
            effects,
        })
    }

}
