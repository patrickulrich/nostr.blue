//! Account-wide `0x8011` post-quantum ML-DSA-44 seed transfer (`kind 478`)
//! inside a post-quantum `0x800e` Device Group, aligned with MDK
//! `marmot-app/src/client/account_pq_seed.rs`.
//!
//! Wire format (strict canonical JSON, max 1,024 B):
//! `{"v":1,"to":"<64 lowercase hex slot>","seed":"<64 lowercase hex 32B seed>"}`
//!
//! Security invariants:
//! - Strictly gated to post-quantum device groups (`is_post_quantum_ciphersuite_id`).
//! - Never logged; wrapped in `Zeroizing` on all paths.
//! - Newly linked devices hold private KP issuance (`kind 459` replies) for
//!   `SEED_HOLD_SECS = 3600` until the account seed is adopted.
//! - Received seed is cryptographically verified to derive the exact ML-DSA-44
//!   public key carried in the sender's verified `0x8011` leaf proof.
//! - Re-signing `0x8011` proofs uses two-phase `effects.needs_pq_proof_resign`
//!   → `apply_pq_seed_proofs` so external signers (NIP-07/NIP-46/NIP-55) work
//!   seamlessly without reverse callbacks from the worker.

use super::*;
use nostrblue_protocol::marmot_types::KIND_ACCOUNT_PQ_SEED;

/// Maximum serialized byte size of an inner `kind 478` account PQ seed payload.
pub const MAX_ACCOUNT_PQ_SEED_CONTENT_BYTES: usize = 1_024;
/// Private KeyPackage issuance hold duration (1 hour) after joining a PQ device
/// group while waiting for the linker's `kind 478` account PQ seed transfer.
pub const PQ_SEED_HOLD_SECS: u64 = 3_600;
/// Initial repeat delay (1 hour) when re-sending `kind 478` to a newly linked sibling.
const SEED_REPEAT_INITIAL_SECS: u64 = 3_600;
/// Maximum repeat backoff (24 hours) when re-sending `kind 478`.
const SEED_REPEAT_MAX_SECS: u64 = 86_400;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct WireAccountPqSeed {
    v: u64,
    to: String,
    seed: String,
}

