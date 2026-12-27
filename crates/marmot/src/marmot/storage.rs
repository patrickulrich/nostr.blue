use super::*;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use nostr::event::{Event, UnsignedEvent};
use nostr::key::PublicKey;
use openmls::extensions::{
    AppDataDictionary, AppDataDictionaryExtension, Extension, ExtensionType, Extensions,
};
use openmls::prelude::{
    BasicCredential, Capabilities, CredentialType, CredentialWithKey, KeyPackageRef, ProposalType,
};
use openmls_basic_credential::SignatureKeyPair;
use openmls_rust_crypto::OpenMlsRustCrypto;
use openmls_traits::storage::StorageProvider;
use openmls_traits::OpenMlsProvider;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use tls_codec::{
    Deserialize as TlsDeserializeTrait, Serialize as TlsSerializeTrait, VLByteSlice,
};

fn generate_random_kp_slot_id() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes)
        .map_err(|e| format!("generate random KeyPackage slot ID: {e}"))?;
    Ok(format!("nb-{}", hex::encode(bytes)))
}

/// Serializable persisted snapshot of a [`MarmotEngine`] instance (intended to be
/// stored inside account-scoped encrypted storage).
#[derive(Serialize, Deserialize)]
struct MarmotEngineSnapshot {
    version: u8,
    identity_pubkey_hex: String,
    signature_keypair_json: String,
    storage_entries: HashMap<String, String>,
    group_index: HashMap<String, MarmotGroupData>,
    #[serde(default)]
    account_identity_proof_v2_b64: Option<String>,
    /// Retained `(epoch, base64(32B exporter key))` per `mls_group_id_hex` for
    /// delayed/reordered `kind 445` group events.
    #[serde(default)]
    retained_group_event_keys: HashMap<String, Vec<(u64, String)>>,
    /// Retained `(epoch, base64(32B media exporter secret))` per `mls_group_id_hex`
    /// for decrypting older `encrypted-media-v2` attachments.
    #[serde(default)]
    retained_media_keys: HashMap<String, Vec<(u64, String)>>,
    /// Per-device random `d`-slot ID for addressable kind-30443 KeyPackages.
    #[serde(default)]
    kp_slot_id: Option<String>,
    /// Currently active published KeyPackageRef hex.
    #[serde(default)]
    active_kp_ref_hex: Option<String>,
    /// Superseded `(kp_ref_hex, retire_at_unix_secs)` awaiting 24h grace-window GC.
    #[serde(default)]
    retired_key_packages: Vec<(String, u64)>,
    /// Persisted accepted/dismissed Welcome wrap event IDs (bounded FIFO).
    #[serde(default)]
    handled_welcome_ids: Vec<String>,
    /// Prior rotated `0x8004` `(rotated_at_epoch, old_nostr_group_id_hex)` routes per group.
    #[serde(default)]
    past_nostr_routes: HashMap<String, Vec<(u64, String)>>,
}


impl MarmotEngine {
    /// Initialize a fresh MLS identity bound to a 32-byte lowercase hex Nostr pubkey.
    pub fn new(identity_pubkey_hex: impl Into<String>) -> Result<Self, String> {
        let identity_pubkey_hex = identity_pubkey_hex.into().to_ascii_lowercase();
        let pk = PublicKey::parse(&identity_pubkey_hex)
            .map_err(|e| format!("invalid Nostr identity pubkey: {e}"))?;
        let identity_pubkey_bytes = pk.to_bytes();

        let provider = OpenMlsRustCrypto::default();
        let signer = SignatureKeyPair::new(DEFAULT_CIPHERSUITE.signature_algorithm())
            .map_err(|e| format!("generate MLS signature keypair: {e:?}"))?;
        signer
            .store(provider.storage())
            .map_err(|e| format!("store MLS signature keypair: {e:?}"))?;

        // Current Marmot profile: BasicCredential.identity is the raw 32-byte x-only pubkey.
        let credential = BasicCredential::new(identity_pubkey_bytes.to_vec());
        let credential_with_key = CredentialWithKey {
            credential: credential.into(),
            signature_key: signer.to_public_vec().into(),
        };

        Ok(Self {
            identity_pubkey_hex,
            identity_pubkey_bytes,
            provider,
            signer,
            credential_with_key,
            account_identity_proof_v2: None,
            group_index: HashMap::new(),
            nostr_route_index: HashMap::new(),
            past_nostr_routes: HashMap::new(),
            retained_group_event_keys: HashMap::new(),
            retained_media_keys: HashMap::new(),
            convergence: HashMap::new(),
            staged_commit_meta: HashMap::new(),
            kp_slot_id: generate_random_kp_slot_id()?,
            active_kp_ref_hex: None,
            retired_key_packages: Vec::new(),
            handled_welcome_ids: Vec::new(),
        })
    }

