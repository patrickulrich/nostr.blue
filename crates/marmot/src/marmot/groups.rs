use super::*;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use nostr::event::{Event, EventBuilder, FinalizeUnsignedEvent, Kind, Tag};
use nostr::key::PublicKey;
use nostr::types::Timestamp;
use openmls::component::ComponentData;
use openmls::extensions::{
    AppDataDictionary, AppDataDictionaryExtension, Extension, ExtensionType, Extensions,
    RequiredCapabilitiesExtension,
};
use openmls::group::{
    GroupContext, MlsGroup, MlsGroupCreateConfig, StagedCommit, PURE_PLAINTEXT_WIRE_FORMAT_POLICY,
};
use openmls::messages::proposals::AppDataUpdateProposal;
use openmls::prelude::{
    BasicCredential, Credential, CredentialType, GroupId, LeafNode, LeafNodeIndex, Proposal,
    ProposalOrRefType, ProposalType, QueuedProposal, Sender, SenderRatchetConfiguration,
};
use openmls_traits::random::OpenMlsRand;
use openmls_traits::OpenMlsProvider;
use std::collections::BTreeSet;
use tls_codec::Serialize as TlsSerializeTrait;

impl MarmotEngine {
    /// Create a new current-profile Marmot MLS group with the local identity as
    /// founding admin (`AppDataDictionary` `0x0006` + `RequiredCapabilities` +
    /// `PURE_PLAINTEXT_WIRE_FORMAT_POLICY`).
    pub fn create_group(
        &mut self,
        name: String,
        description: String,
        relays: Vec<String>,
        extra_admins: Vec<String>,
    ) -> Result<MarmotGroupSummary, String> {
        let canonical_relays = canonicalize_routing_relays(&relays)?;

        let mut nostr_group_id = [0u8; 32];
        let rand_bytes = self
            .provider
            .rand()
            .random_vec(32)
            .map_err(|e| format!("generate nostr_group_id: {e:?}"))?;
        nostr_group_id.copy_from_slice(&rand_bytes);

        let mut admin_bytes: Vec<[u8; 32]> = vec![self.identity_pubkey_bytes];
        for admin in extra_admins {
            if let Ok(pk) = PublicKey::parse(admin.trim()) {
                let bytes = pk.to_bytes();
                if !admin_bytes.contains(&bytes) {
                    admin_bytes.push(bytes);
                }
            }
        }
        admin_bytes.sort();
        admin_bytes.dedup();
        let admin_pubkeys: Vec<String> = admin_bytes.iter().map(hex::encode).collect();

        let required_components: BTreeSet<u16> =
            REQUIRED_GROUP_APP_COMPONENTS.iter().copied().collect();
        let mut dict = AppDataDictionary::new();
        dict.insert(
            COMP_APP_COMPONENTS,
            encode_components_list(&required_components),
        );
        dict.insert(
            COMP_GROUP_PROFILE,
            encode_group_profile_v1(&name, &description)?,
        );
        dict.insert(COMP_GROUP_ADMIN_POLICY, encode_admin_policy_v1(&admin_bytes)?);
        dict.insert(
            COMP_NOSTR_ROUTING,
            encode_nostr_routing_v1(nostr_group_id, &canonical_relays)?,
        );
        dict.insert(
            COMP_GROUP_LIFECYCLE,
            encode_group_lifecycle_v1(GroupLifecycle::Active),
        );

        let req_caps = RequiredCapabilitiesExtension::new(
            &[ExtensionType::AppDataDictionary],
            &[ProposalType::AppDataUpdate, ProposalType::SelfRemove],
            &[CredentialType::Basic],
        );
        let gc_extensions = Extensions::from_vec(vec![
            Extension::RequiredCapabilities(req_caps),
            Extension::AppDataDictionary(AppDataDictionaryExtension::new(dict)),
        ])
        .map_err(|e| format!("build GroupContext extensions: {e:?}"))?;

        let leaf_exts = self.leaf_node_extensions()?;
        let create_config = MlsGroupCreateConfig::builder()
            .ciphersuite(DEFAULT_CIPHERSUITE)
            .capabilities(Self::marmot_capabilities())
            .with_leaf_node_extensions(leaf_exts)
            .map_err(|e| format!("set leaf extensions on group config: {e:?}"))?
            .wire_format_policy(PURE_PLAINTEXT_WIRE_FORMAT_POLICY)
            .max_past_epochs(DEFAULT_MAX_PAST_EPOCHS)
            .with_group_context_extensions(gc_extensions)
            .use_ratchet_tree_extension(true)
            .sender_ratchet_configuration(SenderRatchetConfiguration::new(
                DEFAULT_OUT_OF_ORDER_TOLERANCE,
                DEFAULT_MAX_FORWARD_DISTANCE,
            ))
            .build();

        let group = MlsGroup::new(
            &self.provider,
            &self.signer,
            &create_config,
            self.credential_with_key.clone(),
        )
        .map_err(|e| format!("create MLS group: {e:?}"))?;

        let mls_group_id_hex = hex::encode(group.group_id().as_slice());
        let group_data = MarmotGroupData {
            version: GROUP_DATA_VERSION,
            nostr_group_id,
            name,
            description,
            admin_pubkeys,
            relays: canonical_relays,
            lifecycle: GroupLifecycle::Active,
            encrypted_media_v2: true,
        };
        self.record_epoch_exporters(&mls_group_id_hex, &group);
        self.capture_epoch_anchor(&mls_group_id_hex, &group, &group_data);
        self.group_index.insert(mls_group_id_hex.clone(), group_data);
        self.rebuild_nostr_route_index();
        self.group_summary(&mls_group_id_hex)
    }

