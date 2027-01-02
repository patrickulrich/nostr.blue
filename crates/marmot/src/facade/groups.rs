use super::*;

impl MdkAccountSession {
    // -----------------------------------------------------------------------
    // Group lifecycle: create, invite, confirm, fail, leave, forget, metadata
    // -----------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub(super) fn build_create_group_inputs(
        name: String,
        description: String,
        relays: Vec<String>,
        extra_admins: Vec<String>,
        founding_member_kps: &[Event],
        deletion_events: &[Event],
        ciphersuite: Option<u16>,
        retention_secs: Option<u64>,
        blossom_endpoints: Vec<String>,
        now_secs: u64,
    ) -> Result<(CreateGroupRequest, CreateGroupOptions, Vec<String>), String> {
        let mut clean_relays = Vec::new();
        for r in relays {
            let trimmed = r.trim().to_string();
            validate_nostr_relay_url(&trimmed)?;
            if !clean_relays.contains(&trimmed) {
                clean_relays.push(trimmed);
            }
        }
        if clean_relays.is_empty() {
            return Err("at least one valid group relay URL is required".to_string());
        }

        let (chosen_suite, members) = Self::choose_founding_ciphersuite(
            ciphersuite,
            founding_member_kps,
            deletion_events,
            now_secs,
        )?;

        let mut initial_admins = Vec::new();
        for pk_hex in extra_admins {
            let member_id = parse_member_id(&pk_hex)?;
            if !initial_admins.contains(&member_id) {
                initial_admins.push(member_id);
            }
        }

        let mut nostr_group_id = [0u8; 32];
        getrandom::getrandom(&mut nostr_group_id)
            .map_err(|e| format!("OS entropy unavailable for nostr_group_id: {e}"))?;
        let routing_bytes = encode_nostr_routing_v1(&NostrRoutingV1 {
            nostr_group_id,
            relays: clean_relays,
        })
        .map_err(|e| format!("failed encoding 0x8004 NostrRoutingV1: {e}"))?;

        let app_components = vec![AppComponentData {
            component_id: NOSTR_ROUTING_COMPONENT_ID,
            data: routing_bytes,
        }];

        let mut optional_app_components = Vec::new();
        if let Some(ret) = retention_secs
            && ret > 0
        {
            optional_app_components.push(AppComponentData {
                component_id: GROUP_MESSAGE_RETENTION_COMPONENT_ID,
                data: ret.to_be_bytes().to_vec(),
            });
        }
        let clean_blossom: Vec<String> = blossom_endpoints
            .into_iter()
            .map(|s| s.trim().trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if !clean_blossom.is_empty()
            && let Ok(policy) = EncryptedMediaPolicyV2::blossom_default(clean_blossom.clone())
            && let Ok(encoded) = encode_encrypted_media_policy_v2(&policy)
        {
            optional_app_components.push(AppComponentData {
                component_id: GROUP_ENCRYPTED_MEDIA_V2_COMPONENT_ID,
                data: encoded,
            });
        }

        let req = CreateGroupRequest {
            name: name.trim().to_string(),
            description: description.trim().to_string(),
            members,
            required_features: vec![Feature("self-remove")],
            app_components,
            initial_admins,
        };
        let options = CreateGroupOptions {
            ciphersuite: Some(chosen_suite),
            optional_app_components,
            siblings: Vec::new(),
            chosen: None,
        };
        Ok((req, options, clean_blossom))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_group(
        &mut self,
        name: String,
        description: String,
        relays: Vec<String>,
        extra_admins: Vec<String>,
        founding_member_kps: Vec<Event>,
        deletion_events: Vec<Event>,
        ciphersuite: Option<u16>,
        retention_secs: Option<u64>,
        blossom_endpoints: Vec<String>,
        now_secs: u64,
    ) -> Result<MarmotGroupMutationResult, String> {
        self.last_known_now_secs = now_secs;

        let (mut req, mut options, _) = Self::build_create_group_inputs(
            name,
            description,
            relays,
            extra_admins,
            &founding_member_kps,
            &deletion_events,
            ciphersuite,
            retention_secs,
            blossom_endpoints,
            now_secs,
        )?;
        let kp_pq_alerts_changed = self.check_selected_pq_keys(&mut req.members, now_secs)?;

        let chosen_suite = options.ciphersuite.unwrap_or(CIPHERSUITE_CLASSICAL_0X0001);
        let (taken_siblings, sibling_kps) =
            self.collect_founding_siblings(chosen_suite, false, now_secs);
        options.siblings = sibling_kps;

        let (group_id, send_result) = {
            let engine = self.engine_mut()?;
            match engine.create_group_with_options(req, options, None, None) {
                Ok(res) => res,
                Err(e) => {
                    if !taken_siblings.is_empty() {
                        let _ = self
                            .storage
                            .restore_received_sibling_key_packages(taken_siblings, now_secs);
                    }
                    return Err(format!("failed creating Marmot MLS group: {e}"));
                }
            }
        };

        let outbound_welcomes = match send_result {
            SendResult::FoundingGroupCreated { welcomes } => {
                self.convert_outbound_welcomes(welcomes, now_secs)?
            }
            SendResult::GroupCreated { welcomes, pending } => {
                self.engine_mut()?
                    .confirm_published(pending)
                    .map_err(|e| format!("failed confirming legacy founding group: {e}"))?;
                self.convert_outbound_welcomes(welcomes, now_secs)?
            }
            other => {
                return Err(format!(
                    "unexpected MDK SendResult from create_group: {other:?}"
                ));
            }
        };

        let mut effects = self.drain_effects(now_secs)?;
        effects.peer_pq_key_alerts_changed |= kp_pq_alerts_changed;
        let summary = self.extract_group_summary(&group_id)?;
        let groups = self.list_groups();
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;

        Ok(MarmotGroupMutationResult {
            summary,
            identity_pubkey_hex: self.pubkey_hex.clone(),
            groups,
            welcomes: outbound_welcomes,
            partition_ops,
            effects,
        })
    }

    /// Phase 1 of Policy A `0xF2E1` founding group create: stages the founding
    /// group and encrypted padded ratchet-tree blob in `RatchetTreeCustodyStorage`
    /// without committing the group yet so the host can upload the blob to
    /// Blossom first.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_create_group_external_tree(
        &mut self,
        name: String,
        description: String,
        relays: Vec<String>,
        extra_admins: Vec<String>,
        founding_member_kps: Vec<Event>,
        deletion_events: Vec<Event>,
        ciphersuite: Option<u16>,
        retention_secs: Option<u64>,
        blossom_endpoints: Vec<String>,
        now_secs: u64,
    ) -> Result<(MarmotPreparedRatchetTreeBlob, Vec<StoragePartitionOp>), String> {
        self.last_known_now_secs = now_secs;
        let (mut req, mut options, clean_blossom) = Self::build_create_group_inputs(
            name,
            description,
            relays,
            extra_admins,
            &founding_member_kps,
            &deletion_events,
            ciphersuite,
            retention_secs,
            blossom_endpoints,
            now_secs,
        )?;
        let _ = self.check_selected_pq_keys(&mut req.members, now_secs)?;
        // Verify every invitee KeyPackage advertises `0xF2E1` before staging.
        {
            let engine = self.engine()?;
            for kp in &req.members {
                if !engine
                    .key_package_supports_ratchet_tree_reference(kp)
                    .unwrap_or(false)
                {
                    return Err(
                        "not all founding members advertise 0xF2E1 external ratchet-tree support"
                            .to_string(),
                    );
                }
            }
        }
        let chosen_suite = options.ciphersuite.unwrap_or(CIPHERSUITE_CLASSICAL_0X0001);
        let (taken_siblings, sibling_kps) =
            self.collect_founding_siblings(chosen_suite, true, now_secs);
        options.siblings = sibling_kps;
        let prepared = match self
            .engine()?
            .prepare_founding_create_reference(req, options)
        {
            Ok(p) => p,
            Err(e) => {
                if !taken_siblings.is_empty() {
                    let _ = self
                        .storage
                        .restore_received_sibling_key_packages(taken_siblings, now_secs);
                }
                return Err(format!("prepare_founding_create_reference failed: {e}"));
            }
        };
        let blob_sha256 = *prepared.blob_sha256();
        let blob_sha256_hex = hex::encode(blob_sha256);
        let group_id_hex = hex::encode(prepared.group_id().as_slice());
        let blob = self
            .engine()?
            .ratchet_tree_custody()
            .outbound_blob(&blob_sha256)
            .map_err(|e| format!("failed reading staged ratchet_tree blob: {e}"))?
            .ok_or_else(|| "staged ratchet_tree blob missing from storage".to_string())?;
        // Record attempted Blossom locators durably before upload starts so
        // aborted uploads remain cleanable by custody maintenance.
        let attempted = RatchetTreeLocator::canonical_blossom_v1_list(&clean_blossom, &blob_sha256);
        if !attempted.is_empty() {
            let _ = self
                .engine()?
                .ratchet_tree_custody()
                .record_attempted_locators(&blob_sha256, &attempted);
        }
        self.prepared_founding_creates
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

    /// Phase 2 of Policy A `0xF2E1` founding group create: attaches uploaded
    /// Blossom locators, commits the group atomically, releases custody, and
    /// returns external-tree Welcomes ready for delivery.
    pub fn commit_create_group_external_tree(
        &mut self,
        blob_sha256_hex: &str,
        uploaded_locators: Vec<String>,
        now_secs: u64,
    ) -> Result<MarmotGroupMutationResult, String> {
        self.last_known_now_secs = now_secs;
        let normalized_sha = blob_sha256_hex.trim().to_ascii_lowercase();
        let blob_sha256 = parse_hex_32("blob_sha256_hex", &normalized_sha)?;
        let prepared = self
            .prepared_founding_creates
            .remove(&normalized_sha)
            .ok_or_else(|| {
                format!("no prepared external-tree founding create for `{normalized_sha}`")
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
            let _ = self
                .engine()
                .and_then(|e| {
                    e.abort_prepared_founding_create(prepared, "no_valid_locators")
                        .map_err(|err| err.to_string())
                });
            return Err("no valid Blossom locators provided for ratchet_tree blob".to_string());
        }

        if let Err(e) = self
            .engine()?
            .ratchet_tree_custody()
            .attach_locators(&blob_sha256, &locators)
        {
            let _ = self.engine().map(|eng| {
                let _ = eng.abort_prepared_founding_create(prepared, "locator_attach_failed");
            });
            return Err(format!("attach_locators failed: {e}"));
        }

        let retention_secs = self
            .engine()?
            .ratchet_tree_custody()
            .policy()
            .retention_secs;
        let available_until = now_secs.saturating_add(retention_secs);

        let (group_id, send_result) = {
            let engine = self.engine_mut()?;
            engine
                .commit_prepared_founding_create(prepared, None, None)
                .map_err(|e| format!("commit_prepared_founding_create failed: {e}"))?
        };

        let blob = self
            .storage
            .get_outbound_ratchet_tree_blob(&blob_sha256)
            .map_err(|e| format!("failed reading uploaded ratchet_tree blob: {e}"))?
            .ok_or_else(|| "uploaded ratchet_tree blob missing after commit".to_string())?;
        let rt_ref = blob
            .to_reference(available_until)
            .map_err(|e| format!("failed building RatchetTreeReference: {e}"))?;

        let raw_welcomes = match send_result {
            SendResult::FoundingGroupCreated { welcomes } => welcomes,
            SendResult::GroupCreated { welcomes, pending } => {
                self.engine_mut()?
                    .confirm_published(pending)
                    .map_err(|e| format!("failed confirming founding group: {e}"))?;
                welcomes
            }
            other => {
                return Err(format!(
                    "unexpected SendResult from commit_prepared_founding_create: {other:?}"
                ));
            }
        };
        let stamped_welcomes: Vec<OutboundWelcome> = raw_welcomes
            .into_iter()
            .map(|mut w| {
                if let Some(meta) = w.metadata.as_mut() {
                    meta.ratchet_tree_reference = Some(rt_ref.clone());
                }
                w
            })
            .collect();
        let outbound_welcomes = self.convert_outbound_welcomes(stamped_welcomes, now_secs)?;

        let effects = self.drain_effects(now_secs)?;
        let summary = self.extract_group_summary(&group_id)?;
        let groups = self.list_groups();
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;

        Ok(MarmotGroupMutationResult {
            summary,
            identity_pubkey_hex: self.pubkey_hex.clone(),
            groups,
            welcomes: outbound_welcomes,
            partition_ops,
            effects,
        })
    }

    pub fn abort_create_group_external_tree(
        &mut self,
        blob_sha256_hex: &str,
        reason: &str,
    ) -> Result<Vec<StoragePartitionOp>, String> {
        let normalized = blob_sha256_hex.trim().to_ascii_lowercase();
        if let Some(prepared) = self.prepared_founding_creates.remove(&normalized) {
            self.engine()?
                .abort_prepared_founding_create(prepared, reason)
                .map_err(|e| format!("abort_prepared_founding_create failed: {e}"))?;
        }
        self.storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))
    }

    pub fn stage_add_member(
        &mut self,
        mls_group_id_hex: &str,
        candidates: &[Event],
        deletion_events: &[Event],
        initial_admins: &[String],
        use_external_ratchet_tree: bool,
        now_secs: u64,
    ) -> Result<(AddMemberBundle, Vec<String>, Vec<StoragePartitionOp>, MarmotDrainedEffects), String>
    {
        self.last_known_now_secs = now_secs;
        let gid = parse_group_id(mls_group_id_hex)?;
        self.ensure_group_accepted(&gid, "AddMember")?;
        let group_cs = u16::from(
            self.engine()?
                .group_ciphersuite(&gid)
                .map_err(|e| format!("cannot read group ciphersuite: {e}"))?,
        );
        let summary = self.extract_group_summary(&gid)?;
        let group_relays = summary.relays.clone();
        let blossom_endpoints = summary.blossom_endpoints.clone();
        let mut key_packages = Self::parse_peer_key_package_events(
            candidates,
            deletion_events,
            Some(group_cs),
            now_secs,
        )?;
        let kp_pq_alerts_changed = self.check_selected_pq_keys(&mut key_packages, now_secs)?;
        let invited_pubkey_hex = key_package_metadata(&key_packages[0])
            .map(|m| m.credential_identity_hex)
            .unwrap_or_default();

        let all_support_external = {
            let engine = self.engine()?;
            key_packages.iter().all(|kp| {
                engine
                    .key_package_supports_ratchet_tree_reference(kp)
                    .unwrap_or(false)
            })
        };
        let effective_mode = if use_external_ratchet_tree && all_support_external {
            OutboundRatchetTreeMode::ExternalReference
        } else {
            OutboundRatchetTreeMode::Inline
        };

        let mut admin_ids = Vec::new();
        for pk in initial_admins {
            admin_ids.push(parse_member_id(pk)?);
        }

        let send_res = {
            let engine = self.engine_mut()?;
            engine
                .send_host_change_with_ratchet_tree_mode_and_audit_context(
                    SendIntent::Invite {
                        group_id: gid.clone(),
                        key_packages,
                        initial_admins: admin_ids,
                    },
                    effective_mode,
                    None,
                )
                .map_err(|e| format!("failed staging member invite: {e}"))?
        };

        let (commit_event_445, commit_msg_id, raw_welcomes, pending) = match send_res {
            SendResult::GroupEvolution {
                msg,
                welcomes,
                pending,
            } => (
                transport_message_to_nostr_event(&msg)?,
                msg.id,
                welcomes,
                pending,
            ),
            SendResult::Queued { .. } => {
                return Err(
                    "group has unresolved convergence input; try inviting again once synced"
                        .to_string(),
                );
            }
            other => {
                return Err(format!("unexpected SendResult for Invite: {other:?}"));
            }
        };

        let (welcomes, external_ratchet_tree) =
            if effective_mode == OutboundRatchetTreeMode::ExternalReference {
                let blob = self
                    .engine()?
                    .ratchet_tree_custody()
                    .outbound_blob_for_commit(&gid, &commit_msg_id)
                    .map_err(|e| format!("failed reading staged invite ratchet_tree blob: {e}"))?
                    .ok_or_else(|| {
                        "staged ExternalReference invite missing outbound ratchet_tree blob"
                            .to_string()
                    })?;
                let attempted = RatchetTreeLocator::canonical_blossom_v1_list(
                    &blossom_endpoints,
                    &blob.blob_sha256,
                );
                if !attempted.is_empty() {
                    let _ = self
                        .engine()?
                        .ratchet_tree_custody()
                        .record_attempted_locators(&blob.blob_sha256, &attempted);
                }
                self.storage
                    .put_staged_external_invite_welcomes(pending.as_u64(), raw_welcomes)
                    .map_err(|e| format!("failed persisting staged external-tree Welcomes: {e}"))?;
                let prep = MarmotPreparedRatchetTreeBlob {
                    group_id_hex: mls_group_id_hex.to_string(),
                    blob_sha256_hex: hex::encode(blob.blob_sha256),
                    ciphertext_b64: BASE64_STANDARD.encode(&blob.ciphertext),
                    upload_secret_key_hex: hex::encode(blob.upload_secret_key),
                    blob_size: blob.blob_size,
                    endpoints: blossom_endpoints,
                    pending_ref: Some(pending.as_u64()),
                };
                (Vec::new(), Some(prep))
            } else {
                (self.convert_outbound_welcomes(raw_welcomes, now_secs)?, None)
            };

        let new_epoch = self
            .engine()?
            .epoch(&gid)
            .map(|e| e.0)
            .unwrap_or_default();
        let mut effects = self.drain_effects(now_secs)?;
        effects.peer_pq_key_alerts_changed |= kp_pq_alerts_changed;
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;

        let bundle = AddMemberBundle {
            commit_event_445,
            pending_ref: pending.as_u64(),
            welcomes,
            invited_pubkey_hex,
            new_epoch,
            external_ratchet_tree,
        };
        Ok((bundle, group_relays, partition_ops, effects))
    }

    /// Attach uploaded Blossom locators for a staged `ExternalReference` invite
    /// commit and return sealed Welcomes carrying the `0xF2E1` `ratchet_tree` tag.
    pub fn attach_ratchet_tree_locators_and_finalize_invite(
        &mut self,
        _mls_group_id_hex: &str,
        blob_sha256_hex: &str,
        uploaded_locators: Vec<String>,
        pending_ref: u64,
        now_secs: u64,
    ) -> Result<(Vec<MarmotOutboundWelcome>, Vec<StoragePartitionOp>), String> {
        self.last_known_now_secs = now_secs;
        let normalized_sha = blob_sha256_hex.trim().to_ascii_lowercase();
        let blob_sha256 = parse_hex_32("blob_sha256_hex", &normalized_sha)?;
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
            return Err("no valid Blossom locators provided for invite ratchet_tree blob".to_string());
        }
        self.engine()?
            .ratchet_tree_custody()
            .attach_locators(&blob_sha256, &locators)
            .map_err(|e| format!("attach_locators failed: {e}"))?;
        let retention_secs = self
            .engine()?
            .ratchet_tree_custody()
            .policy()
            .retention_secs;
        let available_until = now_secs.saturating_add(retention_secs);
        let blob = self
            .storage
            .get_outbound_ratchet_tree_blob(&blob_sha256)
            .map_err(|e| format!("failed reading uploaded ratchet_tree blob: {e}"))?
            .ok_or_else(|| "uploaded invite ratchet_tree blob missing".to_string())?;
        let rt_ref = blob
            .to_reference(available_until)
            .map_err(|e| format!("failed building RatchetTreeReference: {e}"))?;
        let raw_welcomes = self
            .storage
            .take_staged_external_invite_welcomes(pending_ref)
            .map_err(|e| format!("failed loading staged external-tree Welcomes: {e}"))?
            .ok_or_else(|| format!("no staged external-tree Welcomes for pending_ref {pending_ref}"))?;
        let stamped: Vec<OutboundWelcome> = raw_welcomes
            .into_iter()
            .map(|mut w| {
                if let Some(meta) = w.metadata.as_mut() {
                    meta.ratchet_tree_reference = Some(rt_ref.clone());
                }
                w
            })
            .collect();
        let welcomes = self.convert_outbound_welcomes(stamped, now_secs)?;
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
        Ok((welcomes, partition_ops))
    }


    pub fn stage_self_update(
        &mut self,
        mls_group_id_hex: &str,
        now_secs: u64,
    ) -> Result<MarmotStagedCommitResult, String> {
        self.last_known_now_secs = now_secs;
        let gid = parse_group_id(mls_group_id_hex)?;
        self.ensure_group_accepted(&gid, "SelfUpdate")?;
        let send_res = self
            .engine_mut()?
            .send(SendIntent::SelfUpdate {
                group_id: gid.clone(),
            })
            .map_err(|e| format!("SelfUpdate failed: {e}"))?;
        self.send_result_to_staged_commit(&gid, send_res, now_secs)
    }

    pub fn stage_remove_member(
        &mut self,
        mls_group_id_hex: &str,
        target_pubkey_hex: &str,
        now_secs: u64,
    ) -> Result<MarmotStagedCommitResult, String> {
        self.last_known_now_secs = now_secs;
        let gid = parse_group_id(mls_group_id_hex)?;
        self.ensure_group_accepted(&gid, "RemoveMember")?;
        let member = parse_member_id(target_pubkey_hex)?;
        let send_res = self
            .engine_mut()?
            .send(SendIntent::RemoveMembers {
                group_id: gid.clone(),
                members: vec![member],
            })
            .map_err(|e| format!("RemoveMembers failed: {e}"))?;
        self.send_result_to_staged_commit(&gid, send_res, now_secs)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn stage_update_group_metadata(
        &mut self,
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
        now_secs: u64,
    ) -> Result<MarmotStagedCommitResult, String> {
        self.stage_update_group_metadata_with_blossom(
            mls_group_id_hex,
            name,
            description,
            relays,
            admin_pubkeys,
            retention_secs,
            avatar_url,
            avatar_dim,
            avatar_thumbhash,
            encrypted_avatar,
            None,
            disband,
            now_secs,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn stage_update_group_metadata_with_blossom(
        &mut self,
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
        blossom_endpoints: Option<Vec<String>>,
        disband: bool,
        now_secs: u64,
    ) -> Result<MarmotStagedCommitResult, String> {
        self.last_known_now_secs = now_secs;
        let gid = parse_group_id(mls_group_id_hex)?;
        self.ensure_group_accepted(&gid, "UpdateGroupMetadata")?;

        if disband {
            let send_res = self
                .engine_mut()?
                .send(SendIntent::Disband {
                    group_id: gid.clone(),
                })
                .map_err(|e| format!("Disband failed: {e}"))?;
            // Advance convergence immediately and surface the staged terminal
            // Disband commit/proposal directly (it is returned in `Vec<SendResult>`,
            // not in `drain_auto_publish()`).
            let effective_res = if matches!(send_res, SendResult::DisbandRequested { .. }) {
                let released = self
                    .engine_mut()?
                    .advance_convergence(&gid)
                    .map_err(|e| format!("advance_convergence after Disband failed: {e}"))?;
                released
                    .into_iter()
                    .find(|r| {
                        matches!(
                            r,
                            SendResult::GroupEvolution { .. } | SendResult::Proposal { .. }
                        )
                    })
                    .unwrap_or(send_res)
            } else {
                send_res
            };
            return self.send_result_to_staged_commit(&gid, effective_res, now_secs);
        }

        let mut component_updates: Vec<AppComponentData> = Vec::new();

        if let Some(new_relays) = relays {
            let mut clean = Vec::new();
            for r in new_relays {
                let trimmed = r.trim().to_string();
                validate_nostr_relay_url(&trimmed)?;
                if !clean.contains(&trimmed) {
                    clean.push(trimmed);
                }
            }
            if clean.is_empty() {
                return Err("group must keep at least one valid relay URL".to_string());
            }
            let current_routing = self
                .engine()?
                .app_component(&gid, NOSTR_ROUTING_COMPONENT_ID)
                .ok()
                .flatten()
                .and_then(|b| decode_nostr_routing_v1(&b).ok())
                .ok_or_else(|| {
                    "group is missing 0x8004 NostrRoutingV1 routing component; refusing to invent a new nostr_group_id"
                        .to_string()
                })?;
            let nostr_group_id = current_routing.nostr_group_id;
            let encoded = encode_nostr_routing_v1(&NostrRoutingV1 {
                nostr_group_id,
                relays: clean,
            })
            .map_err(|e| format!("failed encoding 0x8004 NostrRoutingV1: {e}"))?;
            component_updates.push(AppComponentData {
                component_id: NOSTR_ROUTING_COMPONENT_ID,
                data: encoded,
            });
        }

        if let Some(admins_hex) = admin_pubkeys {
            let mut admins = Vec::with_capacity(admins_hex.len());
            for pk in admins_hex {
                let bytes = parse_hex_32("admin_pubkey", &pk)?;
                if !admins.contains(&bytes) {
                    admins.push(bytes);
                }
            }
            if admins.is_empty() {
                return Err("group must keep at least one admin".to_string());
            }
            let encoded = encode_admin_policy(&admins)?;
            component_updates.push(AppComponentData {
                component_id: GROUP_ADMIN_POLICY_COMPONENT_ID,
                data: encoded,
            });
        }

        if let Some(ret) = retention_secs {
            component_updates.push(AppComponentData {
                component_id: GROUP_MESSAGE_RETENTION_COMPONENT_ID,
                data: ret.to_be_bytes().to_vec(),
            });
        }

        if let Some(opt_url) = avatar_url {
            match opt_url {
                Some(url) if !url.trim().is_empty() => {
                    let trimmed_url = url.trim();
                    reject_unsafe_group_avatar_contact_url(trimmed_url)
                        .map_err(|e| format!("unsafe 0x8007 group avatar URL rejected: {e}"))?;
                    let dim_bytes = avatar_dim
                        .map(|s| s.into_bytes())
                        .unwrap_or_default();
                    let thumb_bytes = avatar_thumbhash
                        .and_then(|b64| BASE64_STANDARD.decode(b64.as_bytes()).ok())
                        .unwrap_or_default();
                    let encoded = encode_group_avatar_url_v1(&GroupAvatarUrlV1 {
                        url: trimmed_url.to_string(),
                        dim: dim_bytes,
                        thumbhash: thumb_bytes,
                    })
                    .map_err(|e| format!("failed encoding 0x8007 GroupAvatarUrlV1: {e}"))?;
                    component_updates.push(AppComponentData {
                        component_id: GROUP_AVATAR_URL_COMPONENT_ID,
                        data: encoded,
                    });
                }
                _ => {
                    let encoded = encode_group_avatar_url_v1(&GroupAvatarUrlV1::default())
                        .unwrap_or_default();
                    component_updates.push(AppComponentData {
                        component_id: GROUP_AVATAR_URL_COMPONENT_ID,
                        data: encoded,
                    });
                }
            }
        }

        if let Some(opt_enc) = encrypted_avatar {
            match opt_enc {
                Some(prep) => {
                    let image_hash = parse_hex_32("image_hash_hex", &prep.image_hash_hex)?;
                    let image_key = parse_hex_32("image_key_hex", &prep.image_key_hex)?;
                    let nonce_vec = hex::decode(prep.image_nonce_hex.trim())
                        .map_err(|e| format!("invalid image_nonce_hex: {e}"))?;
                    let image_nonce: [u8; 12] = nonce_vec
                        .try_into()
                        .map_err(|_| "image_nonce_hex must be 12 bytes".to_string())?;
                    let image_upload_key =
                        parse_hex_32("image_upload_key_hex", &prep.image_upload_key_hex)?;
                    let encoded = encode_group_blossom_image_v1(&GroupBlossomImageV1 {
                        image_hash: image_hash.to_vec(),
                        image_key: image_key.to_vec(),
                        image_nonce: image_nonce.to_vec(),
                        image_upload_key: image_upload_key.to_vec(),
                        media_type: prep.media_type,
                    })
                    .map_err(|e| format!("failed encoding 0x8002 GroupBlossomImageV1: {e}"))?;
                    component_updates.push(AppComponentData {
                        component_id: GROUP_BLOSSOM_IMAGE_COMPONENT_ID,
                        data: encoded,
                    });
                }
                None => {
                    // Per MDK 0x8002 codec, cleared group blossom image state is
                    // encoded as five empty var-length vectors (`GroupBlossomImageV1::default()`).
                    let encoded = encode_group_blossom_image_v1(&GroupBlossomImageV1::default())
                        .map_err(|e| {
                            format!("failed encoding cleared 0x8002 GroupBlossomImageV1: {e}")
                        })?;
                    component_updates.push(AppComponentData {
                        component_id: GROUP_BLOSSOM_IMAGE_COMPONENT_ID,
                        data: encoded,
                    });
                }
            }
        }

        if let Some(endpoints) = blossom_endpoints {
            let mut clean: Vec<String> = Vec::new();
            for ep in endpoints {
                let trimmed = ep.trim().trim_end_matches('/').to_string();
                if trimmed.is_empty() {
                    continue;
                }
                if !trimmed.starts_with("https://")
                    || !nostrblue_protocol::validation::is_public_media_url(&trimmed)
                {
                    return Err(format!(
                        "invalid 0x800b group Blossom endpoint (must be public https://): {trimmed}"
                    ));
                }
                if !clean
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(&trimmed))
                {
                    clean.push(trimmed);
                }
            }
            let policy = EncryptedMediaPolicyV2::blossom_default(clean)
                .map_err(|e| format!("invalid 0x800b EncryptedMediaPolicyV2: {e}"))?;
            let encoded = encode_encrypted_media_policy_v2(&policy)
                .map_err(|e| format!("failed encoding 0x800b EncryptedMediaPolicyV2: {e}"))?;
            component_updates.push(AppComponentData {
                component_id: GROUP_ENCRYPTED_MEDIA_V2_COMPONENT_ID,
                data: encoded,
            });
        }

        // If profile name/description changed alongside component updates, encode 0x8001 into
        // the same atomic UpdateAppComponents commit; otherwise use UpdateGroupData.
        let send_res = if !component_updates.is_empty() {
            if name.is_some() || description.is_some() {
                let current = self
                    .storage
                    .get_group(&gid)
                    .map_err(|e| format!("unknown group: {e}"))?;
                let new_name = name.unwrap_or(current.name);
                let new_desc = description.unwrap_or(current.description);
                let encoded = cgka_traits::app_components::encode_group_profile_v1(
                    &cgka_traits::app_components::GroupProfileV1 {
                        name: new_name,
                        description: new_desc,
                    },
                )
                .map_err(|e| format!("failed encoding 0x8001 GroupProfileV1: {e}"))?;
                component_updates.push(AppComponentData {
                    component_id: cgka_traits::app_components::GROUP_PROFILE_COMPONENT_ID,
                    data: encoded,
                });
            }
            self.engine_mut()?
                .send(SendIntent::UpdateAppComponents {
                    group_id: gid.clone(),
                    updates: component_updates,
                })
                .map_err(|e| format!("UpdateAppComponents failed: {e}"))?
        } else {
            self.engine_mut()?
                .send(SendIntent::UpdateGroupData {
                    group_id: gid.clone(),
                    name,
                    description,
                })
                .map_err(|e| format!("UpdateGroupData failed: {e}"))?
        };

        self.send_result_to_staged_commit(&gid, send_res, now_secs)
    }


    pub fn leave_group(
        &mut self,
        mls_group_id_hex: &str,
        step_down_if_admin: bool,
        now_secs: u64,
    ) -> Result<MarmotStagedCommitResult, String> {
        self.last_known_now_secs = now_secs;
        let gid = parse_group_id(mls_group_id_hex)?;
        let intent = if step_down_if_admin {
            SendIntent::StepDownAndLeave {
                group_id: gid.clone(),
            }
        } else {
            SendIntent::Leave {
                group_id: gid.clone(),
            }
        };
        let send_res = self
            .engine_mut()?
            .send(intent)
            .map_err(|e| format!("leave group failed: {e}"))?;
        let effective_res = if matches!(send_res, SendResult::LeaveRequested { .. }) {
            let released = self
                .engine_mut()?
                .advance_convergence(&gid)
                .map_err(|e| format!("advance_convergence after Leave failed: {e}"))?;
            released
                .into_iter()
                .find(|r| {
                    matches!(
                        r,
                        SendResult::GroupEvolution { .. } | SendResult::Proposal { .. }
                    )
                })
                .unwrap_or(send_res)
        } else {
            send_res
        };
        self.send_result_to_staged_commit(&gid, effective_res, now_secs)
    }

    pub fn forget_local_group(
        &mut self,
        mls_group_id_hex: &str,
        now_secs: u64,
    ) -> Result<MarmotMutationResult, String> {
        self.last_known_now_secs = now_secs;
        let gid = parse_group_id(mls_group_id_hex)?;
        self.engine_mut()?
            .forget_group_local(&gid)
            .map_err(|e| format!("forget_group_local failed: {e}"))?;
        self.mark_key_packages_due_for_immediate_rotation(now_secs);
        let effects = self.drain_effects(now_secs)?;
        let groups = Some(self.list_groups());
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
        Ok(MarmotMutationResult {
            identity_pubkey_hex: self.pubkey_hex.clone(),
            groups,
            pending_welcomes: Some(self.list_pending_welcomes()),
            partition_ops,
            effects,
        })
    }
    // -----------------------------------------------------------------------
    // 0x8002 Encrypted Group Avatars (marmot-group-image-v1)
    // -----------------------------------------------------------------------

    pub fn prepare_group_avatar(
        plaintext_b64: &str,
        media_type: &str,
    ) -> Result<MarmotPreparedGroupAvatar, String> {
        let raw_plaintext = BASE64_STANDARD
            .decode(plaintext_b64.as_bytes())
            .map_err(|e| format!("invalid avatar base64: {e}"))?;
        if raw_plaintext.is_empty() || raw_plaintext.len() > MAX_GROUP_IMAGE_BYTES {
            return Err(format!(
                "group avatar must be 1..={MAX_GROUP_IMAGE_BYTES} bytes"
            ));
        }
        let canonical = canonicalize_marmot_media_type(media_type)
            .map_err(|e| format!("invalid avatar media type: {e}"))?;
        if !matches!(
            canonical.as_str(),
            "image/png" | "image/jpeg" | "image/gif" | "image/webp"
        ) {
            return Err(format!("unsupported avatar media type `{canonical}`"));
        }
        // Strip identifying metadata (EXIF/XMP/IPTC/tEXt/comments) and enforce
        // strict magic-byte MIME parity + 4096px / 16.7M pixel bounds before encryption.
        let plaintext = nostrblue_protocol::media_strip::strip_media_metadata_strict(
            &raw_plaintext,
            &canonical,
            false,
        )?;
        let _ = nostrblue_protocol::media_strip::validate_and_sniff_avatar_image(
            &plaintext,
            &canonical,
        )?;

        let mut content_key = Zeroizing::new([0u8; 32]);
        getrandom::getrandom(content_key.as_mut())
            .map_err(|e| format!("OS entropy failed for avatar key: {e}"))?;
        let mut nonce = [0u8; 12];
        getrandom::getrandom(&mut nonce)
            .map_err(|e| format!("OS entropy failed for avatar nonce: {e}"))?;

        let mut aad = Vec::with_capacity(GROUP_IMAGE_VERSION.len() + 1 + canonical.len());
        aad.extend_from_slice(GROUP_IMAGE_VERSION.as_bytes());
        aad.push(0);
        aad.extend_from_slice(canonical.as_bytes());

        let cipher = ChaCha20Poly1305::new_from_slice(content_key.as_ref())
            .map_err(|_| "invalid avatar cipher key".to_string())?;
        let encrypted = cipher
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: &plaintext,
                    aad: &aad,
                },
            )
            .map_err(|_| "group avatar encryption failed".to_string())?;
        let image_hash_hex = hex::encode(Sha256::digest(&encrypted));

        let upload_keys = Keys::generate();
        let upload_secret = Zeroizing::new(upload_keys.secret_key().to_secret_bytes());

        Ok(MarmotPreparedGroupAvatar {
            ciphertext_b64: BASE64_STANDARD.encode(&encrypted),
            image_hash_hex,
            image_key_hex: hex::encode(content_key.as_ref()),
            image_nonce_hex: hex::encode(nonce),
            image_upload_key_hex: hex::encode(upload_secret.as_ref()),
            media_type: canonical,
        })
    }

    pub fn decrypt_group_avatar(
        &self,
        mls_group_id_hex: &str,
        ciphertext_b64: &str,
    ) -> Result<(String, String), String> {
        let gid = parse_group_id(mls_group_id_hex)?;
        let raw = self
            .engine()?
            .app_component(&gid, GROUP_BLOSSOM_IMAGE_COMPONENT_ID)
            .map_err(|e| format!("failed reading 0x8002 avatar component: {e}"))?
            .ok_or_else(|| "group has no 0x8002 encrypted avatar".to_string())?;
        let img = decode_group_blossom_image_v1(&raw)
            .map_err(|e| format!("invalid 0x8002 avatar component: {e}"))?;
        let ciphertext = BASE64_STANDARD
            .decode(ciphertext_b64.as_bytes())
            .map_err(|e| format!("invalid avatar ciphertext base64: {e}"))?;

        let actual_hash: [u8; 32] = Sha256::digest(&ciphertext).into();
        if img.image_hash.as_slice() != actual_hash {
            return Err("encrypted group avatar SHA-256 hash mismatch".to_string());
        }
        let canonical = canonicalize_marmot_media_type(&img.media_type)
            .map_err(|e| format!("invalid stored avatar media type: {e}"))?;
        let mut aad = Vec::with_capacity(GROUP_IMAGE_VERSION.len() + 1 + canonical.len());
        aad.extend_from_slice(GROUP_IMAGE_VERSION.as_bytes());
        aad.push(0);
        aad.extend_from_slice(canonical.as_bytes());

        let cipher = ChaCha20Poly1305::new_from_slice(&img.image_key)
            .map_err(|_| "invalid stored avatar key".to_string())?;
        let plaintext = cipher
            .decrypt(
                Nonce::from_slice(&img.image_nonce),
                Payload {
                    msg: &ciphertext,
                    aad: &aad,
                },
            )
            .map_err(|_| "group avatar decryption failed".to_string())?;
        // Verify decrypted avatar magic bytes and dimension/pixel bounds before
        // handing untrusted remote pixels to the UI layer.
        let (_, _, verified_mime) =
            nostrblue_protocol::media_strip::validate_and_sniff_avatar_image(
                &plaintext,
                &canonical,
            )?;
        Ok((BASE64_STANDARD.encode(&plaintext), verified_mime.to_string()))
    }

    // -----------------------------------------------------------------------
    // Diagnostics & capability upgrades
    // -----------------------------------------------------------------------

    pub fn get_group_diagnostics(
        &mut self,
        mls_group_id_hex: &str,
    ) -> Result<MarmotDiagnosticsSnapshot, String> {
        let gid = parse_group_id(mls_group_id_hex)?;
        let summary = self.extract_group_summary(&gid)?;
        let group = self
            .storage
            .get_group(&gid)
            .map_err(|e| format!("unknown group: {e}"))?;
        let engine = self.engine_mut()?;

        let upgradeable = engine.upgradeable_capabilities(&gid).ok();
        let own_leaf_index = engine.own_leaf_index(&gid).ok();
        let leaf_count = engine
            .members(&gid)
            .map(|m| m.len())
            .unwrap_or(group.members.len());
        let convergence_delay_ms = engine
            .prepare_convergence_cutoff_delay_ms(&gid)
            .ok()
            .flatten();
        let has_deferred_peels = self
            .storage
            .list_messages(&gid, EpochId(0))
            .map(|rows| {
                rows.iter().any(|r| {
                    matches!(
                        r.state,
                        cgka_traits::message::MessageState::PeelDeferred
                    )
                })
            })
            .unwrap_or(false);

        Ok(MarmotDiagnosticsSnapshot {
            mls_group_id_hex: summary.mls_group_id_hex,
            nostr_group_id_hex: summary.nostr_group_id_hex,
            past_nostr_group_ids: summary.past_nostr_group_ids,
            epoch: summary.epoch,
            ciphersuite: summary.ciphersuite,
            ciphersuite_name: ciphersuite_display_name(summary.ciphersuite),
            is_post_quantum: summary.is_post_quantum,
            required_extensions: group
                .required_capabilities
                .extensions
                .into_iter()
                .collect(),
            required_proposals: group
                .required_capabilities
                .proposals
                .into_iter()
                .collect(),
            required_app_components: group
                .required_capabilities
                .app_components
                .ids
                .into_iter()
                .collect(),
            upgradeable_extensions: upgradeable
                .as_ref()
                .map(|u| u.extensions.iter().copied().collect())
                .unwrap_or_default(),
            upgradeable_proposals: upgradeable
                .as_ref()
                .map(|u| u.proposals.iter().copied().collect())
                .unwrap_or_default(),
            upgradeable_app_components: upgradeable
                .map(|u| u.app_components.ids.into_iter().collect())
                .unwrap_or_default(),
            own_leaf_index,
            member_count: summary.members.len(),
            leaf_count,
            has_pending_commit: summary.has_pending_commit,
            has_deferred_peels,
            convergence_delay_ms,
            quarantined_reason: summary.quarantined_reason,
            can_reinit_to_pq: summary.can_reinit_to_pq,
        })
    }

    pub fn upgrade_group_capabilities(
        &mut self,
        mls_group_id_hex: &str,
    ) -> Result<MarmotStagedCommitResult, String> {
        let gid = parse_group_id(mls_group_id_hex)?;
        self.ensure_group_accepted(&gid, "UpgradeGroupCapabilities")?;
        let send_res = self
            .engine_mut()?
            .upgrade_group_capabilities(&gid)
            .map_err(|e| format!("upgrade_group_capabilities failed: {e}"))?;
        self.send_result_to_staged_commit(&gid, send_res, self.last_known_now_secs)
    }

}