    /// Stable per-device `d`-slot ID used for kind-`30443` KeyPackages.
    pub fn kp_slot_id(&self) -> &str {
        &self.kp_slot_id
    }

    /// All handled (accepted or dismissed) NIP-59 Welcome `wrap_event_id`s.
    pub fn handled_welcome_ids(&self) -> &[String] {
        &self.handled_welcome_ids
    }

    /// Whether a NIP-59 Welcome `wrap_event_id` has already been accepted or dismissed.
    pub fn is_welcome_handled(&self, wrap_event_id: &str) -> bool {
        self.handled_welcome_ids
            .iter()
            .any(|id| id == wrap_event_id)
    }

    /// Record a handled (accepted or dismissed) Welcome `wrap_event_id` in the
    /// bounded FIFO so replayed Welcomes never resurface across restarts.
    pub fn mark_welcome_handled(&mut self, wrap_event_id: String) {
        if self.is_welcome_handled(&wrap_event_id) {
            return;
        }
        self.handled_welcome_ids.push(wrap_event_id);
        if self.handled_welcome_ids.len() > MAX_HANDLED_WELCOME_IDS {
            let excess = self.handled_welcome_ids.len() - MAX_HANDLED_WELCOME_IDS;
            self.handled_welcome_ids.drain(0..excess);
        }
    }

    /// Record `new_kp_ref_hex` as active, schedule the prior active KeyPackage
    /// for deletion after [`RETIRED_KP_GRACE_SECS`] (24h), and immediately GC
    /// any previously retired KeyPackages whose grace window has elapsed.
    pub fn retire_active_key_package(&mut self, new_kp_ref_hex: String, now_secs: u64) -> usize {
        if let Some(prev) = self.active_kp_ref_hex.replace(new_kp_ref_hex.clone())
            && prev != new_kp_ref_hex
            && !self.retired_key_packages.iter().any(|(r, _)| r == &prev)
        {
            self.retired_key_packages
                .push((prev, now_secs.saturating_add(RETIRED_KP_GRACE_SECS)));
        }
        self.prune_retired_key_packages(now_secs)
    }

    /// Delete every superseded KeyPackage whose grace window has elapsed
    /// (`retire_at <= now_secs`) from OpenMLS storage. Returns the number pruned.
    pub fn prune_retired_key_packages(&mut self, now_secs: u64) -> usize {
        let mut pruned = 0usize;
        let mut remaining = Vec::with_capacity(self.retired_key_packages.len());
        for (kp_ref_hex, retire_at) in std::mem::take(&mut self.retired_key_packages) {
            if retire_at <= now_secs {
                if let Ok(ref_bytes) = hex::decode(&kp_ref_hex)
                    && let Ok(encoded) = VLByteSlice(&ref_bytes).tls_serialize_detached()
                    && let Ok(kp_ref) = KeyPackageRef::tls_deserialize_exact(&encoded)
                {
                    let _ = StorageProvider::delete_key_package(self.provider.storage(), &kp_ref);
                }
                pruned += 1;
            } else {
                remaining.push((kp_ref_hex, retire_at));
            }
        }
        self.retired_key_packages = remaining;
        pruned
    }

