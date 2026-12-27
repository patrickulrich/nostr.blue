use super::groups::{
    classify_group_profile, collect_group_members, extract_basic_credential_identity,
    is_admin_pubkey, is_mandatory_group_component, validate_proposal_authorization,
    validate_staged_commit,
};
use super::*;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use nostr::event::{Event, EventBuilder, FinalizeEvent, Kind, Tag};
use nostr::key::{Keys, PublicKey};
use nostr::types::Timestamp;
use openmls::component::ComponentData;
use openmls::framing::ContentType;
use openmls::group::MlsGroup;
use openmls::messages::proposals::AppDataUpdateOperation;
use openmls::prelude::{GroupId, MlsMessageIn, ProcessedMessageContent, ProtocolMessage};
use openmls_traits::random::OpenMlsRand;
use openmls_traits::OpenMlsProvider;
use std::cmp::Ordering;
use tls_codec::{Deserialize as TlsDeserializeTrait, Serialize as TlsSerializeTrait};
use zeroize::Zeroizing;

impl MarmotEngine {
    /// Export the current epoch's 32-byte `encrypted-media` exporter secret +
    /// current epoch number (for `encrypted-media-v2` upload pinning).
    pub fn export_media_secret(&self, mls_group_id_hex: &str) -> Result<(u64, Zeroizing<[u8; 32]>), String> {
        let group = self.load_group(mls_group_id_hex)?;
        let epoch = group.epoch().as_u64();
        let secret = self.export_media_secret_for_group(&group)?;
        Ok((epoch, secret))
    }

    /// Return all candidate 32-byte `encrypted-media` exporter secrets (current
    /// epoch first, followed by retained past epochs newest-first) for decrypting
    /// `encrypted-media-v2` attachments across epoch boundaries.
    pub fn candidate_media_secrets(
        &self,
        mls_group_id_hex: &str,
    ) -> Result<Vec<EpochSecretEntry>, String> {
        let group = self.load_group(mls_group_id_hex)?;
        let cur_epoch = group.epoch().as_u64();
        let mut out = vec![(cur_epoch, self.export_media_secret_for_group(&group)?)];
        if let Some(retained) = self.retained_media_keys.get(mls_group_id_hex) {
            for (ep, key) in retained.iter().rev() {
                if *ep != cur_epoch {
                    out.push((*ep, Zeroizing::new(**key)));
                }
            }
        }
        Ok(out)
    }


    /// Encrypt an inner `MarmotAppEvent` (`kind 9` chat, `7` reaction, `5` delete,
    /// `1009` edit) with arbitrary tags into an ephemeral-signed `kind 445` event,
    /// optionally enforcing that the group's current epoch matches `expected_epoch`.
    ///
    /// Outer kind-445 `created_at` is bound to `now_secs == inner.created_at`.
    pub fn encrypt_group_app_event_at_epoch(
        &mut self,
        mls_group_id_hex: &str,
        inner_kind: u16,
        content: &str,
        tags: Vec<Vec<String>>,
        now_secs: u64,
        expected_epoch: Option<u64>,
    ) -> Result<(Event, DecryptedMarmotMessage), String> {
        let group_data = self
            .group_index
            .get(mls_group_id_hex)
            .cloned()
            .ok_or_else(|| format!("unknown MLS group {mls_group_id_hex}"))?;
        if group_data.lifecycle == GroupLifecycle::Disbanded {
            return Err("cannot send messages in a disbanded group".into());
        }
        if self.needs_replay_rotation(mls_group_id_hex) {
            return Err(
                "Mandatory SelfUpdate required after MLS branch convergence before sending application messages"
                    .into(),
            );
        }
        let nostr_group_id_hex = group_data.nostr_group_id_hex();
        let mut group = self.load_group(mls_group_id_hex)?;
        let epoch = group.epoch().as_u64();
        if let Some(expected) = expected_epoch
            && epoch != expected {
                return Err(format!(
                    "Group keys rotated while preparing attachment (expected epoch {expected}, current epoch {epoch}); please retry"
                ));
            }

        let sender_pk = PublicKey::from_slice(&self.identity_pubkey_bytes)
            .map_err(|e| format!("parse sender pubkey: {e}"))?;
        let app_event =
            MarmotAppEvent::build(sender_pk, inner_kind, content.to_string(), tags.clone(), now_secs)?;
        let rumor_json = serde_json::to_string(&app_event)
            .map_err(|e| format!("serialize inner MarmotAppEvent: {e}"))?;

        let mls_msg = group
            .create_message(&self.provider, &self.signer, rumor_json.as_bytes())
            .map_err(|e| format!("MLS create_message failed: {e:?}"))?;
        let mls_bytes = mls_msg
            .tls_serialize_detached()
            .map_err(|e| format!("serialize MLS application message: {e}"))?;

        let exporter_key = self.export_group_event_key(&group)?;
        let outer_event =
            self.seal_kind_445(&nostr_group_id_hex, &exporter_key, &mls_bytes, now_secs)?;
        self.convergence
            .entry(mls_group_id_hex.to_string())
            .or_default()
            .record_app_witness(epoch, self.identity_pubkey_bytes);

        let local_copy = DecryptedMarmotMessage {
            event_id: app_event.id,
            outer_event_id: outer_event.id.to_hex(),
            mls_group_id_hex: mls_group_id_hex.to_string(),
            nostr_group_id_hex,
            sender_pubkey_hex: self.identity_pubkey_hex.clone(),
            kind: inner_kind,
            tags,
            content: content.to_string(),
            created_at: now_secs,
            epoch,
        };
        Ok((outer_event, local_copy))
    }

    /// Encrypt an inner `MarmotAppEvent` (`kind 9` chat, `7` reaction, `5` delete,
    /// `1009` edit) with arbitrary tags into an ephemeral-signed `kind 445` event.
    ///
    /// Outer kind-445 `created_at` is bound to `now_secs == inner.created_at`.
    pub fn encrypt_group_app_event(
        &mut self,
        mls_group_id_hex: &str,
        inner_kind: u16,
        content: &str,
        tags: Vec<Vec<String>>,
        now_secs: u64,
    ) -> Result<(Event, DecryptedMarmotMessage), String> {
        self.encrypt_group_app_event_at_epoch(
            mls_group_id_hex,
            inner_kind,
            content,
            tags,
            now_secs,
            None,
        )
    }