    /// Stage adding a peer to an existing MLS group WITHOUT merging the pending
    /// commit locally.
    ///
    /// Callers MUST publish `commit_event_445` to group relays and confirm ≥1
    /// relay `OK` before calling [`Self::commit_pending`]; if publishing fails,
    /// call [`Self::abort_pending_commit`] to keep local state consistent.
    pub fn stage_add_member(
        &mut self,
        mls_group_id_hex: &str,
        peer_kp_event: &Event,
        now_secs: u64,
    ) -> Result<AddMemberBundle, String> {
        let (peer_kp, _kp_ref_hex) = self.parse_and_validate_key_package(peer_kp_event)?;
        let invited_pubkey_hex = peer_kp_event.pubkey.to_hex();

        let group_data = self
            .group_index
            .get(mls_group_id_hex)
            .cloned()
            .ok_or_else(|| format!("unknown MLS group {mls_group_id_hex}"))?;
        self.ensure_local_is_admin(&group_data)?;
        if group_data.lifecycle == GroupLifecycle::Disbanded {
            return Err("cannot add members to a disbanded group".into());
        }

        let mut group = self.load_group(mls_group_id_hex)?;
        let pre_commit_key = self.export_group_event_key(&group)?;
        let target_epoch = group.epoch().as_u64() + 1;

        let commit_bundle = group
            .commit_builder()
            .propose_adds([peer_kp])
            .force_self_update(true)
            .load_psks(self.provider.storage())
            .map_err(|e| format!("load PSKs for add_member commit: {e:?}"))?
            .build(
                self.provider.rand(),
                self.provider.crypto(),
                &self.signer,
                // Commit ONLY our newly proposed Add(s); never blindly sweep
                // queued proposals from the proposal store.
                |qp| qp.proposal_or_ref_type() == ProposalOrRefType::Proposal,
            )
            .map_err(|e| format!("MLS add_members build failed: {e:?}"))?
            .stage_commit(&self.provider)
            .map_err(|e| format!("MLS add_members stage failed: {e:?}"))?;

        let welcome_out = commit_bundle
            .to_welcome_msg()
            .ok_or_else(|| "MLS add_member commit did not produce a Welcome message".to_string())?;
        let (commit_out, _welcome, _group_info) = commit_bundle.into_contents();

        let commit_bytes = commit_out
            .tls_serialize_detached()
            .map_err(|e| format!("serialize MLS commit: {e}"))?;
        self.staged_commit_meta.insert(
            mls_group_id_hex.to_string(),
            (
                convergence::CommitOrderingPriority::Privileged,
                convergence::commit_wire_digest(&commit_bytes),
            ),
        );
        let commit_event_445 = self.seal_kind_445(
            &group_data.nostr_group_id_hex(),
            &pre_commit_key,
            &commit_bytes,
            now_secs,
        )?;

        let welcome_bytes = welcome_out
            .tls_serialize_detached()
            .map_err(|e| format!("serialize MLS welcome: {e}"))?;
        let welcome_b64 = BASE64_STANDARD.encode(&welcome_bytes);

        // Strict MIP-02 / inbox_sealer rule: published KP Welcome carries ONLY
        // `["e", kp_event_id]` (NEVER `i` alongside `e`, NEVER `encoding`) plus
        // required `["relays", ...]`.
        let welcome_tags = vec![
            Tag::custom("e", [peer_kp_event.id.to_hex()]),
            Tag::custom("relays", group_data.relays.clone()),
        ];

        let sender_pk = PublicKey::from_slice(&self.identity_pubkey_bytes)
            .map_err(|e| format!("parse local pubkey: {e}"))?;
        let mut welcome_rumor_444 =
            EventBuilder::new(Kind::Custom(KIND_WELCOME_RUMOR), welcome_b64)
                .tags(welcome_tags)
                .custom_created_at(Timestamp::from(now_secs))
                .finalize_unsigned(sender_pk);
        welcome_rumor_444.ensure_id();

        Ok(AddMemberBundle {
            commit_event_445,
            welcome_rumor_444,
            invited_pubkey_hex,
            new_epoch: target_epoch,
        })
    }

    /// Convenience helper (primarily for tests) that stages AND immediately merges
    /// an add-member commit. Production code should use [`Self::stage_add_member`]
    /// + relay publish confirmation + [`Self::commit_pending`].
    pub fn add_member(
        &mut self,
        mls_group_id_hex: &str,
        peer_kp_event: &Event,
        now_secs: u64,
    ) -> Result<AddMemberBundle, String> {
        let bundle = self.stage_add_member(mls_group_id_hex, peer_kp_event, now_secs)?;
        self.commit_pending(mls_group_id_hex)?;
        Ok(bundle)
    }

    /// Merge a previously staged pending commit AFTER relays confirm acceptance.
    pub fn commit_pending(&mut self, mls_group_id_hex: &str) -> Result<MarmotGroupSummary, String> {
        let prev_data = self.group_index.get(mls_group_id_hex).cloned();
        let prev_nostr_id = prev_data.as_ref().map(MarmotGroupData::nostr_group_id_hex);
        let mut group = self.load_group(mls_group_id_hex)?;
        let parent_epoch = group.epoch().as_u64();
        let gid_bytes = group.group_id().as_slice().to_vec();
        self.record_epoch_exporters(mls_group_id_hex, &group);
        if let Some(ref prev) = prev_data {
            self.capture_epoch_anchor(mls_group_id_hex, &group, prev);
        }
        group
            .merge_pending_commit(&self.provider)
            .map_err(|e| format!("merge pending MLS commit: {e:?}"))?;
        let new_epoch = group.epoch().as_u64();
        self.record_epoch_exporters(mls_group_id_hex, &group);
        let updated_opt = extract_group_data_from_group(&group).ok();
        if let Some(ref updated) = updated_opt {
            if let Some(old_h) = prev_nostr_id
                && updated.nostr_group_id_hex() != old_h
            {
                self.record_rotated_nostr_route(mls_group_id_hex, new_epoch, old_h);
            } else {
                self.prune_past_nostr_routes(mls_group_id_hex, new_epoch);
            }
            self.group_index
                .insert(mls_group_id_hex.to_string(), updated.clone());
            self.rebuild_nostr_route_index();
        }
        let (priority, commit_digest) = self
            .staged_commit_meta
            .remove(mls_group_id_hex)
            .unwrap_or((convergence::CommitOrderingPriority::Ordinary, [0u8; 32]));
        let own_checkpoint = updated_opt
            .as_ref()
            .or(prev_data.as_ref())
            .and_then(|gd| {
                convergence::capture_group_anchor(&self.provider, &gid_bytes, new_epoch, gd.clone())
                    .ok()
            });
        let conv = self
            .convergence
            .entry(mls_group_id_hex.to_string())
            .or_default();
        // Executing our own commit rotates our leaf/sender ratchet cleanly.
        conv.require_replay_rotation = false;
        conv.record_active_step(convergence::CommitStepRecord {
            parent_epoch,
            tip_epoch: new_epoch,
            priority,
            committer_pubkey: self.identity_pubkey_bytes,
            commit_digest,
            is_own_commit: true,
            own_commit_checkpoint: own_checkpoint,
        });
        self.group_summary(mls_group_id_hex)
    }

    /// Roll back a staged pending commit when relay publishing fails so local
    /// epoch state never diverges from the group.
    pub fn abort_pending_commit(&mut self, mls_group_id_hex: &str) -> Result<(), String> {
        self.staged_commit_meta.remove(mls_group_id_hex);
        let mut group = self.load_group(mls_group_id_hex)?;
        group
            .clear_pending_commit(self.provider.storage())
            .map_err(|e| format!("clear pending MLS commit: {e:?}"))
    }


    /// Stage an MLS SelfUpdate commit (post-compromise security key rotation)
    /// without merging locally until relays confirm `OK`.
    pub fn stage_self_update(
        &mut self,
        mls_group_id_hex: &str,
        now_secs: u64,
    ) -> Result<(Event, u64), String> {
        let group_data = self
            .group_index
            .get(mls_group_id_hex)
            .cloned()
            .ok_or_else(|| format!("unknown MLS group {mls_group_id_hex}"))?;
        let mut group = self.load_group(mls_group_id_hex)?;
        let pre_commit_key = self.export_group_event_key(&group)?;
        let target_epoch = group.epoch().as_u64() + 1;

        // Pure leaf rotation: do NOT consume the proposal store so queued
        // proposals are never silently swept into a PCS key rotation.
        let commit_bundle = group
            .commit_builder()
            .consume_proposal_store(false)
            .force_self_update(true)
            .load_psks(self.provider.storage())
            .map_err(|e| format!("load PSKs for self_update commit: {e:?}"))?
            .build(
                self.provider.rand(),
                self.provider.crypto(),
                &self.signer,
                |_| true,
            )
            .map_err(|e| format!("MLS self_update build failed: {e:?}"))?
            .stage_commit(&self.provider)
            .map_err(|e| format!("MLS self_update stage failed: {e:?}"))?;

        let commit_bytes = commit_bundle
            .into_commit()
            .tls_serialize_detached()
            .map_err(|e| format!("serialize self_update commit: {e}"))?;
        self.staged_commit_meta.insert(
            mls_group_id_hex.to_string(),
            (
                convergence::CommitOrderingPriority::Ordinary,
                convergence::commit_wire_digest(&commit_bytes),
            ),
        );
        let event = self.seal_kind_445(
            &group_data.nostr_group_id_hex(),
            &pre_commit_key,
            &commit_bytes,
            now_secs,
        )?;
        Ok((event, target_epoch))
    }

