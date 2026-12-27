use super::groups::{
    classify_group_profile, extract_basic_credential_identity, extract_group_data_from_extensions,
    extract_group_data_from_group, is_admin_pubkey, verify_all_ratchet_tree_leaves,
    verify_leaf_account_identity_proof, validate_required_capabilities_and_components,
};
use super::*;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use nostr::event::{Event, EventBuilder, Kind, Tag, UnsignedEvent};
use nostr::types::Timestamp;
use openmls::group::{MlsGroup, MlsGroupJoinConfig, StagedWelcome, PURE_PLAINTEXT_WIRE_FORMAT_POLICY};
use openmls::key_packages::{KeyPackage, Lifetime};
use openmls::prelude::{
    MlsMessageBodyIn, MlsMessageIn, MlsMessageOut, ProtocolVersion, SenderRatchetConfiguration,
};
use openmls_traits::OpenMlsProvider;
use tls_codec::{Deserialize as TlsDeserializeTrait, Serialize as TlsSerializeTrait};

impl MarmotEngine {
    /// Create a fresh current-profile MLS `KeyPackage` and return the unsigned
    /// Nostr **kind `30443`** `EventBuilder` plus its `KeyPackageRef` hex (`i` tag).
    ///
    /// Keeps `.mark_as_last_resort()` with an explicit 30-day `Lifetime` per
    /// MIP-00 so concurrent invites against an addressable per-device slot do
    /// not fail with `NoMatchingKeyPackage` before rotation propagates.
    pub fn create_key_package_event(
        &self,
        slot_id: &str,
        now_secs: u64,
    ) -> Result<(EventBuilder, String), String> {
        let leaf_exts = self.leaf_node_extensions()?;
        let kp_bundle = KeyPackage::builder()
            .leaf_node_capabilities(Self::marmot_capabilities())
            .leaf_node_extensions(leaf_exts)
            .key_package_lifetime(Lifetime::new(KEY_PACKAGE_LIFETIME_SECS))
            .mark_as_last_resort()
            .build(
                DEFAULT_CIPHERSUITE,
                &self.provider,
                &self.signer,
                self.credential_with_key.clone(),
            )
            .map_err(|e| format!("build MLS KeyPackage: {e:?}"))?;

        let kp = kp_bundle.key_package();
        let kp_ref = kp
            .hash_ref(self.provider.crypto())
            .map_err(|e| format!("hash KeyPackageRef: {e:?}"))?;
        let kp_ref_hex = hex::encode(kp_ref.as_slice());

        let mls_msg = MlsMessageOut::from(kp.clone());
        let bytes = mls_msg
            .tls_serialize_detached()
            .map_err(|e| format!("serialize KeyPackage: {e}"))?;
        let content = BASE64_STANDARD.encode(&bytes);

        let app_component_tags: Vec<String> = SUPPORTED_PRIVATE_APP_COMPONENTS
            .iter()
            .map(|id| format!("0x{id:04x}"))
            .collect();

        // Current-profile kind-30443 tags (no `encoding` or `relays` tags;
        // optional NIP-89 `client` tag is applied by the signing pipeline).
        let tags = vec![
            Tag::custom("d", [slot_id.to_string()]),
            Tag::custom("mls_protocol_version", ["1.0".to_string()]),
            Tag::custom("i", [kp_ref_hex.clone()]),
            Tag::custom("mls_ciphersuite", [format!("0x{:04x}", u16::from(DEFAULT_CIPHERSUITE))]),
            Tag::custom("mls_extensions", ["0x0006".to_string()]),
            Tag::custom("mls_proposals", ["0x0008".to_string(), "0x000a".to_string()]),
            Tag::custom("app_components", app_component_tags),
        ];

        let builder = EventBuilder::new(Kind::Custom(KIND_KEY_PACKAGE), content)
            .tags(tags)
            .custom_created_at(Timestamp::from(now_secs));

        Ok((builder, kp_ref_hex))
    }