    /// Encrypt a plaintext `kind 9` chat message into an MLS ApplicationMessage
    /// wrapped inside an ephemeral-key-signed **kind `445`** Nostr group event.
    pub fn encrypt_group_message(
        &mut self,
        mls_group_id_hex: &str,
        plaintext: &str,
        now_secs: u64,
    ) -> Result<(Event, DecryptedMarmotMessage), String> {
        self.encrypt_group_app_event(
            mls_group_id_hex,
            KIND_INNER_CHAT_RUMOR,
            plaintext,
            Vec::new(),
            now_secs,
        )
    }

    /// O(1) check whether `nostr_group_id_hex` (`h`-tag) routes to any joined
    /// MLS group (active or retained rotated `0x8004` route).
    pub fn has_nostr_group_id(&self, nostr_group_id_hex: &str) -> bool {
        self.nostr_route_index.contains_key(nostr_group_id_hex)
    }

    /// Resolve a kind-445 `h`-tag (`nostr_group_id_hex`) to a joined
    /// `mls_group_id_hex` in O(1), checking active routes and retained past
    /// rotated `0x8004` routes (up to [`MAX_RETAINED_PAST_ROUTE_EPOCHS`] epochs).
    pub fn resolve_group_by_nostr_id(&self, nostr_group_id_hex: &str) -> Option<String> {
        self.nostr_route_index.get(nostr_group_id_hex).cloned()
    }

    pub(super) fn record_rotated_nostr_route(
        &mut self,
        mls_group_id_hex: &str,
        new_epoch: u64,
        old_nostr_group_id_hex: String,
    ) {
        let entry = self
            .past_nostr_routes
            .entry(mls_group_id_hex.to_string())
            .or_default();
        if !entry.iter().any(|(_, h)| h == &old_nostr_group_id_hex) {
            entry.push((new_epoch, old_nostr_group_id_hex));
        }
        let min_epoch = new_epoch.saturating_sub(MAX_RETAINED_PAST_ROUTE_EPOCHS);
        entry.retain(|(rot_ep, _)| *rot_ep >= min_epoch);
        self.rebuild_nostr_route_index();
    }

    pub(super) fn prune_past_nostr_routes(&mut self, mls_group_id_hex: &str, current_epoch: u64) {
        let min_epoch = current_epoch.saturating_sub(MAX_RETAINED_PAST_ROUTE_EPOCHS);
        if let Some(entry) = self.past_nostr_routes.get_mut(mls_group_id_hex) {
            entry.retain(|(rot_ep, _)| *rot_ep >= min_epoch);
            if entry.is_empty() {
                self.past_nostr_routes.remove(mls_group_id_hex);
            }
            self.rebuild_nostr_route_index();
        }
    }