    /// Convenience wrapper that stages and immediately merges `self_update`.
    pub fn self_update(
        &mut self,
        mls_group_id_hex: &str,
        now_secs: u64,
    ) -> Result<(Event, u64), String> {
        let (event, epoch) = self.stage_self_update(mls_group_id_hex, now_secs)?;
        self.commit_pending(mls_group_id_hex)?;
        Ok((event, epoch))
    }

    /// Stage removing ALL MLS leaves belonging to `target_pubkey_hex` (admin-only).
    /// Also strips `target_pubkey_hex` from `admin_pubkeys` if present (refusing
    /// to deplete the last remaining admin).
    pub fn stage_remove_member(
        &mut self,
        mls_group_id_hex: &str,
        target_pubkey_hex: &str,
        now_secs: u64,
    ) -> Result<(Event, u64), String> {
        let target_hex = PublicKey::parse(target_pubkey_hex.trim())
            .map_err(|e| format!("invalid member pubkey: {e}"))?
            .to_hex();
        if target_hex == self.identity_pubkey_hex {
            return Err("use leave_group to remove yourself from a group".into());
        }
        let group_data = self
            .group_index
            .get(mls_group_id_hex)
            .cloned()
            .ok_or_else(|| format!("unknown MLS group {mls_group_id_hex}"))?;
        self.ensure_local_is_admin(&group_data)?;

        let mut group = self.load_group(mls_group_id_hex)?;
        let leaf_indices: Vec<LeafNodeIndex> = group
            .members()
            .filter_map(|m| {
                let id = extract_basic_credential_identity(&m.credential).ok()?;
                id.eq_ignore_ascii_case(&target_hex).then_some(m.index)
            })
            .collect();
        if leaf_indices.is_empty() {
            return Err(format!("member {target_hex} is not in this group"));
        }

        let remaining_admins: Vec<[u8; 32]> = group_data
            .admin_pubkeys
            .iter()
            .filter(|a| !a.eq_ignore_ascii_case(&target_hex))
            .filter_map(|a| PublicKey::parse(a).ok().map(|p| p.to_bytes()))
            .collect();
        if remaining_admins.is_empty() {
            return Err("cannot remove the last group admin".into());
        }

        let pre_commit_key = self.export_group_event_key(&group)?;
        let target_epoch = group.epoch().as_u64() + 1;
        let own_leaf = group.own_leaf_index();
        let member_pks = snapshot_member_pubkeys(&group);

        let mut proposals: Vec<Proposal> = Vec::new();
        let mut app_updates: Vec<(u16, Vec<u8>)> = Vec::new();
        if group_data
            .admin_pubkeys
            .iter()
            .any(|a| a.eq_ignore_ascii_case(&target_hex))
            && group.extensions().app_data_dictionary().is_some()
        {
            let encoded_admins = encode_admin_policy_v1(&remaining_admins)?;
            proposals.push(Proposal::AppDataUpdate(Box::new(
                AppDataUpdateProposal::update(COMP_GROUP_ADMIN_POLICY, encoded_admins.clone()),
            )));
            app_updates.push((COMP_GROUP_ADMIN_POLICY, encoded_admins));
        }

        let mut builder = group
            .commit_builder()
            .propose_removals(leaf_indices)
            .add_proposals(proposals)
            .load_psks(self.provider.storage())
            .map_err(|e| format!("load PSKs for remove commit: {e:?}"))?;
        if !app_updates.is_empty() {
            let mut updater = builder.app_data_dictionary_updater();
            for (cid, bytes) in app_updates {
                updater.set(ComponentData::from_parts(cid, bytes.into()));
            }
            let changes = updater.changes();
            builder.with_app_data_dictionary_updates(changes);
        }
        let committable_filter = |qp: &QueuedProposal| {
            allow_safe_proposal_for_commit(&member_pks, &group_data, own_leaf, qp)
        };
        let commit_bundle = builder
            .build(
                self.provider.rand(),
                self.provider.crypto(),
                &self.signer,
                committable_filter,
            )
            .map_err(|e| format!("build remove commit: {e:?}"))?
            .stage_commit(&self.provider)
            .map_err(|e| format!("stage remove commit: {e:?}"))?;

        let commit_bytes = commit_bundle
            .into_commit()
            .tls_serialize_detached()
            .map_err(|e| format!("serialize remove commit: {e}"))?;
        self.staged_commit_meta.insert(
            mls_group_id_hex.to_string(),
            (
                convergence::CommitOrderingPriority::Privileged,
                convergence::commit_wire_digest(&commit_bytes),
            ),
        );
        let event = self.seal_kind_445(
            &group_data.nostr_group_id_hex(),
            &pre_commit_key,
            &commit_bytes,
            now_secs,
        )?;
        Ok((event, target_epoch))
    }