    /// Nostr identity pubkey (64-char lowercase hex) bound to this engine.
    pub fn identity_pubkey_hex(&self) -> &str {
        &self.identity_pubkey_hex
    }

    /// Raw Ed25519 MLS leaf signature public key bytes.
    pub fn mls_signature_public_key(&self) -> Vec<u8> {
        self.signer.to_public_vec()
    }

    /// Whether this engine holds a verified 104-byte `0x8009` AccountIdentityProofV2.
    pub fn has_account_identity_proof(&self) -> bool {
        self.account_identity_proof_v2.is_some()
    }

    /// Build the unsigned unpublished `kind 450` proof event for the account signer.
    pub fn account_identity_proof_request(&self, now_secs: u64) -> Result<UnsignedEvent, String> {
        let pk = PublicKey::from_slice(&self.identity_pubkey_bytes)
            .map_err(|e| format!("invalid identity pubkey: {e}"))?;
        build_account_identity_proof_event(pk, &self.signer.to_public_vec(), now_secs)
    }

    /// Verify and store a signed `kind 450` AccountIdentityProofV2 on this engine.
    pub fn set_signed_account_identity_proof(&mut self, signed_event: &Event) -> Result<(), String> {
        if signed_event.pubkey.to_bytes() != self.identity_pubkey_bytes {
            return Err("signed kind-450 proof pubkey does not match engine identity".into());
        }
        let encoded = encode_account_identity_proof_v2(signed_event, &self.signer.to_public_vec())?;
        self.account_identity_proof_v2 = Some(encoded);
        Ok(())
    }

    /// Delete an orphaned staged KeyPackage bundle from OpenMLS storage (e.g.,
    /// when kind-30443 signing or relay enqueue fails after staging).
    pub fn discard_staged_key_package(&mut self, kp_ref_hex: &str) {
        if let Ok(ref_bytes) = hex::decode(kp_ref_hex)
            && let Ok(encoded) = VLByteSlice(&ref_bytes).tls_serialize_detached()
            && let Ok(kp_ref) = KeyPackageRef::tls_deserialize_exact(&encoded)
        {
            let _ = StorageProvider::delete_key_package(self.provider.storage(), &kp_ref);
        }
    }

    /// Whether `mls_group_id_hex` requires a mandatory `SelfUpdate` before
    /// sending further application messages (set after a branch convergence
    /// reorg across an `OwnCommit` checkpoint to prevent sender ratchet reuse).
    pub fn needs_replay_rotation(&self, mls_group_id_hex: &str) -> bool {
        self.convergence
            .get(mls_group_id_hex)
            .is_some_and(|c| c.require_replay_rotation)
    }

    /// Rebuild the O(1) `nostr_group_id_hex -> mls_group_id_hex` route index
    /// from active groups and retained rotated `0x8004` routes.
    pub(super) fn rebuild_nostr_route_index(&mut self) {
        self.nostr_route_index.clear();
        for (gid, routes) in &self.past_nostr_routes {
            if self.group_index.contains_key(gid) {
                for (_, old_h) in routes {
                    self.nostr_route_index
                        .entry(old_h.clone())
                        .or_insert_with(|| gid.clone());
                }
            }
        }
        for (gid, data) in &self.group_index {
            self.nostr_route_index
                .insert(data.nostr_group_id_hex(), gid.clone());
        }
    }