    /// Verify, peel (checking current + retained past + competing branch keys),
    /// and process an incoming **kind `445`** Marmot group event, including
    /// MDK-compliant live commit rollback & 6-rule branch convergence.
    pub fn process_group_event(&mut self, event: &Event) -> Result<MarmotProcessedEvent, String> {
        event
            .verify()
            .map_err(|e| format!("kind-445 signature invalid: {e}"))?;
        let nostr_group_id_hex = validate_kind_445_tags(event)?;

        let mls_group_id_hex = self
            .resolve_group_by_nostr_id(&nostr_group_id_hex)
            .ok_or_else(|| format!("no joined MLS group for h={nostr_group_id_hex}"))?;

        let mut group = self.load_group(&mls_group_id_hex)?;
        let current_epoch = group.epoch().as_u64();
        let (mls_bytes, peeled_from_competing_idx) =
            match self.peel_with_candidate_keys_ext(&mls_group_id_hex, &group, &event.content) {
                Ok(found) => found,
                Err(_) => {
                    return Ok(MarmotProcessedEvent::PeelDeferred {
                        mls_group_id_hex,
                        nostr_group_id_hex,
                    });
                }
            };

        let mls_in = MlsMessageIn::tls_deserialize_exact(&mls_bytes)
            .map_err(|e| format!("deserialize MLS message inside kind-445: {e}"))?;
        let protocol_msg: ProtocolMessage = mls_in
            .try_into_protocol_message()
            .map_err(|e| format!("expected MLS ProtocolMessage: {e:?}"))?;

        let wire_epoch = protocol_msg.epoch().as_u64();
        let wire_content_type = protocol_msg.content_type();

        // Competing-branch evaluation:
        // 1) A Commit at an earlier epoch within `MAX_REWIND_COMMITS` (forking from a retained anchor).
        // 2) A Commit or ApplicationMessage peeled under a retained competing branch tip's exporter key.
        if let Some(comp_idx) = peeled_from_competing_idx {
            if wire_content_type == ContentType::Commit {
                return self.evaluate_competing_branch_commit(
                    &mls_group_id_hex,
                    &mls_bytes,
                    Some(comp_idx),
                    wire_epoch,
                );
            }
            if wire_content_type == ContentType::Application {
                return self.record_competing_branch_witness(
                    &mls_group_id_hex,
                    &mls_bytes,
                    comp_idx,
                );
            }
            return Ok(MarmotProcessedEvent::Ignored);
        }
        if wire_content_type == ContentType::Commit && wire_epoch < current_epoch {
            if current_epoch.saturating_sub(wire_epoch) <= convergence::MAX_REWIND_COMMITS {
                return self.evaluate_competing_branch_commit(
                    &mls_group_id_hex,
                    &mls_bytes,
                    None,
                    wire_epoch,
                );
            }
            return Ok(MarmotProcessedEvent::Ignored);
        }

        let commit_digest = convergence::commit_wire_digest(&mls_bytes);
        let processed = group
            .process_message(&self.provider, protocol_msg)
            .map_err(|e| format!("MLS process_message failed: {e:?}"))?;

        let sender_identity = extract_basic_credential_identity(processed.credential())?;
        let sender_pk_bytes = PublicKey::parse(&sender_identity)
            .map_err(|e| format!("invalid MLS sender pubkey: {e}"))?
            .to_bytes();
        let msg_epoch = processed.epoch().as_u64();
        let current_group_data = self
            .group_index
            .get(&mls_group_id_hex)
            .cloned()
            .ok_or_else(|| format!("unknown MLS group {mls_group_id_hex}"))?;

        match processed.into_content() {
            ProcessedMessageContent::ApplicationMessage(app_msg) => {
                // Disbanded is terminal: reject new messages at or beyond the
                // disbanded epoch (delayed messages from strictly earlier epochs
                // are still readable via retained exporters).
                if current_group_data.lifecycle == GroupLifecycle::Disbanded
                    && msg_epoch >= group.epoch().as_u64()
                {
                    return Err("rejecting application message in permanently disbanded MLS group".into());
                }
                let raw_bytes = app_msg.into_bytes();
                let app_event: MarmotAppEvent = serde_json::from_slice(&raw_bytes)
                    .map_err(|e| format!("parse inner MarmotAppEvent JSON: {e}"))?;
                app_event.verify_id()?;
                if !app_event.pubkey.eq_ignore_ascii_case(&sender_identity) {
                    return Err(format!(
                        "inner app event pubkey `{}` does not match authenticated MLS sender `{sender_identity}`",
                        app_event.pubkey
                    ));
                }
                self.convergence
                    .entry(mls_group_id_hex.clone())
                    .or_default()
                    .record_app_witness(msg_epoch, sender_pk_bytes);
                // Peer-sent kind-1210 system events are ignored over the wire
                // (system rows are strictly locally derived).
                if app_event.kind == KIND_INNER_SYSTEM {
                    return Ok(MarmotProcessedEvent::Ignored);
                }
                Ok(MarmotProcessedEvent::ApplicationMessage(
                    DecryptedMarmotMessage {
                        event_id: app_event.id,
                        outer_event_id: event.id.to_hex(),
                        mls_group_id_hex,
                        nostr_group_id_hex,
                        sender_pubkey_hex: sender_identity,
                        kind: app_event.kind,
                        tags: app_event.tags,
                        content: app_event.content,
                        created_at: app_event.created_at,
                        epoch: msg_epoch,
                    },
                ))
            }
            ProcessedMessageContent::StagedCommitMessage(staged_commit) => {
                let validated_group_data = validate_staged_commit(
                    &group,
                    &current_group_data,
                    &sender_identity,
                    &staged_commit,
                )?;
                let priority = convergence::classify_commit_priority(&staged_commit);
                // Reject 0x8004 routing rotation that collides with another joined group's route.
                if validated_group_data.nostr_group_id != current_group_data.nostr_group_id {
                    let new_h = validated_group_data.nostr_group_id_hex();
                    if let Some(other_gid) = self.resolve_group_by_nostr_id(&new_h)
                        && other_gid != mls_group_id_hex
                    {
                        return Err(format!(
                            "rejecting MLS commit rotating nostr_group_id to colliding group route {new_h}"
                        ));
                    }
                }
                let self_removed = staged_commit.self_removed();
                let parent_epoch = group.epoch().as_u64();
                self.record_epoch_exporters(&mls_group_id_hex, &group);
                self.capture_epoch_anchor(&mls_group_id_hex, &group, &current_group_data);
                group
                    .merge_staged_commit(&self.provider, *staged_commit)
                    .map_err(|e| format!("merge staged MLS commit: {e:?}"))?;
                let new_epoch = group.epoch().as_u64();
                let members = collect_group_members(&group);
                if self_removed || !group.is_active() {
                    self.forget_local_group(&mls_group_id_hex);
                } else {
                    self.record_epoch_exporters(&mls_group_id_hex, &group);
                    if validated_group_data.nostr_group_id != current_group_data.nostr_group_id {
                        self.record_rotated_nostr_route(
                            &mls_group_id_hex,
                            new_epoch,
                            current_group_data.nostr_group_id_hex(),
                        );
                    } else {
                        self.prune_past_nostr_routes(&mls_group_id_hex, new_epoch);
                    }
                    self.group_index
                        .insert(mls_group_id_hex.clone(), validated_group_data);
                    self.rebuild_nostr_route_index();
                    self.convergence
                        .entry(mls_group_id_hex.clone())
                        .or_default()
                        .record_active_step(convergence::CommitStepRecord {
                            parent_epoch,
                            tip_epoch: new_epoch,
                            priority,
                            committer_pubkey: sender_pk_bytes,
                            commit_digest,
                            is_own_commit: false,
                            own_commit_checkpoint: None,
                        });
                }
                Ok(MarmotProcessedEvent::EpochAdvanced {
                    mls_group_id_hex,
                    new_epoch,
                    members,
                })
            }
            ProcessedMessageContent::ProposalMessage(proposal) => {
                if current_group_data.lifecycle == GroupLifecycle::Disbanded {
                    return Err("rejecting MLS proposal in permanently disbanded group".into());
                }
                let group_profile = classify_group_profile(group.extensions())?;
                validate_proposal_authorization(
                    &group,
                    &current_group_data,
                    group_profile,
                    proposal.proposal(),
                    proposal.sender(),
                    None,
                )?;
                group
                    .store_pending_proposal(self.provider.storage(), *proposal)
                    .map_err(|e| format!("store pending MLS proposal: {e:?}"))?;
                Ok(MarmotProcessedEvent::ProposalQueued { mls_group_id_hex })
            }
            ProcessedMessageContent::UnresolvedAppDataCommit(unresolved) => {
                if current_group_data.lifecycle == GroupLifecycle::Disbanded {
                    return Err(
                        "rejecting AppDataUpdate commit in permanently disbanded MLS group".into(),
                    );
                }
                if !is_admin_pubkey(&current_group_data, &sender_identity) {
                    return Err(format!(
                        "rejecting AppDataUpdate commit from non-admin `{sender_identity}`"
                    ));
                }
                let mut updater = group.app_data_dictionary_updater();
                for prop in unresolved.app_data_update_proposals() {
                    let cid = prop.component_id();
                    match prop.operation() {
                        AppDataUpdateOperation::Update(data) => {
                            updater.set(ComponentData::from_parts(cid, data.clone()));
                        }
                        AppDataUpdateOperation::Remove => {
                            if is_mandatory_group_component(cid) {
                                return Err(format!(
                                    "rejecting AppDataUpdate commit removing mandatory component 0x{cid:04x}"
                                ));
                            }
                            updater.remove(&cid);
                        }
                    }
                }
                let changes = updater.changes();
                let staged_commit = group
                    .stage_app_data_commit(&self.provider, *unresolved, changes)
                    .map_err(|e| format!("stage resolved AppDataUpdate commit: {e:?}"))?;
                let validated_group_data = validate_staged_commit(
                    &group,
                    &current_group_data,
                    &sender_identity,
                    &staged_commit,
                )?;
                let priority = convergence::classify_commit_priority(&staged_commit);
                if validated_group_data.nostr_group_id != current_group_data.nostr_group_id {
                    let new_h = validated_group_data.nostr_group_id_hex();
                    if let Some(other_gid) = self.resolve_group_by_nostr_id(&new_h)
                        && other_gid != mls_group_id_hex
                    {
                        return Err(format!(
                            "rejecting MLS commit rotating nostr_group_id to colliding group route {new_h}"
                        ));
                    }
                }
                let self_removed = staged_commit.self_removed();
                let parent_epoch = group.epoch().as_u64();
                self.record_epoch_exporters(&mls_group_id_hex, &group);
                self.capture_epoch_anchor(&mls_group_id_hex, &group, &current_group_data);
                group
                    .merge_staged_commit(&self.provider, staged_commit)
                    .map_err(|e| format!("merge resolved AppDataUpdate commit: {e:?}"))?;
                let new_epoch = group.epoch().as_u64();
                let members = collect_group_members(&group);
                if self_removed || !group.is_active() {
                    self.forget_local_group(&mls_group_id_hex);
                } else {
                    self.record_epoch_exporters(&mls_group_id_hex, &group);
                    if validated_group_data.nostr_group_id != current_group_data.nostr_group_id {
                        self.record_rotated_nostr_route(
                            &mls_group_id_hex,
                            new_epoch,
                            current_group_data.nostr_group_id_hex(),
                        );
                    } else {
                        self.prune_past_nostr_routes(&mls_group_id_hex, new_epoch);
                    }
                    self.group_index
                        .insert(mls_group_id_hex.clone(), validated_group_data);
                    self.rebuild_nostr_route_index();
                    self.convergence
                        .entry(mls_group_id_hex.clone())
                        .or_default()
                        .record_active_step(convergence::CommitStepRecord {
                            parent_epoch,
                            tip_epoch: new_epoch,
                            priority,
                            committer_pubkey: sender_pk_bytes,
                            commit_digest,
                            is_own_commit: false,
                            own_commit_checkpoint: None,
                        });
                }
                Ok(MarmotProcessedEvent::EpochAdvanced {
                    mls_group_id_hex,
                    new_epoch,
                    members,
                })
            }
            ProcessedMessageContent::ExternalJoinProposalMessage(_)
            | ProcessedMessageContent::OwnPendingCommit
            | ProcessedMessageContent::OwnPrivateMessage => Ok(MarmotProcessedEvent::Ignored),
        }
    }

