//! MIP-05 `marmot-push-v2` (`kinds 446–449`) MLS-internal push gossip registry,
//! leaf-bound verification, epoch-advance pruning, repair-ask snapshots,
//! pre-departure removals, and `8 + 1` anonymous trigger batch construction.

use super::*;
use crate::mdk_storage::partitions::{
    StoredLocalPushConfigV2, StoredPushTokenRecordV2, StoredPushTokenTombstoneV2,
};
use crate::push_v2::{
    KIND_MIP05_TOKEN_LIST, KIND_MIP05_TOKEN_REMOVAL, KIND_MIP05_TOKEN_UPDATE, MIP05_V2_CHUNK_BYTES,
    MIP05_V2_VERSION_TAG, PushGossipVersion, PushPlatformV2, PushServerKemConfig,
    PushTokenAnnouncePayloadV2, PushTokenGossipEntryV2, PushTokenGossipPayloadV2,
    PushTokenRemovalEntryV2, PushTokenRemovalPayloadV2, build_padded_trigger_gift_wraps_v2,
    encrypt_token_v2, enforce_push_gossip_version, format_push_token_fingerprint,
    push_have_element_v2, push_token_fingerprint_v1,
};
use cgka_traits::app_components::LeafInstanceV1;
use nostrblue_protocol::marmot_types::{MarmotPushGossipGroupStatus, MarmotPushTriggerBatch};

/// Maximum entries accepted or emitted in one `kind 447` / `448` / `449` gossip message.
const MAX_PUSH_GOSSIP_ENTRIES: usize = 32;
/// Maximum `have` elements parsed from an incoming `kind 447` announce.
const MAX_PUSH_HAVE_ELEMENTS: usize = 4_096;

fn parse_fingerprint_12(raw: &str) -> Result<[u8; 12], String> {
    let trimmed = raw.trim();
    let hex_part = trimmed.strip_prefix("sha256:").unwrap_or(trimmed);
    let bytes = hex::decode(hex_part)
        .map_err(|e| format!("invalid token_fingerprint hex: {e}"))?;
    bytes
        .try_into()
        .map_err(|_| "token_fingerprint must be 12 bytes (24 hex chars)".to_string())
}

fn parse_leaf_instance(hex_str: &str) -> Result<LeafInstanceV1, String> {
    let raw = parse_hex_32("leaf_instance_id_hex", hex_str)?;
    LeafInstanceV1::new(raw).map_err(|e| format!("invalid leaf_instance_id: {e}"))
}

fn canonical_push_key(
    member_id_hex: &str,
    leaf_index: u32,
    leaf_instance_id_hex: &str,
    leaf_sig_key_hash_hex: &str,
) -> (String, u32, String, String) {
    (
        member_id_hex.trim().to_ascii_lowercase(),
        leaf_index,
        leaf_instance_id_hex.trim().to_ascii_lowercase(),
        leaf_sig_key_hash_hex.trim().to_ascii_lowercase(),
    )
}

fn stored_record_to_wire(r: &StoredPushTokenRecordV2) -> PushTokenGossipEntryV2 {
    PushTokenGossipEntryV2 {
        member_id_hex: r.member_id_hex.clone(),
        leaf_index: r.leaf_index,
        leaf_instance_id_hex: r.leaf_instance_id_hex.clone(),
        platform: r.platform.clone(),
        token_fingerprint: r.token_fingerprint.clone(),
        server_pubkey_hex: r.server_pubkey_hex.clone(),
        relay_hint: r.relay_hint.clone(),
        encrypted_token: r.encrypted_token_b64.clone(),
        owner_ts: r.owner_ts,
        owner_sig: r.owner_sig_b64.clone(),
    }
}

impl MdkAccountSession {
    fn group_push_gossip_status(&self, gid: &GroupId) -> Option<MarmotPushGossipGroupStatus> {
        let gid_hex = hex::encode(gid.as_slice());
        if self.is_device_group_id(gid) {
            return None;
        }
        let ctx = self.engine().ok()?.group_push_v2_context(gid).ok()?;
        let (tokens, _, own_binding) = self.storage.list_group_push_v2_tokens(gid).ok()?;
        let own_leaf_idx = ctx.own_leaf_index;
        let own_member_hex = self.pubkey_hex.as_str();
        let active_peer_tokens = tokens
            .iter()
            .filter(|t| {
                !(t.member_id_hex.eq_ignore_ascii_case(own_member_hex)
                    && t.leaf_index == own_leaf_idx)
            })
            .count();
        Some(MarmotPushGossipGroupStatus {
            mls_group_id_hex: gid_hex,
            active_peer_tokens,
            own_announced: own_binding.is_some(),
            v2_supported: ctx.all_leaves_advertise_push_v2 || ctx.is_pq_ciphersuite,
        })
    }