    /// Stage an admin `AppDataUpdate` commit updating group name, description,
    /// relays, admin policy, or lifecycle (`Disbanded`).
    #[allow(clippy::too_many_arguments)]
    pub fn stage_update_group_metadata(
        &mut self,
        mls_group_id_hex: &str,
        name: Option<String>,
        description: Option<String>,
        relays: Option<Vec<String>>,
        admin_pubkeys: Option<Vec<String>>,
        disband: bool,
        now_secs: u64,
    ) -> Result<(Event, u64), String> {
        let group_data = self
            .group_index
            .get(mls_group_id_hex)
            .cloned()
            .ok_or_else(|| format!("unknown MLS group {mls_group_id_hex}"))?;
        self.ensure_local_is_admin(&group_data)?;
        if group_data.lifecycle == GroupLifecycle::Disbanded {
            return Err("disbanded groups cannot be modified".into());
        }

        let mut group = self.load_group(mls_group_id_hex)?;
        if group.extensions().app_data_dictionary().is_none() {
            return Err("legacy 0xF2EE groups do not support AppDataUpdate metadata edits".into());
        }

        if disband
            && (name.is_some()
                || description.is_some()
                || relays.is_some()
                || admin_pubkeys.is_some())
        {
            return Err("disband commit must not bundle other metadata edits".into());
        }

        let mut proposals = Vec::new();
        let mut app_updates: Vec<(u16, Vec<u8>)> = Vec::new();
        let mut disband_removals: Vec<LeafNodeIndex> = Vec::new();
        let own_leaf = group.own_leaf_index();

        if disband {
            // MDK-compliant atomic Disband commit:
            // 1. Remove every other leaf inline.
            // 2. Narrow `0x8003` admin policy strictly to `[self]`.
            // 3. Set `0x800c` lifecycle to `Disbanded`.
            // 4. Include zero queued external proposals.
            disband_removals = group
                .members()
                .filter(|m| m.index != own_leaf)
                .map(|m| m.index)
                .collect();
            let encoded_self_admin = encode_admin_policy_v1(&[self.identity_pubkey_bytes])?;
            proposals.push(Proposal::AppDataUpdate(Box::new(
                AppDataUpdateProposal::update(COMP_GROUP_ADMIN_POLICY, encoded_self_admin.clone()),
            )));
            app_updates.push((COMP_GROUP_ADMIN_POLICY, encoded_self_admin));

            let encoded_lifecycle = encode_group_lifecycle_v1(GroupLifecycle::Disbanded);
            proposals.push(Proposal::AppDataUpdate(Box::new(
                AppDataUpdateProposal::update(COMP_GROUP_LIFECYCLE, encoded_lifecycle.clone()),
            )));
            app_updates.push((COMP_GROUP_LIFECYCLE, encoded_lifecycle));
        } else {
            if name.is_some() || description.is_some() {
                let new_name = name.unwrap_or_else(|| group_data.name.clone());
                let new_desc = description.unwrap_or_else(|| group_data.description.clone());
                let encoded = encode_group_profile_v1(&new_name, &new_desc)?;
                proposals.push(Proposal::AppDataUpdate(Box::new(
                    AppDataUpdateProposal::update(COMP_GROUP_PROFILE, encoded.clone()),
                )));
                app_updates.push((COMP_GROUP_PROFILE, encoded));
            }
            if let Some(new_relays) = relays {
                let encoded = encode_nostr_routing_v1(group_data.nostr_group_id, &new_relays)?;
                proposals.push(Proposal::AppDataUpdate(Box::new(
                    AppDataUpdateProposal::update(COMP_NOSTR_ROUTING, encoded.clone()),
                )));
                app_updates.push((COMP_NOSTR_ROUTING, encoded));
            }
            if let Some(new_admins) = admin_pubkeys {
                let mut admin_bytes = Vec::new();
                for a in new_admins {
                    let pk = PublicKey::parse(a.trim())
                        .map_err(|e| format!("invalid admin pubkey `{a}`: {e}"))?;
                    admin_bytes.push(pk.to_bytes());
                }
                let encoded = encode_admin_policy_v1(&admin_bytes)?;
                proposals.push(Proposal::AppDataUpdate(Box::new(
                    AppDataUpdateProposal::update(COMP_GROUP_ADMIN_POLICY, encoded.clone()),
                )));
                app_updates.push((COMP_GROUP_ADMIN_POLICY, encoded));
            }
        }
        if proposals.is_empty() {
            return Err("no group metadata changes requested".into());
        }

        let pre_commit_key = self.export_group_event_key(&group)?;
        let target_epoch = group.epoch().as_u64() + 1;
        let member_pks = snapshot_member_pubkeys(&group);
        let mut builder = group
            .commit_builder()
            .propose_removals(disband_removals)
            .add_proposals(proposals)
            .load_psks(self.provider.storage())
            .map_err(|e| format!("load PSKs for metadata commit: {e:?}"))?;
        let mut updater = builder.app_data_dictionary_updater();
        for (cid, bytes) in app_updates {
            updater.set(ComponentData::from_parts(cid, bytes.into()));
        }
        let changes = updater.changes();
        builder.with_app_data_dictionary_updates(changes);
        let committable_filter = |qp: &QueuedProposal| {
            if disband {
                qp.proposal_or_ref_type() == ProposalOrRefType::Proposal
            } else {
                allow_safe_proposal_for_commit(&member_pks, &group_data, own_leaf, qp)
            }
        };
        let commit_bundle = builder
            .build(
                self.provider.rand(),
                self.provider.crypto(),
                &self.signer,
                committable_filter,
            )
            .map_err(|e| format!("build metadata commit: {e:?}"))?
            .stage_commit(&self.provider)
            .map_err(|e| format!("stage metadata commit: {e:?}"))?;

        let commit_bytes = commit_bundle
            .into_commit()
            .tls_serialize_detached()
            .map_err(|e| format!("serialize metadata commit: {e}"))?;
        self.staged_commit_meta.insert(
            mls_group_id_hex.to_string(),
            (
                convergence::CommitOrderingPriority::Privileged,
                convergence::commit_wire_digest(&commit_bytes),
            ),
        );
        let event = self.seal_kind_445(
            &group_data.nostr_group_id_hex(),
            &pre_commit_key,
            &commit_bytes,
            now_secs,
        )?;
        Ok((event, target_epoch))
    }

    /// Create a `SelfRemove` proposal (`kind 445`) so a non-admin local device
    /// leaves the MLS group cleanly. Active admins must demote themselves first
    /// so `admin_pubkeys` never retains a departed member or becomes adminless.
    /// Call [`Self::forget_local_group`] after relay publish.
    pub fn create_self_remove(
        &mut self,
        mls_group_id_hex: &str,
        now_secs: u64,
    ) -> Result<Event, String> {
        let group_data = self
            .group_index
            .get(mls_group_id_hex)
            .cloned()
            .ok_or_else(|| format!("unknown MLS group {mls_group_id_hex}"))?;
        if is_admin_pubkey(&group_data, &self.identity_pubkey_hex) {
            return Err(
                "Active group admins must transfer or demote their admin role before leaving via SelfRemove"
                    .to_string(),
            );
        }
        let mut group = self.load_group(mls_group_id_hex)?;
        let exporter_key = self.export_group_event_key(&group)?;
        let msg_out = group
            .leave_group_via_self_remove(&self.provider, &self.signer)
            .map_err(|e| format!("MLS SelfRemove failed: {e:?}"))?;
        let bytes = msg_out
            .tls_serialize_detached()
            .map_err(|e| format!("serialize SelfRemove proposal: {e}"))?;
        self.seal_kind_445(&group_data.nostr_group_id_hex(), &exporter_key, &bytes, now_secs)
    }

    /// Return `true` if `mls_group_id_hex` has any queued pending proposals
    /// that this device is authorized to auto-commit (non-self, non-admin
    /// `SelfRemove` per RFC 9420 §12.2 & Marmot departure rules, or peer `Update`).
    pub fn has_committable_pending_proposals(&self, mls_group_id_hex: &str) -> bool {
        let Some(group_data) = self.group_index.get(mls_group_id_hex) else {
            return false;
        };
        if group_data.lifecycle == GroupLifecycle::Disbanded {
            return false;
        }
        let Ok(group) = self.load_group(mls_group_id_hex) else {
            return false;
        };
        let own_leaf = group.own_leaf_index();
        let member_pks = snapshot_member_pubkeys(&group);
        group
            .pending_proposals()
            .any(|qp| is_committable_queued_proposal(&member_pks, group_data, own_leaf, qp))
    }

