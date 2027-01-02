use super::*;

impl MdkAccountSession {
    pub(super) fn resolve_commit_timestamp(
        &self,
        _group_id: &GroupId,
        origin_commit_id: Option<&MessageId>,
        fallback_now_secs: u64,
    ) -> u64 {
        let Some(cid) = origin_commit_id else {
            return fallback_now_secs;
        };
        if let Some(&ts) = self.commit_timestamps.get(cid.as_slice()) {
            return ts;
        }
        if let Ok(record) = self.storage.get_message(cid) {
            if let Ok(ev) = Event::from_json(&record.payload) {
                return ev.created_at.as_secs();
            }
            if let Ok(tm) = serde_json::from_slice::<TransportMessage>(&record.payload)
                && let Ok(ev) = transport_message_to_nostr_event(&tm)
            {
                return ev.created_at.as_secs();
            }
        }
        fallback_now_secs
    }

    pub fn acknowledge_pending_application_events(
        &mut self,
        ids: &[String],
    ) -> Result<Vec<StoragePartitionOp>, String> {
        let mut msg_ids = Vec::with_capacity(ids.len());
        for raw in ids {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(bytes) = hex::decode(trimmed)
                && !bytes.is_empty()
            {
                msg_ids.push(MessageId::new(bytes));
            }
        }
        if !msg_ids.is_empty() {
            self.storage
                .delete_pending_application_events(&msg_ids)
                .map_err(|e| format!("delete_pending_application_events failed: {e}"))?;
        }
        self.storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))
    }
    /// Monotonically advance `last_known_now_secs` when the caller supplies a
    /// non-zero wall-clock timestamp so long-lived sessions never stamp stale
    /// timestamps on alerts, system rows, or inbox sealers.
    pub fn refresh_now(&mut self, now_secs: u64) -> u64 {
        if now_secs > 0 {
            self.last_known_now_secs = self.last_known_now_secs.max(now_secs);
        }
        self.last_known_now_secs
    }

    pub fn record_commit_unknown(
        &mut self,
        mls_group_id_hex: &str,
        pending_ref: u64,
        commit_event: &Event,
        target_relays: &[String],
        now_secs: u64,
    ) -> Result<MarmotMutationResult, String> {
        self.record_commit_unknown_with_welcomes(
            mls_group_id_hex,
            pending_ref,
            commit_event,
            target_relays,
            &[],
            Vec::new(),
            now_secs,
        )
    }

    /// Record durable `OutboundFanout` possible exposure for a staged commit
    /// whose relay publish returned `CompletionUnknown` (transport/timeout/
    /// disconnect after wire frames may have been written), persisting any
    /// `post_confirmation_welcomes` so they survive cold restarts.
    #[allow(clippy::too_many_arguments)]
    pub fn record_commit_unknown_with_welcomes(
        &mut self,
        mls_group_id_hex: &str,
        pending_ref: u64,
        commit_event: &Event,
        target_relays: &[String],
        failed_relays: &[(String, String, bool)],
        post_confirmation_welcomes: Vec<MarmotOutboundWelcome>,
        now_secs: u64,
    ) -> Result<MarmotMutationResult, String> {
        let now = self.refresh_now(now_secs);
        let now_ms = now.saturating_mul(1000);
        let gid = parse_group_id(mls_group_id_hex)?;
        let pending = PendingStateRef::new(pending_ref);
        let transport_msg = nostr_event_to_transport_message(commit_event)?;
        let transport_group_id = match &transport_msg.envelope {
            TransportEnvelope::GroupMessage { transport_group_id } => transport_group_id.clone(),
            _ => return Err("commit event does not carry a GroupMessage envelope".to_string()),
        };
        let endpoints: Vec<TransportEndpoint> = if target_relays.is_empty() {
            vec![TransportEndpoint::from("unknown-relay")]
        } else {
            target_relays
                .iter()
                .map(|r| TransportEndpoint::from(r.as_str()))
                .collect()
        };
        let account_id = MemberId::new(self.pubkey.to_bytes().to_vec());
        let request = TransportPublishRequest {
            account_id,
            message: transport_msg.clone(),
            target: TransportPublishTarget::Group {
                group_id: gid.clone(),
                transport_group_id,
                endpoints: endpoints.clone(),
            },
            required_acks: 1,
        };
        let pending_kind = self
            .engine()?
            .pending_fanout_kind(pending)
            .unwrap_or(FanoutPendingKind::GroupEvolution);
        // Convert sealed `PreWrapped` Welcomes into `TransportMessage`s for
        // MDK's `OutboundFanout` contract while persisting the full typed list
        // (including `ClassicalRumor` welcomes and `rewrap_material_b64`) in
        // `AccountPartition::pending_fanout_welcomes`.
        let mut transport_welcomes: Vec<TransportMessage> = Vec::new();
        for w in &post_confirmation_welcomes {
            if let MarmotOutboundWelcome::PreWrapped {
                recipient_pubkey_hex,
                gift_wrap_event,
                ..
            } = w
                && let Ok(mut tm) = nostr_event_to_transport_message(gift_wrap_event)
                && let Ok(recip) = parse_member_id(recipient_pubkey_hex)
            {
                tm.envelope = TransportEnvelope::Welcome { recipient: recip };
                transport_welcomes.push(tm);
            }
        }
        let mut fanout = OutboundFanout::stage_with_post_confirmation_welcomes(
            request,
            Some(pending),
            Some(gid.clone()),
            now_ms,
            Some(transport_msg.id.clone()),
            Some(pending_kind),
            transport_welcomes,
        )
        .map_err(|e| format!("failed staging outbound fanout: {e}"))?;
        for (idx, endpoint) in endpoints.into_iter().enumerate() {
            let matched = failed_relays
                .iter()
                .find(|(u, _, _)| u.trim().eq_ignore_ascii_case(endpoint.0.trim()));
            let (reason, kind, pre_send) = match matched {
                Some((_, r, true)) => (
                    r.clone(),
                    TransportEndpointFailureKind::PossiblyExposed,
                    false,
                ),
                Some((_, r, false)) => (
                    r.clone(),
                    TransportEndpointFailureKind::RetryableUnavailable,
                    true,
                ),
                None => (
                    "completion_unknown".to_string(),
                    TransportEndpointFailureKind::PossiblyExposed,
                    false,
                ),
            };
            fanout
                .mark_attempt_started_at(idx, now_ms)
                .map_err(|e| format!("failed marking fanout attempt start: {e}"))?;
            fanout
                .record_target_failure_at(
                    idx,
                    TransportEndpointFailure {
                        endpoint,
                        reason,
                        kind,
                        rejection_category: None,
                        size_class: None,
                        required_pow_difficulty: None,
                        pre_send,
                    },
                    now_ms,
                )
                .map_err(|e| format!("failed recording fanout exposure: {e}"))?;
        }
        let msg_id_hex = hex::encode(fanout.message_id().as_slice());
        self.storage
            .put_outbound_fanout(&fanout)
            .map_err(|e| format!("failed persisting possibly-exposed fanout: {e}"))?;
        if !post_confirmation_welcomes.is_empty() {
            self.storage
                .set_pending_fanout_welcomes(&msg_id_hex, post_confirmation_welcomes)
                .map_err(|e| format!("failed persisting post-confirmation welcomes: {e}"))?;
        }
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
        Ok(MarmotMutationResult {
            identity_pubkey_hex: self.pubkey_hex.clone(),
            groups: None,
            pending_welcomes: None,
            partition_ops,
            effects: MarmotDrainedEffects::default(),
        })
    }

    pub fn confirm_published(
        &mut self,
        mls_group_id_hex: &str,
        pending_ref: u64,
    ) -> Result<MarmotGroupMutationResult, String> {
        self.confirm_published_with_relays(mls_group_id_hex, pending_ref, &[], &[], None)
    }

    pub fn confirm_published_with_relays(
        &mut self,
        mls_group_id_hex: &str,
        pending_ref: u64,
        acked_relays: &[String],
        target_relays: &[String],
        commit_event: Option<&Event>,
    ) -> Result<MarmotGroupMutationResult, String> {
        let gid = parse_group_id(mls_group_id_hex)?;
        let pending = PendingStateRef::new(pending_ref);
        let now = self.effective_now_secs();
        let now_ms = now.saturating_mul(1000);
        let existing_fanout = self
            .storage
            .list_outbound_fanouts_for_group(&gid)
            .unwrap_or_default()
            .into_iter()
            .find(|f| f.pending_ref() == Some(pending));

        let mut fanout_opt = existing_fanout;
        if fanout_opt.is_none()
            && let Some(ev) = commit_event
            && target_relays.len() > acked_relays.len()
            && let Ok(transport_msg) = nostr_event_to_transport_message(ev)
            && let TransportEnvelope::GroupMessage { transport_group_id } = &transport_msg.envelope
        {
            let endpoints: Vec<TransportEndpoint> = target_relays
                .iter()
                .map(|r| TransportEndpoint::from(r.as_str()))
                .collect();
            let account_id = MemberId::new(self.pubkey.to_bytes().to_vec());
            let request = TransportPublishRequest {
                account_id,
                message: transport_msg.clone(),
                target: TransportPublishTarget::Group {
                    group_id: gid.clone(),
                    transport_group_id: transport_group_id.clone(),
                    endpoints,
                },
                required_acks: 1,
            };
            let pending_kind = self
                .engine()?
                .pending_fanout_kind(pending)
                .unwrap_or(FanoutPendingKind::GroupEvolution);
            if let Ok(staged) = OutboundFanout::stage_with_post_confirmation_welcomes(
                request,
                Some(pending),
                Some(gid.clone()),
                now_ms,
                Some(transport_msg.id.clone()),
                Some(pending_kind),
                Vec::new(),
            ) {
                fanout_opt = Some(staged);
            }
        }

        let mut released_welcomes = Vec::new();
        if let Some(mut fanout) = fanout_opt {
            let msg_id = fanout.message_id().clone();
            let msg_id_hex = hex::encode(msg_id.as_slice());
            let mut matched_any = false;
            for url in acked_relays {
                let ep = TransportEndpoint::from(url.as_str());
                if let Some(idx) = fanout.target_index_of(&ep) {
                    let _ = fanout.acknowledge_target(idx, FanoutAcknowledgement::ReadBack);
                    matched_any = true;
                }
            }
            if !matched_any {
                let _ = fanout.acknowledge_target(0, FanoutAcknowledgement::ReadBack);
            }
            fanout.mark_post_confirmation_welcomes_released();
            released_welcomes = self
                .storage
                .take_pending_fanout_welcomes(&msg_id_hex)
                .unwrap_or_default();
            let has_tail_targets = !fanout.outstanding_target_indexes().is_empty();
            if has_tail_targets {
                // Persist first so `confirm_published_fanout` updates the live
                // row and keeps unacknowledged relays queued for tail replication.
                let _ = self.storage.put_outbound_fanout(&fanout);
                self.engine_mut()?
                    .confirm_published_fanout(pending, &mut fanout)
                    .map_err(|e| format!("confirm_published_fanout failed: {e}"))?;
                let _ = self.storage.put_outbound_fanout(&fanout);
            } else {
                let _ = self.storage.put_outbound_fanout(&fanout);
                self.engine_mut()?
                    .confirm_published_fanout_and_retire(pending, &mut fanout)
                    .map_err(|e| format!("confirm_published_fanout_and_retire failed: {e}"))?;
                let _ = self.storage.delete_outbound_fanout(&msg_id);
            }
        } else {
            self.engine_mut()?
                .confirm_published(pending)
                .map_err(|e| format!("confirm_published failed: {e}"))?;
        }
        self.last_group_activity_secs
            .insert(gid.as_slice().to_vec(), now);
        let _ = self.storage.record_group_activity_secs(&gid, now);
        let effects = self.drain_effects(self.last_known_now_secs)?;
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
            welcomes: released_welcomes,
            partition_ops,
            effects,
        })
    }

    pub fn publish_failed(
        &mut self,
        mls_group_id_hex: &str,
        pending_ref: u64,
    ) -> Result<MarmotMutationResult, String> {
        let pending = PendingStateRef::new(pending_ref);
        if let Ok(gid) = parse_group_id(mls_group_id_hex) {
            let fanouts = self
                .storage
                .list_outbound_fanouts_for_group(&gid)
                .unwrap_or_default();
            if let Some(existing) = fanouts.iter().find(|f| f.pending_ref() == Some(pending)) {
                if existing.possible_exposure() {
                    return Err(
                        "Refusing rollback of possibly-exposed pending commit — awaiting relay reconciliation"
                            .to_string(),
                    );
                }
                let msg_id_hex = hex::encode(existing.message_id().as_slice());
                let _ = self.storage.take_pending_fanout_welcomes(&msg_id_hex);
                let _ = self.storage.delete_outbound_fanout(existing.message_id());
            }
        }
        let _ = self.storage.remove_staged_external_invite_welcomes(pending_ref);
        self.engine_mut()?
            .publish_failed(pending)
            .map_err(|e| format!("publish_failed rollback failed: {e}"))?;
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

    /// List durable [`OutboundFanout`] rows with outstanding relay targets due
    /// for tail replication or `CompletionUnknown` recovery (pruning confirmed
    /// secondary targets older than 24h and deleting fully-settled rows).
    pub fn list_pending_outbound_fanouts(
        &mut self,
        now_secs: u64,
    ) -> Result<(Vec<MarmotPendingOutboundFanout>, Vec<StoragePartitionOp>), String> {
        const SECONDARY_FANOUT_TTL_MS: u64 = 24 * 60 * 60 * 1000;
        const BASE_BACKOFF_MS: u64 = 5_000;
        const MAX_BACKOFF_MS: u64 = 3_600_000;

        let now = self.refresh_now(now_secs);
        let now_ms = now.saturating_mul(1000);
        let fanouts = self
            .storage
            .list_outbound_fanouts()
            .map_err(|e| format!("list_outbound_fanouts failed: {e}"))?;
        let mut due_items = Vec::new();

        for mut fanout in fanouts {
            let msg_id = fanout.message_id().clone();
            let msg_id_hex = hex::encode(msg_id.as_slice());
            let outstanding = fanout.outstanding_target_indexes();
            let is_pending = matches!(fanout.mls_state(), FanoutMlsState::Pending(_));

            // Retire confirmed fanouts with zero outstanding targets or past 24h secondary TTL.
            if !is_pending {
                if outstanding.is_empty() {
                    let _ = self.storage.take_pending_fanout_welcomes(&msg_id_hex);
                    let _ = self.storage.delete_outbound_fanout(&msg_id);
                    continue;
                }
                if now_ms.saturating_sub(fanout.created_at_ms()) >= SECONDARY_FANOUT_TTL_MS {
                    let _ = fanout.abandon_secondary_targets(&outstanding);
                    let _ = self.storage.take_pending_fanout_welcomes(&msg_id_hex);
                    let _ = self.storage.delete_outbound_fanout(&msg_id);
                    continue;
                }
            }

            let mut remaining_relays = Vec::new();
            for idx in outstanding {
                let attempts = fanout.target_attempt_count(idx);
                let backoff_ms = if attempts == 0 {
                    0
                } else {
                    BASE_BACKOFF_MS
                        .saturating_mul(1u64 << attempts.saturating_sub(1).min(10))
                        .min(MAX_BACKOFF_MS)
                };
                let last_ms = fanout.target_last_attempt_at_ms(idx).unwrap_or(0);
                if now_ms >= last_ms.saturating_add(backoff_ms)
                    && let Some(ep) = fanout.target_endpoint(idx)
                    && !ep.0.is_empty()
                    && ep.0 != "unknown-relay"
                {
                    remaining_relays.push(ep.0.clone());
                }
            }
            if remaining_relays.is_empty() {
                continue;
            }
            let Ok(event) = transport_message_to_nostr_event(&fanout.request().message) else {
                continue;
            };
            let mls_group_id_hex = fanout
                .group_id()
                .map(|g| hex::encode(g.as_slice()))
                .unwrap_or_default();
            let post_confirmation_welcomes = if is_pending {
                self.storage.peek_pending_fanout_welcomes(&msg_id_hex)
            } else {
                Vec::new()
            };
            due_items.push(MarmotPendingOutboundFanout {
                message_id_hex: msg_id_hex,
                mls_group_id_hex,
                pending_ref: fanout.pending_ref().map(|p| p.as_u64()),
                is_confirmed: fanout.mls_state() == FanoutMlsState::Confirmed,
                event,
                remaining_relays,
                post_confirmation_welcomes,
            });
        }

        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
        Ok((due_items, partition_ops))
    }

    /// Record the per-relay outcome of a tail-replication or recovery attempt
    /// on a durable [`OutboundFanout`]. Promotes any newly-acknowledged pending
    /// MLS commit immediately and returns its released `post_confirmation_welcomes`.
    pub fn record_outbound_fanout_attempt(
        &mut self,
        message_id_hex: &str,
        acked_relays: &[String],
        rejected_relays: &[(String, String)],
        ambiguous_relays: &[(String, String)],
        now_secs: u64,
    ) -> Result<MarmotFanoutAttemptResult, String> {
        let now = self.refresh_now(now_secs);
        let now_ms = now.saturating_mul(1000);
        let normalized_id = message_id_hex.trim().to_ascii_lowercase();
        let fanouts = self
            .storage
            .list_outbound_fanouts()
            .map_err(|e| format!("list_outbound_fanouts failed: {e}"))?;
        let Some(mut fanout) = fanouts
            .into_iter()
            .find(|f| hex::encode(f.message_id().as_slice()) == normalized_id)
        else {
            return Ok(MarmotFanoutAttemptResult {
                confirmed_now: false,
                fully_settled: true,
                released_welcomes: Vec::new(),
                groups: None,
                partition_ops: Vec::new(),
                effects: MarmotDrainedEffects::default(),
            });
        };

        let msg_id = fanout.message_id().clone();
        let pending_before = fanout.pending_ref();

        for url in acked_relays {
            let ep = TransportEndpoint::from(url.as_str());
            if let Some(idx) = fanout.target_index_of(&ep) {
                if pending_before.is_some() {
                    let _ = fanout.acknowledge_target(idx, FanoutAcknowledgement::ReadBack);
                } else {
                    let _ = fanout.mark_attempt_started_at(idx, now_ms);
                    let _ = fanout.mark_target_accepted(idx);
                }
            }
        }
        for (url, reason) in rejected_relays {
            let ep = TransportEndpoint::from(url.as_str());
            if let Some(idx) = fanout.target_index_of(&ep) {
                let _ = fanout.mark_attempt_started_at(idx, now_ms);
                let _ = fanout.record_target_failure_at(
                    idx,
                    TransportEndpointFailure {
                        endpoint: ep,
                        reason: reason.clone(),
                        kind: TransportEndpointFailureKind::TerminalRejected,
                        rejection_category: None,
                        size_class: None,
                        required_pow_difficulty: None,
                        pre_send: false,
                    },
                    now_ms,
                );
            }
        }
        for (url, reason) in ambiguous_relays {
            let ep = TransportEndpoint::from(url.as_str());
            if let Some(idx) = fanout.target_index_of(&ep) {
                let _ = fanout.mark_attempt_started_at(idx, now_ms);
                let _ = fanout.record_target_failure_at(
                    idx,
                    TransportEndpointFailure {
                        endpoint: ep,
                        reason: reason.clone(),
                        kind: TransportEndpointFailureKind::PossiblyExposed,
                        rejection_category: None,
                        size_class: None,
                        required_pow_difficulty: None,
                        pre_send: false,
                    },
                    now_ms,
                );
            }
        }

        let mut confirmed_now = false;
        let mut released_welcomes = Vec::new();
        let mut groups = None;
        let mut effects = MarmotDrainedEffects::default();

        if let Some(pending) = pending_before
            && fanout.outcome().accepted_targets > 0
        {
            fanout.mark_post_confirmation_welcomes_released();
            released_welcomes = self
                .storage
                .take_pending_fanout_welcomes(&normalized_id)
                .unwrap_or_default();
            let _ = self.storage.put_outbound_fanout(&fanout);
            match self
                .engine_mut()?
                .confirm_published_fanout(pending, &mut fanout)
            {
                Ok(_) => {
                    confirmed_now = true;
                    if let Some(gid) = fanout.group_id().cloned() {
                        self.last_group_activity_secs
                            .insert(gid.as_slice().to_vec(), now);
                        let _ = self.storage.record_group_activity_secs(&gid, now);
                    }
                    effects = self.drain_effects(now)?;
                    groups = Some(self.list_groups());
                }
                Err(EngineError::UnknownPending) => {
                    // Already settled by incoming relay echo / convergence.
                    let _ = self.storage.delete_outbound_fanout(&msg_id);
                    let partition_ops = self
                        .storage
                        .take_dirty_partition_ops()
                        .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
                    return Ok(MarmotFanoutAttemptResult {
                        confirmed_now: false,
                        fully_settled: true,
                        released_welcomes,
                        groups: Some(self.list_groups()),
                        partition_ops,
                        effects,
                    });
                }
                Err(e) => return Err(format!("confirm_published_fanout failed: {e}")),
            }
        }

        let fully_settled = fanout.outstanding_target_indexes().is_empty()
            && !matches!(fanout.mls_state(), FanoutMlsState::Pending(_));
        if fully_settled {
            let _ = self.storage.delete_outbound_fanout(&msg_id);
        } else {
            self.storage
                .put_outbound_fanout(&fanout)
                .map_err(|e| format!("put_outbound_fanout failed: {e}"))?;
        }
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
        Ok(MarmotFanoutAttemptResult {
            confirmed_now,
            fully_settled,
            released_welcomes,
            groups,
            partition_ops,
            effects,
        })
    }

    pub fn confirm_queued_outbound_intent(
        &mut self,
        intent_id_hex: &str,
    ) -> Result<MarmotMutationResult, String> {
        let bytes = hex::decode(intent_id_hex)
            .map_err(|e| format!("invalid queued intent_id_hex: {e}"))?;
        self.engine_mut()?
            .confirm_queued_outbound_intent(&MessageId::new(bytes))
            .map_err(|e| format!("confirm_queued_outbound_intent failed: {e}"))?;
        let effects = self.drain_effects(self.last_known_now_secs)?;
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

    pub fn retry_queued_outbound_intent(
        &mut self,
        mls_group_id_hex: &str,
        intent_id_hex: &str,
    ) -> Result<MarmotMutationResult, String> {
        let gid = parse_group_id(mls_group_id_hex)?;
        let bytes = hex::decode(intent_id_hex)
            .map_err(|e| format!("invalid queued intent_id_hex: {e}"))?;
        self.engine_mut()?
            .retry_queued_outbound_intent(&gid, &MessageId::new(bytes));
        let effects = self.drain_effects(self.last_known_now_secs)?;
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
    // Epoch pin, application message encryption, and media secrets
    // -----------------------------------------------------------------------

    pub fn get_epoch_pin(&self, mls_group_id_hex: &str) -> Result<MarmotEpochPin, String> {
        let gid = parse_group_id(mls_group_id_hex)?;
        self.ensure_group_accepted(&gid, "GetEpochPin")?;
        let engine = self.engine()?;
        let summary = self.extract_group_summary(&gid)?;
        if summary.lifecycle == GroupLifecycle::Disbanded {
            return Err("cannot send media to a disbanded MLS group".to_string());
        }
        let pin = engine
            .epoch_pin(&gid)
            .map_err(|e| format!("failed reading epoch_pin: {e}"))?;
        let ctx = engine
            .group_context(&gid)
            .map_err(|e| format!("failed reading group_context: {e}"))?;
        let media_secret = ctx
            .exporter_secret(
                cgka_traits::app_components::GROUP_ENCRYPTED_MEDIA_EXPORTER_CACHE_KEY,
                32,
            )
            .ok_or_else(|| "encrypted-media exporter secret unavailable".to_string())?;

        Ok(MarmotEpochPin {
            epoch: pin.epoch.0,
            identity_hex: hex::encode(pin.identity),
            member_pubkeys: summary.members,
            media_secret_hex: hex::encode(media_secret.as_slice()),
            encrypted_media_v2: summary.encrypted_media_v2,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn encrypt_group_app_event(
        &mut self,
        mls_group_id_hex: &str,
        inner_kind: u16,
        content: String,
        tags: Vec<Vec<String>>,
        now_secs: u64,
        expected_epoch: Option<u64>,
        expected_epoch_identity_hex: Option<String>,
        only_to_members: Option<Vec<String>>,
    ) -> Result<MarmotEncryptedAppResult, String> {
        self.last_known_now_secs = now_secs;
        let gid = parse_group_id(mls_group_id_hex)?;
        self.ensure_group_accepted(&gid, "AppMessage")?;
        let summary = self.extract_group_summary(&gid)?;
        let group_relays = summary.relays.clone();
        let nostr_group_id_hex = summary.nostr_group_id_hex.clone();

        let expected_pin = match (expected_epoch, expected_epoch_identity_hex) {
            (Some(ep), Some(id_hex)) => Some(EpochPin {
                epoch: EpochId(ep),
                identity: parse_hex_32("expected_epoch_identity_hex", &id_hex)?,
            }),
            (Some(ep), None) => {
                let live_pin = self
                    .engine()?
                    .epoch_pin(&gid)
                    .map_err(|e| format!("failed reading live epoch_pin: {e}"))?;
                if live_pin.epoch.0 != ep {
                    return Err(format!(
                        "MLS epoch changed from {ep} to {}; retry media encryption",
                        live_pin.epoch.0
                    ));
                }
                Some(live_pin)
            }
            _ => None,
        };

        let only_members = match only_to_members {
            Some(list) => {
                let mut ids = Vec::with_capacity(list.len());
                for pk in list {
                    ids.push(parse_member_id(&pk)?);
                }
                Some(ids)
            }
            None => None,
        };

        if inner_kind == KIND_HISTORY_DELIVERY {
            if tags.iter().any(|t| {
                t.first().map(String::as_str) == Some(history::INTERNAL_HISTORY_BUILD_TAG)
            }) {
                let spec: history::HistoryDeliveryBuildSpec = serde_json::from_str(&content)
                    .map_err(|e| format!("invalid HistoryDeliveryBuildSpec JSON: {e}"))?;
                return self.build_encrypted_history_delivery(mls_group_id_hex, spec, now_secs);
            }
            if tags.iter().any(|t| {
                t.first().map(String::as_str) == Some(history::INTERNAL_HISTORY_SEAL_BLOSSOM_TAG)
            }) {
                let spec: history::SealBlossomHistorySpec = serde_json::from_str(&content)
                    .map_err(|e| format!("invalid SealBlossomHistorySpec JSON: {e}"))?;
                return self.seal_blossom_history_bundle_for_upload(spec, now_secs);
            }
            if tags.iter().any(|t| {
                t.first().map(String::as_str) == Some(history::INTERNAL_HISTORY_OPEN_BLOSSOM_TAG)
            }) {
                let spec: history::OpenBlossomHistorySpec = serde_json::from_str(&content)
                    .map_err(|e| format!("invalid OpenBlossomHistorySpec JSON: {e}"))?;
                return self.open_downloaded_blossom_history(mls_group_id_hex, spec, now_secs);
            }
        }

        let app_event = MarmotAppEvent::new(
            self.pubkey_hex.clone(),
            now_secs,
            u64::from(inner_kind),
            tags.clone(),
            content.clone(),
        );
        let payload = app_event
            .encode()
            .map_err(|e| format!("failed encoding inner MarmotAppEvent: {e}"))?;

        let send_res = {
            let engine = self.engine_mut()?;
            engine
                .send(SendIntent::AppMessage {
                    group_id: gid.clone(),
                    payload,
                    expected_epoch: expected_pin,
                    only_to_members: only_members,
                })
                .map_err(|e| {
                    let code = e.privacy_safe_kind();
                    format!("failed encrypting Marmot application message ({code}): {e}")
                })?
        };

        let (outer_event, local_msg, queued_intent_id_hex) = match send_res {
            SendResult::ApplicationMessage {
                msg,
                app_event_id,
                source_epoch,
                retention,
                authority,
                ..
            } => {
                let ev = transport_message_to_nostr_event(&msg)?;
                let has_imeta = tags
                    .iter()
                    .any(|t| t.first().map(String::as_str) == Some("imeta"));
                let media_secret_hex = if has_imeta {
                    self.engine()
                        .ok()
                        .and_then(|e| e.group_context(&gid).ok())
                        .and_then(|ctx| {
                            ctx.exporter_secret(
                                cgka_traits::app_components::GROUP_ENCRYPTED_MEDIA_EXPORTER_CACHE_KEY,
                                32,
                            )
                        })
                        .map(|s| hex::encode(s.as_slice()))
                } else {
                    None
                };
                let local = DecryptedMarmotMessage {
                    event_id: app_event_id,
                    outer_event_id: ev.id.to_hex(),
                    mls_group_id_hex: mls_group_id_hex.to_string(),
                    nostr_group_id_hex,
                    sender_pubkey_hex: self.pubkey_hex.clone(),
                    kind: inner_kind,
                    tags,
                    content,
                    created_at: now_secs,
                    epoch: source_epoch.0,
                    expires_at: retention.expires_at,
                    retention_seconds: retention.retention_seconds,
                    moderation_grant: authority.map(|a| a.moderation_grant),
                    invalidated: false,
                    origin_commit_id: None,
                    media_secret_hex,
                };
                (Some(ev), Some(local), None)
            }
            SendResult::Queued { intent_id, .. } => {
                // Queued intents will encrypt under a post-convergence epoch;
                // never capture the stale pre-convergence epoch media secret here.
                let local = DecryptedMarmotMessage {
                    event_id: app_event.id,
                    outer_event_id: String::new(),
                    mls_group_id_hex: mls_group_id_hex.to_string(),
                    nostr_group_id_hex,
                    sender_pubkey_hex: self.pubkey_hex.clone(),
                    kind: inner_kind,
                    tags,
                    content,
                    created_at: now_secs,
                    epoch: summary.epoch,
                    expires_at: None,
                    retention_seconds: summary.retention_secs,
                    moderation_grant: None,
                    invalidated: false,
                    origin_commit_id: None,
                    media_secret_hex: None,
                };
                (None, Some(local), Some(hex::encode(intent_id.as_slice())))
            }
            other => {
                return Err(format!("unexpected SendResult for AppMessage: {other:?}"));
            }
        };

        let effects = self.drain_effects(now_secs)?;
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;

        Ok(MarmotEncryptedAppResult {
            outer_event,
            local_msg,
            queued_intent_id_hex,
            group_relays,
            identity_pubkey_hex: self.pubkey_hex.clone(),
            partition_ops,
            effects,
        })
    }

    pub fn candidate_media_secrets(&self, mls_group_id_hex: &str) -> Result<Vec<(u64, String)>, String> {
        let gid = parse_group_id(mls_group_id_hex)?;
        let engine = self.engine()?;
        let mut out: Vec<(u64, String)> = Vec::new();
        let mut seen_pairs: BTreeSet<(u64, String)> = BTreeSet::new();

        if let Ok(ctx) = engine.group_context(&gid)
            && let Some(secret) = ctx.exporter_secret(
                cgka_traits::app_components::GROUP_ENCRYPTED_MEDIA_EXPORTER_CACHE_KEY,
                32,
            )
        {
            let ep = ctx.epoch().0;
            let secret_hex = hex::encode(secret.as_slice());
            if seen_pairs.insert((ep, secret_hex.clone())) {
                out.push((ep, secret_hex));
            }
        }

        // Also query retained past-epoch anchor secrets for older attachments.
        // Deduplicate by `(epoch, secret_hex)` rather than `epoch` alone so
        // multiple secrets across forks/ReInit at the same epoch number stay tryable.
        if let Ok(snapshots) = self.storage.list_group_snapshots(&gid) {
            let mut past_epochs: BTreeSet<u64> = BTreeSet::new();
            for name in snapshots {
                if let Some(ep) = parse_epoch_from_snapshot_name(&name) {
                    past_epochs.insert(ep);
                }
            }
            for ep in past_epochs.into_iter().rev() {
                if let Ok(Some(secret)) =
                    engine.retained_encrypted_media_exporter_secret(&gid, EpochId(ep))
                {
                    let secret_hex = hex::encode(secret.as_slice());
                    if seen_pairs.insert((ep, secret_hex.clone())) {
                        out.push((ep, secret_hex));
                    }
                }
            }
        }

        Ok(out)
    }

    // -----------------------------------------------------------------------
    // Commits: SelfUpdate, RemoveMember, UpdateGroupMetadata, Leave, Upgrade
    // -----------------------------------------------------------------------

    pub(super) fn send_result_to_staged_commit(
        &mut self,
        gid: &GroupId,
        send_res: SendResult,
        now_secs: u64,
    ) -> Result<MarmotStagedCommitResult, String> {
        let group_relays = self
            .extract_group_summary(gid)
            .map(|g| g.relays)
            .unwrap_or_default();
        let target_epoch = self
            .engine()?
            .epoch(gid)
            .map(|e| e.0)
            .unwrap_or_default();

        let (commit_event, pending_ref, queued_intent_id_hex, no_change, welcomes) = match send_res {
            SendResult::GroupEvolution {
                msg,
                welcomes,
                pending,
            } => (
                Some(transport_message_to_nostr_event(&msg)?),
                Some(pending.as_u64()),
                None,
                false,
                self.convert_outbound_welcomes(welcomes, now_secs)?,
            ),
            SendResult::Proposal { msg } => (
                Some(transport_message_to_nostr_event(&msg)?),
                None,
                None,
                false,
                Vec::new(),
            ),
            SendResult::Queued { intent_id, .. } => (
                None,
                None,
                Some(hex::encode(intent_id.as_slice())),
                false,
                Vec::new(),
            ),
            SendResult::NoChange { .. } => (None, None, None, true, Vec::new()),
            SendResult::DisbandRequested { .. } | SendResult::LeaveRequested { .. } => {
                (None, None, None, false, Vec::new())
            }
            other => {
                return Err(format!("unexpected SendResult for commit intent: {other:?}"));
            }
        };

        let mut effects = self.drain_effects(now_secs)?;
        if commit_event.is_none() && !no_change {
            let gid_hex = hex::encode(gid.as_slice());
            if !effects.pending_convergence_groups.contains(&gid_hex) {
                effects.pending_convergence_groups.push(gid_hex);
            }
        }
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;

        Ok(MarmotStagedCommitResult {
            commit_event,
            pending_ref,
            queued_intent_id_hex,
            no_change,
            target_epoch,
            group_relays,
            welcomes,
            partition_ops,
            effects,
        })
    }
    // -----------------------------------------------------------------------
    // Inbound kind-445 group event processing & convergence
    // -----------------------------------------------------------------------

    pub fn process_group_event(&mut self, event: &Event) -> Result<MarmotProcessEventOutcome, String> {
        let h_tag = event.tags.iter().find_map(|t| {
            let s = t.as_slice();
            if s.first().map(String::as_str) == Some("h") {
                s.get(1).cloned()
            } else {
                None
            }
        });
        let matched_group_before = h_tag.as_deref().and_then(|h| {
            let h_bytes = hex::decode(h).ok()?;
            self.storage
                .list_transport_group_routes()
                .ok()?
                .into_iter()
                .find(|r| r.transport_group_id == h_bytes)
                .map(|r| r.group_id)
        });
        let is_joined_nostr_group = matched_group_before.is_some();

        let transport_msg = match nostr_event_to_transport_message(event) {
            Ok(m) => m,
            Err(e) => {
                return Ok(MarmotProcessEventOutcome {
                    outcome: Err(e),
                    is_joined_nostr_group,
                    groups: None,
                    partition_ops: Vec::new(),
                    effects: MarmotDrainedEffects::default(),
                });
            }
        };
        let event_ts = event.created_at.as_secs();
        if self.commit_timestamps.len() >= 4_096 {
            self.commit_timestamps.clear();
        }
        self.commit_timestamps
            .insert(transport_msg.id.as_slice().to_vec(), event_ts);
        if let Some(ref gid) = matched_group_before {
            let act_ts = self.last_known_now_secs.max(event_ts);
            self.last_group_activity_secs
                .insert(gid.as_slice().to_vec(), act_ts);
            let _ = self.storage.record_group_activity_secs(gid, act_ts);
        }

        let ingest_res = self.engine_mut()?.ingest(transport_msg);
        let mut effects = self.drain_effects(self.last_known_now_secs)?;

        let (outcome, groups_changed) = match ingest_res {
            Ok(IngestOutcome::Processed) => {
                if let Some(first_app) = effects
                    .messages
                    .iter()
                    .find(|m| m.kind != KIND_INNER_SYSTEM)
                    .cloned()
                {
                    (Ok(MarmotProcessedEvent::ApplicationMessage(Box::new(first_app))), false)
                } else if let Some(gid) = matched_group_before.as_ref()
                    && let Ok(summary) = self.extract_group_summary(gid)
                {
                    (
                        Ok(MarmotProcessedEvent::EpochAdvanced {
                            mls_group_id_hex: summary.mls_group_id_hex,
                            new_epoch: summary.epoch,
                            members: summary.members,
                        }),
                        true,
                    )
                } else {
                    (Ok(MarmotProcessedEvent::Ignored), !effects.messages.is_empty())
                }
            }
            Ok(IngestOutcome::Buffered { group_id, .. }) => {
                let gid_hex = hex::encode(group_id.as_slice());
                if !effects.pending_convergence_groups.contains(&gid_hex) {
                    effects.pending_convergence_groups.push(gid_hex.clone());
                }
                (
                    Ok(MarmotProcessedEvent::PeelDeferred {
                        mls_group_id_hex: gid_hex,
                        nostr_group_id_hex: h_tag.unwrap_or_default(),
                    }),
                    false,
                )
            }
            Ok(IngestOutcome::TransportDeferred { group_id, .. }) => (
                Ok(MarmotProcessedEvent::PeelDeferred {
                    mls_group_id_hex: hex::encode(group_id.as_slice()),
                    nostr_group_id_hex: h_tag.unwrap_or_default(),
                }),
                false,
            ),
            Ok(IngestOutcome::ResourceRefused { resource, .. }) => (
                Ok(MarmotProcessedEvent::Retryable {
                    reason: format!("resource_refused:{resource:?}"),
                }),
                false,
            ),
            Ok(IngestOutcome::Ignored {
                category: InputRejectionCategory::UnknownGroup,
            }) => (
                Ok(MarmotProcessedEvent::Retryable {
                    reason: "unknown_group".to_string(),
                }),
                false,
            ),
            Ok(IngestOutcome::LocalState {
                state: LocalIngestState::Quarantined,
            }) => (
                Ok(MarmotProcessedEvent::Retryable {
                    reason: "quarantined".to_string(),
                }),
                false,
            ),
            Ok(IngestOutcome::Ignored { .. })
            | Ok(IngestOutcome::Stale { .. })
            | Ok(IngestOutcome::LocalState { .. })
            | Ok(IngestOutcome::Rejected { .. })
            | Ok(IngestOutcome::InboxSealed)
            | Ok(IngestOutcome::GroupRecovery { .. }) => (Ok(MarmotProcessedEvent::Ignored), false),
            Err(err) => (Err(format!("MDK ingest error: {err}")), false),
        };

        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;

        let groups = if groups_changed
            || effects.epoch_or_state_changed
            || !effects.joined_group_ids.is_empty()
            || !effects.terminated_group_ids.is_empty()
            || !effects.restored_group_ids.is_empty()
            || !effects.system_invalidations.is_empty()
            || !effects.unrecoverable_group_ids.is_empty()
            || !effects.quarantined_groups.is_empty()
        {
            Some(self.list_groups())
        } else {
            None
        };

        Ok(MarmotProcessEventOutcome {
            outcome,
            is_joined_nostr_group,
            groups,
            partition_ops,
            effects,
        })
    }

    pub fn prepare_convergence_delay(
        &mut self,
        mls_group_id_hex: &str,
    ) -> Result<(Option<u64>, Vec<StoragePartitionOp>), String> {
        let gid = parse_group_id(mls_group_id_hex)?;
        let delay_ms = self
            .engine_mut()?
            .prepare_convergence_cutoff_delay_ms(&gid)
            .map_err(|e| format!("prepare_convergence_cutoff_delay_ms failed: {e}"))?;
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
        Ok((delay_ms, partition_ops))
    }

    pub fn advance_convergence(
        &mut self,
        mls_group_id_hex: Option<&str>,
    ) -> Result<MarmotConvergenceResult, String> {
        let target_gids: Vec<GroupId> = match mls_group_id_hex {
            Some(h) => vec![parse_group_id(h)?],
            None => self.storage.list_groups().unwrap_or_default(),
        };

        let mut releases = Vec::new();
        let mut min_delay: Option<u64> = None;
        let mut convergence_alerts = Vec::new();

        for gid in target_gids {
            let results = match self.engine_mut()?.advance_convergence(&gid) {
                Ok(r) => r,
                Err(err) => {
                    convergence_alerts.push(MarmotGroupAlert {
                        mls_group_id_hex: hex::encode(gid.as_slice()),
                        kind: "convergence_error".to_string(),
                        detail: format!("Convergence pass error ({})", err.privacy_safe_kind()),
                        reference_id_hex: None,
                        created_at: self.last_known_now_secs,
                    });
                    continue;
                }
            };
            let queued_intents = self
                .storage
                .list_queued_outbound_intents(&gid)
                .unwrap_or_default();
            let group_relays = self
                .extract_group_summary(&gid)
                .map(|g| g.relays)
                .unwrap_or_default();
            let (nostr_group_id_hex, _) = self.nostr_group_id_for_group(&gid);
            let gid_hex = hex::encode(gid.as_slice());

            for res in results {
                match res {
                    SendResult::ApplicationMessage {
                        msg,
                        app_event_id,
                        source_epoch,
                        retention,
                        authority,
                        ..
                    } => {
                        if let Ok(outer_event) = transport_message_to_nostr_event(&msg) {
                            let regen_intent_id = self
                                .engine()
                                .ok()
                                .and_then(|e| e.regenerated_queued_intent_for_message(&msg.id))
                                .map(|(_, intent_id)| intent_id);
                            let queued_intent_id_hex = regen_intent_id
                                .as_ref()
                                .map(|id| hex::encode(id.as_slice()));
                            let decoded_app_event = queued_intents
                                .iter()
                                .find_map(|rec| {
                                    let SendIntent::AppMessage { payload, .. } = &rec.intent else {
                                        return None;
                                    };
                                    let ev = MarmotAppEvent::decode(payload.as_slice()).ok()?;
                                    if regen_intent_id.as_ref() == Some(&rec.id)
                                        || ev.id == app_event_id
                                    {
                                        Some(ev)
                                    } else {
                                        None
                                    }
                                });
                            let (kind, tags, content, created_at) = match decoded_app_event {
                                Some(ev) => (
                                    ev.kind as u16,
                                    ev.tags,
                                    ev.content,
                                    ev.created_at,
                                ),
                                None => (
                                    9,
                                    Vec::new(),
                                    String::new(),
                                    outer_event.created_at.as_secs(),
                                ),
                            };
                            let has_imeta = tags
                                .iter()
                                .any(|t| t.first().map(String::as_str) == Some("imeta"));
                            let media_secret_hex = if has_imeta {
                                self.engine()
                                    .ok()
                                    .and_then(|e| e.group_context(&gid).ok())
                                    .and_then(|ctx| {
                                        ctx.exporter_secret(
                                            cgka_traits::app_components::GROUP_ENCRYPTED_MEDIA_EXPORTER_CACHE_KEY,
                                            32,
                                        )
                                    })
                                    .map(|s| hex::encode(s.as_slice()))
                            } else {
                                None
                            };
                            let local_msg = DecryptedMarmotMessage {
                                event_id: app_event_id,
                                outer_event_id: outer_event.id.to_hex(),
                                mls_group_id_hex: gid_hex.clone(),
                                nostr_group_id_hex: nostr_group_id_hex.clone(),
                                sender_pubkey_hex: self.pubkey_hex.clone(),
                                kind,
                                tags,
                                content,
                                created_at,
                                epoch: source_epoch.0,
                                expires_at: retention.expires_at,
                                retention_seconds: retention.retention_seconds,
                                moderation_grant: authority.map(|a| a.moderation_grant),
                                invalidated: false,
                                origin_commit_id: None,
                                media_secret_hex,
                            };
                            releases.push(MarmotConvergenceRelease::ApplicationMessage {
                                outer_event,
                                local_msg: Box::new(local_msg),
                                group_relays: group_relays.clone(),
                                queued_intent_id_hex,
                            });
                        }
                    }
                    SendResult::Proposal { msg } => {
                        if let Ok(proposal_event) = transport_message_to_nostr_event(&msg) {
                            let queued_intent_id_hex = self
                                .engine()
                                .ok()
                                .and_then(|e| e.regenerated_queued_intent_for_message(&msg.id))
                                .map(|(_, id)| hex::encode(id.as_slice()));
                            releases.push(MarmotConvergenceRelease::Proposal {
                                proposal_event,
                                group_relays: group_relays.clone(),
                                queued_intent_id_hex,
                            });
                        }
                    }
                    SendResult::GroupEvolution {
                        msg,
                        welcomes,
                        pending,
                    } => {
                        if let Ok(commit_event) = transport_message_to_nostr_event(&msg) {
                            let converted_welcomes = self
                                .convert_outbound_welcomes(welcomes, self.last_known_now_secs)
                                .unwrap_or_default();
                            releases.push(MarmotConvergenceRelease::GroupEvolution {
                                commit_event,
                                pending_ref: pending.as_u64(),
                                welcomes: converted_welcomes,
                                group_relays: group_relays.clone(),
                            });
                        }
                    }
                    _ => {}
                }
            }

            if let Ok(Some(delay)) = self
                .engine_mut()?
                .prepare_convergence_cutoff_delay_ms(&gid)
            {
                min_delay = Some(min_delay.map_or(delay, |prev| prev.min(delay)));
            }
        }

        let mut effects = self.drain_effects(self.last_known_now_secs)?;
        effects.group_alerts.extend(convergence_alerts);
        let groups = self.list_groups();
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;

        Ok(MarmotConvergenceResult {
            releases,
            next_cutoff_delay_ms: min_delay,
            groups,
            partition_ops,
            effects,
        })
    }

    // -----------------------------------------------------------------------
    // Hydration quarantine recovery, MDK-aligned maintenance, & sync cursors
    // -----------------------------------------------------------------------

    pub fn retry_group_hydration(
        &mut self,
        mls_group_id_hex: &str,
        now_secs: u64,
    ) -> Result<MarmotMutationResult, String> {
        let now = self.refresh_now(now_secs);
        let gid = parse_group_id(mls_group_id_hex)?;
        let recovered = self
            .engine_mut()?
            .retry_hydrate_quarantined_group(&gid)
            .map_err(|e| format!("retry_hydrate_quarantined_group failed: {e}"))?;
        if !recovered {
            return Err("Group hydration recovery requires a full session reopen".to_string());
        }
        let effects = self.drain_effects(now)?;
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

}