    /// Evaluate a competing commit against a retained pre-commit anchor (or an
    /// alternate competing branch tip) using MDK's exact 6-rule branch selector.
    fn evaluate_competing_branch_commit(
        &mut self,
        mls_group_id_hex: &str,
        mls_bytes: &[u8],
        competing_idx: Option<usize>,
        commit_parent_epoch: u64,
    ) -> Result<MarmotProcessedEvent, String> {
        let live_group = self.load_group(mls_group_id_hex)?;
        let current_tip_epoch = live_group.epoch().as_u64();
        let gid_bytes = live_group.group_id().as_slice().to_vec();
        let current_group_data = self
            .group_index
            .get(mls_group_id_hex)
            .cloned()
            .ok_or_else(|| format!("unknown MLS group {mls_group_id_hex}"))?;

        let (base_anchor, fork_epoch, mut cand_witnesses, base_steps) = {
            let Some(conv) = self.convergence.get(mls_group_id_hex) else {
                return Ok(MarmotProcessedEvent::Ignored);
            };
            if let Some(idx) = competing_idx {
                let Some(comp) = conv.competing_branches.get(idx) else {
                    return Ok(MarmotProcessedEvent::Ignored);
                };
                if comp.tip_epoch != commit_parent_epoch
                    || current_tip_epoch.saturating_sub(comp.fork_epoch)
                        > convergence::MAX_REWIND_COMMITS
                {
                    return Ok(MarmotProcessedEvent::Ignored);
                }
                (
                    comp.anchor.clone(),
                    comp.fork_epoch,
                    comp.app_witnesses.clone(),
                    comp.steps.clone(),
                )
            } else {
                let Some(anchor) = conv.anchor_for_epoch(commit_parent_epoch) else {
                    return Ok(MarmotProcessedEvent::Ignored);
                };
                (
                    anchor.clone(),
                    commit_parent_epoch,
                    std::collections::BTreeMap::new(),
                    Vec::new(),
                )
            }
        };

        let commit_digest = convergence::commit_wire_digest(mls_bytes);
        // Ignore if this exact commit is already on our active branch.
        if self.convergence.get(mls_group_id_hex).is_some_and(|c| {
            c.active_steps
                .iter()
                .any(|s| s.parent_epoch == commit_parent_epoch && s.commit_digest == commit_digest)
        }) {
            return Ok(MarmotProcessedEvent::Ignored);
        }

        // Probe the competing commit on an isolated provider without mutating live state.
        let probe = convergence::seed_probe_provider(&base_anchor)?;
        let gid = GroupId::from_slice(&gid_bytes);
        let mut probe_group = MlsGroup::load(probe.storage(), &gid)
            .map_err(|e| format!("load probe MLS group: {e:?}"))?
            .ok_or_else(|| "probe MLS group missing from anchor".to_string())?;
        let mls_in = MlsMessageIn::tls_deserialize_exact(mls_bytes)
            .map_err(|e| format!("deserialize competing MLS commit: {e}"))?;
        let proto_msg = mls_in
            .try_into_protocol_message()
            .map_err(|e| format!("competing MLS message is not ProtocolMessage: {e:?}"))?;
        let processed = match probe_group.process_message(&probe, proto_msg) {
            Ok(p) => p,
            Err(_) => return Ok(MarmotProcessedEvent::Ignored),
        };
        let sender_identity = extract_basic_credential_identity(processed.credential())?;
        let sender_pk_bytes = PublicKey::parse(&sender_identity)
            .map_err(|e| format!("invalid competing committer pubkey: {e}"))?
            .to_bytes();

        let (validated_data, priority, self_removed) = match processed.into_content() {
            ProcessedMessageContent::StagedCommitMessage(staged) => {
                let validated = validate_staged_commit(
                    &probe_group,
                    &base_anchor.group_data,
                    &sender_identity,
                    &staged,
                )?;
                let prio = convergence::classify_commit_priority(&staged);
                let sr = staged.self_removed();
                probe_group
                    .merge_staged_commit(&probe, *staged)
                    .map_err(|e| format!("merge competing staged commit: {e:?}"))?;
                (validated, prio, sr)
            }
            ProcessedMessageContent::UnresolvedAppDataCommit(unresolved) => {
                if !is_admin_pubkey(&base_anchor.group_data, &sender_identity) {
                    return Ok(MarmotProcessedEvent::Ignored);
                }
                let mut updater = probe_group.app_data_dictionary_updater();
                for prop in unresolved.app_data_update_proposals() {
                    let cid = prop.component_id();
                    match prop.operation() {
                        AppDataUpdateOperation::Update(data) => {
                            updater.set(ComponentData::from_parts(cid, data.clone()));
                        }
                        AppDataUpdateOperation::Remove => {
                            if is_mandatory_group_component(cid) {
                                return Ok(MarmotProcessedEvent::Ignored);
                            }
                            updater.remove(&cid);
                        }
                    }
                }
                let changes = updater.changes();
                let staged = probe_group
                    .stage_app_data_commit(&probe, *unresolved, changes)
                    .map_err(|e| format!("stage competing AppData commit: {e:?}"))?;
                let validated = validate_staged_commit(
                    &probe_group,
                    &base_anchor.group_data,
                    &sender_identity,
                    &staged,
                )?;
                let prio = convergence::classify_commit_priority(&staged);
                let sr = staged.self_removed();
                probe_group
                    .merge_staged_commit(&probe, staged)
                    .map_err(|e| format!("merge competing AppData commit: {e:?}"))?;
                (validated, prio, sr)
            }
            _ => return Ok(MarmotProcessedEvent::Ignored),
        };

        // Reject colliding 0x8004 rotation.
        if validated_data.nostr_group_id != base_anchor.group_data.nostr_group_id {
            let new_h = validated_data.nostr_group_id_hex();
            if let Some(other_gid) = self.resolve_group_by_nostr_id(&new_h)
                && other_gid != mls_group_id_hex
            {
                return Ok(MarmotProcessedEvent::Ignored);
            }
        }

        let cand_tip_epoch = probe_group.epoch().as_u64();
        let cand_score = convergence::compute_branch_score(
            fork_epoch,
            cand_tip_epoch,
            &cand_witnesses,
            priority,
            sender_pk_bytes,
            commit_digest,
        );

        let active_score = {
            let Some(conv) = self.convergence.get(mls_group_id_hex) else {
                return Ok(MarmotProcessedEvent::Ignored);
            };
            let Some(active_tip) = conv.active_tip_step(current_tip_epoch) else {
                return Ok(MarmotProcessedEvent::Ignored);
            };
            convergence::compute_branch_score(
                fork_epoch,
                current_tip_epoch,
                &conv.app_witnesses,
                active_tip.priority,
                active_tip.committer_pubkey,
                active_tip.commit_digest,
            )
        };

        let cand_group_event_key = {
            let exported = probe_group
                .export_secret(probe.crypto(), EXPORTER_LABEL, EXPORTER_CONTEXT, 32)
                .map_err(|e| format!("export competing branch key: {e:?}"))?;
            let mut key = Zeroizing::new([0u8; 32]);
            key.copy_from_slice(exported.as_slice());
            key
        };
        let cand_anchor = convergence::capture_group_anchor(
            &probe,
            &gid_bytes,
            cand_tip_epoch,
            validated_data.clone(),
        )?;

        let new_step = convergence::CommitStepRecord {
            parent_epoch: commit_parent_epoch,
            tip_epoch: cand_tip_epoch,
            priority,
            committer_pubkey: sender_pk_bytes,
            commit_digest,
            is_own_commit: false,
            own_commit_checkpoint: None,
        };
        let mut cand_steps = base_steps;
        cand_steps.retain(|s| s.tip_epoch != cand_tip_epoch);
        cand_steps.push(new_step);
        cand_steps.sort_by_key(|s| s.tip_epoch);

        if convergence::compare_branch_scores(&cand_score, &active_score) != Ordering::Greater {
            // Competing branch loses for now — retain its materialized tip so a
            // follow-up commit or witness quorum can extend it within the rewind horizon.
            self.convergence
                .entry(mls_group_id_hex.to_string())
                .or_default()
                .record_competing_branch(convergence::CompetingBranchTip {
                    fork_epoch,
                    tip_epoch: cand_tip_epoch,
                    priority,
                    committer_pubkey: sender_pk_bytes,
                    commit_digest,
                    is_own_commit: false,
                    group_event_key: cand_group_event_key,
                    anchor: cand_anchor,
                    app_witnesses: cand_witnesses,
                    steps: cand_steps,
                });
            return Ok(MarmotProcessedEvent::Ignored);
        }

        // Winning reorg! Check whether we are superseding or rewinding across
        // any of our own commits (or extending from an OwnCommit checkpoint) so
        // we enforce mandatory SelfUpdate before next send.
        let crossed_own_commit = self
            .convergence
            .get(mls_group_id_hex)
            .is_some_and(|c| c.has_own_commit_after(fork_epoch));
        let restored_own_commit = competing_idx.is_some_and(|idx| {
            self.convergence
                .get(mls_group_id_hex)
                .and_then(|c| c.competing_branches.get(idx))
                .is_some_and(|b| b.is_own_commit)
        });

        // Demote our old active tip to competing_branches (preferring the clean
        // post-merge `own_commit_checkpoint` when our tip was an OwnCommit).
        let old_active_competing = self
            .convergence
            .get(mls_group_id_hex)
            .and_then(|c| c.active_tip_step(current_tip_epoch).cloned())
            .and_then(|step| {
                let live_key = self.export_group_event_key(&live_group).ok()?;
                let live_anchor = step.own_commit_checkpoint.clone().or_else(|| {
                    convergence::capture_group_anchor(
                        &self.provider,
                        &gid_bytes,
                        current_tip_epoch,
                        current_group_data.clone(),
                    )
                    .ok()
                })?;
                let (active_w, active_branch_steps) = self
                    .convergence
                    .get(mls_group_id_hex)
                    .map(|c| {
                        let steps = c
                            .active_steps
                            .iter()
                            .filter(|s| s.tip_epoch > fork_epoch)
                            .cloned()
                            .collect();
                        (c.app_witnesses.clone(), steps)
                    })
                    .unwrap_or_default();
                Some(convergence::CompetingBranchTip {
                    fork_epoch,
                    tip_epoch: current_tip_epoch,
                    priority: step.priority,
                    committer_pubkey: step.committer_pubkey,
                    commit_digest: step.commit_digest,
                    is_own_commit: step.is_own_commit,
                    group_event_key: live_key,
                    anchor: live_anchor,
                    app_witnesses: active_w,
                    steps: active_branch_steps,
                })
            });

        // Apply winning probe state atomically to ONLY this group in live storage.
        convergence::apply_probe_to_live(&self.provider, &probe, &gid_bytes)?;
        let members = collect_group_members(&probe_group);
        if self_removed || !probe_group.is_active() {
            self.forget_local_group(mls_group_id_hex);
        } else {
            self.record_epoch_exporters(mls_group_id_hex, &probe_group);
            if validated_data.nostr_group_id != current_group_data.nostr_group_id {
                self.record_rotated_nostr_route(
                    mls_group_id_hex,
                    cand_tip_epoch,
                    current_group_data.nostr_group_id_hex(),
                );
            } else {
                self.prune_past_nostr_routes(mls_group_id_hex, cand_tip_epoch);
            }
            self.group_index
                .insert(mls_group_id_hex.to_string(), validated_data);
            self.rebuild_nostr_route_index();

            let conv = self
                .convergence
                .entry(mls_group_id_hex.to_string())
                .or_default();
            if let Some(idx) = competing_idx
                && idx < conv.competing_branches.len()
            {
                conv.competing_branches.remove(idx);
            }
            if let Some(old_tip) = old_active_competing {
                conv.record_competing_branch(old_tip);
            }
            conv.active_steps.retain(|s| s.tip_epoch <= fork_epoch);
            conv.app_witnesses.retain(|&ep, _| ep <= fork_epoch);
            for (ep, senders) in std::mem::take(&mut cand_witnesses) {
                conv.app_witnesses.entry(ep).or_default().extend(senders);
            }
            if crossed_own_commit || restored_own_commit {
                conv.require_replay_rotation = true;
            }
            for step in cand_steps {
                conv.record_active_step(step);
            }
        }

        Ok(MarmotProcessedEvent::EpochAdvanced {
            mls_group_id_hex: mls_group_id_hex.to_string(),
            new_epoch: cand_tip_epoch,
            members,
        })
    }