    /// Stage a Commit flushing all authorized queued pending proposals
    /// (non-self non-admin `SelfRemove`s and peer `Update`s) so `create_message`
    /// is never wedged by `MlsGroupStateError::PendingProposal`.
    /// Returns `Ok(None)` when no committable proposals are pending.
    pub fn stage_commit_pending_proposals(
        &mut self,
        mls_group_id_hex: &str,
        now_secs: u64,
    ) -> Result<Option<(Event, u64)>, String> {
        if !self.has_committable_pending_proposals(mls_group_id_hex) {
            return Ok(None);
        }
        let group_data = self
            .group_index
            .get(mls_group_id_hex)
            .cloned()
            .ok_or_else(|| format!("unknown MLS group {mls_group_id_hex}"))?;
        let mut group = self.load_group(mls_group_id_hex)?;
        let pre_commit_key = self.export_group_event_key(&group)?;
        let target_epoch = group.epoch().as_u64() + 1;
        let own_leaf = group.own_leaf_index();
        let member_pks = snapshot_member_pubkeys(&group);
        let commit_bundle = group
            .commit_builder()
            .load_psks(self.provider.storage())
            .map_err(|e| format!("load PSKs for pending-proposal commit: {e:?}"))?
            .build(
                self.provider.rand(),
                self.provider.crypto(),
                &self.signer,
                |qp| is_committable_queued_proposal(&member_pks, &group_data, own_leaf, qp),
            )
            .map_err(|e| format!("build pending-proposal commit: {e:?}"))?
            .stage_commit(&self.provider)
            .map_err(|e| format!("stage pending-proposal commit: {e:?}"))?;

        let commit_bytes = commit_bundle
            .into_commit()
            .tls_serialize_detached()
            .map_err(|e| format!("serialize pending-proposal commit: {e}"))?;
        self.staged_commit_meta.insert(
            mls_group_id_hex.to_string(),
            (
                convergence::CommitOrderingPriority::Ordinary,
                convergence::commit_wire_digest(&commit_bytes),
            ),
        );
        let event = self.seal_kind_445(
            &group_data.nostr_group_id_hex(),
            &pre_commit_key,
            &commit_bytes,
            now_secs,
        )?;
        Ok(Some((event, target_epoch)))
    }

    /// Capture a per-group pre-commit storage anchor for bounded live commit rollback.
    pub(super) fn capture_epoch_anchor(
        &mut self,
        mls_group_id_hex: &str,
        group: &MlsGroup,
        group_data: &MarmotGroupData,
    ) {
        if let Ok(anchor) = convergence::capture_group_anchor(
            &self.provider,
            group.group_id().as_slice(),
            group.epoch().as_u64(),
            group_data.clone(),
        ) {
            self.convergence
                .entry(mls_group_id_hex.to_string())
                .or_default()
                .record_anchor(anchor);
        }
    }

    /// Remove a group from local state (used after leaving or on desync reset).
    pub fn forget_local_group(&mut self, mls_group_id_hex: &str) {
        self.group_index.remove(mls_group_id_hex);
        self.past_nostr_routes.remove(mls_group_id_hex);
        self.retained_group_event_keys.remove(mls_group_id_hex);
        self.retained_media_keys.remove(mls_group_id_hex);
        self.convergence.remove(mls_group_id_hex);
        self.staged_commit_meta.remove(mls_group_id_hex);
        self.rebuild_nostr_route_index();
        if let Ok(mut group) = self.load_group(mls_group_id_hex) {
            let _ = group.delete(self.provider.storage());
        }
    }


    /// Return `true` if any joined MLS group currently has an uncommitted
    /// staged pending commit (waiting for relay `OK`). Snapshots must not be
    /// persisted while a pending commit is uncommitted.
    pub fn has_any_pending_commit(&self) -> bool {
        self.group_index.keys().any(|gid| {
            self.load_group(gid)
                .is_ok_and(|g| g.pending_commit().is_some())
        })
    }


    /// List summaries of all active groups known to this engine.
    pub fn list_groups(&self) -> Vec<MarmotGroupSummary> {
        let mut out = Vec::with_capacity(self.group_index.len());
        for mls_group_id_hex in self.group_index.keys() {
            if let Ok(summary) = self.group_summary(mls_group_id_hex) {
                out.push(summary);
            }
        }
        out.sort_by(|a, b| {
            a.name
                .cmp(&b.name)
                .then(a.mls_group_id_hex.cmp(&b.mls_group_id_hex))
        });
        out
    }

    /// Return the summary of one group by its MLS group ID hex.
    pub fn group_summary(&self, mls_group_id_hex: &str) -> Result<MarmotGroupSummary, String> {
        let data = self
            .group_index
            .get(mls_group_id_hex)
            .ok_or_else(|| format!("unknown MLS group {mls_group_id_hex}"))?;
        let group = self.load_group(mls_group_id_hex)?;
        Ok(MarmotGroupSummary {
            mls_group_id_hex: mls_group_id_hex.to_string(),
            nostr_group_id_hex: data.nostr_group_id_hex(),
            name: data.name.clone(),
            description: data.description.clone(),
            admin_pubkeys: data.admin_pubkeys.clone(),
            relays: data.relays.clone(),
            epoch: group.epoch().as_u64(),
            members: collect_group_members(&group),
            lifecycle: data.lifecycle,
            encrypted_media_v2: data.encrypted_media_v2,
        })
    }

    pub(super) fn ensure_local_is_admin(&self, data: &MarmotGroupData) -> Result<(), String> {
        if data
            .admin_pubkeys
            .iter()
            .any(|a| a.eq_ignore_ascii_case(&self.identity_pubkey_hex))
        {
            Ok(())
        } else {
            Err("only group admins can perform this action".into())
        }
    }

    pub(super) fn load_group(&self, mls_group_id_hex: &str) -> Result<MlsGroup, String> {
        let bytes =
            hex::decode(mls_group_id_hex).map_err(|e| format!("invalid mls_group_id hex: {e}"))?;
        let gid = GroupId::from_slice(&bytes);
        MlsGroup::load(self.provider.storage(), &gid)
            .map_err(|e| format!("load MLS group: {e:?}"))?
            .ok_or_else(|| format!("MLS group {mls_group_id_hex} not found in keystore"))
    }

}

pub(super) fn extract_basic_credential_identity(credential: &Credential) -> Result<String, String> {
    let basic = BasicCredential::try_from(credential.clone())
        .map_err(|e| format!("MLS credential is not Basic: {e:?}"))?;
    let raw = basic.identity();
    if raw.len() == 32 {
        let pk = PublicKey::from_slice(raw)
            .map_err(|e| format!("invalid 32-byte BasicCredential pubkey: {e}"))?;
        return Ok(pk.to_hex());
    }
    if raw.len() == 64 {
        let s = std::str::from_utf8(raw)
            .map_err(|e| format!("legacy 64-byte BasicCredential is not UTF-8: {e}"))?;
        let pk = PublicKey::parse(s)
            .map_err(|e| format!("legacy 64-byte BasicCredential is not valid hex pubkey: {e}"))?;
        return Ok(pk.to_hex());
    }
    Err(format!(
        "MLS BasicCredential identity must be 32 raw bytes, got {} bytes",
        raw.len()
    ))
}

pub(super) fn is_admin_pubkey(data: &MarmotGroupData, pubkey_hex: &str) -> bool {
    data.admin_pubkeys
        .iter()
        .any(|a| a.eq_ignore_ascii_case(pubkey_hex))
}

pub(super) fn is_mandatory_group_component(component_id: u16) -> bool {
    matches!(
        component_id,
        COMP_APP_COMPONENTS
            | COMP_GROUP_PROFILE
            | COMP_GROUP_ADMIN_POLICY
            | COMP_NOSTR_ROUTING
            | COMP_ACCOUNT_IDENTITY_PROOF_V2
            | COMP_GROUP_LIFECYCLE
    )
}