    fn emit_push_status_effect(&self, gid: &GroupId, effects: &mut MarmotDrainedEffects) {
        if let Some(status) = self.group_push_gossip_status(gid) {
            effects
                .push_gossip_statuses
                .retain(|s| s.mls_group_id_hex != status.mls_group_id_hex);
            effects.push_gossip_statuses.push(status);
        }
    }

    fn send_push_gossip_app_event(
        &mut self,
        gid: &GroupId,
        kind: u16,
        content: String,
        now_secs: u64,
        effects: &mut MarmotDrainedEffects,
    ) -> bool {
        let inner_ev = MarmotAppEvent::new(
            self.pubkey_hex.clone(),
            now_secs,
            u64::from(kind),
            Vec::new(),
            content,
        );
        let Ok(payload) = inner_ev.encode() else {
            return false;
        };
        let group_relays = self
            .extract_group_summary(gid)
            .map(|g| g.relays)
            .unwrap_or_default();
        if let Ok(SendResult::ApplicationMessage { msg, .. }) = self.engine_mut().and_then(|e| {
            e.send(SendIntent::AppMessage {
                group_id: gid.clone(),
                payload,
                expected_epoch: None,
                only_to_members: None,
            })
            .map_err(|err| err.to_string())
        }) && let Ok(outer_ev) = transport_message_to_nostr_event(&msg)
        {
            effects.auto_app_messages.push((outer_ev, group_relays));
            true
        } else {
            false
        }
    }

    /// Verify and ingest an incoming MLS-internal MIP-05 `marmot-push-v2`
    /// gossip message (`kind 447` announce/repair-ask, `kind 448` snapshot,
    /// `kind 449` removal), keeping it completely hidden from chat timelines.
    pub(super) fn handle_incoming_push_gossip(
        &mut self,
        gid: &GroupId,
        inner_kind: u16,
        app_ev: &MarmotAppEvent,
        now_secs: u64,
        effects: &mut MarmotDrainedEffects,
    ) {
        if self.is_device_group_id(gid) {
            return;
        }
        let gid_hex = hex::encode(gid.as_slice());
        // Check group acceptance (zero-fetch privacy wall) & anti-downgrade.
        if !self.can_gossip_push_tokens_for_group(&gid_hex).unwrap_or(false) {
            return;
        }
        let Ok(ctx) = self.engine().and_then(|e| {
            e.group_push_v2_context(gid).map_err(|err| err.to_string())
        }) else {
            return;
        };

        match inner_kind {
            KIND_MIP05_TOKEN_UPDATE | KIND_MIP05_TOKEN_LIST => {
                // Parse version first for anti-downgrade enforcement.
                let Ok(root) = serde_json::from_str::<serde_json::Value>(&app_ev.content) else {
                    return;
                };
                let version_str = root.get("v").and_then(|v| v.as_str()).unwrap_or_default();
                let gossip_ver = if version_str == MIP05_V2_VERSION_TAG {
                    PushGossipVersion::V2
                } else {
                    PushGossipVersion::V1
                };
                if enforce_push_gossip_version(
                    gossip_ver,
                    ctx.ciphersuite_id,
                    ctx.requires_account_identity_proof_v3,
                )
                .is_err()
                {
                    return;
                }
                if gossip_ver != PushGossipVersion::V2 {
                    return;
                }

                let (tokens, repair_have): (Vec<PushTokenGossipEntryV2>, Option<HashSet<String>>) =
                    if inner_kind == KIND_MIP05_TOKEN_UPDATE {
                        let Ok(payload) =
                            serde_json::from_str::<PushTokenAnnouncePayloadV2>(&app_ev.content)
                        else {
                            return;
                        };
                        let has_have_field = root.get("have").and_then(|v| v.as_array()).is_some();
                        let ask = if has_have_field {
                            let set: HashSet<String> = payload
                                .have
                                .into_iter()
                                .take(MAX_PUSH_HAVE_ELEMENTS)
                                .collect();
                            Some(set)
                        } else if payload.tokens.is_empty() {
                            Some(HashSet::new())
                        } else {
                            None
                        };
                        (payload.tokens, ask)
                    } else {
                        let Ok(payload) =
                            serde_json::from_str::<PushTokenGossipPayloadV2>(&app_ev.content)
                        else {
                            return;
                        };
                        (payload.tokens, None)
                    };

                for entry in tokens.into_iter().take(MAX_PUSH_GOSSIP_ENTRIES) {
                    let _ = self.verify_and_store_push_token_entry_v2(gid, &gid_hex, &entry);
                }

                // Answer missing-digest `have` repair-asks from other members with a
                // bounded `kind 448` snapshot (`PushTokenGossipPayloadV2`, no `have`).
                if let Some(ref have_set) = repair_have
                    && !app_ev.pubkey.eq_ignore_ascii_case(&self.pubkey_hex)
                {
                    self.emit_push_v2_snapshot_for_group(gid, Some(have_set), now_secs, effects);
                }

                self.emit_push_status_effect(gid, effects);
            }
            KIND_MIP05_TOKEN_REMOVAL => {
                let Ok(payload) =
                    serde_json::from_str::<PushTokenRemovalPayloadV2>(&app_ev.content)
                else {
                    return;
                };
                if payload.v != MIP05_V2_VERSION_TAG {
                    return;
                }
                for rem in payload.removals.into_iter().take(MAX_PUSH_GOSSIP_ENTRIES) {
                    let _ = self.verify_and_store_push_removal_entry_v2(gid, &gid_hex, &rem);
                }
                self.emit_push_status_effect(gid, effects);
            }
            _ => {}
        }
    }