fn is_lower_hex_32(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Encode a canonical `kind 478` account PQ seed payload.
pub fn encode_account_pq_seed_payload(
    to_slot: &DeviceSlotId,
    seed: &[u8; 32],
) -> Zeroizing<String> {
    let to_hex = hex::encode(to_slot);
    let seed_hex = Zeroizing::new(hex::encode(seed));
    Zeroizing::new(format!(
        r#"{{"v":1,"to":"{to_hex}","seed":"{}"}}"#,
        seed_hex.as_str()
    ))
}

/// Decode and strictly validate an incoming `kind 478` account PQ seed payload.
pub fn decode_account_pq_seed_payload(
    content: &str,
) -> Result<(DeviceSlotId, Zeroizing<[u8; 32]>), String> {
    if content.len() > MAX_ACCOUNT_PQ_SEED_CONTENT_BYTES {
        return Err("kind 478 payload exceeds size bound".to_string());
    }
    let wire: WireAccountPqSeed =
        serde_json::from_str(content).map_err(|e| format!("invalid kind 478 JSON: {e}"))?;
    if wire.v != 1 {
        return Err(format!("unsupported kind 478 version {}", wire.v));
    }
    if !is_lower_hex_32(&wire.to) || !is_lower_hex_32(&wire.seed) {
        return Err("kind 478 `to` and `seed` must be 64-char lowercase hex".to_string());
    }
    let to_vec = hex::decode(&wire.to).map_err(|e| format!("invalid kind 478 `to`: {e}"))?;
    let mut to = [0u8; 32];
    to.copy_from_slice(&to_vec);
    let mut seed_vec =
        Zeroizing::new(hex::decode(&wire.seed).map_err(|e| format!("invalid kind 478 seed: {e}"))?);
    let mut seed = Zeroizing::new([0u8; 32]);
    seed.copy_from_slice(&seed_vec);
    seed_vec.zeroize();
    Ok((to, seed))
}

impl MdkAccountSession {
    /// Returns `true` when private KeyPackage issuance (`kind 459` replies)
    /// must be held because this device joined a PQ device group and is still
    /// waiting for the account's `0x8011` PQ seed (`kind 478`).
    pub(super) fn is_private_kp_held_for_pq_seed(&self, now_secs: u64) -> bool {
        let Ok(st) = self.storage.pq_seed_state() else {
            return false;
        };
        if st.holds_account_key {
            return false;
        }
        st.seed_hold_until.is_some_and(|until| now_secs < until)
    }

    /// Arm the 1-hour private KP hold when joining a PQ device group if our
    /// own `0x8011` ML-DSA-44 public key differs from the linker's leaf proof;
    /// otherwise mark `holds_account_key = true` immediately.
    pub(super) fn note_joined_device_group_for_pq_seed(
        &mut self,
        device_group_id: &GroupId,
        now_secs: u64,
    ) {
        let Ok(suite) = self.engine().and_then(|e| {
            e.group_ciphersuite(device_group_id)
                .map_err(|err| err.to_string())
        }) else {
            return;
        };
        if !is_post_quantum_ciphersuite_id(u16::from(suite)) {
            return;
        }
        let own_pq = self
            .engine()
            .ok()
            .and_then(|e| e.own_account_pq_pubkey(suite));
        let roster = self
            .engine()
            .ok()
            .and_then(|e| e.app_component(device_group_id, DEVICE_ROSTER_COMPONENT_ID).ok().flatten())
            .and_then(|b| decode_device_roster_v1(&b).ok());
        let linker_slot = roster
            .as_ref()
            .and_then(|r| r.devices.get(&self.primary_kp_slot))
            .and_then(|entry| entry.linked_by);
        let linker_pq = linker_slot.and_then(|slot| {
            self.device_group_leaf_pq_pubkey(device_group_id, roster.as_ref()?, &slot)
        });

        let already_matches = match (own_pq, linker_pq) {
            (Some(mine), Some(theirs)) => mine == theirs,
            // If we founded the group (no linker_slot), we already hold the account key.
            (_, None) if linker_slot.is_none() => true,
            _ => false,
        };

        let _ = self.storage.update_pq_seed_state(|st| {
            if already_matches {
                st.holds_account_key = true;
                st.seed_hold_until = None;
            } else if !st.holds_account_key && st.seed_hold_until.is_none() {
                st.seed_hold_until = Some(now_secs.saturating_add(PQ_SEED_HOLD_SECS));
            }
        });
    }

    /// Resolve a roster device's verified `0x8011` ML-DSA-44 public key from
    /// the device group's current ratchet tree.
    pub(super) fn device_group_leaf_pq_pubkey(
        &self,
        device_group_id: &GroupId,
        roster: &DeviceRosterV1,
        slot: &DeviceSlotId,
    ) -> Option<[u8; ML_DSA_44_PUBLIC_KEY_LEN]> {
        let engine = self.engine().ok()?;
        let leaves = engine
            .group_member_pq_keys(device_group_id, Some(roster))
            .ok()?;
        let found = leaves
            .into_iter()
            .find(|leaf| leaf.device_slot.as_ref() == Some(slot))?;
        let pk = found.pq_pubkey?;
        <[u8; ML_DSA_44_PUBLIC_KEY_LEN]>::try_from(pk.as_slice()).ok()
    }

    /// Handle an incoming inner `kind 478` account PQ seed transfer inside our
    /// trusted post-quantum `0x800e` Device Group.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn handle_incoming_account_pq_seed(
        &mut self,
        device_group_id: &GroupId,
        roster: &DeviceRosterV1,
        dg_suite: Ciphersuite,
        epoch: EpochId,
        sender_leaf_index: Option<u32>,
        app_ev: &MarmotAppEvent,
        now_secs: u64,
        effects: &mut MarmotDrainedEffects,
    ) -> bool {
        // Strictly refuse over classical device groups (wire confidentiality
        // must be post-quantum to transport the account ML-DSA-44 seed).
        if !is_post_quantum_ciphersuite_id(u16::from(dg_suite)) {
            return true;
        }
        let Ok((to_slot, seed)) = decode_account_pq_seed_payload(&app_ev.content) else {
            return true;
        };
        if to_slot != self.primary_kp_slot {
            return true;
        }
        let Some(leaf_idx) = sender_leaf_index else {
            return true;
        };
        let sender_slot = match self.engine().ok().and_then(|e| {
            e.member_device_tag_claim_at(device_group_id, epoch, leaf_idx, roster)
                .ok()
                .flatten()
        }) {
            Some(DeviceTagClaim::Device(slot))
                if slot != self.primary_kp_slot && roster.devices.contains_key(&slot) =>
            {
                slot
            }
            _ => return true,
        };

        // Never overwrite an already-held account key once converged.
        if self
            .storage
            .pq_seed_state()
            .ok()
            .is_some_and(|st| st.holds_account_key)
        {
            return true;
        }

        // Verify the received seed derives the exact ML-DSA-44 public key in
        // the sending sibling's verified `0x8011` leaf proof.
        let Some(sender_leaf_pq) =
            self.device_group_leaf_pq_pubkey(device_group_id, roster, &sender_slot)
        else {
            return true;
        };
        let derived_kp = MlDsa44ProofKeyPair::from_seed(*seed);
        if derived_kp.public_key() != sender_leaf_pq {
            return true;
        }

        // If our local seed already equals the transferred seed, simply mark
        // `holds_account_key = true` and release the KP hold.
        if self.ml_dsa_seed == *seed {
            let _ = self.storage.update_pq_seed_state(|st| {
                st.holds_account_key = true;
                st.seed_hold_until = None;
                st.pending_adopted_seed = None;
            });
            return true;
        }

        // Stage the verified seed for two-phase main-thread `kind 490` signing.
        let _ = self.storage.update_pq_seed_state(|st| {
            st.pending_adopted_seed = Some(*seed);
            st.seed_hold_until = None;
        });
        if let Ok(unsigned) = self.collect_v3_proof_events_for_seed(*seed, now_secs)
            && !unsigned.is_empty()
        {
            effects.needs_pq_proof_resign = unsigned;
            effects.pq_proof_resign_created_at = now_secs;
        }
        true
    }

    /// Build unsigned `kind 490` `AccountIdentityProofV3` events for every
    /// operated ciphersuite binding our device's MLS leaf signature keys to
    /// `seed`'s ML-DSA-44 public key.
    pub(super) fn collect_v3_proof_events_for_seed(
        &self,
        seed: [u8; 32],
        now_secs: u64,
    ) -> Result<Vec<UnsignedEvent>, String> {
        let self_id = MemberId::new(self.pubkey.to_bytes().to_vec());
        let ml_dsa_kp = MlDsa44ProofKeyPair::from_seed(seed);
        let expected_pq_pk = ml_dsa_kp.public_key();
        let binding = self
            .storage
            .account_device_signer(&self_id)
            .map_err(|e| format!("failed reading account device signer: {e}"))?
            .ok_or_else(|| "missing account device signer binding".to_string())?;

        let mut out = Vec::new();
        for suite_id in OPERATED_CIPHERSUITE_IDS {
            let suite = Ciphersuite::try_from(suite_id)
                .map_err(|_| format!("unsupported ciphersuite 0x{suite_id:04x}"))?;
            let scheme = suite.signature_algorithm();
            let Some(sig_pk) = binding.signature_public_key(scheme as u16) else {
                continue;
            };
            let req = AccountIdentityProofV3Request::new(
                self_id.as_slice().to_vec(),
                sig_pk.to_vec(),
                suite,
                scheme,
                now_secs,
                expected_pq_pk,
            );
            out.push(req.proof_event()?);
        }
        Ok(out)
    }

    /// Complete two-phase `kind 478` seed adoption once the main thread signs
    /// the returned `kind 490` events via `BlueSigner`: replaces MDK's active
    /// `0x8011` proofs via `Engine::replace_account_identity_proof_v3_signer`,
    /// persists the new `ml_dsa_seed`, sets `holds_account_key = true`, and
    /// prompts immediate own-leaf refresh across groups.
    pub fn apply_pq_seed_proofs(
        &mut self,
        signed_events: Vec<Event>,
        proof_created_at: u64,
    ) -> Result<MarmotMutationResult, String> {
        let now = self.refresh_now(proof_created_at);
        let pending_seed = self
            .storage
            .pq_seed_state()
            .map_err(|e| format!("failed reading pq_seed_state: {e}"))?
            .pending_adopted_seed
            .ok_or_else(|| "no pending adopted PQ seed awaiting proofs".to_string())?;
        let seed_guard = Zeroizing::new(pending_seed);
        let ml_dsa_kp = MlDsa44ProofKeyPair::from_seed(*seed_guard);
        let proof_signer = CachingExternalProofSigner::new(signed_events, ml_dsa_kp);

        if let Some(ref clock) = self.build_clock {
            clock.pin(proof_created_at);
        }
        let replace_res = self
            .engine_mut()?
            .replace_account_identity_proof_v3_signer(&proof_signer);
        if let Some(ref clock) = self.build_clock {
            clock.unpin();
        }
        replace_res.map_err(|e| format!("replace_account_identity_proof_v3_signer failed: {e}"))?;

        self.ml_dsa_seed = *seed_guard;
        self.storage
            .set_ml_dsa_seed(*seed_guard)
            .map_err(|e| format!("failed persisting adopted ml_dsa_seed: {e}"))?;
        let _ = self.storage.update_pq_seed_state(|st| {
            st.holds_account_key = true;
            st.seed_hold_until = None;
            st.pending_adopted_seed = None;
        });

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

    /// Periodic maintenance pass for `kind 478` account PQ seed distribution:
    /// 1. If a newly adopted seed is still awaiting main-thread `kind 490`
    ///    signing (e.g., after an interrupted restart), re-emit `needs_pq_proof_resign`.
    /// 2. If we hold the account's PQ key in a PQ device group, send `kind 478`
    ///    to every active sibling whose leaf carries a different `0x8011` key
    ///    (or no proof yet), backing off 1h → 24h per sibling slot.
    pub(super) fn run_pq_seed_maintenance(
        &mut self,
        now_secs: u64,
        effects: &mut MarmotDrainedEffects,
    ) {
        let Ok(mut st) = self.storage.pq_seed_state() else {
            return;
        };
        if let Some(pending) = st.pending_adopted_seed {
            if effects.needs_pq_proof_resign.is_empty()
                && let Ok(unsigned) = self.collect_v3_proof_events_for_seed(pending, now_secs)
                && !unsigned.is_empty()
            {
                effects.needs_pq_proof_resign = unsigned;
                effects.pq_proof_resign_created_at = now_secs;
            }
            return;
        }
        // Release expired seed hold cleanly.
        if let Some(until) = st.seed_hold_until
            && now_secs >= until
        {
            let _ = self.storage.update_pq_seed_state(|s| {
                s.seed_hold_until = None;
            });
            st.seed_hold_until = None;
        }

        let Ok(Some(dg_gid)) = self.storage.trusted_device_group_id() else {
            return;
        };
        let Ok((roster, dg_suite)) = self.engine().and_then(|e| {
            let bytes = e
                .app_component(&dg_gid, DEVICE_ROSTER_COMPONENT_ID)
                .map_err(|err| err.to_string())?
                .ok_or_else(|| "missing device roster".to_string())?;
            let roster = decode_device_roster_v1(&bytes)?;
            let suite = e
                .group_ciphersuite(&dg_gid)
                .map_err(|err| err.to_string())?;
            Ok((roster, suite))
        }) else {
            return;
        };
        if !is_post_quantum_ciphersuite_id(u16::from(dg_suite)) {
            return;
        }

        // Founder (no `linked_by`) automatically holds the account key.
        if !st.holds_account_key {
            let is_founder = roster
                .devices
                .get(&self.primary_kp_slot)
                .is_some_and(|d| d.linked_by.is_none());
            if is_founder {
                let _ = self.storage.update_pq_seed_state(|s| {
                    s.holds_account_key = true;
                    s.seed_hold_until = None;
                });
                st.holds_account_key = true;
            } else {
                return;
            }
        }

        let Some(own_pq) = self.engine().ok().and_then(|e| e.own_account_pq_pubkey(dg_suite)) else {
            return;
        };
        let group_relays = self
            .extract_group_summary(&dg_gid)
            .map(|g| g.relays)
            .unwrap_or_default();

        for (slot, entry) in &roster.devices {
            if *slot == self.primary_kp_slot || entry.status != DeviceStatusV1::Active {
                continue;
            }
            let slot_hex = hex::encode(slot);
            let leaf_pq = self.device_group_leaf_pq_pubkey(&dg_gid, &roster, slot);
            if leaf_pq.as_ref() == Some(&own_pq) {
                // Sibling converged onto our account PQ key — clear repeat tracking.
                self.pq_seed_repeat_attempts.remove(&slot_hex);
                continue;
            }
            let last_sent = st.seed_sent_slots.get(&slot_hex).copied().unwrap_or(0);
            let attempts = self.pq_seed_repeat_attempts.get(&slot_hex).copied().unwrap_or(0);
            let backoff = if last_sent == 0 {
                0
            } else {
                SEED_REPEAT_INITIAL_SECS
                    .saturating_mul(1u64 << attempts.min(5))
                    .min(SEED_REPEAT_MAX_SECS)
            };
            if last_sent > 0 && now_secs < last_sent.saturating_add(backoff) {
                continue;
            }
            let payload_json = encode_account_pq_seed_payload(slot, &self.ml_dsa_seed);
            let inner_ev = MarmotAppEvent::new(
                self.pubkey_hex.clone(),
                now_secs,
                u64::from(KIND_ACCOUNT_PQ_SEED),
                Vec::new(),
                payload_json.as_str().to_string(),
            );
            let Ok(encoded) = inner_ev.encode() else {
                continue;
            };
            if let Ok(SendResult::ApplicationMessage { msg, .. }) = self.engine_mut().and_then(|e| {
                e.send(SendIntent::AppMessage {
                    group_id: dg_gid.clone(),
                    payload: encoded,
                    expected_epoch: None,
                    only_to_members: None,
                })
                .map_err(|err| err.to_string())
            }) && let Ok(outer_ev) = transport_message_to_nostr_event(&msg)
            {
                effects
                    .auto_app_messages
                    .push((outer_ev, group_relays.clone()));
                self.pq_seed_repeat_attempts
                    .insert(slot_hex.clone(), attempts.saturating_add(1));
                let _ = self.storage.update_pq_seed_state(|s| {
                    s.seed_sent_slots.insert(slot_hex, now_secs);
                });
            }
        }
    }
}