    /// Record an authenticated application message witness on a retained competing
    /// branch tip and switch to that branch if witness quorum makes it beat active.
    fn record_competing_branch_witness(
        &mut self,
        mls_group_id_hex: &str,
        mls_bytes: &[u8],
        comp_idx: usize,
    ) -> Result<MarmotProcessedEvent, String> {
        let live_group = self.load_group(mls_group_id_hex)?;
        let current_tip_epoch = live_group.epoch().as_u64();
        let gid_bytes = live_group.group_id().as_slice().to_vec();
        let current_group_data = self
            .group_index
            .get(mls_group_id_hex)
            .cloned()
            .ok_or_else(|| format!("unknown MLS group {mls_group_id_hex}"))?;

        let comp = match self
            .convergence
            .get(mls_group_id_hex)
            .and_then(|c| c.competing_branches.get(comp_idx))
            .cloned()
        {
            Some(c) => c,
            None => return Ok(MarmotProcessedEvent::Ignored),
        };
        if current_tip_epoch.saturating_sub(comp.fork_epoch) > convergence::MAX_REWIND_COMMITS {
            return Ok(MarmotProcessedEvent::Ignored);
        }

        let probe = convergence::seed_probe_provider(&comp.anchor)?;
        let gid = GroupId::from_slice(&gid_bytes);
        let mut probe_group = MlsGroup::load(probe.storage(), &gid)
            .map_err(|e| format!("load competing witness probe: {e:?}"))?
            .ok_or_else(|| "competing witness probe group missing".to_string())?;
        let mls_in = MlsMessageIn::tls_deserialize_exact(mls_bytes)
            .map_err(|e| format!("deserialize competing app msg: {e}"))?;
        let proto_msg = mls_in
            .try_into_protocol_message()
            .map_err(|e| format!("competing app msg not ProtocolMessage: {e:?}"))?;
        let processed = match probe_group.process_message(&probe, proto_msg) {
            Ok(p) => p,
            Err(_) => return Ok(MarmotProcessedEvent::Ignored),
        };
        let sender_identity = extract_basic_credential_identity(processed.credential())?;
        let sender_pk_bytes = PublicKey::parse(&sender_identity)
            .map_err(|e| format!("invalid competing witness pubkey: {e}"))?
            .to_bytes();
        let msg_epoch = processed.epoch().as_u64();
        if !matches!(
            processed.into_content(),
            ProcessedMessageContent::ApplicationMessage(_)
        ) {
            return Ok(MarmotProcessedEvent::Ignored);
        }

        // Update witnesses on the competing branch and re-score against active.
        let mut updated_witnesses = comp.app_witnesses.clone();
        updated_witnesses
            .entry(msg_epoch)
            .or_default()
            .insert(sender_pk_bytes);
        let cand_score = convergence::compute_branch_score(
            comp.fork_epoch,
            comp.tip_epoch,
            &updated_witnesses,
            comp.priority,
            comp.committer_pubkey,
            comp.commit_digest,
        );
        let active_score = {
            let Some(conv) = self.convergence.get(mls_group_id_hex) else {
                return Ok(MarmotProcessedEvent::Ignored);
            };
            let Some(active_tip) = conv.active_tip_step(current_tip_epoch) else {
                return Ok(MarmotProcessedEvent::Ignored);
            };
            convergence::compute_branch_score(
                comp.fork_epoch,
                current_tip_epoch,
                &conv.app_witnesses,
                active_tip.priority,
                active_tip.committer_pubkey,
                active_tip.commit_digest,
            )
        };

        if convergence::compare_branch_scores(&cand_score, &active_score) != Ordering::Greater {
            if let Some(conv) = self.convergence.get_mut(mls_group_id_hex)
                && let Some(slot) = conv.competing_branches.get_mut(comp_idx)
            {
                slot.app_witnesses = updated_witnesses;
            }
            return Ok(MarmotProcessedEvent::Ignored);
        }

        // Competing branch now beats active thanks to authenticated witness quorum!
        let crossed_own_commit = self
            .convergence
            .get(mls_group_id_hex)
            .is_some_and(|c| c.has_own_commit_after(comp.fork_epoch));
        // Demote displaced active tip into competing_branches before overwriting live state.
        let old_active_competing = self
            .convergence
            .get(mls_group_id_hex)
            .and_then(|c| c.active_tip_step(current_tip_epoch).cloned())
            .and_then(|step| {
                let live_key = self.export_group_event_key(&live_group).ok()?;
                let live_anchor = step.own_commit_checkpoint.clone().or_else(|| {
                    convergence::capture_group_anchor(
                        &self.provider,
                        &gid_bytes,
                        current_tip_epoch,
                        current_group_data.clone(),
                    )
                    .ok()
                })?;
                let (active_w, active_branch_steps) = self
                    .convergence
                    .get(mls_group_id_hex)
                    .map(|c| {
                        let steps = c
                            .active_steps
                            .iter()
                            .filter(|s| s.tip_epoch > comp.fork_epoch)
                            .cloned()
                            .collect();
                        (c.app_witnesses.clone(), steps)
                    })
                    .unwrap_or_default();
                Some(convergence::CompetingBranchTip {
                    fork_epoch: comp.fork_epoch,
                    tip_epoch: current_tip_epoch,
                    priority: step.priority,
                    committer_pubkey: step.committer_pubkey,
                    commit_digest: step.commit_digest,
                    is_own_commit: step.is_own_commit,
                    group_event_key: live_key,
                    anchor: live_anchor,
                    app_witnesses: active_w,
                    steps: active_branch_steps,
                })
            });
        // Re-seed clean pre-witness probe anchor so live state has unconsumed ratchets
        // cleanly restored for `comp.tip_epoch`.
        let clean_probe = convergence::seed_probe_provider(&comp.anchor)?;
        let clean_group = MlsGroup::load(clean_probe.storage(), &gid)
            .map_err(|e| format!("load winning competing group: {e:?}"))?
            .ok_or_else(|| "winning competing group missing".to_string())?;
        convergence::apply_probe_to_live(&self.provider, &clean_probe, &gid_bytes)?;
        let members = collect_group_members(&clean_group);
        self.record_epoch_exporters(mls_group_id_hex, &clean_group);
        if comp.anchor.group_data.nostr_group_id != current_group_data.nostr_group_id {
            self.record_rotated_nostr_route(
                mls_group_id_hex,
                comp.tip_epoch,
                current_group_data.nostr_group_id_hex(),
            );
        }
        self.group_index
            .insert(mls_group_id_hex.to_string(), comp.anchor.group_data.clone());
        self.rebuild_nostr_route_index();

        let conv = self
            .convergence
            .entry(mls_group_id_hex.to_string())
            .or_default();
        if comp_idx < conv.competing_branches.len() {
            conv.competing_branches.remove(comp_idx);
        }
        if let Some(old_tip) = old_active_competing {
            conv.record_competing_branch(old_tip);
        }
        conv.active_steps.retain(|s| s.tip_epoch <= comp.fork_epoch);
        conv.app_witnesses.retain(|&ep, _| ep <= comp.fork_epoch);
        for (ep, senders) in updated_witnesses {
            conv.app_witnesses.entry(ep).or_default().extend(senders);
        }
        if crossed_own_commit || comp.is_own_commit {
            conv.require_replay_rotation = true;
        }
        if comp.steps.is_empty() {
            conv.record_active_step(convergence::CommitStepRecord {
                parent_epoch: comp.tip_epoch.saturating_sub(1),
                tip_epoch: comp.tip_epoch,
                priority: comp.priority,
                committer_pubkey: comp.committer_pubkey,
                commit_digest: comp.commit_digest,
                is_own_commit: comp.is_own_commit,
                own_commit_checkpoint: comp.is_own_commit.then_some(comp.anchor),
            });
        } else {
            for step in comp.steps {
                conv.record_active_step(step);
            }
        }

        Ok(MarmotProcessedEvent::EpochAdvanced {
            mls_group_id_hex: mls_group_id_hex.to_string(),
            new_epoch: comp.tip_epoch,
            members,
        })
    }