    fn verify_and_store_push_token_entry_v2(
        &self,
        gid: &GroupId,
        gid_hex: &str,
        entry: &PushTokenGossipEntryV2,
    ) -> Result<bool, String> {
        let member_id = parse_hex_32("member_id_hex", &entry.member_id_hex)?;
        let leaf_instance_id = parse_leaf_instance(&entry.leaf_instance_id_hex)?;
        let platform = PushPlatformV2::parse_strict(&entry.platform)?;
        let server_pubkey = parse_hex_32("server_pubkey_hex", &entry.server_pubkey_hex)?;
        let token_fingerprint = parse_fingerprint_12(&entry.token_fingerprint)?;
        let enc_bytes = BASE64_STANDARD
            .decode(entry.encrypted_token.as_bytes())
            .map_err(|e| format!("invalid encrypted_token base64: {e}"))?;
        let enc_arr: [u8; MIP05_V2_CHUNK_BYTES] = enc_bytes
            .try_into()
            .map_err(|_| "invalid EncryptedTokenV2 chunk length".to_string())?;
        let sig_bytes = BASE64_STANDARD
            .decode(entry.owner_sig.as_bytes())
            .map_err(|e| format!("invalid owner_sig base64: {e}"))?;
        if let Some(ref hint) = entry.relay_hint
            && validate_nostr_relay_url(hint).is_err()
        {
            return Err("invalid push relay_hint URL".to_string());
        }

        let verify_input = PushRecordV2VerificationInput {
            member_id,
            leaf_index: entry.leaf_index,
            leaf_instance_id,
            platform: platform.platform_byte(),
            server_pubkey,
            token_fingerprint,
            owner_ts: entry.owner_ts,
            payload: PushSignedRecordV2Payload::Token {
                relay_hint: entry.relay_hint.as_deref(),
                encrypted_token: &enc_arr,
            },
        };
        let Some(verified) = self.verify_push_record_v2(gid_hex, &verify_input, &sig_bytes)? else {
            return Ok(false);
        };

        let leaf_sig_key_hash_hex = hex::encode(verified.leaf_sig_key_hash);
        let record_digest_v2_hex = hex::encode(verified.record_digest_v2);
        let key = canonical_push_key(
            &entry.member_id_hex,
            entry.leaf_index,
            &entry.leaf_instance_id_hex,
            &leaf_sig_key_hash_hex,
        );
        let record = StoredPushTokenRecordV2 {
            member_id_hex: key.0.clone(),
            leaf_index: entry.leaf_index,
            leaf_instance_id_hex: key.2.clone(),
            leaf_sig_key_hash_hex: key.3.clone(),
            platform: entry.platform.clone(),
            token_fingerprint: entry.token_fingerprint.to_ascii_lowercase(),
            server_pubkey_hex: entry.server_pubkey_hex.to_ascii_lowercase(),
            relay_hint: entry.relay_hint.clone(),
            encrypted_token_b64: entry.encrypted_token.clone(),
            owner_ts: entry.owner_ts,
            owner_sig_b64: entry.owner_sig.clone(),
            record_digest_v2_hex,
        };

        let stored = self
            .storage
            .with_group_push_v2_mut(gid, |tokens, tombstones, _| {
                // Respect newer or equal-timestamp tombstone for the same canonical binding.
                if let Some(tomb) = tombstones.get(&key)
                    && tomb.owner_ts >= record.owner_ts
                {
                    return false;
                }
                let replace = tokens.get(&key).is_none_or(|cur| {
                    (record.owner_ts, record.record_digest_v2_hex.as_str())
                        > (cur.owner_ts, cur.record_digest_v2_hex.as_str())
                });
                if replace {
                    tombstones.remove(&key);
                    tokens.insert(key, record);
                    true
                } else {
                    false
                }
            })
            .map_err(|e| format!("failed persisting push_v2 token: {e}"))?;
        Ok(stored)
    }