    /// Serialize complete MLS keystore, signature keypair, proof, retained keys,
    /// and group index to JSON for encrypted persistence.
    pub fn export_snapshot(&self) -> Result<String, String> {
        let sig_json = Zeroizing::new(
            serde_json::to_string(&self.signer)
                .map_err(|e| format!("serialize MLS signer: {e}"))?,
        );
        let values = self
            .provider
            .storage()
            .values
            .read()
            .map_err(|_| "MLS storage lock poisoned".to_string())?;
        let mut storage_entries = HashMap::with_capacity(values.len());
        for (k, v) in values.iter() {
            storage_entries.insert(BASE64_STANDARD.encode(k), BASE64_STANDARD.encode(v));
        }
        let encode_key_map = |m: &RetainedEpochKeys| {
            m.iter()
                .map(|(gid, list)| {
                    let enc = list
                        .iter()
                        .map(|(ep, key)| (*ep, BASE64_STANDARD.encode(**key)))
                        .collect();
                    (gid.clone(), enc)
                })
                .collect()
        };
        let snapshot = MarmotEngineSnapshot {
            version: 2,
            identity_pubkey_hex: self.identity_pubkey_hex.clone(),
            signature_keypair_json: (*sig_json).clone(),
            storage_entries,
            group_index: self.group_index.clone(),
            account_identity_proof_v2_b64: self
                .account_identity_proof_v2
                .as_ref()
                .map(|b| BASE64_STANDARD.encode(b)),
            retained_group_event_keys: encode_key_map(&self.retained_group_event_keys),
            retained_media_keys: encode_key_map(&self.retained_media_keys),
            kp_slot_id: Some(self.kp_slot_id.clone()),
            active_kp_ref_hex: self.active_kp_ref_hex.clone(),
            retired_key_packages: self.retired_key_packages.clone(),
            handled_welcome_ids: self.handled_welcome_ids.clone(),
            past_nostr_routes: self.past_nostr_routes.clone(),
        };
        serde_json::to_string(&snapshot).map_err(|e| format!("serialize MLS snapshot: {e}"))
    }

    /// Restore an engine from a JSON snapshot created by [`Self::export_snapshot`].
    pub fn import_snapshot(json: &str) -> Result<Self, String> {
        let snapshot: MarmotEngineSnapshot =
            serde_json::from_str(json).map_err(|e| format!("parse MLS snapshot: {e}"))?;
        if snapshot.version != 1 && snapshot.version != 2 {
            return Err(format!("unsupported MLS snapshot version {}", snapshot.version));
        }
        let pk = PublicKey::parse(&snapshot.identity_pubkey_hex)
            .map_err(|e| format!("invalid identity pubkey in snapshot: {e}"))?;
        let identity_pubkey_bytes = pk.to_bytes();

        let provider = OpenMlsRustCrypto::default();
        {
            let mut values = provider
                .storage()
                .values
                .write()
                .map_err(|_| "MLS storage lock poisoned".to_string())?;
            for (k_b64, v_b64) in snapshot.storage_entries {
                let k = BASE64_STANDARD
                    .decode(k_b64)
                    .map_err(|e| format!("decode storage key: {e}"))?;
                let v = BASE64_STANDARD
                    .decode(v_b64)
                    .map_err(|e| format!("decode storage value: {e}"))?;
                values.insert(k, v);
            }
        }

        let signer: SignatureKeyPair = serde_json::from_str(&snapshot.signature_keypair_json)
            .map_err(|e| format!("deserialize MLS signer: {e}"))?;
        let credential = BasicCredential::new(identity_pubkey_bytes.to_vec());
        let credential_with_key = CredentialWithKey {
            credential: credential.into(),
            signature_key: signer.to_public_vec().into(),
        };

        let account_identity_proof_v2 = match snapshot.account_identity_proof_v2_b64 {
            Some(b64) => {
                let raw = BASE64_STANDARD
                    .decode(b64)
                    .map_err(|e| format!("decode snapshot account proof: {e}"))?;
                // Drop stale proof if it doesn't verify for this leaf key.
                if verify_account_identity_proof_v2(
                    &raw,
                    &identity_pubkey_bytes,
                    &signer.to_public_vec(),
                )
                .is_ok()
                {
                    Some(raw)
                } else {
                    None
                }
            }
            None => None,
        };

        let decode_key_map = |m: HashMap<String, Vec<(u64, String)>>| {
            let mut out = HashMap::new();
            for (gid, list) in m {
                let mut decoded = Vec::new();
                for (ep, b64) in list {
                    if let Ok(raw) = BASE64_STANDARD.decode(b64)
                        && raw.len() == 32
                    {
                        let mut arr = [0u8; 32];
                        arr.copy_from_slice(&raw);
                        decoded.push((ep, Zeroizing::new(arr)));
                    }
                }
                if !decoded.is_empty() {
                    out.insert(gid, decoded);
                }
            }
            out
        };

        let kp_slot_id = match snapshot.kp_slot_id {
            Some(slot) if !slot.trim().is_empty() => slot,
            _ => generate_random_kp_slot_id()?,
        };
        let mut handled_welcome_ids = snapshot.handled_welcome_ids;
        if handled_welcome_ids.len() > MAX_HANDLED_WELCOME_IDS {
            let excess = handled_welcome_ids.len() - MAX_HANDLED_WELCOME_IDS;
            handled_welcome_ids.drain(0..excess);
        }

        let mut engine = Self {
            identity_pubkey_hex: pk.to_hex(),
            identity_pubkey_bytes,
            provider,
            signer,
            credential_with_key,
            account_identity_proof_v2,
            group_index: snapshot.group_index,
            nostr_route_index: HashMap::new(),
            past_nostr_routes: snapshot.past_nostr_routes,
            retained_group_event_keys: decode_key_map(snapshot.retained_group_event_keys),
            retained_media_keys: decode_key_map(snapshot.retained_media_keys),
            convergence: HashMap::new(),
            staged_commit_meta: HashMap::new(),
            kp_slot_id,
            active_kp_ref_hex: snapshot.active_kp_ref_hex,
            retired_key_packages: snapshot.retired_key_packages,
            handled_welcome_ids,
        };
        engine.rebuild_nostr_route_index();
        Ok(engine)
    }