pub(super) fn snapshot_member_pubkeys(group: &MlsGroup) -> HashMap<LeafNodeIndex, String> {
    group
        .members()
        .filter_map(|m| {
            let pk = extract_basic_credential_identity(&m.credential).ok()?;
            Some((m.index, pk))
        })
        .collect()
}

/// Whether a queued pending proposal in `proposal_store` is safe and authorized
/// for this device (`own_leaf`) to commit:
/// - `Proposal::SelfRemove`: strictly non-self (`leaver_idx != own_leaf`,
///   RFC 9420 §12.2) AND non-admin (`!admins.contains(leaver_pk)`, Marmot
///   member-departure policy).
/// - `Proposal::Update`: strictly peer-sent (`sender_idx != own_leaf`).
/// - All privileged proposals (`Add`, `Remove`, `AppDataUpdate`,
///   `GroupContextExtensions`, etc.) are NEVER swept from the proposal store.
pub(super) fn is_committable_queued_proposal(
    member_pks: &HashMap<LeafNodeIndex, String>,
    group_data: &MarmotGroupData,
    own_leaf: LeafNodeIndex,
    qp: &QueuedProposal,
) -> bool {
    if qp.proposal_or_ref_type() == ProposalOrRefType::Proposal {
        return false;
    }
    match qp.proposal() {
        Proposal::SelfRemove => {
            let Sender::Member(leaver_idx) = qp.sender() else {
                return false;
            };
            if *leaver_idx == own_leaf {
                return false;
            }
            let Some(leaver_pk) = member_pks.get(leaver_idx) else {
                return false;
            };
            !is_admin_pubkey(group_data, leaver_pk)
        }
        Proposal::Update(_) => {
            matches!(qp.sender(), Sender::Member(idx) if *idx != own_leaf)
        }
        _ => false,
    }
}

/// Allowlist predicate for admin commits (`stage_remove_member`,
/// `stage_update_group_metadata`): always accepts the caller's own inline
/// proposals plus safe committable queued proposals (`SelfRemove`/`Update`),
/// never blindly sweeping arbitrary queued privileged proposals.
pub(super) fn allow_safe_proposal_for_commit(
    member_pks: &HashMap<LeafNodeIndex, String>,
    group_data: &MarmotGroupData,
    own_leaf: LeafNodeIndex,
    qp: &QueuedProposal,
) -> bool {
    qp.proposal_or_ref_type() == ProposalOrRefType::Proposal
        || is_committable_queued_proposal(member_pks, group_data, own_leaf, qp)
}

pub(super) fn validate_required_capabilities_and_components(
    extensions: &Extensions<GroupContext>,
) -> Result<(), String> {
    if let Some(req_caps) = extensions.required_capabilities() {
        for ext_ty in req_caps.extension_types() {
            let supported = matches!(
                ext_ty,
                ExtensionType::ApplicationId
                    | ExtensionType::RatchetTree
                    | ExtensionType::RequiredCapabilities
                    | ExtensionType::ExternalPub
                    | ExtensionType::ExternalSenders
                    | ExtensionType::LastResort
                    | ExtensionType::AppDataDictionary
            );
            if !supported {
                return Err(format!(
                    "rejecting MLS group requiring unsupported extension {ext_ty:?}"
                ));
            }
        }
        for prop_ty in req_caps.proposal_types() {
            let supported = matches!(
                prop_ty,
                ProposalType::Add
                    | ProposalType::Update
                    | ProposalType::Remove
                    | ProposalType::PreSharedKey
                    | ProposalType::Reinit
                    | ProposalType::ExternalInit
                    | ProposalType::GroupContextExtensions
                    | ProposalType::AppDataUpdate
                    | ProposalType::SelfRemove
            );
            if !supported {
                return Err(format!(
                    "rejecting MLS group requiring unsupported proposal {prop_ty:?}"
                ));
            }
        }
        for cred_ty in req_caps.credential_types() {
            if *cred_ty != CredentialType::Basic {
                return Err(format!(
                    "rejecting MLS group requiring unsupported credential type {cred_ty:?}"
                ));
            }
        }
    }

    if let Some(app_dict_ext) = extensions.app_data_dictionary() {
        let dict = app_dict_ext.dictionary();
        if let Some(req_bytes) = dict.get(&COMP_APP_COMPONENTS) {
            let req_ids = decode_components_list(req_bytes)?;
            for cid in req_ids {
                let is_supported = cid == COMP_APP_COMPONENTS
                    || SUPPORTED_PRIVATE_APP_COMPONENTS.contains(&cid);
                if !is_supported {
                    return Err(format!(
                        "rejecting MLS group requiring unsupported app component 0x{cid:04x}"
                    ));
                }
                // Group-level required components must carry a dictionary entry
                // (leaf-only 0x8009 lives on LeafNodes, not GroupContext).
                let is_group_level = matches!(
                    cid,
                    COMP_GROUP_PROFILE
                        | COMP_GROUP_ADMIN_POLICY
                        | COMP_NOSTR_ROUTING
                        | COMP_ENCRYPTED_MEDIA_V1
                        | COMP_ENCRYPTED_MEDIA_V2
                        | COMP_GROUP_LIFECYCLE
                );
                if is_group_level && !dict.contains(&cid) {
                    return Err(format!(
                        "rejecting MLS group requiring 0x{cid:04x} without a matching AppDataDictionary entry"
                    ));
                }
            }
        }
    }
    Ok(())
}

pub(super) fn classify_group_profile(
    extensions: &Extensions<GroupContext>,
) -> Result<GroupProtocolProfile, String> {
    let has_current = extensions.app_data_dictionary().is_some();
    let has_legacy = extensions.unknown(MARMOT_GROUP_DATA_EXT_TYPE).is_some();
    match (has_current, has_legacy) {
        (true, true) => Err(
            "rejecting hybrid MLS group carrying both 0x0006 AppDataDictionary and legacy 0xF2EE"
                .to_string(),
        ),
        (true, false) => Ok(GroupProtocolProfile::Current),
        (false, true) => Ok(GroupProtocolProfile::Legacy),
        (false, false) => Err(
            "MLS group has neither 0x0006 AppDataDictionary nor legacy 0xF2EE GroupData".to_string(),
        ),
    }
}

pub(super) fn verify_leaf_account_identity_proof(
    leaf: &LeafNode,
    expected_profile: GroupProtocolProfile,
) -> Result<(), String> {
    let identity_hex = extract_basic_credential_identity(leaf.credential())?;
    let pk = PublicKey::parse(&identity_hex)
        .map_err(|e| format!("invalid pubkey `{identity_hex}` in MLS leaf: {e}"))?;
    let dict = leaf
        .extensions()
        .app_data_dictionary()
        .map(|ext| ext.dictionary());
    let v2_proof = dict.and_then(|d| d.get(&COMP_ACCOUNT_IDENTITY_PROOF_V2));
    let legacy_proof = leaf
        .extensions()
        .unknown(LEGACY_ACCOUNT_IDENTITY_PROOF_EXT_TYPE);
    if v2_proof.is_some() && legacy_proof.is_some() {
        return Err(format!(
            "MLS leaf for `{identity_hex}` mixes current 0x8009 and legacy 0xF2F1 identity proofs"
        ));
    }
    match expected_profile {
        GroupProtocolProfile::Current => match v2_proof {
            Some(proof_bytes) => {
                verify_account_identity_proof_v2(
                    proof_bytes,
                    &pk.to_bytes(),
                    leaf.signature_key().as_slice(),
                )?;
                Ok(())
            }
            None => Err(format!(
                "MLS leaf for `{identity_hex}` is missing mandatory 0x8009 account identity proof"
            )),
        },
        GroupProtocolProfile::Legacy => match legacy_proof {
            Some(ext) => {
                verify_legacy_account_identity_proof_f2f1(
                    &ext.0,
                    &pk.to_bytes(),
                    leaf.signature_key().as_slice(),
                )?;
                Ok(())
            }
            None => Err(format!(
                "legacy 0xF2EE MLS leaf for `{identity_hex}` is missing mandatory 0xF2F1 account identity proof"
            )),
        },
    }
}