    fn verify_and_store_push_removal_entry_v2(
        &self,
        gid: &GroupId,
        gid_hex: &str,
        rem: &PushTokenRemovalEntryV2,
    ) -> Result<bool, String> {
        let member_id = parse_hex_32("member_id_hex", &rem.member_id_hex)?;
        let leaf_instance_id = parse_leaf_instance(&rem.leaf_instance_id_hex)?;
        let platform = PushPlatformV2::parse_strict(&rem.platform)?;
        let server_pubkey = parse_hex_32("server_pubkey_hex", &rem.server_pubkey_hex)?;
        let token_fingerprint = parse_fingerprint_12(&rem.token_fingerprint)?;
        let sig_bytes = BASE64_STANDARD
            .decode(rem.owner_sig.as_bytes())
            .map_err(|e| format!("invalid removal owner_sig base64: {e}"))?;

        let verify_input = PushRecordV2VerificationInput {
            member_id,
            leaf_index: rem.leaf_index,
            leaf_instance_id,
            platform: platform.platform_byte(),
            server_pubkey,
            token_fingerprint,
            owner_ts: rem.owner_ts,
            payload: PushSignedRecordV2Payload::Removal,
        };
        let Some(verified) = self.verify_push_record_v2(gid_hex, &verify_input, &sig_bytes)? else {
            return Ok(false);
        };

        let leaf_sig_key_hash_hex = hex::encode(verified.leaf_sig_key_hash);
        let record_digest_v2_hex = hex::encode(verified.record_digest_v2);
        let key = canonical_push_key(
            &rem.member_id_hex,
            rem.leaf_index,
            &rem.leaf_instance_id_hex,
            &leaf_sig_key_hash_hex,
        );
        let tomb = StoredPushTokenTombstoneV2 {
            member_id_hex: key.0.clone(),
            leaf_index: rem.leaf_index,
            leaf_instance_id_hex: key.2.clone(),
            leaf_sig_key_hash_hex: key.3.clone(),
            platform: rem.platform.clone(),
            token_fingerprint: rem.token_fingerprint.to_ascii_lowercase(),
            server_pubkey_hex: rem.server_pubkey_hex.to_ascii_lowercase(),
            owner_ts: rem.owner_ts,
            owner_sig_b64: rem.owner_sig.clone(),
            record_digest_v2_hex,
        };

        let removed = self
            .storage
            .with_group_push_v2_mut(gid, |tokens, tombstones, _| {
                if let Some(cur) = tokens.get(&key)
                    && cur.owner_ts > tomb.owner_ts
                {
                    return false;
                }
                tokens.remove(&key);
                let replace_tomb = tombstones
                    .get(&key)
                    .is_none_or(|cur| tomb.owner_ts >= cur.owner_ts);
                if replace_tomb {
                    tombstones.insert(key, tomb);
                }
                true
            })
            .map_err(|e| format!("failed persisting push_v2 tombstone: {e}"))?;
        Ok(removed)
    }

    /// Prune stored push tokens & tombstones whose canonical 4-tuple leaf
    /// binding `(member_id, leaf_index, leaf_instance_id, leaf_sig_key_hash)`
    /// disappeared from `gid`'s current ratchet tree, and re-announce our own
    /// token if our own leaf rotated.
    pub(super) fn prune_stale_push_tokens_for_group(
        &mut self,
        gid: &GroupId,
        now_secs: u64,
        effects: &mut MarmotDrainedEffects,
    ) {
        if self.is_device_group_id(gid) {
            return;
        }
        let Ok(ctx) = self.engine().and_then(|e| {
            e.group_push_v2_context(gid).map_err(|err| err.to_string())
        }) else {
            return;
        };
        let mut live_bindings: HashSet<(String, u32, String, String)> = HashSet::new();
        for leaf in &ctx.leaves {
            let Some(inst) = leaf.leaf_instance_id else {
                continue;
            };
            live_bindings.insert(canonical_push_key(
                &hex::encode(leaf.member.as_slice()),
                leaf.leaf_index,
                &hex::encode(inst.as_bytes()),
                &hex::encode(leaf.leaf_sig_key_hash),
            ));
        }

        let own_inst_hex = ctx.own_leaf_instance_id.map(|i| hex::encode(i.as_bytes()));
        let mut needs_own_reannounce = false;
        let _ = self
            .storage
            .with_group_push_v2_mut(gid, |tokens, tombstones, own_binding| {
                tokens.retain(|k, _| live_bindings.contains(k));
                tombstones.retain(|k, _| live_bindings.contains(k));
                let binding_changed = match (own_binding.as_ref(), own_inst_hex.as_deref()) {
                    (Some((announced_inst, _)), Some(cur_inst)) => announced_inst != cur_inst,
                    (None, Some(_)) => true,
                    (Some(_), None) => true,
                    (None, None) => false,
                };
                if binding_changed {
                    *own_binding = None;
                    needs_own_reannounce = own_inst_hex.is_some();
                }
            });

        if needs_own_reannounce
            && self
                .storage
                .local_push_v2_config()
                .ok()
                .flatten()
                .is_some()
        {
            self.emit_push_v2_announce_for_group(gid, now_secs, effects);
        }
        self.emit_push_status_effect(gid, effects);
    }