    pub(super) fn marmot_capabilities() -> Capabilities {
        // RFC 9420 §7.2: advertise ONLY non-default extensions & proposals.
        Capabilities::new(
            None,
            Some(&[DEFAULT_CIPHERSUITE]),
            Some(&[ExtensionType::AppDataDictionary]),
            Some(&[ProposalType::AppDataUpdate, ProposalType::SelfRemove]),
            Some(&[CredentialType::Basic]),
        )
    }

    pub(super) fn leaf_node_extensions(&self) -> Result<Extensions<openmls::treesync::LeafNode>, String> {
        let proof = self.account_identity_proof_v2.as_ref().ok_or_else(|| {
            "account identity proof (0x8009) must be signed before building MLS leaf nodes"
                .to_string()
        })?;
        // Include `0x0001` self-listing alongside private Marmot components (do NOT advertise
        // `0x0002` SafeAAD in `0x0001` since we do not implement SafeAAD framing, while still
        // populating the empty `0x0002` dictionary entry to match MDK leaf expectations).
        let mut supported: BTreeSet<u16> = SUPPORTED_PRIVATE_APP_COMPONENTS.iter().copied().collect();
        supported.insert(COMP_APP_COMPONENTS);
        let mut dict = AppDataDictionary::new();
        dict.insert(COMP_APP_COMPONENTS, encode_components_list(&supported));
        dict.insert(COMP_SAFE_AAD, encode_components_list(&BTreeSet::new()));
        dict.insert(COMP_ACCOUNT_IDENTITY_PROOF_V2, proof.clone());
        Extensions::single(Extension::AppDataDictionary(
            AppDataDictionaryExtension::new(dict),
        ))
        .map_err(|e| format!("build leaf AppDataDictionary extension: {e:?}"))
    }

}