    /// Stage a fresh kind-`30443` KeyPackage using this device's stable random
    /// `kp_slot_id` WITHOUT retiring the previously active KeyPackage yet.
    ///
    /// Call [`Self::commit_key_package_rotation`] ONLY after signing + enqueue
    /// succeed, or [`Self::discard_staged_key_package`] on failure so an aborted
    /// rotation never orphans private keys or prematurely retires an active KP.
    pub fn stage_key_package_event(&self, now_secs: u64) -> Result<(EventBuilder, String), String> {
        let slot = self.kp_slot_id.clone();
        self.create_key_package_event(&slot, now_secs)
    }

    /// Serializable variant of [`Self::stage_key_package_event`] for Worker RPC transport.
    pub fn stage_key_package_data(&self, now_secs: u64) -> Result<StagedKeyPackageData, String> {
        let leaf_exts = self.leaf_node_extensions()?;
        let kp_bundle = KeyPackage::builder()
            .leaf_node_capabilities(Self::marmot_capabilities())
            .leaf_node_extensions(leaf_exts)
            .key_package_lifetime(Lifetime::new(KEY_PACKAGE_LIFETIME_SECS))
            .mark_as_last_resort()
            .build(
                DEFAULT_CIPHERSUITE,
                &self.provider,
                &self.signer,
                self.credential_with_key.clone(),
            )
            .map_err(|e| format!("build MLS KeyPackage: {e:?}"))?;

        let kp = kp_bundle.key_package();
        let kp_ref = kp
            .hash_ref(self.provider.crypto())
            .map_err(|e| format!("hash KeyPackageRef: {e:?}"))?;
        let kp_ref_hex = hex::encode(kp_ref.as_slice());

        let mls_msg = MlsMessageOut::from(kp.clone());
        let bytes = mls_msg
            .tls_serialize_detached()
            .map_err(|e| format!("serialize KeyPackage: {e}"))?;
        let content = BASE64_STANDARD.encode(&bytes);

        let mut app_component_tag = vec!["app_components".to_string()];
        for id in SUPPORTED_PRIVATE_APP_COMPONENTS {
            app_component_tag.push(format!("0x{id:04x}"));
        }

        let tags = vec![
            vec!["d".to_string(), self.kp_slot_id.clone()],
            vec!["mls_protocol_version".to_string(), "1.0".to_string()],
            vec!["i".to_string(), kp_ref_hex.clone()],
            vec![
                "mls_ciphersuite".to_string(),
                format!("0x{:04x}", u16::from(DEFAULT_CIPHERSUITE)),
            ],
            vec!["mls_extensions".to_string(), "0x0006".to_string()],
            vec![
                "mls_proposals".to_string(),
                "0x0008".to_string(),
                "0x000a".to_string(),
            ],
            app_component_tag,
        ];

        Ok(StagedKeyPackageData {
            kind: KIND_KEY_PACKAGE,
            content,
            tags,
            created_at: now_secs,
            kp_ref_hex,
            identity_pubkey_hex: self.identity_pubkey_hex.clone(),
        })
    }

    /// Finalize a staged KeyPackage rotation AFTER signing + relay enqueue
    /// succeed, scheduling the prior active KeyPackage for 24-hour grace-window GC.
    pub fn commit_key_package_rotation(&mut self, new_kp_ref_hex: String, now_secs: u64) -> usize {
        self.retire_active_key_package(new_kp_ref_hex, now_secs)
    }

    /// Create a fresh kind-`30443` KeyPackage using this device's stable random
    /// `kp_slot_id`, schedule the previous active KeyPackage for 24-hour GC,
    /// and immediately prune any retired KeyPackages past their grace window.
    pub fn create_and_rotate_key_package_event(
        &mut self,
        now_secs: u64,
    ) -> Result<(EventBuilder, String), String> {
        let (builder, kp_ref_hex) = self.stage_key_package_event(now_secs)?;
        self.commit_key_package_rotation(kp_ref_hex.clone(), now_secs);
        Ok((builder, kp_ref_hex))
    }