pub(super) fn verify_all_ratchet_tree_leaves(
    group: &MlsGroup,
    expected_profile: GroupProtocolProfile,
) -> Result<(), String> {
    let tree = group.export_ratchet_tree();
    for leaf in tree.leaves() {
        verify_leaf_account_identity_proof(leaf, expected_profile)?;
    }
    Ok(())
}

pub(super) fn sender_pubkey_hex(group: &MlsGroup, sender: &Sender) -> Option<String> {
    match sender {
        Sender::Member(leaf_index) => group
            .member(*leaf_index)
            .and_then(|cred| extract_basic_credential_identity(cred).ok()),
        _ => None,
    }
}

pub(super) fn validate_proposal_authorization(
    group: &MlsGroup,
    group_data: &MarmotGroupData,
    expected_profile: GroupProtocolProfile,
    proposal: &Proposal,
    proposal_sender: &Sender,
    committer_is_admin: Option<bool>,
) -> Result<(), String> {
    let proposer_pk = sender_pubkey_hex(group, proposal_sender);
    let proposer_is_admin = proposer_pk
        .as_deref()
        .is_some_and(|pk| is_admin_pubkey(group_data, pk));
    let admin_authorized = proposer_is_admin && committer_is_admin.unwrap_or(true);

    match proposal {
        Proposal::SelfRemove => {
            let leaver = proposer_pk.ok_or_else(|| {
                "MLS SelfRemove proposal sender has no valid BasicCredential".to_string()
            })?;
            if is_admin_pubkey(group_data, &leaver) {
                return Err(format!(
                    "rejecting MLS SelfRemove from active admin `{leaver}`; admin must demote first"
                ));
            }
            Ok(())
        }
        Proposal::Update(update) => {
            if expected_profile == GroupProtocolProfile::Current && !admin_authorized {
                return Err(
                    "rejecting non-admin standalone MLS Update proposal on Current profile (use SelfUpdate commit)"
                        .to_string(),
                );
            }
            let expected_sender = proposer_pk.ok_or_else(|| {
                "MLS Update proposal sender has no valid BasicCredential".to_string()
            })?;
            let updated_pk = extract_basic_credential_identity(update.leaf_node().credential())?;
            if !updated_pk.eq_ignore_ascii_case(&expected_sender) {
                return Err(format!(
                    "rejecting MLS Update proposal changing BasicCredential identity from `{expected_sender}` to `{updated_pk}`"
                ));
            }
            verify_leaf_account_identity_proof(update.leaf_node(), expected_profile)
        }
        Proposal::Remove(_) => {
            if admin_authorized {
                Ok(())
            } else {
                Err("rejecting non-admin MLS Remove proposal (members must leave via SelfRemove)".to_string())
            }
        }
        Proposal::Add(add) => {
            if !admin_authorized {
                return Err("rejecting non-admin MLS Add proposal".to_string());
            }
            verify_leaf_account_identity_proof(add.key_package().leaf_node(), expected_profile)
        }
        Proposal::AppDataUpdate(_) => {
            if !admin_authorized {
                return Err("rejecting non-admin MLS AppDataUpdate proposal".to_string());
            }
            Ok(())
        }
        Proposal::GroupContextExtensions(gce) => {
            if !admin_authorized {
                return Err(
                    "rejecting non-admin MLS GroupContextExtensions proposal".to_string(),
                );
            }
            let next_profile = classify_group_profile(gce.extensions())?;
            if expected_profile == GroupProtocolProfile::Current
                && next_profile == GroupProtocolProfile::Legacy
            {
                return Err(
                    "rejecting MLS GroupContextExtensions downgrade from 0x0006 to legacy 0xF2EE"
                        .to_string(),
                );
            }
            Ok(())
        }
        Proposal::ReInit(_)
        | Proposal::ExternalInit(_)
        | Proposal::PreSharedKey(_)
        | Proposal::AppEphemeral(_)
        | Proposal::Custom(_) => Err(format!(
            "rejecting unsupported MLS proposal type {:?}",
            proposal.proposal_type()
        )),
    }
}