    /// Emit a canonical `kind 447` `PushTokenAnnouncePayloadV2` (always
    /// serializing `"have": [...]`, even when empty) for `gid`. Strictly
    /// suppressed while `pending_confirmation`, declined, removed, or disbanded.
    pub(super) fn emit_push_v2_announce_for_group(
        &mut self,
        gid: &GroupId,
        now_secs: u64,
        effects: &mut MarmotDrainedEffects,
    ) {
        if self.is_device_group_id(gid) {
            return;
        }
        let gid_hex = hex::encode(gid.as_slice());
        if !self.can_gossip_push_tokens_for_group(&gid_hex).unwrap_or(false) {
            return;
        }
        let Ok((existing_tokens, existing_tombstones, _)) =
            self.storage.list_group_push_v2_tokens(gid)
        else {
            return;
        };

        // Build `have` array from all currently verified records & tombstones.
        let mut have: Vec<String> = Vec::new();
        for rec in &existing_tokens {
            if let Ok(digest) = parse_hex_32("digest", &rec.record_digest_v2_hex) {
                have.push(push_have_element_v2(&digest));
            }
        }
        for tomb in &existing_tombstones {
            if let Ok(digest) = parse_hex_32("digest", &tomb.record_digest_v2_hex) {
                have.push(push_have_element_v2(&digest));
            }
        }
        have.sort();
        have.dedup();

        // Sign our own token entry if local push-v2 config is enabled.
        let mut own_entries = Vec::new();
        if let Ok(Some(cfg)) = self.storage.local_push_v2_config()
            && let Ok(platform) = PushPlatformV2::parse_strict(&cfg.platform)
        {
            let kem_cfg = PushServerKemConfig {
                server_pubkey_hex: cfg.server_pubkey_hex.clone(),
                server_kem_pk_hex: cfg.server_kem_pk_hex.clone(),
                server_key_id_hex: String::new(),
                relay_hint: cfg.relay_hint.clone(),
            };
            match encrypt_token_v2(platform, cfg.token_utf8.as_bytes(), &kem_cfg).and_then(
                |enc_chunk| {
                    let fp = push_token_fingerprint_v1(
                        gid.as_slice(),
                        &self.pubkey.to_bytes(),
                        platform.platform_byte(),
                        cfg.token_utf8.as_bytes(),
                    )
                    .map_err(|e| format!("fingerprint: {e}"))?;
                    let signed = self.sign_push_record_v2(
                        &gid_hex,
                        platform.platform_byte(),
                        &cfg.server_pubkey_hex,
                        fp,
                        now_secs,
                        PushSignedRecordV2Payload::Token {
                            relay_hint: cfg.relay_hint.as_deref(),
                            encrypted_token: &enc_chunk,
                        },
                    )?;
                    Ok((enc_chunk, fp, signed))
                },
            ) {
                Ok((enc_chunk, fp, signed)) => {
                let fp_hex = format_push_token_fingerprint(&fp);
                let leaf_inst_hex = hex::encode(signed.leaf_instance_id.as_bytes());
                let leaf_sig_hash_hex = hex::encode(signed.leaf_sig_key_hash);
                let digest_hex = hex::encode(signed.record_digest_v2);
                let enc_b64 = BASE64_STANDARD.encode(enc_chunk);
                let sig_b64 = BASE64_STANDARD.encode(&signed.owner_sig);
                let wire = PushTokenGossipEntryV2 {
                    member_id_hex: self.pubkey_hex.clone(),
                    leaf_index: signed.leaf_index,
                    leaf_instance_id_hex: leaf_inst_hex.clone(),
                    platform: cfg.platform.clone(),
                    token_fingerprint: fp_hex.clone(),
                    server_pubkey_hex: cfg.server_pubkey_hex.to_ascii_lowercase(),
                    relay_hint: cfg.relay_hint.clone(),
                    encrypted_token: enc_b64.clone(),
                    owner_ts: now_secs,
                    owner_sig: sig_b64.clone(),
                };
                let key = canonical_push_key(
                    &self.pubkey_hex,
                    signed.leaf_index,
                    &leaf_inst_hex,
                    &leaf_sig_hash_hex,
                );
                let stored = StoredPushTokenRecordV2 {
                    member_id_hex: key.0.clone(),
                    leaf_index: signed.leaf_index,
                    leaf_instance_id_hex: leaf_inst_hex.clone(),
                    leaf_sig_key_hash_hex: leaf_sig_hash_hex,
                    platform: cfg.platform.clone(),
                    token_fingerprint: fp_hex.clone(),
                    server_pubkey_hex: cfg.server_pubkey_hex.to_ascii_lowercase(),
                    relay_hint: cfg.relay_hint.clone(),
                    encrypted_token_b64: enc_b64,
                    owner_ts: now_secs,
                    owner_sig_b64: sig_b64,
                    record_digest_v2_hex: digest_hex,
                };
                let _ = self
                    .storage
                    .with_group_push_v2_mut(gid, |tokens, tombstones, own_binding| {
                        tombstones.remove(&key);
                        tokens.insert(key, stored);
                        *own_binding = Some((leaf_inst_hex, fp_hex));
                    });
                let own_have = push_have_element_v2(&signed.record_digest_v2);
                if !have.contains(&own_have) {
                    have.push(own_have);
                    have.sort();
                }
                own_entries.push(wire);
                }
                Err(_err) => {}
            }
        }

        let announce = PushTokenAnnouncePayloadV2 {
            v: MIP05_V2_VERSION_TAG.to_string(),
            tokens: own_entries,
            have,
        };
        if let Ok(json) = serde_json::to_string(&announce) {
            let _ = self.send_push_gossip_app_event(
                gid,
                KIND_MIP05_TOKEN_UPDATE,
                json,
                now_secs,
                effects,
            );
        }
        self.emit_push_status_effect(gid, effects);
    }