    /// Parse and cryptographically verify a peer's kind `30443` (or legacy `443`)
    /// KeyPackage event. Verifies:
    /// 1. Nostr Schnorr event signature.
    /// 2. MLS KeyPackage signature & protocol version.
    /// 3. MLS `BasicCredential` matches `event.pubkey` (raw 32-byte pubkey).
    /// 4. Mandatory `0x8009` AccountIdentityProofV2 (when present or required by kind `30443`).
    pub fn parse_and_validate_key_package(
        &self,
        event: &Event,
    ) -> Result<(KeyPackage, String), String> {
        let kind = event.kind.as_u16();
        if kind != KIND_KEY_PACKAGE && kind != KIND_LEGACY_KEY_PACKAGE {
            return Err(format!(
                "expected KeyPackage kind {KIND_KEY_PACKAGE} or {KIND_LEGACY_KEY_PACKAGE}, got {kind}"
            ));
        }
        event
            .verify()
            .map_err(|e| format!("KeyPackage Nostr signature invalid: {e}"))?;

        let raw_bytes = decode_key_package_content(event)?;
        let mls_in = MlsMessageIn::tls_deserialize_exact(&raw_bytes)
            .map_err(|e| format!("deserialize MLS KeyPackage message: {e}"))?;
        let kp_in = match mls_in.extract() {
            MlsMessageBodyIn::KeyPackage(kp) => kp,
            _ => return Err("MLS message is not a KeyPackage".to_string()),
        };

        let kp = kp_in
            .validate(self.provider.crypto(), ProtocolVersion::Mls10)
            .map_err(|e| format!("validate MLS KeyPackage: {e:?}"))?;

        let author_hex = event.pubkey.to_hex();
        let cred_identity = extract_basic_credential_identity(kp.leaf_node().credential())?;
        if !cred_identity.eq_ignore_ascii_case(&author_hex) {
            return Err(format!(
                "KeyPackage MLS credential `{cred_identity}` does not match event pubkey `{author_hex}`"
            ));
        }

        // Verify account identity proof in LeafNode (0x8009 for current kind-30443;
        // 0x8009 or 0xF2F1 for legacy kind-443; reject hybrid or carrier-free leaves).
        let expected_profile = if kind == KIND_KEY_PACKAGE {
            GroupProtocolProfile::Current
        } else if kp
            .leaf_node()
            .extensions()
            .unknown(LEGACY_ACCOUNT_IDENTITY_PROOF_EXT_TYPE)
            .is_some()
        {
            GroupProtocolProfile::Legacy
        } else {
            GroupProtocolProfile::Current
        };
        verify_leaf_account_identity_proof(kp.leaf_node(), expected_profile)?;

        let kp_ref = kp
            .hash_ref(self.provider.crypto())
            .map_err(|e| format!("hash peer KeyPackageRef: {e:?}"))?;
        Ok((kp, hex::encode(kp_ref.as_slice())))
    }