pub(super) fn validate_staged_commit(
    group: &MlsGroup,
    current_group_data: &MarmotGroupData,
    sender_identity: &str,
    staged_commit: &StagedCommit,
) -> Result<MarmotGroupData, String> {
    if current_group_data.lifecycle == GroupLifecycle::Disbanded {
        return Err("rejecting MLS commit in permanently disbanded group".to_string());
    }
    let current_profile = classify_group_profile(group.extensions())?;
    let next_profile = classify_group_profile(staged_commit.group_context().extensions())?;
    validate_required_capabilities_and_components(staged_commit.group_context().extensions())?;
    if current_profile == GroupProtocolProfile::Current
        && next_profile == GroupProtocolProfile::Legacy
    {
        return Err(
            "rejecting MLS commit downgrading group profile from 0x0006 to legacy 0xF2EE"
                .to_string(),
        );
    }
    let committer_is_admin = is_admin_pubkey(current_group_data, sender_identity);

    let mut backed_app_updates: BTreeSet<u16> = BTreeSet::new();
    let mut has_gce_proposal = false;
    let mut removed_leaf_indices: BTreeSet<LeafNodeIndex> = BTreeSet::new();
    let mut added_pubkeys: BTreeSet<String> = BTreeSet::new();

    for qp in staged_commit.queued_proposals() {
        validate_proposal_authorization(
            group,
            current_group_data,
            current_profile,
            qp.proposal(),
            qp.sender(),
            Some(committer_is_admin),
        )?;
        match qp.proposal() {
            Proposal::AppDataUpdate(upd) => {
                backed_app_updates.insert(upd.component_id());
            }
            Proposal::GroupContextExtensions(_) => {
                has_gce_proposal = true;
            }
            Proposal::Remove(rm) => {
                removed_leaf_indices.insert(rm.removed());
            }
            Proposal::SelfRemove => {
                if let Sender::Member(idx) = qp.sender() {
                    removed_leaf_indices.insert(*idx);
                }
            }
            Proposal::Add(add) => {
                if let Ok(pk) = extract_basic_credential_identity(add.key_package().leaf_node().credential()) {
                    added_pubkeys.insert(pk.to_ascii_lowercase());
                }
            }
            _ => {}
        }
    }

    // Verify every AppDataDictionary mutation is backed by an AppDataUpdate
    // (or GroupContextExtensions) proposal so commits cannot smuggle unproposed
    // GroupContext state changes.
    if !has_gce_proposal
        && let (Some(prev_ext), Some(next_ext)) = (
            group.extensions().app_data_dictionary(),
            staged_commit.group_context().extensions().app_data_dictionary(),
        )
    {
        let prev_dict = prev_ext.dictionary();
        let next_dict = next_ext.dictionary();
        for entry in next_dict.entries() {
            let cid = entry.id();
            let changed = prev_dict.get(&cid) != Some(entry.data());
            if changed && !backed_app_updates.contains(&cid) {
                return Err(format!(
                    "rejecting MLS commit mutating AppDataDictionary component 0x{cid:04x} without an AppDataUpdate proposal"
                ));
            }
        }
        for entry in prev_dict.entries() {
            let cid = entry.id();
            if !next_dict.contains(&cid) && !backed_app_updates.contains(&cid) {
                return Err(format!(
                    "rejecting MLS commit removing AppDataDictionary component 0x{cid:04x} without an AppDataUpdate proposal"
                ));
            }
        }
    }

    if let Some(update_leaf) = staged_commit.update_path_leaf_node() {
        let update_pk = extract_basic_credential_identity(update_leaf.credential())?;
        if !update_pk.eq_ignore_ascii_case(sender_identity) {
            return Err(format!(
                "rejecting MLS commit update path changing BasicCredential identity from `{sender_identity}` to `{update_pk}`"
            ));
        }
        verify_leaf_account_identity_proof(update_leaf, next_profile)?;
    }

    let updated_data = extract_group_data_from_extensions(staged_commit.group_context().extensions())?;
    if updated_data.nostr_group_id != current_group_data.nostr_group_id && !committer_is_admin {
        return Err("rejecting non-admin MLS commit altering 0x8004 nostr_group_id".to_string());
    }
    if updated_data.admin_pubkeys.is_empty() {
        return Err("rejecting MLS commit with empty admin list".to_string());
    }
    // Admin-leaf coupling: every pubkey listed in `0x8003` admin_pubkeys MUST
    // retain at least one surviving leaf in the post-commit ratchet tree.
    let mut surviving_pubkeys: BTreeSet<String> = group
        .members()
        .filter(|m| !removed_leaf_indices.contains(&m.index))
        .filter_map(|m| extract_basic_credential_identity(&m.credential).ok())
        .map(|pk| pk.to_ascii_lowercase())
        .collect();
    surviving_pubkeys.extend(added_pubkeys);
    for admin in &updated_data.admin_pubkeys {
        if !surviving_pubkeys.contains(&admin.to_ascii_lowercase()) {
            return Err(format!(
                "rejecting MLS commit leaving admin `{admin}` with no surviving leaf in group"
            ));
        }
    }
    if updated_data.lifecycle == GroupLifecycle::Disbanded {
        if !committer_is_admin {
            return Err("rejecting non-admin MLS disband commit".to_string());
        }
        let sender_lower = sender_identity.to_ascii_lowercase();
        if updated_data.admin_pubkeys.len() != 1
            || !updated_data.admin_pubkeys[0].eq_ignore_ascii_case(&sender_lower)
        {
            return Err(
                "rejecting MLS disband commit whose 0x8003 admin list is not narrowed strictly to the committer"
                    .to_string(),
            );
        }
        let mut removed_leaves = BTreeSet::new();
        for qp in staged_commit.queued_proposals() {
            match qp.proposal() {
                Proposal::Remove(rm) => {
                    removed_leaves.insert(rm.removed());
                }
                Proposal::AppDataUpdate(upd)
                    if matches!(
                        upd.component_id(),
                        COMP_GROUP_ADMIN_POLICY | COMP_GROUP_LIFECYCLE
                    ) => {}
                other => {
                    return Err(format!(
                        "rejecting MLS disband commit containing disallowed proposal: {other:?}"
                    ));
                }
            }
        }
        let committer_leaf = staged_commit.queued_proposals().find_map(|qp| match qp.sender() {
            Sender::Member(idx) => Some(*idx),
            _ => None,
        });
        for m in group.members() {
            let is_committer = committer_leaf.map_or_else(
                || {
                    extract_basic_credential_identity(&m.credential)
                        .is_ok_and(|pk| pk.eq_ignore_ascii_case(&sender_lower))
                },
                |idx| m.index == idx,
            );
            if !is_committer && !removed_leaves.contains(&m.index) {
                return Err(
                    "rejecting MLS disband commit that leaves non-committer members in the group"
                        .to_string(),
                );
            }
        }
    }
    Ok(updated_data)
}

pub(super) fn extract_group_data_from_group(group: &MlsGroup) -> Result<MarmotGroupData, String> {
    extract_group_data_from_extensions(group.extensions())
}

pub(super) fn extract_group_data_from_extensions(
    extensions: &Extensions<GroupContext>,
) -> Result<MarmotGroupData, String> {
    match classify_group_profile(extensions)? {
        GroupProtocolProfile::Current => {
            let app_dict_ext = extensions
                .app_data_dictionary()
                .expect("Current profile guarantees AppDataDictionary");
            let dict = app_dict_ext.dictionary();
            let routing_bytes = dict.get(&COMP_NOSTR_ROUTING).ok_or_else(|| {
                "GroupContext AppDataDictionary missing 0x8004 routing".to_string()
            })?;
            let (nostr_group_id, relays) = decode_nostr_routing_v1(routing_bytes)?;

            let (name, description) = match dict.get(&COMP_GROUP_PROFILE) {
                Some(bytes) => decode_group_profile_v1(bytes)?,
                None => (String::new(), String::new()),
            };

            let admin_bytes = dict.get(&COMP_GROUP_ADMIN_POLICY).ok_or_else(|| {
                "GroupContext AppDataDictionary missing 0x8003 admin policy".to_string()
            })?;
            let admin_pubkeys = decode_admin_policy_v1(admin_bytes)?
                .into_iter()
                .map(hex::encode)
                .collect();

            let lifecycle = match dict.get(&COMP_GROUP_LIFECYCLE) {
                Some(bytes) => decode_group_lifecycle_v1(bytes)?,
                None => GroupLifecycle::Active,
            };

            let required_components = dict
                .get(&COMP_APP_COMPONENTS)
                .and_then(|b| decode_components_list(b).ok())
                .unwrap_or_default();
            // Current-profile (`0x0006`) groups use MIP-04 v2 media unless explicitly
            // pinned to frozen v1 (`0x8008`) without v2 (`0x800b`).
            let encrypted_media_v2 = !dict.contains(&COMP_ENCRYPTED_MEDIA_V1)
                || required_components.contains(&COMP_ENCRYPTED_MEDIA_V2)
                || dict.contains(&COMP_ENCRYPTED_MEDIA_V2);

            Ok(MarmotGroupData {
                version: GROUP_DATA_VERSION,
                nostr_group_id,
                name,
                description,
                admin_pubkeys,
                relays,
                lifecycle,
                encrypted_media_v2,
            })
        }
        GroupProtocolProfile::Legacy => {
            let ext = extensions
                .unknown(MARMOT_GROUP_DATA_EXT_TYPE)
                .expect("Legacy profile guarantees 0xF2EE extension");
            MarmotGroupData::decode_tls(&ext.0)
        }
    }
}

pub(super) fn collect_group_members(group: &MlsGroup) -> Vec<String> {
    let mut members: Vec<String> = group
        .members()
        .filter_map(|m| extract_basic_credential_identity(&m.credential).ok())
        .collect();
    members.sort();
    members.dedup();
    members
}