    /// Emit a bounded `kind 448` (`PushTokenGossipPayloadV2`, NO `have` field)
    /// snapshot of verified group tokens (either all tokens after `MemberAdded`,
    /// or only those absent from a peer's `have` digest prefixes).
    pub(super) fn emit_push_v2_snapshot_for_group(
        &mut self,
        gid: &GroupId,
        peer_have: Option<&HashSet<String>>,
        now_secs: u64,
        effects: &mut MarmotDrainedEffects,
    ) {
        if self.is_device_group_id(gid) {
            return;
        }
        let gid_hex = hex::encode(gid.as_slice());
        if !self.can_gossip_push_tokens_for_group(&gid_hex).unwrap_or(false) {
            return;
        }
        let Ok((tokens, _, _)) = self.storage.list_group_push_v2_tokens(gid) else {
            return;
        };
        let to_send: Vec<PushTokenGossipEntryV2> = tokens
            .iter()
            .filter(|rec| match peer_have {
                Some(have_set) => parse_hex_32("digest", &rec.record_digest_v2_hex)
                    .ok()
                    .map(|d| push_have_element_v2(&d))
                    .is_none_or(|elem| !have_set.contains(&elem)),
                None => true,
            })
            .take(MAX_PUSH_GOSSIP_ENTRIES)
            .map(stored_record_to_wire)
            .collect();
        if to_send.is_empty() {
            return;
        }
        let payload = PushTokenGossipPayloadV2 {
            v: MIP05_V2_VERSION_TAG.to_string(),
            tokens: to_send,
        };
        if let Ok(json) = serde_json::to_string(&payload) {
            let _ = self.send_push_gossip_app_event(
                gid,
                KIND_MIP05_TOKEN_LIST,
                json,
                now_secs,
                effects,
            );
        }
    }