    /// Join an MLS group from a NIP-59 unwrapped **kind `444`** Welcome rumor.
    pub fn join_from_welcome(
        &mut self,
        welcome_rumor: &UnsignedEvent,
    ) -> Result<MarmotGroupSummary, String> {
        validate_kind_444_welcome_tags(welcome_rumor)?;

        let welcome_bytes = BASE64_STANDARD
            .decode(welcome_rumor.content.trim())
            .map_err(|e| format!("decode Welcome base64: {e}"))?;
        let mls_in = MlsMessageIn::tls_deserialize_exact(&welcome_bytes)
            .map_err(|e| format!("deserialize MLS Welcome message: {e}"))?;
        let welcome = match mls_in.extract() {
            MlsMessageBodyIn::Welcome(w) => w,
            _ => return Err("MLS message is not a Welcome".to_string()),
        };

        let join_config = MlsGroupJoinConfig::builder()
            .wire_format_policy(PURE_PLAINTEXT_WIRE_FORMAT_POLICY)
            .max_past_epochs(DEFAULT_MAX_PAST_EPOCHS)
            .use_ratchet_tree_extension(true)
            .sender_ratchet_configuration(SenderRatchetConfiguration::new(
                DEFAULT_OUT_OF_ORDER_TOLERANCE,
                DEFAULT_MAX_FORWARD_DISTANCE,
            ))
            .build();
        let staged = StagedWelcome::new_from_welcome(&self.provider, &join_config, welcome, None)
            .map_err(|e| format!("stage MLS Welcome: {e:?}"))?;
        // Reject replayed Welcomes for an already-joined group BEFORE calling
        // `staged.into_group(&self.provider)` so a replayed Welcome can never
        // overwrite an active group's epoch or ratchet tree.
        let welcome_gid = staged.group_context().group_id();
        let welcome_gid_hex = hex::encode(welcome_gid.as_slice());
        if self.group_index.contains_key(&welcome_gid_hex)
            || MlsGroup::load(self.provider.storage(), welcome_gid)
                .ok()
                .flatten()
                .is_some()
        {
            return Err(format!(
                "MLS group {welcome_gid_hex} is already joined; ignoring replayed Welcome"
            ));
        }
        let group_profile = classify_group_profile(staged.group_context().extensions())?;
        validate_required_capabilities_and_components(staged.group_context().extensions())?;
        let welcome_group_data =
            extract_group_data_from_extensions(staged.group_context().extensions())?;
        // Reject Welcomes whose `nostr_group_id` (`h`-tag) collides with another
        // already-joined group (active or retained rotated route) BEFORE importing
        // into local storage so an attacker cannot hijack routing for an existing group.
        let welcome_h = welcome_group_data.nostr_group_id_hex();
        if let Some(other_gid) = self.resolve_group_by_nostr_id(&welcome_h)
            && other_gid != welcome_gid_hex
        {
            return Err(format!(
                "Welcome nostr_group_id {welcome_h} collides with already-joined MLS group {other_gid}"
            ));
        }
        // Verify the Welcome sender's leaf identity proof, NIP-59 rumor pubkey
        // binding, AND admin authorization BEFORE accepting into local storage.
        let welcome_sender_leaf = staged
            .welcome_sender()
            .map_err(|e| format!("Welcome missing sender leaf: {e:?}"))?;
        verify_leaf_account_identity_proof(welcome_sender_leaf, group_profile)?;
        let welcome_sender_pk = extract_basic_credential_identity(welcome_sender_leaf.credential())?;
        if !welcome_rumor
            .pubkey
            .to_hex()
            .eq_ignore_ascii_case(&welcome_sender_pk)
        {
            return Err(format!(
                "Welcome rumor pubkey `{}` does not match MLS Welcome sender leaf `{welcome_sender_pk}`",
                welcome_rumor.pubkey.to_hex()
            ));
        }
        if !is_admin_pubkey(&welcome_group_data, &welcome_sender_pk) {
            return Err(format!(
                "Welcome sender `{welcome_sender_pk}` is not an authorized group admin"
            ));
        }
        let mut group = staged
            .into_group(&self.provider)
            .map_err(|e| format!("join MLS group from Welcome: {e:?}"))?;
        // Verify every existing member leaf in the ratchet tree carries a valid
        // profile-matched Schnorr binding to its claimed Nostr BasicCredential.
        if let Err(e) = verify_all_ratchet_tree_leaves(&group, group_profile) {
            let _ = group.delete(self.provider.storage());
            return Err(e);
        }

        let group_data = extract_group_data_from_group(&group)?;
        let mls_group_id_hex = hex::encode(group.group_id().as_slice());
        self.record_epoch_exporters(&mls_group_id_hex, &group);
        self.capture_epoch_anchor(&mls_group_id_hex, &group, &group_data);
        self.group_index.insert(mls_group_id_hex.clone(), group_data);
        self.rebuild_nostr_route_index();
        self.group_summary(&mls_group_id_hex)
    }

}

fn decode_key_package_content(event: &Event) -> Result<Vec<u8>, String> {
    let encoding = event
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(String::as_str) == Some("encoding"))
        .and_then(|t| t.as_slice().get(1))
        .map(String::as_str);

    let trimmed = event.content.trim();
    match encoding {
        Some("hex") => hex::decode(trimmed).map_err(|e| format!("decode hex KeyPackage: {e}")),
        _ => BASE64_STANDARD
            .decode(trimmed)
            .or_else(|_| hex::decode(trimmed))
            .map_err(|e| format!("decode KeyPackage payload: {e}")),
    }
}