    pub(super) fn export_group_event_key(&self, group: &MlsGroup) -> Result<Zeroizing<[u8; 32]>, String> {
        let exported = group
            .export_secret(self.provider.crypto(), EXPORTER_LABEL, EXPORTER_CONTEXT, 32)
            .map_err(|e| format!("MLS export_secret(group-event) failed: {e:?}"))?;
        let mut key = Zeroizing::new([0u8; 32]);
        key.copy_from_slice(exported.as_slice());
        Ok(key)
    }

    pub(super) fn export_media_secret_for_group(&self, group: &MlsGroup) -> Result<Zeroizing<[u8; 32]>, String> {
        let exported = group
            .export_secret(
                self.provider.crypto(),
                EXPORTER_LABEL,
                EXPORTER_MEDIA_CONTEXT,
                32,
            )
            .map_err(|e| format!("MLS export_secret(encrypted-media) failed: {e:?}"))?;
        let mut key = Zeroizing::new([0u8; 32]);
        key.copy_from_slice(exported.as_slice());
        Ok(key)
    }

    pub(super) fn record_epoch_exporters(&mut self, mls_group_id_hex: &str, group: &MlsGroup) {
        let epoch = group.epoch().as_u64();
        if let Ok(key) = self.export_group_event_key(group) {
            let entry = self
                .retained_group_event_keys
                .entry(mls_group_id_hex.to_string())
                .or_default();
            if !entry.iter().any(|(ep, _)| *ep == epoch) {
                entry.push((epoch, key));
                if entry.len() > MAX_RETAINED_EXPORTER_EPOCHS {
                    let excess = entry.len() - MAX_RETAINED_EXPORTER_EPOCHS;
                    entry.drain(0..excess);
                }
            }
        }
        if let Ok(mkey) = self.export_media_secret_for_group(group) {
            let entry = self
                .retained_media_keys
                .entry(mls_group_id_hex.to_string())
                .or_default();
            if !entry.iter().any(|(ep, _)| *ep == epoch) {
                entry.push((epoch, mkey));
                if entry.len() > MAX_RETAINED_EXPORTER_EPOCHS {
                    let excess = entry.len() - MAX_RETAINED_EXPORTER_EPOCHS;
                    entry.drain(0..excess);
                }
            }
        }
    }