    /// Emit a pre-departure `kind 449` removal for our own leaf in `gid`.
    fn emit_push_v2_removal_for_group(
        &mut self,
        gid: &GroupId,
        now_secs: u64,
        effects: &mut MarmotDrainedEffects,
    ) {
        if self.is_device_group_id(gid) {
            return;
        }
        let gid_hex = hex::encode(gid.as_slice());
        if !self.can_gossip_push_tokens_for_group(&gid_hex).unwrap_or(false) {
            return;
        }
        let Ok(Some(cfg)) = self.storage.local_push_v2_config() else {
            return;
        };
        let Ok(platform) = PushPlatformV2::parse_strict(&cfg.platform) else {
            return;
        };
        let Ok(fp) = push_token_fingerprint_v1(
            gid.as_slice(),
            &self.pubkey.to_bytes(),
            platform.platform_byte(),
            cfg.token_utf8.as_bytes(),
        ) else {
            return;
        };
        let Ok(signed) = self.sign_push_record_v2(
            &gid_hex,
            platform.platform_byte(),
            &cfg.server_pubkey_hex,
            fp,
            now_secs,
            PushSignedRecordV2Payload::Removal,
        ) else {
            return;
        };
        let leaf_inst_hex = hex::encode(signed.leaf_instance_id.as_bytes());
        let leaf_sig_hash_hex = hex::encode(signed.leaf_sig_key_hash);
        let fp_hex = format_push_token_fingerprint(&fp);
        let sig_b64 = BASE64_STANDARD.encode(&signed.owner_sig);
        let key = canonical_push_key(
            &self.pubkey_hex,
            signed.leaf_index,
            &leaf_inst_hex,
            &leaf_sig_hash_hex,
        );
        let rem_entry = PushTokenRemovalEntryV2 {
            member_id_hex: self.pubkey_hex.clone(),
            leaf_index: signed.leaf_index,
            leaf_instance_id_hex: leaf_inst_hex.clone(),
            platform: cfg.platform.clone(),
            token_fingerprint: fp_hex.clone(),
            server_pubkey_hex: cfg.server_pubkey_hex.to_ascii_lowercase(),
            owner_ts: now_secs,
            owner_sig: sig_b64.clone(),
        };
        let tomb = StoredPushTokenTombstoneV2 {
            member_id_hex: key.0.clone(),
            leaf_index: signed.leaf_index,
            leaf_instance_id_hex: leaf_inst_hex,
            leaf_sig_key_hash_hex: leaf_sig_hash_hex,
            platform: cfg.platform.clone(),
            token_fingerprint: fp_hex,
            server_pubkey_hex: cfg.server_pubkey_hex.to_ascii_lowercase(),
            owner_ts: now_secs,
            owner_sig_b64: sig_b64,
            record_digest_v2_hex: hex::encode(signed.record_digest_v2),
        };
        let _ = self
            .storage
            .with_group_push_v2_mut(gid, |tokens, tombstones, own_binding| {
                tokens.remove(&key);
                tombstones.insert(key, tomb);
                *own_binding = None;
            });
        let payload = PushTokenRemovalPayloadV2 {
            v: MIP05_V2_VERSION_TAG.to_string(),
            removals: vec![rem_entry],
        };
        if let Ok(json) = serde_json::to_string(&payload) {
            let _ = self.send_push_gossip_app_event(
                gid,
                KIND_MIP05_TOKEN_REMOVAL,
                json,
                now_secs,
                effects,
            );
        }
        self.emit_push_status_effect(gid, effects);
    }

