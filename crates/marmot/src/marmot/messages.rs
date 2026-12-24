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
use openmls::group::MlsGroup;
use openmls::messages::proposals::AppDataUpdateOperation;
use openmls::prelude::{MlsMessageIn, ProcessedMessageContent, ProtocolMessage};
use openmls_traits::random::OpenMlsRand;
use openmls_traits::OpenMlsProvider;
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
                    out.push((*ep, Zeroizing::new(*key)));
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

    /// Resolve a kind-445 `h`-tag (`nostr_group_id_hex`) to a joined
    /// `mls_group_id_hex`, checking active routes first and then retained past
    /// rotated `0x8004` routes (up to [`MAX_RETAINED_PAST_ROUTE_EPOCHS`] epochs).
    pub fn resolve_group_by_nostr_id(&self, nostr_group_id_hex: &str) -> Option<String> {
        if let Some((id, _)) = self
            .group_index
            .iter()
            .find(|(_, data)| data.nostr_group_id_hex() == nostr_group_id_hex)
        {
            return Some(id.clone());
        }
        for (gid, routes) in &self.past_nostr_routes {
            if self.group_index.contains_key(gid)
                && routes.iter().any(|(_, old_h)| old_h == nostr_group_id_hex)
            {
                return Some(gid.clone());
            }
        }
        None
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
    }

    pub(super) fn prune_past_nostr_routes(&mut self, mls_group_id_hex: &str, current_epoch: u64) {
        let min_epoch = current_epoch.saturating_sub(MAX_RETAINED_PAST_ROUTE_EPOCHS);
        if let Some(entry) = self.past_nostr_routes.get_mut(mls_group_id_hex) {
            entry.retain(|(rot_ep, _)| *rot_ep >= min_epoch);
            if entry.is_empty() {
                self.past_nostr_routes.remove(mls_group_id_hex);
            }
        }
    }

    /// Verify, peel (checking current + retained past epochs), and process an
    /// incoming **kind `445`** Marmot group event.
    pub fn process_group_event(&mut self, event: &Event) -> Result<MarmotProcessedEvent, String> {
        event
            .verify()
            .map_err(|e| format!("kind-445 signature invalid: {e}"))?;
        let nostr_group_id_hex = validate_kind_445_tags(event)?;

        let mls_group_id_hex = self
            .resolve_group_by_nostr_id(&nostr_group_id_hex)
            .ok_or_else(|| format!("no joined MLS group for h={nostr_group_id_hex}"))?;

        let mut group = self.load_group(&mls_group_id_hex)?;
        let mls_bytes = self.peel_with_candidate_keys(&mls_group_id_hex, &group, &event.content)?;

        let mls_in = MlsMessageIn::tls_deserialize_exact(&mls_bytes)
            .map_err(|e| format!("deserialize MLS message inside kind-445: {e}"))?;
        let protocol_msg: ProtocolMessage = mls_in
            .try_into_protocol_message()
            .map_err(|e| format!("expected MLS ProtocolMessage: {e:?}"))?;

        let processed = group
            .process_message(&self.provider, protocol_msg)
            .map_err(|e| format!("MLS process_message failed: {e:?}"))?;

        let sender_identity = extract_basic_credential_identity(processed.credential())?;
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
                self.record_epoch_exporters(&mls_group_id_hex, &group);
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
                self.record_epoch_exporters(&mls_group_id_hex, &group);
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
                entry.push((epoch, *key));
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
                entry.push((epoch, *mkey));
                if entry.len() > MAX_RETAINED_EXPORTER_EPOCHS {
                    let excess = entry.len() - MAX_RETAINED_EXPORTER_EPOCHS;
                    entry.drain(0..excess);
                }
            }
        }
    }

    pub(super) fn peel_with_candidate_keys(
        &self,
        mls_group_id_hex: &str,
        group: &MlsGroup,
        content: &str,
    ) -> Result<Vec<u8>, String> {
        let current_key = self.export_group_event_key(group)?;
        if let Ok(plain) = peel_kind_445_content(content, &current_key) {
            return Ok(plain);
        }
        if let Some(retained) = self.retained_group_event_keys.get(mls_group_id_hex) {
            for (_ep, past_key) in retained.iter().rev() {
                if past_key == &*current_key {
                    continue;
                }
                if let Ok(plain) = peel_kind_445_content(content, past_key) {
                    return Ok(plain);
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