    pub(super) fn peel_with_candidate_keys_ext(
        &self,
        mls_group_id_hex: &str,
        group: &MlsGroup,
        content: &str,
    ) -> Result<(Vec<u8>, Option<usize>), String> {
        let current_key = self.export_group_event_key(group)?;
        if let Ok(plain) = peel_kind_445_content(content, &current_key) {
            return Ok((plain, None));
        }
        if let Some(retained) = self.retained_group_event_keys.get(mls_group_id_hex) {
            for (_ep, past_key) in retained.iter().rev() {
                if **past_key == *current_key {
                    continue;
                }
                if let Ok(plain) = peel_kind_445_content(content, past_key) {
                    return Ok((plain, None));
                }
            }
        }
        if let Some(conv) = self.convergence.get(mls_group_id_hex) {
            for (idx, comp) in conv.competing_branches.iter().enumerate() {
                if let Ok(plain) = peel_kind_445_content(content, &comp.group_event_key) {
                    return Ok((plain, Some(idx)));
                }
            }
        }
        Err("kind-445 outer ChaCha20Poly1305 decryption failed (wrong epoch or tampered)".into())
    }

    pub(super) fn seal_kind_445(
        &self,
        nostr_group_id_hex: &str,
        exporter_key: &[u8; 32],
        mls_bytes: &[u8],
        now_secs: u64,
    ) -> Result<Event, String> {
        let rand_nonce = self
            .provider
            .rand()
            .random_vec(NONCE_LEN)
            .map_err(|e| format!("generate kind-445 nonce: {e:?}"))?;
        let mut nonce = [0u8; NONCE_LEN];
        nonce.copy_from_slice(&rand_nonce);

        let cipher = ChaCha20Poly1305::new_from_slice(exporter_key)
            .map_err(|e| format!("init ChaCha20Poly1305: {e}"))?;
        let ciphertext = cipher
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: mls_bytes,
                    aad: b"",
                },
            )
            .map_err(|_| "ChaCha20Poly1305 encrypt failed".to_string())?;

        let mut framed = Vec::with_capacity(NONCE_LEN + ciphertext.len());
        framed.extend_from_slice(&nonce);
        framed.extend_from_slice(&ciphertext);
        let content = BASE64_STANDARD.encode(&framed);

        // Fresh ephemeral Nostr key per kind-445 event (never the account identity).
        let ephemeral = Keys::generate();
        EventBuilder::new(Kind::Custom(KIND_GROUP_MESSAGE), content)
            .tag(Tag::custom("h", [nostr_group_id_hex.to_string()]))
            .custom_created_at(Timestamp::from(now_secs))
            .finalize(&ephemeral)
            .map_err(|e| format!("sign ephemeral kind-445 event: {e}"))
    }
}

fn peel_kind_445_content(content: &str, exporter_key: &[u8; 32]) -> Result<Vec<u8>, String> {
    let decoded = BASE64_STANDARD
        .decode(content.trim())
        .map_err(|e| format!("kind-445 content is not valid base64: {e}"))?;
    if decoded.len() < MIN_SEALED_GROUP_BYTES {
        return Err(format!(
            "kind-445 decoded payload too short ({} bytes, need at least {MIN_SEALED_GROUP_BYTES})",
            decoded.len()
        ));
    }
    let (nonce, ciphertext) = decoded.split_at(NONCE_LEN);
    let cipher = ChaCha20Poly1305::new_from_slice(exporter_key)
        .map_err(|e| format!("init ChaCha20Poly1305: {e}"))?;
    cipher
        .decrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: ciphertext,
                aad: b"",
            },
        )
        .map_err(|_| {
            "kind-445 outer ChaCha20Poly1305 decryption failed (wrong epoch or tampered)".to_string()
        })
}