    /// Configure or disable this device's MIP-05 `marmot-push-v2` registration,
    /// announcing (`kind 447`) or removing (`kind 449`) across all accepted groups.
    #[allow(clippy::too_many_arguments)]
    pub fn push_v2_set_local_device_config(
        &mut self,
        enabled: bool,
        platform: String,
        token_utf8: String,
        server_pubkey_hex: String,
        server_kem_pk_hex: String,
        relay_hint: Option<String>,
        now_secs: u64,
    ) -> Result<MarmotMutationResult, String> {
        let now = self.refresh_now(now_secs);
        let mut effects = self.drain_effects(now)?;
        let gids: Vec<GroupId> = self.storage.list_groups().unwrap_or_default();

        if !enabled {
            for gid in &gids {
                self.emit_push_v2_removal_for_group(gid, now, &mut effects);
            }
            self.storage
                .set_local_push_v2_config(None)
                .map_err(|e| format!("failed clearing local push v2 config: {e}"))?;
        } else {
            let _ = PushPlatformV2::parse_strict(&platform)?;
            let kem_cfg = PushServerKemConfig {
                server_pubkey_hex: server_pubkey_hex.clone(),
                server_kem_pk_hex: server_kem_pk_hex.clone(),
                server_key_id_hex: String::new(),
                relay_hint: relay_hint.clone(),
            };
            kem_cfg.validate()?;
            self.storage
                .set_local_push_v2_config(Some(StoredLocalPushConfigV2 {
                    platform,
                    token_utf8,
                    server_pubkey_hex: server_pubkey_hex.trim().to_ascii_lowercase(),
                    server_kem_pk_hex: server_kem_pk_hex.trim().to_ascii_lowercase(),
                    relay_hint,
                    updated_at: now,
                }))
                .map_err(|e| format!("failed saving local push v2 config: {e}"))?;
            for gid in &gids {
                self.emit_push_v2_announce_for_group(gid, now, &mut effects);
            }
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
            effects,
        })
    }

    pub fn push_v2_announce_for_group(
        &mut self,
        mls_group_id_hex: &str,
        now_secs: u64,
    ) -> Result<MarmotMutationResult, String> {
        let now = self.refresh_now(now_secs);
        let gid = parse_group_id(mls_group_id_hex)?;
        let mut effects = self.drain_effects(now)?;
        self.emit_push_v2_announce_for_group(&gid, now, &mut effects);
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

    pub fn push_v2_prepare_departure_removals(
        &mut self,
        mls_group_id_hex: Option<&str>,
        now_secs: u64,
    ) -> Result<MarmotMutationResult, String> {
        let now = self.refresh_now(now_secs);
        let mut effects = self.drain_effects(now)?;
        if let Some(gid_hex) = mls_group_id_hex {
            let gid = parse_group_id(gid_hex)?;
            self.emit_push_v2_removal_for_group(&gid, now, &mut effects);
        } else {
            let gids: Vec<GroupId> = self.storage.list_groups().unwrap_or_default();
            for gid in &gids {
                self.emit_push_v2_removal_for_group(gid, now, &mut effects);
            }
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
            effects,
        })
    }

    /// Build `8 + 1` CSPRNG-padded anonymous NIP-59 `kind 446` trigger gift-wrap
    /// batches grouped by `server_pubkey_hex` for all active verified peer tokens
    /// in `mls_group_id_hex` (excluding this device's own leaf).
    pub fn push_v2_build_group_triggers(
        &self,
        mls_group_id_hex: &str,
        now_secs: u64,
    ) -> Result<Vec<MarmotPushTriggerBatch>, String> {
        let gid = parse_group_id(mls_group_id_hex)?;
        if self.is_device_group_id(&gid) {
            return Ok(Vec::new());
        }
        let gid_hex = hex::encode(gid.as_slice());
        if !self.can_gossip_push_tokens_for_group(&gid_hex).unwrap_or(false) {
            return Ok(Vec::new());
        }
        let Ok(ctx) = self.engine().and_then(|e| {
            e.group_push_v2_context(&gid).map_err(|err| err.to_string())
        }) else {
            return Ok(Vec::new());
        };
        let (tokens, _, _) = self
            .storage
            .list_group_push_v2_tokens(&gid)
            .map_err(|e| format!("failed listing push_v2 tokens: {e}"))?;
        if tokens.is_empty() {
            return Ok(Vec::new());
        }

        // Group verified `2,170`-byte EncryptedTokenV2 chunks by server pubkey.
        let mut by_server: BTreeMap<String, (Option<String>, Vec<[u8; MIP05_V2_CHUNK_BYTES]>)> =
            BTreeMap::new();
        for rec in tokens {
            // Never trigger our own active leaf (other linked devices of our account
            // at different `leaf_index` still receive push wakes).
            if rec.member_id_hex.eq_ignore_ascii_case(&self.pubkey_hex)
                && rec.leaf_index == ctx.own_leaf_index
            {
                continue;
            }
            let Ok(raw) = BASE64_STANDARD.decode(rec.encrypted_token_b64.as_bytes()) else {
                continue;
            };
            let Ok(chunk): Result<[u8; MIP05_V2_CHUNK_BYTES], _> = raw.try_into() else {
                continue;
            };
            let entry = by_server
                .entry(rec.server_pubkey_hex.clone())
                .or_insert_with(|| (rec.relay_hint.clone(), Vec::new()));
            if entry.0.is_none() && rec.relay_hint.is_some() {
                entry.0 = rec.relay_hint.clone();
            }
            entry.1.push(chunk);
        }

        let mut batches = Vec::new();
        for (server_pubkey_hex, (relay_hint, chunks)) in by_server {
            if chunks.is_empty() {
                continue;
            }
            if let Ok(gift_wrap_events) =
                build_padded_trigger_gift_wraps_v2(&server_pubkey_hex, &chunks, now_secs)
            {
                batches.push(MarmotPushTriggerBatch {
                    server_pubkey_hex,
                    relay_hint,
                    gift_wrap_events,
                });
            }
        }
        Ok(batches)
    }
}
