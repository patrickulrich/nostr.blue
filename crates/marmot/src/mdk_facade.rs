//! High-level account session facade wrapping MDK (`cgka-engine`,
//! `transport-nostr-peeler`, `marmot-pairing`) over [`MarmotEngineStorage`].
//!
//! Designed to execute synchronously inside both native `spawn_blocking` tasks
//! and `/marmot-worker.js` (Web WASM) with zero reverse callbacks to the UI
//! thread:
//! - Account identity proof acquisition (`kind 450` / `kind 490`) uses a
//!   deterministic two-phase handshake (`Init` → `SupplySignedProofs`).
//! - Inbound `kind 1059` gift wraps (`442`/`444`/`461`/`1159`) are unwrapped
//!   once on the main thread and passed through `PreDecryptedMarmotSigner` into
//!   `NostrInboxSealer::open_account_gift_wrap` so 100% of MDK validation and
//!   PQ `0x8014` decapsulation run inside MDK.
//! - Outbound PQ `kind 442` Welcomes are ephemerally wrapped directly by MDK
//!   (`NostrInboxSealer::seal_welcome_for_pow`); classical `kind 444` Welcomes
//!   are returned as exact MDK-formatted `UnsignedEvent` rumors for `BlueSigner`
//!   NIP-59 gift-wrapping on the main thread.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use cgka_engine::account_identity_proof::{
    AccountIdentityProofRequest, AccountIdentityProofSigner, AccountIdentityProofV3Request,
    AccountIdentityProofV3Signer, MlDsa44ProofKeyPair, validate_v3_proof_for_key,
};
use cgka_engine::engine::{Ciphersuite, Engine, EngineBuilder, OsEntropy, SystemWallClock};
use cgka_engine::feature_registry::FeatureRegistry;
use cgka_engine::key_package::key_package_metadata;
use cgka_engine::ratchet_tree_blob::{RatchetTreeBlobKey, decrypt_and_verify_ratchet_tree_blob};
use cgka_engine::{RatchetTreeFetchInspection, is_post_quantum_ciphersuite_id};
use cgka_traits::agent_text_stream::{
    AGENT_TEXT_STREAM_QUIC_RECEIVE_CAPABILITY, AGENT_TEXT_STREAM_QUIC_RECEIVE_FEATURE,
};
use cgka_traits::app_components::{
    ACCOUNT_DEVICES_COMPONENT_ID, ACCOUNT_IDENTITY_PROOF_COMPONENT_ID,
    ACCOUNT_IDENTITY_PROOF_V3_COMPONENT_ID, AGENT_TEXT_STREAM_QUIC_COMPONENT_ID,
    AppComponentData, DEVICE_ROSTER_COMPONENT_ID, EncryptedMediaPolicyV2,
    GROUP_ADMIN_POLICY_COMPONENT_ID, GROUP_AVATAR_URL_COMPONENT_ID,
    GROUP_BLOSSOM_IMAGE_COMPONENT_ID, GROUP_ENCRYPTED_MEDIA_V1_COMPONENT_ID,
    GROUP_ENCRYPTED_MEDIA_V2_COMPONENT_ID, GROUP_MESSAGE_RETENTION_COMPONENT_ID,
    GROUP_REINIT_COMPONENT_ID, GroupAvatarUrlV1, GroupBlossomImageV1,
    LEAF_INSTANCE_COMPONENT_ID, ML_DSA_44_PUBLIC_KEY_LEN, ML_DSA_44_SIGNATURE_LEN,
    NOSTR_ROUTING_COMPONENT_ID, NOSTR_WELCOME_WRAP_KEY_COMPONENT_ID, NostrRoutingV1,
    PRIVATE_USE_APP_COMPONENT_ID_START, canonicalize_marmot_media_type,
    decode_encrypted_media_policy_v2, decode_group_avatar_url_v1,
    decode_group_blossom_image_v1, decode_nostr_routing_v1, decode_quic_varint,
    default_group_components, derive_suite_slot_hex, encode_encrypted_media_policy_v2,
    encode_group_avatar_url_v1, encode_group_blossom_image_v1, encode_nostr_routing_v1,
    encode_quic_varint,
};
use cgka_traits::app_event::{
    AppMessageRetentionDecision, MarmotAppEvent, group_system_event_material,
};
use cgka_traits::capabilities::{Capability, CapabilityRequirement, Feature, RequirementLevel};
use cgka_traits::engine::{
    CgkaEngine, CreateGroupOptions, CreateGroupRequest, EpochPin, GroupEvent, KeyPackage,
    OutboundWelcome, SendIntent, SendResult,
};
use cgka_traits::engine_state::{EpochState, PendingStateRef};
use cgka_traits::group::ProtocolProfile;
use cgka_traits::ingest::{IngestOutcome, LocalIngestState, PeeledContent, PeeledMessage};
use cgka_traits::peeler::{InboxSealer, WelcomeReceivePolicy};
use cgka_traits::push_notifications::{
    PUSH_NOTIFICATIONS_V2_CAPABILITY, PUSH_NOTIFICATIONS_V2_FEATURE,
};
use cgka_traits::ratchet_tree_reference::RatchetTreeReference;
use cgka_traits::storage::{
    AccountDeviceSignerBinding, AccountDeviceSignerStorage, GroupStorage, MessageStorage,
    StorageError, StorageProvider, WelcomeStorage,
};
use cgka_traits::transport::{Timestamp as MdkTimestamp, TransportMessage};
use cgka_traits::types::{EpochId, GroupId, MemberId, MessageId};
use cgka_traits::{
    RATCHET_TREE_REFERENCE_CAPABILITY, RATCHET_TREE_REFERENCE_FEATURE, WallClock,
};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use marmot_pairing::{
    AccountKey, ExistingDeviceEvent, ExistingDevicePairing, KeyPackageEventId, KeyPackageRef,
    NewDeviceConfirmation, NewDeviceEvent, NewDevicePairing, PairingMessage, PublishedKeyPackage,
    SessionId, SignatureKey, SlotId,
};
use nostr::prelude::{
    Event, EventBuilder, FinalizeUnsignedEvent, Keys, Kind, PublicKey, Tag,
    Timestamp as NostrTimestamp, UnsignedEvent,
};
use nostrblue_protocol::marmot_types::{
    AddMemberBundle, CIPHERSUITE_CLASSICAL_0X0001, CIPHERSUITE_PQ_0X0020, DecryptedMarmotMessage,
    GroupLifecycle, KIND_INNER_SYSTEM, KIND_KEY_PACKAGE, KIND_LEGACY_KEY_PACKAGE,
    KIND_WELCOME_RUMOR, LoadedMarmotPartitions, MarmotAppInvalidation, MarmotAutoProposalItem,
    MarmotAutoPublishItem, MarmotConvergenceRelease, MarmotConvergenceResult,
    MarmotDiagnosticsSnapshot, MarmotDrainedEffects, MarmotEncryptedAppResult, MarmotEpochPin,
    MarmotGroupMutationResult, MarmotGroupSummary, MarmotInboxIngestResult, MarmotInitResult,
    MarmotMutationResult, MarmotOutboundWelcome, MarmotPairingStatus, MarmotPendingWelcomeInfo,
    MarmotPreparedGroupAvatar, MarmotProcessEventOutcome, MarmotProcessedEvent, MarmotSasEmoji,
    MarmotStagedCommitResult, MarmotSystemRowInvalidation, StagedKeyPackageData,
    StoragePartitionOp, validate_nostr_relay_url,
};
use openmls_basic_credential::SignatureKeyPair;
use openmls_traits::crypto::OpenMlsCrypto;
use sha2::{Digest, Sha256};
use transport_nostr_peeler::{
    AccountGiftWrap, MarmotNostrSigner, MarmotSignerError, NostrInboxSealer, NostrMlsPeeler,
    NostrTransportEvent, SignerFuture,
};
use zeroize::Zeroizing;

use crate::mdk_storage::MarmotEngineStorage;

const OPERATED_CIPHERSUITE_IDS: [u16; 2] = [CIPHERSUITE_CLASSICAL_0X0001, CIPHERSUITE_PQ_0X0020];
const GROUP_IMAGE_VERSION: &str = "marmot-group-image-v1";
const MAX_GROUP_IMAGE_BYTES: usize = 10 * 1024 * 1024;
const ACCOUNT_IDENTITY_PROOF_V2_FEATURE: Feature = Feature("account-identity-proof-v2");
const ACCOUNT_IDENTITY_PROOF_V3_FEATURE: Feature = Feature("account-identity-proof-v3");
const KEY_PACKAGE_CLIENT_NAME: &str = "nostr.blue";

pub type PairingStepOutcome = (Option<MarmotPairingStatus>, Option<u16>, Option<String>);

fn parse_hex_32(label: &str, value: &str) -> Result<[u8; 32], String> {
    let bytes = hex::decode(value.trim()).map_err(|e| format!("invalid hex {label}: {e}"))?;
    bytes
        .try_into()
        .map_err(|_| format!("{label} must be exactly 32 bytes"))
}

fn parse_group_id(hex_str: &str) -> Result<GroupId, String> {
    let bytes = hex::decode(hex_str.trim())
        .map_err(|e| format!("invalid mls_group_id_hex `{hex_str}`: {e}"))?;
    if bytes.is_empty() {
        return Err("mls_group_id_hex must not be empty".to_string());
    }
    Ok(GroupId::new(bytes))
}

fn parse_member_id(hex_str: &str) -> Result<MemberId, String> {
    let bytes = parse_hex_32("pubkey_hex", hex_str)?;
    Ok(MemberId::new(bytes.to_vec()))
}

fn transport_message_to_nostr_event(msg: &TransportMessage) -> Result<Event, String> {
    Event::from_json(&msg.payload)
        .map_err(|e| format!("failed to decode MDK TransportMessage as Nostr Event: {e}"))
}

fn nostr_event_to_transport_message(event: &Event) -> Result<TransportMessage, String> {
    let dto = NostrTransportEvent::from_nostr_event(event)
        .map_err(|e| format!("failed to convert Nostr Event to NostrTransportEvent: {e}"))?;
    dto.to_transport_message()
        .map_err(|e| format!("failed to convert NostrTransportEvent to TransportMessage: {e}"))
}

fn ciphersuite_display_name(id: u16) -> String {
    match id {
        0x0001 => "MLS_128_DHKEMX25519_AES128GCM_SHA256_Ed25519 (0x0001)".to_string(),
        0x0020 => "MLS_128_XWING_AES128GCM_SHA256_MLDSA44 (0x0020 PQ)".to_string(),
        other => format!("MLS Ciphersuite 0x{other:04x}"),
    }
}

fn app_feature_registry() -> FeatureRegistry {
    let mut registry = FeatureRegistry::new();
    registry.register(
        Feature("self-remove"),
        CapabilityRequirement {
            requires: Capability::Proposal(10),
            level: RequirementLevel::Required,
            description: "MIP-03 SelfRemove group departure",
        },
    );
    registry.register(
        AGENT_TEXT_STREAM_QUIC_RECEIVE_FEATURE,
        CapabilityRequirement {
            requires: AGENT_TEXT_STREAM_QUIC_RECEIVE_CAPABILITY,
            level: RequirementLevel::Optional,
            description: "retired agent text stream receive role",
        },
    );
    registry.register(
        RATCHET_TREE_REFERENCE_FEATURE,
        CapabilityRequirement {
            requires: RATCHET_TREE_REFERENCE_CAPABILITY,
            level: RequirementLevel::Optional,
            description: "external ratchet-tree reference receive support",
        },
    );
    registry.register(
        PUSH_NOTIFICATIONS_V2_FEATURE,
        CapabilityRequirement {
            requires: PUSH_NOTIFICATIONS_V2_CAPABILITY,
            level: RequirementLevel::Optional,
            description: "marmot-push-v2 leaf-authenticated PQ notification gossip",
        },
    );
    registry.register(
        ACCOUNT_IDENTITY_PROOF_V2_FEATURE,
        CapabilityRequirement {
            requires: Capability::AppComponent(ACCOUNT_IDENTITY_PROOF_COMPONENT_ID),
            level: RequirementLevel::Optional,
            description: "account identity proof v2 (0x8009) group requirement",
        },
    );
    registry.register(
        ACCOUNT_IDENTITY_PROOF_V3_FEATURE,
        CapabilityRequirement {
            requires: Capability::AppComponent(ACCOUNT_IDENTITY_PROOF_V3_COMPONENT_ID),
            level: RequirementLevel::Optional,
            description: "account identity proof v3 (0x8011) group requirement",
        },
    );
    registry
}

fn supported_app_component_ids() -> Vec<u16> {
    let mut ids: BTreeSet<u16> = default_group_components();
    for extra in [
        GROUP_BLOSSOM_IMAGE_COMPONENT_ID,
        NOSTR_ROUTING_COMPONENT_ID,
        GROUP_MESSAGE_RETENTION_COMPONENT_ID,
        AGENT_TEXT_STREAM_QUIC_COMPONENT_ID,
        GROUP_AVATAR_URL_COMPONENT_ID,
        GROUP_ENCRYPTED_MEDIA_V1_COMPONENT_ID,
        GROUP_ENCRYPTED_MEDIA_V2_COMPONENT_ID,
        ACCOUNT_DEVICES_COMPONENT_ID,
        DEVICE_ROSTER_COMPONENT_ID,
        GROUP_REINIT_COMPONENT_ID,
        ACCOUNT_IDENTITY_PROOF_V3_COMPONENT_ID,
        LEAF_INSTANCE_COMPONENT_ID,
        NOSTR_WELCOME_WRAP_KEY_COMPONENT_ID,
    ] {
        ids.insert(extra);
    }
    ids.into_iter().collect()
}

// ---------------------------------------------------------------------------
// Wall clock with optional fixed timestamp during proof signing
// ---------------------------------------------------------------------------

struct FixedOrSystemWallClock {
    pinned_secs: Option<u64>,
}

fn encode_admin_policy(admins: &[[u8; 32]]) -> Result<Vec<u8>, String> {
    let mut sorted = admins.to_vec();
    sorted.sort();
    sorted.dedup();
    if sorted.is_empty() {
        return Err("admin policy must contain at least one admin".to_string());
    }
    let mut body = Vec::with_capacity(sorted.len() * 32);
    for a in &sorted {
        body.extend_from_slice(a);
    }
    let mut out = Vec::new();
    encode_quic_varint(body.len() as u64, &mut out)
        .map_err(|e| format!("failed encoding admin policy length: {e}"))?;
    out.extend_from_slice(&body);
    Ok(out)
}

fn decode_admin_policy(bytes: &[u8]) -> Result<Vec<[u8; 32]>, String> {
    let (len, prefix_len) =
        decode_quic_varint(bytes).map_err(|e| format!("admin policy decode failed: {e}"))?;
    let len = usize::try_from(len).map_err(|_| "admin policy length overflow".to_string())?;
    let end = prefix_len
        .checked_add(len)
        .ok_or_else(|| "admin policy length overflow".to_string())?;
    if end != bytes.len() || len == 0 || len % 32 != 0 {
        return Err("invalid 0x8003 admin policy bytes".to_string());
    }
    Ok(bytes[prefix_len..end].as_chunks::<32>().0.to_vec())
}

impl WallClock for FixedOrSystemWallClock {
    fn now(&self) -> MdkTimestamp {
        if let Some(secs) = self.pinned_secs {
            return MdkTimestamp(secs);
        }
        SystemWallClock.now()
    }

    fn now_ms(&self) -> u64 {
        if let Some(secs) = self.pinned_secs {
            return secs.saturating_mul(1000);
        }
        SystemWallClock.now_ms()
    }
}

// ---------------------------------------------------------------------------
// Two-phase external proof signer (kind 450 + kind 490 + local ML-DSA-44)
// ---------------------------------------------------------------------------

struct CachingExternalProofSigner {
    signed_by_id: HashMap<[u8; 32], Event>,
    missing: Mutex<Vec<UnsignedEvent>>,
    ml_dsa_kp: MlDsa44ProofKeyPair,
}

impl CachingExternalProofSigner {
    fn new(signed_events: Vec<Event>, ml_dsa_kp: MlDsa44ProofKeyPair) -> Self {
        let mut signed_by_id = HashMap::with_capacity(signed_events.len());
        for ev in signed_events {
            signed_by_id.insert(ev.id.to_bytes(), ev);
        }
        Self {
            signed_by_id,
            missing: Mutex::new(Vec::new()),
            ml_dsa_kp,
        }
    }

    fn take_missing(&self) -> Vec<UnsignedEvent> {
        self.missing
            .lock()
            .map(|mut g| std::mem::take(&mut *g))
            .unwrap_or_default()
    }
}

impl AccountIdentityProofSigner for CachingExternalProofSigner {
    fn sign_account_identity_proof(
        &self,
        request: &AccountIdentityProofRequest,
    ) -> Result<[u8; 64], String> {
        let unsigned = request.proof_event()?;
        let event_id = unsigned
            .id
            .ok_or_else(|| "proof event id missing".to_string())?
            .to_bytes();
        if let Some(signed) = self.signed_by_id.get(&event_id) {
            return request.signature_from_signed_event(signed.clone());
        }
        if let Ok(mut guard) = self.missing.lock()
            && !guard.iter().any(|u| u.id == unsigned.id)
        {
            guard.push(unsigned);
        }
        Err("NEEDS_EXTERNAL_PROOF".to_string())
    }
}

impl AccountIdentityProofV3Signer for CachingExternalProofSigner {
    fn pq_public_key(&self) -> [u8; ML_DSA_44_PUBLIC_KEY_LEN] {
        self.ml_dsa_kp.public_key()
    }

    fn sign_classical_v3_proof(
        &self,
        request: &AccountIdentityProofV3Request,
    ) -> Result<[u8; 64], String> {
        let unsigned = request.proof_event()?;
        let event_id = unsigned
            .id
            .ok_or_else(|| "v3 proof event id missing".to_string())?
            .to_bytes();
        if let Some(signed) = self.signed_by_id.get(&event_id) {
            return request.signature_from_signed_event(signed.clone());
        }
        if let Ok(mut guard) = self.missing.lock()
            && !guard.iter().any(|u| u.id == unsigned.id)
        {
            guard.push(unsigned);
        }
        Err("NEEDS_EXTERNAL_PROOF".to_string())
    }

    fn sign_pq_v3_proof(&self, tbs: &[u8]) -> Result<[u8; ML_DSA_44_SIGNATURE_LEN], String> {
        self.ml_dsa_kp.sign_hedged(tbs, &OsEntropy)
    }
}

// ---------------------------------------------------------------------------
// Pre-decrypted MarmotNostrSigner for zero-double-prompt kind-1059 unsealing
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct PreDecryptedMarmotSigner {
    pubkey: PublicKey,
    decryptions: HashMap<String, String>,
}

impl PreDecryptedMarmotSigner {
    fn for_gift_wrap(
        pubkey: PublicKey,
        gift_wrap_content: String,
        seal_json: String,
        seal_content: Option<String>,
        rumor_json: String,
    ) -> Self {
        let mut decryptions = HashMap::with_capacity(2);
        decryptions.insert(gift_wrap_content, seal_json);
        if let Some(sc) = seal_content {
            decryptions.insert(sc, rumor_json);
        }
        Self {
            pubkey,
            decryptions,
        }
    }

    fn pubkey_only(pubkey: PublicKey) -> Self {
        Self {
            pubkey,
            decryptions: HashMap::new(),
        }
    }
}

impl MarmotNostrSigner for PreDecryptedMarmotSigner {
    fn get_public_key(&self) -> SignerFuture<'_, Result<PublicKey, MarmotSignerError>> {
        let pk = self.pubkey;
        Box::pin(async move { Ok(pk) })
    }

    fn sign_event(
        &self,
        _unsigned: UnsignedEvent,
    ) -> SignerFuture<'_, Result<Event, MarmotSignerError>> {
        Box::pin(async {
            Err(MarmotSignerError::new(
                "PreDecryptedMarmotSigner cannot sign events",
            ))
        })
    }

    fn nip04_encrypt<'a>(
        &'a self,
        _public_key: &'a PublicKey,
        _content: &'a str,
    ) -> SignerFuture<'a, Result<String, MarmotSignerError>> {
        Box::pin(async {
            Err(MarmotSignerError::new(
                "PreDecryptedMarmotSigner cannot nip04_encrypt",
            ))
        })
    }

    fn nip04_decrypt<'a>(
        &'a self,
        _public_key: &'a PublicKey,
        _payload: &'a str,
    ) -> SignerFuture<'a, Result<String, MarmotSignerError>> {
        Box::pin(async {
            Err(MarmotSignerError::new(
                "PreDecryptedMarmotSigner cannot nip04_decrypt",
            ))
        })
    }

    fn nip44_encrypt<'a>(
        &'a self,
        _public_key: &'a PublicKey,
        _content: &'a str,
    ) -> SignerFuture<'a, Result<String, MarmotSignerError>> {
        Box::pin(async {
            Err(MarmotSignerError::new(
                "PreDecryptedMarmotSigner cannot nip44_encrypt",
            ))
        })
    }

    fn nip44_decrypt<'a>(
        &'a self,
        _public_key: &'a PublicKey,
        payload: &'a str,
    ) -> SignerFuture<'a, Result<String, MarmotSignerError>> {
        let found = self.decryptions.get(payload).cloned();
        Box::pin(async move {
            found.ok_or_else(|| {
                MarmotSignerError::new("payload not found in PreDecryptedMarmotSigner cache")
            })
        })
    }
}

// ---------------------------------------------------------------------------
// Pending external ratchet-tree Welcome cache (in-memory for active fetch)
// ---------------------------------------------------------------------------

struct PendingRatchetTreeWelcome {
    msg: TransportMessage,
    peeled: PeeledMessage,
    tree_key: RatchetTreeBlobKey,
    reference: RatchetTreeReference,
    info: MarmotPendingWelcomeInfo,
}

// ---------------------------------------------------------------------------
// MdkAccountSession
// ---------------------------------------------------------------------------

/// Active MDK account session holding [`MarmotEngineStorage`], [`Engine`],
/// external ratchet-tree pending welcome state, and active SAS pairing state.
pub struct MdkAccountSession {
    pubkey_hex: String,
    pubkey: PublicKey,
    storage: MarmotEngineStorage,
    engine: Option<Engine<MarmotEngineStorage>>,
    ml_dsa_seed: [u8; 32],
    primary_kp_slot: [u8; 32],
    pending_ratchet_tree_welcomes: HashMap<String, PendingRatchetTreeWelcome>,
    pairing_new: Option<NewDevicePairing>,
    pairing_existing: Option<ExistingDevicePairing>,
    active_existing_session_id: Option<SessionId>,
    last_known_now_secs: u64,
}

impl MdkAccountSession {
    pub fn identity_pubkey_hex(&self) -> &str {
        &self.pubkey_hex
    }

    pub fn is_ready(&self) -> bool {
        self.engine.is_some()
    }

    pub fn storage(&self) -> &MarmotEngineStorage {
        &self.storage
    }

    fn engine(&self) -> Result<&Engine<MarmotEngineStorage>, String> {
        self.engine
            .as_ref()
            .ok_or_else(|| "MDK engine awaiting account identity proofs (call SupplySignedProofs)".to_string())
    }

    fn engine_mut(&mut self) -> Result<&mut Engine<MarmotEngineStorage>, String> {
        self.engine
            .as_mut()
            .ok_or_else(|| "MDK engine awaiting account identity proofs (call SupplySignedProofs)".to_string())
    }

    /// Initialize an account session from hydrated encrypted partitions.
    ///
    /// If account identity proofs (`kind 450` / `kind 490`) for `[0x0001, 0x0020]`
    /// are missing, pre-generates & stores the MLS leaf signature keypairs and
    /// returns `ready = false` with ALL required unsigned proof events so the
    /// caller can sign them in one pass via `BlueSigner` and call
    /// [`Self::supply_signed_proofs`].
    pub fn init(
        pubkey_hex: &str,
        loaded: &LoadedMarmotPartitions,
        now_secs: u64,
    ) -> Result<(Self, MarmotInitResult), String> {
        let normalized_pk = pubkey_hex.trim().to_ascii_lowercase();
        let pk_bytes = parse_hex_32("pubkey_hex", &normalized_pk)?;
        let pubkey = PublicKey::from_slice(&pk_bytes)
            .map_err(|e| format!("invalid account pubkey: {e}"))?;

        let storage = MarmotEngineStorage::from_loaded_partitions(loaded)
            .map_err(|e| format!("failed to restore Marmot partitions: {e}"))?;
        let ml_dsa_seed = storage
            .get_or_create_ml_dsa_seed()
            .map_err(|e| format!("failed to initialize ML-DSA-44 seed: {e}"))?;
        let primary_kp_slot = storage
            .get_or_create_primary_kp_slot()
            .map_err(|e| format!("failed to initialize KeyPackage slot: {e}"))?;

        let mut session = Self {
            pubkey_hex: normalized_pk,
            pubkey,
            storage,
            engine: None,
            ml_dsa_seed,
            primary_kp_slot,
            pending_ratchet_tree_welcomes: HashMap::new(),
            pairing_new: None,
            pairing_existing: None,
            active_existing_session_id: None,
            last_known_now_secs: now_secs,
        };

        // Pre-ensure MLS signature keys exist for all operated ciphersuites and
        // inspect whether any V2 (450) or V3 (490) proof needs signing.
        let needs_proofs = session.collect_missing_proof_events(now_secs)?;
        if !needs_proofs.is_empty() {
            let partition_ops = session
                .storage
                .take_dirty_partition_ops()
                .map_err(|e| format!("failed collecting dirty partitions: {e}"))?;
            let res = MarmotInitResult {
                identity_pubkey_hex: session.pubkey_hex.clone(),
                ready: false,
                needs_proofs,
                proof_created_at: now_secs,
                groups: Vec::new(),
                handled_welcome_ids: session.storage.handled_welcome_ids().unwrap_or_default(),
                active_kp_ref_hex: None,
                owned_key_packages: Vec::new(),
                pending_welcomes: Vec::new(),
                partition_ops,
                effects: MarmotDrainedEffects::default(),
            };
            return Ok((session, res));
        }

        // All proofs appear present; build the live MDK engine.
        let init_res = session.try_finish_engine_build(Vec::new(), now_secs)?;
        Ok((session, init_res))
    }

    /// Complete two-phase initialization after the main thread signs the
    /// `kind 450` / `kind 490` events returned by [`Self::init`].
    pub fn supply_signed_proofs(
        &mut self,
        signed_events: Vec<Event>,
        proof_created_at: u64,
    ) -> Result<MarmotInitResult, String> {
        self.last_known_now_secs = proof_created_at.max(self.last_known_now_secs);
        self.try_finish_engine_build(signed_events, proof_created_at)
    }

    fn collect_missing_proof_events(&self, now_secs: u64) -> Result<Vec<UnsignedEvent>, String> {
        let self_id = MemberId::new(self.pubkey.to_bytes().to_vec());
        let crypto = cgka_engine::provider::new_crypto();
        let ml_dsa_kp = MlDsa44ProofKeyPair::from_seed(self.ml_dsa_seed);
        let expected_pq_pk = ml_dsa_kp.public_key();

        let binding = self
            .storage
            .with_transaction(|tx| -> Result<AccountDeviceSignerBinding, StorageError> {
                let mut binding = tx
                    .account_device_signer(&self_id)?
                    .unwrap_or_else(|| AccountDeviceSignerBinding::new(self_id.clone()));
                let mut changed = false;
                for suite_id in OPERATED_CIPHERSUITE_IDS {
                    let suite = Ciphersuite::try_from(suite_id).map_err(|_| {
                        StorageError::Backend(format!("unsupported ciphersuite 0x{suite_id:04x}"))
                    })?;
                    let scheme = suite.signature_algorithm();
                    let scheme_id = scheme as u16;
                    let has_valid_kp = binding
                        .signature_public_key(scheme_id)
                        .and_then(|pk| SignatureKeyPair::read(tx.mls_storage(), pk, scheme))
                        .is_some();
                    if !has_valid_kp {
                        let (private, public) = crypto.signature_key_gen(scheme).map_err(|e| {
                            StorageError::Backend(format!("signature_key_gen({scheme:?}): {e}"))
                        })?;
                        let signer = SignatureKeyPair::from_raw(scheme, private, public);
                        signer.store(tx.mls_storage()).map_err(|e| {
                            StorageError::Backend(format!("store signer({scheme:?}): {e:?}"))
                        })?;
                        binding.set_signature_public_key(scheme_id, signer.to_public_vec());
                        changed = true;
                    }
                }
                if changed {
                    tx.put_account_device_signer(&binding)?;
                }
                Ok(binding)
            })
            .map_err(|e| format!("failed preparing account device signer binding: {e}"))?;

        let mut missing = Vec::new();
        for suite_id in OPERATED_CIPHERSUITE_IDS {
            let suite = Ciphersuite::try_from(suite_id)
                .map_err(|_| format!("unsupported ciphersuite 0x{suite_id:04x}"))?;
            let scheme = suite.signature_algorithm();
            let scheme_id = scheme as u16;
            let sig_pk = binding
                .signature_public_key(scheme_id)
                .ok_or_else(|| format!("missing signature key for scheme {scheme_id}"))?;

            if binding.account_identity_proof(suite_id).is_none() {
                let req = AccountIdentityProofRequest::current(
                    self_id.as_slice().to_vec(),
                    sig_pk.to_vec(),
                    suite,
                    scheme,
                    now_secs,
                );
                missing.push(req.proof_event()?);
            }

            let v3_valid = binding.account_identity_proof_v3(suite_id).is_some_and(|raw| {
                validate_v3_proof_for_key(raw, self_id.as_slice(), sig_pk, suite)
                    .is_ok_and(|decoded| decoded.pq_pubkey == expected_pq_pk)
            });
            if !v3_valid {
                let req = AccountIdentityProofV3Request::new(
                    self_id.as_slice().to_vec(),
                    sig_pk.to_vec(),
                    suite,
                    scheme,
                    now_secs,
                    expected_pq_pk,
                );
                missing.push(req.proof_event()?);
            }
        }

        Ok(missing)
    }

    fn try_finish_engine_build(
        &mut self,
        signed_events: Vec<Event>,
        proof_created_at: u64,
    ) -> Result<MarmotInitResult, String> {
        let ml_dsa_kp = MlDsa44ProofKeyPair::from_seed(self.ml_dsa_seed);
        let proof_signer = Arc::new(CachingExternalProofSigner::new(signed_events, ml_dsa_kp));

        // Pin the clock during build when signing fresh proofs so the
        // `created_at` MDK computes matches the signed `kind 450` / `490` events.
        let build_clock: Arc<dyn WallClock> = Arc::new(FixedOrSystemWallClock {
            pinned_secs: if proof_created_at > 0 {
                Some(proof_created_at)
            } else {
                None
            },
        });
        let peeler_clock: Arc<dyn WallClock> =
            Arc::new(FixedOrSystemWallClock { pinned_secs: None });
        let peeler = NostrMlsPeeler::new(Arc::new(OsEntropy), peeler_clock);

        let build_result = EngineBuilder::new(self.storage.clone())
            .identity(self.pubkey.to_bytes().to_vec())
            .ciphersuite(Ciphersuite::MLS_128_DHKEMX25519_AES128GCM_SHA256_Ed25519)
            .supported_ciphersuite_ids(OPERATED_CIPHERSUITE_IDS)
            .protocol_profile(ProtocolProfile::Current)
            .feature_registry(app_feature_registry())
            .supported_app_components(supported_app_component_ids())
            .account_identity_proof_signer(proof_signer.clone())
            .account_identity_proof_v3_signer(proof_signer.clone())
            .maintenance_sources(build_clock, Arc::new(OsEntropy))
            .peeler(Box::new(peeler))
            .build();

        match build_result {
            Ok(mut engine) => {
                // Switch the live engine's wall clock back to live time after proof verification?
                // Note: Engine already persisted the proofs inside AccountDeviceSignerBinding;
                // rebuild cheaply from persisted proofs using SystemWallClock so all subsequent
                // operations use live wall time!
                let live_engine = if proof_created_at > 0 {
                    let live_clock: Arc<dyn WallClock> =
                        Arc::new(FixedOrSystemWallClock { pinned_secs: None });
                    let live_peeler = NostrMlsPeeler::new(Arc::new(OsEntropy), live_clock.clone());
                    let noop_signer = Arc::new(CachingExternalProofSigner::new(
                        Vec::new(),
                        MlDsa44ProofKeyPair::from_seed(self.ml_dsa_seed),
                    ));
                    match EngineBuilder::new(self.storage.clone())
                        .identity(self.pubkey.to_bytes().to_vec())
                        .ciphersuite(Ciphersuite::MLS_128_DHKEMX25519_AES128GCM_SHA256_Ed25519)
                        .supported_ciphersuite_ids(OPERATED_CIPHERSUITE_IDS)
                        .protocol_profile(ProtocolProfile::Current)
                        .feature_registry(app_feature_registry())
                        .supported_app_components(supported_app_component_ids())
                        .account_identity_proof_signer(noop_signer.clone())
                        .account_identity_proof_v3_signer(noop_signer)
                        .maintenance_sources(live_clock, Arc::new(OsEntropy))
                        .peeler(Box::new(live_peeler))
                        .build()
                    {
                        Ok(rebuilt) => rebuilt,
                        Err(_) => engine,
                    }
                } else {
                    engine
                };
                engine = live_engine;

                let _ = engine.retire_non_current_key_packages();
                engine
                    .hydrate_all_stored_groups()
                    .map_err(|e| format!("failed to hydrate stored Marmot groups: {e}"))?;

                self.engine = Some(engine);
                let effects = self.drain_effects(self.last_known_now_secs)?;
                let groups = self.list_groups();
                let owned_key_packages = self.list_owned_key_packages(self.last_known_now_secs);
                let active_kp_ref_hex = owned_key_packages.first().map(|kp| kp.kp_ref_hex.clone());
                let pending_welcomes = self.list_pending_welcomes();
                let handled_welcome_ids = self.storage.handled_welcome_ids().unwrap_or_default();
                let partition_ops = self
                    .storage
                    .take_dirty_partition_ops()
                    .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;

                Ok(MarmotInitResult {
                    identity_pubkey_hex: self.pubkey_hex.clone(),
                    ready: true,
                    needs_proofs: Vec::new(),
                    proof_created_at,
                    groups,
                    handled_welcome_ids,
                    active_kp_ref_hex,
                    owned_key_packages,
                    pending_welcomes,
                    partition_ops,
                    effects,
                })
            }
            Err(err) => {
                let missing = proof_signer.take_missing();
                if !missing.is_empty() {
                    let partition_ops = self
                        .storage
                        .take_dirty_partition_ops()
                        .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
                    return Ok(MarmotInitResult {
                        identity_pubkey_hex: self.pubkey_hex.clone(),
                        ready: false,
                        needs_proofs: missing,
                        proof_created_at,
                        groups: Vec::new(),
                        handled_welcome_ids: self
                            .storage
                            .handled_welcome_ids()
                            .unwrap_or_default(),
                        active_kp_ref_hex: None,
                        owned_key_packages: Vec::new(),
                        pending_welcomes: Vec::new(),
                        partition_ops,
                        effects: MarmotDrainedEffects::default(),
                    });
                }
                Err(format!("failed to initialize MDK engine: {err}"))
            }
        }
    }

    // -----------------------------------------------------------------------
    // KeyPackage formatting & generation (kind 30443 for [0x0020, 0x0001])
    // -----------------------------------------------------------------------

    fn key_package_to_staged(
        &self,
        kp: &KeyPackage,
        created_at: u64,
    ) -> Result<StagedKeyPackageData, String> {
        let meta = key_package_metadata(kp)
            .map_err(|e| format!("failed reading KeyPackage metadata: {e}"))?;
        let slot_id = if meta.ciphersuite == CIPHERSUITE_CLASSICAL_0X0001 {
            hex::encode(self.primary_kp_slot)
        } else {
            derive_suite_slot_hex(&self.primary_kp_slot, meta.ciphersuite)
        };

        let mls_extensions: Vec<String> = meta
            .mls_extensions
            .iter()
            .map(|id| format!("0x{id:04x}"))
            .collect();
        let mls_proposals: Vec<String> = meta
            .mls_proposals
            .iter()
            .map(|id| format!("0x{id:04x}"))
            .collect();
        let app_components: Vec<String> = meta
            .app_components
            .iter()
            .filter(|id| **id >= PRIVATE_USE_APP_COMPONENT_ID_START)
            .map(|id| format!("0x{id:04x}"))
            .collect();

        let mut tags = vec![
            vec!["d".to_string(), slot_id.clone()],
            vec!["mls_protocol_version".to_string(), "1.0".to_string()],
            vec!["i".to_string(), meta.key_package_ref_hex.clone()],
            vec![
                "mls_ciphersuite".to_string(),
                format!("0x{:04x}", meta.ciphersuite),
            ],
        ];
        if !mls_extensions.is_empty() {
            let mut tag = Vec::with_capacity(mls_extensions.len() + 1);
            tag.push("mls_extensions".to_string());
            tag.extend(mls_extensions);
            tags.push(tag);
        }
        if !mls_proposals.is_empty() {
            let mut tag = Vec::with_capacity(mls_proposals.len() + 1);
            tag.push("mls_proposals".to_string());
            tag.extend(mls_proposals);
            tags.push(tag);
        }
        if !app_components.is_empty() {
            let mut tag = Vec::with_capacity(app_components.len() + 1);
            tag.push("app_components".to_string());
            tag.extend(app_components);
            tags.push(tag);
        }
        tags.push(vec![
            "client".to_string(),
            KEY_PACKAGE_CLIENT_NAME.to_string(),
        ]);

        Ok(StagedKeyPackageData {
            kind: KIND_KEY_PACKAGE,
            content: BASE64_STANDARD.encode(kp.bytes()),
            tags,
            created_at,
            kp_ref_hex: meta.key_package_ref_hex,
            identity_pubkey_hex: self.pubkey_hex.clone(),
            ciphersuite: meta.ciphersuite,
            slot_id,
        })
    }

    pub fn list_owned_key_packages(&self, now_secs: u64) -> Vec<StagedKeyPackageData> {
        let Ok(engine) = self.engine() else {
            return Vec::new();
        };
        let Ok(owned) = engine.durably_owned_key_packages() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for kp in &owned {
            if let Ok(staged) = self.key_package_to_staged(kp, now_secs) {
                out.push(staged);
            }
        }
        // Prefer PQ (0x0020) first, then classical (0x0001).
        out.sort_by_key(|a| std::cmp::Reverse(a.ciphersuite));
        out
    }

    pub fn generate_key_packages(
        &mut self,
        ciphersuite: Option<u16>,
        now_secs: u64,
    ) -> Result<(Vec<StagedKeyPackageData>, Vec<StoragePartitionOp>), String> {
        self.last_known_now_secs = now_secs;
        let suites: Vec<Ciphersuite> = match ciphersuite {
            Some(id) => vec![
                Ciphersuite::try_from(id)
                    .map_err(|_| format!("unsupported ciphersuite 0x{id:04x}"))?,
            ],
            None => vec![
                Ciphersuite::try_from(CIPHERSUITE_PQ_0X0020)
                    .map_err(|_| "PQ ciphersuite 0x0020 unavailable".to_string())?,
                Ciphersuite::MLS_128_DHKEMX25519_AES128GCM_SHA256_Ed25519,
            ],
        };

        let mut raw_kps = Vec::with_capacity(suites.len());
        {
            let engine = self.engine_mut()?;
            for suite in suites {
                let kp = engine
                    .fresh_key_package_for_ciphersuite(suite)
                    .map_err(|e| format!("failed generating KeyPackage for {suite:?}: {e}"))?;
                raw_kps.push(kp);
            }
        }

        let mut packages = Vec::with_capacity(raw_kps.len());
        for kp in &raw_kps {
            packages.push(self.key_package_to_staged(kp, now_secs)?);
        }
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
        Ok((packages, partition_ops))
    }

    // -----------------------------------------------------------------------
    // Peer KeyPackage parsing (kind 30443 / 443 -> Vec<KeyPackage>)
    // -----------------------------------------------------------------------

    fn parse_peer_key_package_events(
        candidates: &[Event],
        required_ciphersuite: Option<u16>,
    ) -> Result<Vec<KeyPackage>, String> {
        // Deduplicate per (author, d-slot) choosing the latest NIP-01 replaceable version.
        let mut best_by_slot: BTreeMap<(String, String), &Event> = BTreeMap::new();
        for ev in candidates {
            let k = ev.kind.as_u16();
            if k != KIND_KEY_PACKAGE && k != KIND_LEGACY_KEY_PACKAGE {
                continue;
            }
            if ev.verify().is_err() {
                continue;
            }
            let author = ev.pubkey.to_hex();
            let d_slot = ev
                .tags
                .iter()
                .find_map(|t| {
                    let s = t.as_slice();
                    if s.first().map(String::as_str) == Some("d") {
                        s.get(1).cloned()
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| ev.id.to_hex());
            let key = (author, d_slot);
            let replace = match best_by_slot.get(&key) {
                None => true,
                Some(prev) => {
                    ev.created_at > prev.created_at
                        || (ev.created_at == prev.created_at && ev.id < prev.id)
                }
            };
            if replace {
                best_by_slot.insert(key, ev);
            }
        }

        // Parse & validate each slot candidate, keeping one best KeyPackage per
        // distinct leaf signature key (and matching ciphersuite if specified).
        let mut parsed: Vec<(KeyPackage, cgka_engine::KeyPackageMetadata, u64)> = Vec::new();
        for ev in best_by_slot.values() {
            let bytes = match BASE64_STANDARD.decode(ev.content.trim().as_bytes()) {
                Ok(b) if !b.is_empty() => b,
                _ => match hex::decode(ev.content.trim()) {
                    Ok(b) if !b.is_empty() => b,
                    _ => continue,
                },
            };
            let kp = KeyPackage::with_source_event_id(bytes, MessageId::new(ev.id.to_bytes().to_vec()))
                .with_protocol_profile(ProtocolProfile::Current);
            let Ok(meta) = key_package_metadata(&kp) else {
                continue;
            };
            if meta.protocol_profile != ProtocolProfile::Current {
                continue;
            }
            if !meta.credential_identity_hex.eq_ignore_ascii_case(&ev.pubkey.to_hex()) {
                continue;
            }
            if let Some(req_cs) = required_ciphersuite
                && meta.ciphersuite != req_cs
            {
                continue;
            }
            parsed.push((kp, meta, ev.created_at.as_secs()));
        }

        if parsed.is_empty() {
            return Err(match required_ciphersuite {
                Some(cs) => format!(
                    "no valid current-profile peer KeyPackages found for ciphersuite 0x{cs:04x}"
                ),
                None => "no valid current-profile peer KeyPackages found".to_string(),
            });
        }

        // Sort newest first and deduplicate by leaf_signature_key.
        parsed.sort_by_key(|a| std::cmp::Reverse(a.2));
        let mut seen_leaf_keys: BTreeSet<Vec<u8>> = BTreeSet::new();
        let mut out = Vec::new();
        for (kp, meta, _) in parsed {
            if seen_leaf_keys.insert(meta.leaf_signature_key) {
                out.push(kp);
            }
        }
        Ok(out)
    }

    fn choose_founding_ciphersuite(
        requested: Option<u16>,
        candidates: &[Event],
    ) -> Result<(u16, Vec<KeyPackage>), String> {
        if let Some(cs) = requested {
            let kps = if candidates.is_empty() {
                Vec::new()
            } else {
                Self::parse_peer_key_package_events(candidates, Some(cs))?
            };
            return Ok((cs, kps));
        }

        if candidates.is_empty() {
            // Solo group defaults to post-quantum 0x0020!
            return Ok((CIPHERSUITE_PQ_0X0020, Vec::new()));
        }

        // Prefer PQ 0x0020 if EVERY invited account has at least one valid 0x0020 KeyPackage;
        // otherwise fall back to classical 0x0001.
        let invited_accounts: BTreeSet<String> = candidates
            .iter()
            .filter(|ev| {
                let k = ev.kind.as_u16();
                (k == KIND_KEY_PACKAGE || k == KIND_LEGACY_KEY_PACKAGE) && ev.verify().is_ok()
            })
            .map(|ev| ev.pubkey.to_hex())
            .collect();

        if let Ok(pq_kps) = Self::parse_peer_key_package_events(candidates, Some(CIPHERSUITE_PQ_0X0020)) {
            let pq_accounts: BTreeSet<String> = pq_kps
                .iter()
                .filter_map(|kp| key_package_metadata(kp).ok())
                .map(|m| m.credential_identity_hex)
                .collect();
            if !invited_accounts.is_empty() && invited_accounts.is_subset(&pq_accounts) {
                return Ok((CIPHERSUITE_PQ_0X0020, pq_kps));
            }
        }

        let classical_kps =
            Self::parse_peer_key_package_events(candidates, Some(CIPHERSUITE_CLASSICAL_0X0001))?;
        Ok((CIPHERSUITE_CLASSICAL_0X0001, classical_kps))
    }

    // -----------------------------------------------------------------------
    // Outbound Welcome conversion (PQ kind 442 pre-wrapped vs classical 444)
    // -----------------------------------------------------------------------

    fn convert_outbound_welcomes(
        &self,
        welcomes: Vec<OutboundWelcome>,
        now_secs: u64,
    ) -> Result<Vec<MarmotOutboundWelcome>, String> {
        let mut out = Vec::with_capacity(welcomes.len());
        let clock: Arc<dyn WallClock> = Arc::new(FixedOrSystemWallClock {
            pinned_secs: Some(now_secs),
        });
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
                let (transport_msg, _) =
                    futures::executor::block_on(sealer.seal_welcome_for_pow(&welcome, 0))
                        .map_err(|e| format!("failed sealing PQ kind-442 Welcome: {e}"))?;
                let gift_wrap_event = transport_message_to_nostr_event(&transport_msg)?;
                out.push(MarmotOutboundWelcome::PreWrapped {
                    recipient_pubkey_hex,
                    gift_wrap_event,
                    local_id_hex,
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
        Ok(out)
    }

    fn build_classical_welcome_rumor(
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

    // -----------------------------------------------------------------------
    // Group summary, pending welcomes, diagnostics, and effect draining
    // -----------------------------------------------------------------------

    fn nostr_group_id_for_group(&self, gid: &GroupId) -> (String, Vec<String>) {
        let current_from_component = self
            .engine()
            .ok()
            .and_then(|e| e.app_component(gid, NOSTR_ROUTING_COMPONENT_ID).ok().flatten())
            .and_then(|bytes| decode_nostr_routing_v1(&bytes).ok())
            .map(|routing| hex::encode(routing.nostr_group_id));

        let mut routes: Vec<(u64, String)> = self
            .storage
            .list_transport_group_routes()
            .unwrap_or_default()
            .into_iter()
            .filter(|r| &r.group_id == gid)
            .map(|r| (r.source_epoch.0, hex::encode(r.transport_group_id)))
            .collect();
        routes.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

        let current = current_from_component
            .or_else(|| routes.first().map(|(_, h)| h.clone()))
            .unwrap_or_else(|| hex::encode(gid.as_slice()));

        let mut past = Vec::new();
        for (_, h) in routes {
            if h != current && !past.contains(&h) {
                past.push(h);
            }
        }
        (current, past)
    }

    pub fn group_summary(&self, mls_group_id_hex: &str) -> Result<MarmotGroupSummary, String> {
        let gid = parse_group_id(mls_group_id_hex)?;
        self.extract_group_summary(&gid)
    }

    fn extract_group_summary(&self, gid: &GroupId) -> Result<MarmotGroupSummary, String> {
        let group = self
            .storage
            .get_group(gid)
            .map_err(|e| format!("unknown Marmot group: {e}"))?;
        let engine = self.engine()?;

        let mls_group_id_hex = hex::encode(gid.as_slice());
        let (nostr_group_id_hex, past_nostr_group_ids) = self.nostr_group_id_for_group(gid);

        let is_disbanded = group.disbanded.is_some();
        let lifecycle = if is_disbanded {
            GroupLifecycle::Disbanded
        } else {
            GroupLifecycle::Active
        };

        // Read app components in one batched call when the group is live.
        let component_ids = [
            NOSTR_ROUTING_COMPONENT_ID,
            GROUP_ADMIN_POLICY_COMPONENT_ID,
            GROUP_MESSAGE_RETENTION_COMPONENT_ID,
            GROUP_AVATAR_URL_COMPONENT_ID,
            GROUP_BLOSSOM_IMAGE_COMPONENT_ID,
            GROUP_ENCRYPTED_MEDIA_V2_COMPONENT_ID,
        ];
        let components = if !is_disbanded && !group.removed && !group.unrecoverable {
            engine
                .app_components(gid, &component_ids)
                .unwrap_or_else(|_| vec![None; component_ids.len()])
        } else {
            vec![None; component_ids.len()]
        };

        let routing = components[0]
            .as_deref()
            .and_then(|b| decode_nostr_routing_v1(b).ok());
        let relays = routing
            .as_ref()
            .map(|r| r.relays.clone())
            .unwrap_or_default();

        let admin_pubkeys = components[1]
            .as_deref()
            .and_then(|b| decode_admin_policy(b).ok())
            .map(|admins| admins.into_iter().map(hex::encode).collect::<Vec<_>>())
            .unwrap_or_default();

        let retention_secs = components[2]
            .as_deref()
            .and_then(|b| <[u8; 8]>::try_from(b).ok())
            .map(u64::from_be_bytes)
            .unwrap_or(0);

        let avatar_v1 = components[3]
            .as_deref()
            .and_then(|b| decode_group_avatar_url_v1(b).ok());
        let avatar_url = avatar_v1
            .as_ref()
            .filter(|a| !a.url.is_empty())
            .map(|a| a.url.clone());
        let avatar_dim = avatar_v1
            .as_ref()
            .filter(|a| !a.dim.is_empty())
            .and_then(|a| String::from_utf8(a.dim.clone()).ok());
        let avatar_thumbhash = avatar_v1
            .as_ref()
            .filter(|a| !a.thumbhash.is_empty())
            .map(|a| BASE64_STANDARD.encode(&a.thumbhash));

        let blossom_img = components[4]
            .as_deref()
            .and_then(|b| decode_group_blossom_image_v1(b).ok());
        let encrypted_avatar_hash_hex = blossom_img
            .as_ref()
            .map(|img| hex::encode(&img.image_hash));
        let encrypted_avatar_media_type = blossom_img.as_ref().map(|img| img.media_type.clone());
        let encrypted_avatar_key_hex = blossom_img.as_ref().map(|img| hex::encode(&img.image_key));
        let encrypted_avatar_nonce_hex = blossom_img
            .as_ref()
            .map(|img| hex::encode(&img.image_nonce));

        let media_v2 = components[5]
            .as_deref()
            .and_then(|b| decode_encrypted_media_policy_v2(b).ok());
        let encrypted_media_v2 = media_v2.is_some()
            || group
                .required_capabilities
                .app_components
                .contains(GROUP_ENCRYPTED_MEDIA_V2_COMPONENT_ID);
        let blossom_endpoints: Vec<String> = media_v2
            .map(|m| {
                m.default_blob_endpoints
                    .into_iter()
                    .map(|ep| ep.base_url)
                    .collect()
            })
            .unwrap_or_default();

        let ciphersuite = engine
            .group_ciphersuite(gid)
            .map(u16::from)
            .unwrap_or(CIPHERSUITE_CLASSICAL_0X0001);
        let is_post_quantum = is_post_quantum_ciphersuite_id(ciphersuite);

        let is_device_group = group
            .required_capabilities
            .app_components
            .contains(DEVICE_ROSTER_COMPONENT_ID);
        let can_disband = !is_disbanded
            && !group.removed
            && !is_device_group
            && admin_pubkeys
                .iter()
                .any(|a| a.eq_ignore_ascii_case(&self.pubkey_hex));

        let can_reinit_to_pq = !is_disbanded
            && !is_post_quantum
            && !group.removed
            && !is_device_group
            && Ciphersuite::try_from(CIPHERSUITE_PQ_0X0020)
                .ok()
                .is_some_and(|pq_cs| engine.reinit_readiness(gid, pq_cs).is_ok());

        let reinit_successor_group_id_hex = engine
            .reinit_tombstone(gid)
            .ok()
            .flatten()
            .map(|t| hex::encode(t.new_group_id.as_slice()));

        let has_pending_commit = matches!(
            engine.epoch_state(gid),
            Some(EpochState::PendingPublish(_))
        );

        let mut member_counts: BTreeMap<String, u32> = BTreeMap::new();
        let live_members = engine
            .members(gid)
            .unwrap_or_else(|_| group.members.clone());
        for m in &live_members {
            let pk = hex::encode(m.id.as_slice());
            *member_counts.entry(pk).or_insert(0) += 1;
        }
        let members: Vec<String> = member_counts.keys().cloned().collect();
        let member_device_counts: Vec<(String, u32)> = member_counts.into_iter().collect();

        Ok(MarmotGroupSummary {
            mls_group_id_hex,
            nostr_group_id_hex,
            past_nostr_group_ids,
            name: group.name,
            description: group.description,
            admin_pubkeys,
            relays,
            epoch: group.epoch.0,
            members,
            lifecycle,
            encrypted_media_v2,
            ciphersuite,
            is_post_quantum,
            retention_secs,
            avatar_url,
            avatar_dim,
            avatar_thumbhash,
            encrypted_avatar_hash_hex,
            encrypted_avatar_media_type,
            encrypted_avatar_key_hex,
            encrypted_avatar_nonce_hex,
            blossom_endpoints,
            can_disband,
            can_reinit_to_pq,
            is_device_group,
            is_removed: group.removed,
            is_unrecoverable: group.unrecoverable,
            pending_confirmation: false,
            quarantined_reason: None,
            has_pending_commit,
            reinit_successor_group_id_hex,
            member_device_counts,
        })
    }

    pub fn list_groups(&self) -> Vec<MarmotGroupSummary> {
        let Ok(records) = self.storage.list_group_records() else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(records.len());
        for record in records {
            if let Ok(summary) = self.extract_group_summary(&record.id) {
                out.push(summary);
            }
        }
        out.sort_by(|a, b| a.mls_group_id_hex.cmp(&b.mls_group_id_hex));
        out
    }

    pub fn list_pending_welcomes(&self) -> Vec<MarmotPendingWelcomeInfo> {
        let mut out = Vec::new();
        for pw in self.pending_ratchet_tree_welcomes.values() {
            out.push(pw.info.clone());
        }
        if let Ok(stored) = self.storage.list_welcomes() {
            for pw in stored {
                let wid = hex::encode(pw.message_id.as_slice());
                if out.iter().any(|existing| existing.welcome_id_hex == wid) {
                    continue;
                }
                let (is_rejoin, welcomer_pubkey_hex) = match &pw.rejoin {
                    Some(r) => (true, Some(hex::encode(r.welcomer.as_slice()))),
                    None => (false, None),
                };
                let group_name = self
                    .storage
                    .get_group(&pw.group_id)
                    .map(|g| g.name)
                    .unwrap_or_else(|_| "Encrypted Group".to_string());
                let group_description = self
                    .storage
                    .get_group(&pw.group_id)
                    .map(|g| g.description)
                    .unwrap_or_default();
                out.push(MarmotPendingWelcomeInfo {
                    welcome_id_hex: wid,
                    mls_group_id_hex: hex::encode(pw.group_id.as_slice()),
                    group_name,
                    group_description,
                    welcomer_pubkey_hex,
                    relays: Vec::new(),
                    ciphersuite: CIPHERSUITE_CLASSICAL_0X0001,
                    is_post_quantum: false,
                    requires_ratchet_tree_fetch: false,
                    ratchet_tree_urls: Vec::new(),
                    ratchet_tree_sha256_hex: None,
                    ratchet_tree_size: None,
                    is_rejoin,
                    created_at: self.last_known_now_secs,
                });
            }
        }
        out
    }

    fn drain_effects(&mut self, now_secs: u64) -> Result<MarmotDrainedEffects, String> {
        let (events, auto_publishes_raw, auto_proposals_raw, pending_conv) = {
            let engine = self.engine_mut()?;
            (
                engine.drain_events(),
                engine.drain_auto_publish(),
                engine.drain_auto_proposals(),
                engine.drain_pending_convergence_groups(),
            )
        };

        let mut effects = MarmotDrainedEffects::default();

        for ev in events {
            match ev {
                GroupEvent::MessageReceived {
                    group_id,
                    message_id,
                    sender,
                    epoch,
                    payload,
                    retention,
                    authority,
                    encrypted_media_secret,
                    ..
                } => {
                    let sender_hex = hex::encode(sender.as_slice());
                    if let Ok(app_ev) = MarmotAppEvent::decode(&payload)
                        && app_ev.validate_sender(&sender_hex).is_ok()
                    {
                        let (nostr_group_id_hex, _) = self.nostr_group_id_for_group(&group_id);
                        let (retention_seconds, expires_at) = match retention {
                            Some(AppMessageRetentionDecision {
                                retention_seconds,
                                expires_at,
                            }) => (retention_seconds, expires_at),
                            None => (0, None),
                        };
                        effects.messages.push(DecryptedMarmotMessage {
                            event_id: app_ev.id,
                            outer_event_id: hex::encode(message_id.as_slice()),
                            mls_group_id_hex: hex::encode(group_id.as_slice()),
                            nostr_group_id_hex,
                            sender_pubkey_hex: sender_hex,
                            kind: app_ev.kind as u16,
                            tags: app_ev.tags,
                            content: app_ev.content,
                            created_at: app_ev.created_at,
                            epoch: epoch.0,
                            expires_at,
                            retention_seconds,
                            moderation_grant: authority.map(|a| a.moderation_grant),
                            invalidated: false,
                            origin_commit_id: None,
                            media_secret_hex: encrypted_media_secret
                                .map(|s| hex::encode(s.as_bytes())),
                        });
                    }
                }
                GroupEvent::GroupStateChanged {
                    group_id,
                    epoch,
                    actor,
                    change,
                    origin_commit_id,
                } => {
                    if let Ok(mat) =
                        group_system_event_material(&group_id, epoch.0, actor.as_ref(), &change)
                    {
                        let (nostr_group_id_hex, _) = self.nostr_group_id_for_group(&group_id);
                        effects.messages.push(DecryptedMarmotMessage {
                            event_id: mat.message_id_hex,
                            outer_event_id: origin_commit_id
                                .as_ref()
                                .map(|id| hex::encode(id.as_slice()))
                                .unwrap_or_default(),
                            mls_group_id_hex: mat.group_id_hex,
                            nostr_group_id_hex,
                            sender_pubkey_hex: mat.sender,
                            kind: KIND_INNER_SYSTEM,
                            tags: mat.tags,
                            content: mat.content,
                            created_at: now_secs,
                            epoch: epoch.0,
                            expires_at: None,
                            retention_seconds: 0,
                            moderation_grant: None,
                            invalidated: false,
                            origin_commit_id: origin_commit_id
                                .map(|id| hex::encode(id.as_slice())),
                            media_secret_hex: None,
                        });
                    }
                }
                GroupEvent::AppMessageInvalidated {
                    group_id,
                    message_id,
                    reason,
                    ..
                } => {
                    effects.app_invalidations.push(MarmotAppInvalidation {
                        mls_group_id_hex: hex::encode(group_id.as_slice()),
                        outer_event_id_hex: hex::encode(message_id.as_slice()),
                        reason: format!("{reason:?}"),
                    });
                }
                GroupEvent::GroupStateInvalidated {
                    group_id,
                    invalidated_commit_id,
                    ..
                } => {
                    effects.system_invalidations.push(MarmotSystemRowInvalidation {
                        mls_group_id_hex: hex::encode(group_id.as_slice()),
                        commit_id_hex: hex::encode(invalidated_commit_id.as_slice()),
                        restored: false,
                    });
                }
                GroupEvent::GroupStateRevalidated {
                    group_id,
                    revalidated_commit_id,
                    ..
                } => {
                    effects.system_invalidations.push(MarmotSystemRowInvalidation {
                        mls_group_id_hex: hex::encode(group_id.as_slice()),
                        commit_id_hex: hex::encode(revalidated_commit_id.as_slice()),
                        restored: true,
                    });
                }
                GroupEvent::GroupJoined { group_id, .. } => {
                    effects
                        .joined_group_ids
                        .push(hex::encode(group_id.as_slice()));
                }
                GroupEvent::LocalGroupCopyTerminated {
                    group_id,
                    voluntary,
                } => {
                    effects
                        .terminated_group_ids
                        .push((hex::encode(group_id.as_slice()), voluntary));
                }
                GroupEvent::LocalGroupCopyRestored { group_id } => {
                    effects
                        .restored_group_ids
                        .push(hex::encode(group_id.as_slice()));
                }
                _ => {}
            }
        }

        for ap in auto_publishes_raw {
            if let Ok(commit_event) = transport_message_to_nostr_event(&ap.msg) {
                let mls_group_id_hex = self
                    .engine()
                    .ok()
                    .and_then(|e| e.pending_group_id(ap.pending).ok())
                    .map(|gid| hex::encode(gid.as_slice()))
                    .unwrap_or_default();
                let group_relays = self
                    .group_summary(&mls_group_id_hex)
                    .map(|g| g.relays)
                    .unwrap_or_default();
                let welcomes = self
                    .convert_outbound_welcomes(ap.welcomes, now_secs)
                    .unwrap_or_default();
                effects.auto_publishes.push(MarmotAutoPublishItem {
                    mls_group_id_hex,
                    pending_ref: ap.pending.as_u64(),
                    commit_event,
                    group_relays,
                    welcomes,
                });
            }
        }

        for prop_msg in auto_proposals_raw {
            if let Ok(proposal_event) = transport_message_to_nostr_event(&prop_msg) {
                let h_tag = proposal_event.tags.iter().find_map(|t| {
                    let s = t.as_slice();
                    if s.first().map(String::as_str) == Some("h") {
                        s.get(1).cloned()
                    } else {
                        None
                    }
                });
                let matched_group = h_tag.and_then(|h| {
                    self.list_groups()
                        .into_iter()
                        .find(|g| g.nostr_group_id_hex == h || g.past_nostr_group_ids.contains(&h))
                });
                let (mls_group_id_hex, group_relays) = matched_group
                    .map(|g| (g.mls_group_id_hex, g.relays))
                    .unwrap_or_default();
                effects.auto_proposals.push(MarmotAutoProposalItem {
                    mls_group_id_hex,
                    proposal_event,
                    group_relays,
                });
            }
        }

        effects.pending_convergence_groups = pending_conv
            .into_iter()
            .map(|gid| hex::encode(gid.as_slice()))
            .collect();

        Ok(effects)
    }

    // -----------------------------------------------------------------------
    // Group lifecycle: create, invite, confirm, fail, leave, forget, metadata
    // -----------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub fn create_group(
        &mut self,
        name: String,
        description: String,
        relays: Vec<String>,
        extra_admins: Vec<String>,
        founding_member_kps: Vec<Event>,
        ciphersuite: Option<u16>,
        retention_secs: Option<u64>,
        blossom_endpoints: Vec<String>,
        now_secs: u64,
    ) -> Result<MarmotGroupMutationResult, String> {
        self.last_known_now_secs = now_secs;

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

        let (chosen_suite, members) =
            Self::choose_founding_ciphersuite(ciphersuite, &founding_member_kps)?;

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
        if !blossom_endpoints.is_empty() {
            let clean_blossom: Vec<String> = blossom_endpoints
                .into_iter()
                .map(|s| s.trim().trim_end_matches('/').to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if !clean_blossom.is_empty()
                && let Ok(policy) = EncryptedMediaPolicyV2::blossom_default(clean_blossom)
                && let Ok(encoded) = encode_encrypted_media_policy_v2(&policy)
            {
                optional_app_components.push(AppComponentData {
                    component_id: GROUP_ENCRYPTED_MEDIA_V2_COMPONENT_ID,
                    data: encoded,
                });
            }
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

        let (group_id, send_result) = {
            let engine = self.engine_mut()?;
            engine
                .create_group_with_options(req, options, None, None)
                .map_err(|e| format!("failed creating Marmot MLS group: {e}"))?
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

    pub fn stage_add_member(
        &mut self,
        mls_group_id_hex: &str,
        candidates: &[Event],
        initial_admins: &[String],
        now_secs: u64,
    ) -> Result<(AddMemberBundle, Vec<String>, Vec<StoragePartitionOp>, MarmotDrainedEffects), String>
    {
        self.last_known_now_secs = now_secs;
        let gid = parse_group_id(mls_group_id_hex)?;
        let group_cs = u16::from(
            self.engine()?
                .group_ciphersuite(&gid)
                .map_err(|e| format!("cannot read group ciphersuite: {e}"))?,
        );
        let group_relays = self
            .extract_group_summary(&gid)
            .map(|g| g.relays)
            .unwrap_or_default();
        let key_packages = Self::parse_peer_key_package_events(candidates, Some(group_cs))?;
        let invited_pubkey_hex = key_package_metadata(&key_packages[0])
            .map(|m| m.credential_identity_hex)
            .unwrap_or_default();

        let mut admin_ids = Vec::new();
        for pk in initial_admins {
            admin_ids.push(parse_member_id(pk)?);
        }

        let send_res = {
            let engine = self.engine_mut()?;
            engine
                .send(SendIntent::Invite {
                    group_id: gid.clone(),
                    key_packages,
                    initial_admins: admin_ids,
                })
                .map_err(|e| format!("failed staging member invite: {e}"))?
        };

        let (commit_event_445, welcomes, pending) = match send_res {
            SendResult::GroupEvolution {
                msg,
                welcomes,
                pending,
            } => (
                transport_message_to_nostr_event(&msg)?,
                self.convert_outbound_welcomes(welcomes, now_secs)?,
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

        let new_epoch = self
            .engine()?
            .epoch(&gid)
            .map(|e| e.0)
            .unwrap_or_default();
        let effects = self.drain_effects(now_secs)?;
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
        };
        Ok((bundle, group_relays, partition_ops, effects))
    }

    pub fn confirm_published(
        &mut self,
        mls_group_id_hex: &str,
        pending_ref: u64,
    ) -> Result<MarmotGroupMutationResult, String> {
        let gid = parse_group_id(mls_group_id_hex)?;
        self.engine_mut()?
            .confirm_published(PendingStateRef::new(pending_ref))
            .map_err(|e| format!("confirm_published failed: {e}"))?;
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
            welcomes: Vec::new(),
            partition_ops,
            effects,
        })
    }

    pub fn publish_failed(
        &mut self,
        _mls_group_id_hex: &str,
        pending_ref: u64,
    ) -> Result<MarmotMutationResult, String> {
        self.engine_mut()?
            .publish_failed(PendingStateRef::new(pending_ref))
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
                .map_err(|e| format!("failed encrypting Marmot application message: {e}"))?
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
                let media_secret_hex = self
                    .engine()
                    .ok()
                    .and_then(|e| e.group_context(&gid).ok())
                    .and_then(|ctx| {
                        ctx.exporter_secret(
                            cgka_traits::app_components::GROUP_ENCRYPTED_MEDIA_EXPORTER_CACHE_KEY,
                            32,
                        )
                    })
                    .map(|s| hex::encode(s.as_slice()));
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
                (None, None, Some(hex::encode(intent_id.as_slice())))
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
        let mut seen_epochs: BTreeSet<u64> = BTreeSet::new();

        if let Ok(ctx) = engine.group_context(&gid)
            && let Some(secret) = ctx.exporter_secret(
                cgka_traits::app_components::GROUP_ENCRYPTED_MEDIA_EXPORTER_CACHE_KEY,
                32,
            )
        {
            let ep = ctx.epoch().0;
            seen_epochs.insert(ep);
            out.push((ep, hex::encode(secret.as_slice())));
        }

        // Also query retained past-epoch anchor secrets for older attachments.
        if let Ok(snapshots) = self.storage.list_group_snapshots(&gid) {
            let mut past_epochs = Vec::new();
            for name in snapshots {
                if let Some(ep) = parse_epoch_from_snapshot_name(&name)
                    && seen_epochs.insert(ep)
                {
                    past_epochs.push(ep);
                }
            }
            past_epochs.sort_by(|a, b| b.cmp(a));
            for ep in past_epochs {
                if let Ok(Some(secret)) =
                    engine.retained_encrypted_media_exporter_secret(&gid, EpochId(ep))
                {
                    out.push((ep, hex::encode(secret.as_slice())));
                }
            }
        }

        Ok(out)
    }

    // -----------------------------------------------------------------------
    // Commits: SelfUpdate, RemoveMember, UpdateGroupMetadata, Leave, Upgrade
    // -----------------------------------------------------------------------

    fn send_result_to_staged_commit(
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
            SendResult::NoChange { .. }
            | SendResult::DisbandRequested { .. }
            | SendResult::LeaveRequested { .. } => (None, None, None, true, Vec::new()),
            other => {
                return Err(format!("unexpected SendResult for commit intent: {other:?}"));
            }
        };

        let effects = self.drain_effects(now_secs)?;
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

    pub fn stage_self_update(
        &mut self,
        mls_group_id_hex: &str,
        now_secs: u64,
    ) -> Result<MarmotStagedCommitResult, String> {
        self.last_known_now_secs = now_secs;
        let gid = parse_group_id(mls_group_id_hex)?;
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
        self.last_known_now_secs = now_secs;
        let gid = parse_group_id(mls_group_id_hex)?;

        if disband {
            let send_res = self
                .engine_mut()?
                .send(SendIntent::Disband {
                    group_id: gid.clone(),
                })
                .map_err(|e| format!("Disband failed: {e}"))?;
            // Immediately trigger convergence check so MDK emits the terminal Disband commit
            // in `auto_publishes` when the group is already settled.
            let _ = self.engine_mut()?.advance_convergence(&gid);
            return self.send_result_to_staged_commit(&gid, send_res, now_secs);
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
                .and_then(|b| decode_nostr_routing_v1(&b).ok());
            let nostr_group_id = current_routing.map(|r| r.nostr_group_id).unwrap_or_else(|| {
                let mut id = [0u8; 32];
                let _ = getrandom::getrandom(&mut id);
                id
            });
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
                    let dim_bytes = avatar_dim
                        .map(|s| s.into_bytes())
                        .unwrap_or_default();
                    let thumb_bytes = avatar_thumbhash
                        .and_then(|b64| BASE64_STANDARD.decode(b64.as_bytes()).ok())
                        .unwrap_or_default();
                    let encoded = encode_group_avatar_url_v1(&GroupAvatarUrlV1 {
                        url: url.trim().to_string(),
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
                    component_updates.push(AppComponentData {
                        component_id: GROUP_BLOSSOM_IMAGE_COMPONENT_ID,
                        data: Vec::new(),
                    });
                }
            }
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
        let _ = self.engine_mut()?.advance_convergence(&gid);
        self.send_result_to_staged_commit(&gid, send_res, now_secs)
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

    pub fn mark_welcome_handled(
        &mut self,
        welcome_id_hex: &str,
    ) -> Result<MarmotMutationResult, String> {
        let normalized = welcome_id_hex.trim().to_ascii_lowercase();
        self.pending_ratchet_tree_welcomes.remove(&normalized);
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
        let clock: Arc<dyn WallClock> = Arc::new(FixedOrSystemWallClock {
            pinned_secs: Some(now_secs),
        });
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
                    let inspection = self
                        .engine()?
                        .inspect_welcome_for_ratchet_tree_fetch(&transport_msg, &peeled)
                        .map_err(|e| format!("inspect_welcome_for_ratchet_tree_fetch failed: {e}"))?;
                    match inspection {
                        RatchetTreeFetchInspection::Ready {
                            group_id,
                            tree_key,
                            unverified_group_name,
                            unverified_group_description,
                            ..
                        } => {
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
                                relays: Vec::new(),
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
                                is_rejoin: false,
                                created_at: now_secs,
                            };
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
                            return Ok(MarmotInboxIngestResult {
                                outcome: "needs_ratchet_tree_fetch".to_string(),
                                welcome: Some(info),
                                auto_joined_group: None,
                                groups: None,
                                pending_welcomes: self.list_pending_welcomes(),
                                partition_ops: Vec::new(),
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
                            return Err(format!("Welcome rejected before ratchet-tree fetch: {err}"));
                        }
                    }
                }

                // Inline ratchet tree: let MDK ingest & join (or park rejoin for confirmation).
                let ingest_outcome = self
                    .engine_mut()?
                    .ingest_unsealed(transport_msg, Ok(*peeled))
                    .map_err(|e| format!("MDK Welcome ingest failed: {e}"))?;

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

    pub fn accept_pending_welcome(
        &mut self,
        welcome_id_hex: &str,
        ratchet_tree_blob_b64: Option<String>,
    ) -> Result<MarmotGroupMutationResult, String> {
        let normalized = welcome_id_hex.trim().to_ascii_lowercase();

        // Case 1: External ratchet-tree Welcome staged in memory awaiting fetched blob.
        if let Some(pending) = self.pending_ratchet_tree_welcomes.remove(&normalized) {
            let blob_b64 = ratchet_tree_blob_b64.ok_or_else(|| {
                "ratchet_tree_blob_b64 is required for external ratchet-tree Welcome".to_string()
            })?;
            let blob_bytes = BASE64_STANDARD
                .decode(blob_b64.as_bytes())
                .map_err(|e| format!("invalid ratchet_tree_blob_b64: {e}"))?;
            let tree_tls = decrypt_and_verify_ratchet_tree_blob(
                &blob_bytes,
                &pending.reference,
                &pending.tree_key,
            )
            .map_err(|e| format!("ratchet-tree blob verification failed: {e}"))?;

            let gid = self
                .engine_mut()?
                .join_welcome_with_ratchet_tree(pending.msg, pending.peeled, Some(&tree_tls))
                .map_err(|e| format!("join_welcome_with_ratchet_tree failed: {e}"))?;
            let _ = self.storage.mark_welcome_handled(normalized);
            let effects = self.drain_effects(self.last_known_now_secs)?;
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
        let msg = self
            .engine()?
            .stored_welcome(&wid, &rejoin.local_state_token)
            .map_err(|e| format!("stored_welcome failed: {e}"))?;
        let _ = self.storage.mark_welcome_handled(normalized);
        let summary = self.extract_group_summary(&stored.group_id)?;
        let effects = self.drain_effects(self.last_known_now_secs)?;
        let groups = self.list_groups();
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
        let _ = msg;
        Ok(MarmotGroupMutationResult {
            summary,
            identity_pubkey_hex: self.pubkey_hex.clone(),
            groups,
            welcomes: Vec::new(),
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
            Ok(IngestOutcome::Ignored { .. })
            | Ok(IngestOutcome::Stale { .. })
            | Ok(IngestOutcome::LocalState { .. })
            | Ok(IngestOutcome::Rejected { .. })
            | Ok(IngestOutcome::ResourceRefused { .. })
            | Ok(IngestOutcome::InboxSealed)
            | Ok(IngestOutcome::GroupRecovery { .. }) => (Ok(MarmotProcessedEvent::Ignored), false),
            Err(err) => (Err(format!("MDK ingest error: {err}")), false),
        };

        // Always arm a convergence timer if MDK has a pending cutoff delay on this group.
        if let Some(gid) = matched_group_before.as_ref()
            && self
                .engine_mut()
                .ok()
                .and_then(|e| e.prepare_convergence_cutoff_delay_ms(gid).ok().flatten())
                .is_some()
        {
            let gid_hex = hex::encode(gid.as_slice());
            if !effects.pending_convergence_groups.contains(&gid_hex) {
                effects.pending_convergence_groups.push(gid_hex);
            }
        }

        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;

        let groups = if groups_changed
            || !effects.joined_group_ids.is_empty()
            || !effects.terminated_group_ids.is_empty()
            || !effects.restored_group_ids.is_empty()
            || !effects.system_invalidations.is_empty()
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

        for gid in target_gids {
            let results = match self.engine_mut()?.advance_convergence(&gid) {
                Ok(r) => r,
                Err(_) => continue,
            };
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
                            let local_msg = DecryptedMarmotMessage {
                                event_id: app_event_id,
                                outer_event_id: outer_event.id.to_hex(),
                                mls_group_id_hex: gid_hex.clone(),
                                nostr_group_id_hex: nostr_group_id_hex.clone(),
                                sender_pubkey_hex: self.pubkey_hex.clone(),
                                kind: 9,
                                tags: Vec::new(),
                                content: String::new(),
                                created_at: outer_event.created_at.as_secs(),
                                epoch: source_epoch.0,
                                expires_at: retention.expires_at,
                                retention_seconds: retention.retention_seconds,
                                moderation_grant: authority.map(|a| a.moderation_grant),
                                invalidated: false,
                                origin_commit_id: None,
                                media_secret_hex: None,
                            };
                            releases.push(MarmotConvergenceRelease::ApplicationMessage {
                                outer_event,
                                local_msg: Box::new(local_msg),
                                group_relays: group_relays.clone(),
                                queued_intent_id_hex: None,
                            });
                        }
                    }
                    SendResult::Proposal { msg } => {
                        if let Ok(proposal_event) = transport_message_to_nostr_event(&msg) {
                            releases.push(MarmotConvergenceRelease::Proposal {
                                proposal_event,
                                group_relays: group_relays.clone(),
                                queued_intent_id_hex: None,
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

        let effects = self.drain_effects(self.last_known_now_secs)?;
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
    // 0x8002 Encrypted Group Avatars (marmot-group-image-v1)
    // -----------------------------------------------------------------------

    pub fn prepare_group_avatar(
        plaintext_b64: &str,
        media_type: &str,
    ) -> Result<MarmotPreparedGroupAvatar, String> {
        let plaintext = BASE64_STANDARD
            .decode(plaintext_b64.as_bytes())
            .map_err(|e| format!("invalid avatar base64: {e}"))?;
        if plaintext.is_empty() || plaintext.len() > MAX_GROUP_IMAGE_BYTES {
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
        Ok((BASE64_STANDARD.encode(&plaintext), canonical))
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
        let send_res = self
            .engine_mut()?
            .upgrade_group_capabilities(&gid)
            .map_err(|e| format!("upgrade_group_capabilities failed: {e}"))?;
        self.send_result_to_staged_commit(&gid, send_res, self.last_known_now_secs)
    }

    // -----------------------------------------------------------------------
    // Device pairing (`marmot-pairing` SAS verification)
    // -----------------------------------------------------------------------

    fn sas_to_dtos(code: &marmot_pairing::SasCode) -> Vec<MarmotSasEmoji> {
        code.emoji()
            .iter()
            .map(|e| MarmotSasEmoji {
                symbol: e.emoji.to_string(),
                description: e.description.to_string(),
            })
            .collect()
    }

    pub fn pairing_start_new_device(
        &mut self,
        kp_event_id_hex: &str,
        kp_ref_hex: &str,
        now_secs: u64,
    ) -> Result<PairingStepOutcome, String> {
        self.last_known_now_secs = now_secs;
        let account = AccountKey::new(self.pubkey.to_bytes());
        let event_id = KeyPackageEventId::new(parse_hex_32("kp_event_id_hex", kp_event_id_hex)?);
        let kp_ref_bytes = hex::decode(kp_ref_hex.trim())
            .map_err(|e| format!("invalid kp_ref_hex: {e}"))?;
        let kp_ref = KeyPackageRef::new(kp_ref_bytes)
            .ok_or_else(|| "invalid KeyPackageRef length".to_string())?;

        let (pairing, req) = NewDevicePairing::start(account, event_id, kp_ref, now_secs);
        let session_id_hex = hex::encode(pairing.session_id().as_bytes());
        let msg = PairingMessage::Request(req);
        let kind = msg.kind();
        let content = msg.to_content();
        self.pairing_new = Some(pairing);

        let status = MarmotPairingStatus {
            session_id_hex,
            role: "new_device".to_string(),
            phase: "awaiting_answer".to_string(),
            sas_emojis: Vec::new(),
            peer_key_package_event_id_hex: None,
            peer_key_package_ref_hex: None,
            peer_slot_hex: None,
            device_group_id_hex: None,
        };
        Ok((Some(status), Some(kind), Some(content)))
    }

    pub fn pairing_handle_message(
        &mut self,
        kind: u16,
        content: &str,
        created_at: u64,
        now_secs: u64,
    ) -> Result<PairingStepOutcome, String> {
        self.last_known_now_secs = now_secs;
        let msg = PairingMessage::from_content(kind, content)
            .map_err(|e| format!("invalid pairing message: {e}"))?;

        if let Some(new_dev) = self.pairing_new.as_mut() {
            let ev = new_dev.receive(&msg, now_secs);
            let session_id_hex = hex::encode(new_dev.session_id().as_bytes());
            let sas_emojis = new_dev
                .code(now_secs)
                .map(Self::sas_to_dtos)
                .unwrap_or_default();
            let peer_slot_hex = new_dev
                .existing_device_slot()
                .map(|s| hex::encode(s.as_bytes()));
            let device_group_id_hex = new_dev
                .linked()
                .map(|l| hex::encode(l.device_group_id.as_slice()));

            let (phase, outbound) = match ev {
                NewDeviceEvent::Reveal(reveal) => {
                    ("comparing".to_string(), Some(PairingMessage::Reveal(reveal)))
                }
                NewDeviceEvent::PeerConfirmed => ("peer_confirmed".to_string(), None),
                NewDeviceEvent::Linked { confirm, .. } => {
                    ("linked".to_string(), Some(PairingMessage::Confirm(confirm)))
                }
                NewDeviceEvent::Ended { cancel, .. } => (
                    "ended".to_string(),
                    cancel.map(PairingMessage::Cancel),
                ),
                NewDeviceEvent::Ignored(_) => ("ignored".to_string(), None),
            };
            let (out_kind, out_content) = match outbound {
                Some(m) => (Some(m.kind()), Some(m.to_content())),
                None => (None, None),
            };
            return Ok((
                Some(MarmotPairingStatus {
                    session_id_hex,
                    role: "new_device".to_string(),
                    phase,
                    sas_emojis,
                    peer_key_package_event_id_hex: None,
                    peer_key_package_ref_hex: None,
                    peer_slot_hex,
                    device_group_id_hex,
                }),
                out_kind,
                out_content,
            ));
        }

        let account = AccountKey::new(self.pubkey.to_bytes());
        let own_slot = SlotId::new(self.primary_kp_slot);
        let existing = self
            .pairing_existing
            .get_or_insert_with(|| ExistingDevicePairing::new(account, own_slot));
        let ev = existing.receive(&msg, created_at, now_secs);

        match ev {
            ExistingDeviceEvent::Requested { session_id, .. } => {
                self.active_existing_session_id = Some(session_id);
                let live = existing
                    .live_requests(now_secs)
                    .into_iter()
                    .find(|r| r.session_id == session_id);
                let status = MarmotPairingStatus {
                    session_id_hex: hex::encode(session_id.as_bytes()),
                    role: "existing_device".to_string(),
                    phase: "requested".to_string(),
                    sas_emojis: Vec::new(),
                    peer_key_package_event_id_hex: live
                        .as_ref()
                        .map(|l| hex::encode(l.key_package_event_id.as_bytes())),
                    peer_key_package_ref_hex: live
                        .map(|l| hex::encode(l.key_package_ref.as_slice())),
                    peer_slot_hex: None,
                    device_group_id_hex: None,
                };
                Ok((Some(status), None, None))
            }
            ExistingDeviceEvent::CodeReady { session_id } => {
                self.active_existing_session_id = Some(session_id);
                let sas_emojis = existing
                    .code(&session_id, now_secs)
                    .map(Self::sas_to_dtos)
                    .unwrap_or_default();
                let status = MarmotPairingStatus {
                    session_id_hex: hex::encode(session_id.as_bytes()),
                    role: "existing_device".to_string(),
                    phase: "comparing".to_string(),
                    sas_emojis,
                    peer_key_package_event_id_hex: None,
                    peer_key_package_ref_hex: None,
                    peer_slot_hex: None,
                    device_group_id_hex: None,
                };
                Ok((Some(status), None, None))
            }
            ExistingDeviceEvent::Linked(link) => {
                let status = MarmotPairingStatus {
                    session_id_hex: hex::encode(link.session_id.as_bytes()),
                    role: "existing_device".to_string(),
                    phase: "linked".to_string(),
                    sas_emojis: Vec::new(),
                    peer_key_package_event_id_hex: Some(hex::encode(
                        link.key_package_event_id.as_bytes(),
                    )),
                    peer_key_package_ref_hex: Some(hex::encode(link.key_package_ref.as_slice())),
                    peer_slot_hex: Some(hex::encode(link.existing_device_slot.as_bytes())),
                    device_group_id_hex: Some(hex::encode(link.device_group_id.as_slice())),
                };
                Ok((Some(status), None, None))
            }
            ExistingDeviceEvent::Ended {
                session_id, cancel, ..
            } => {
                let (out_kind, out_content) = match cancel.map(PairingMessage::Cancel) {
                    Some(m) => (Some(m.kind()), Some(m.to_content())),
                    None => (None, None),
                };
                let status = MarmotPairingStatus {
                    session_id_hex: hex::encode(session_id.as_bytes()),
                    role: "existing_device".to_string(),
                    phase: "ended".to_string(),
                    sas_emojis: Vec::new(),
                    peer_key_package_event_id_hex: None,
                    peer_key_package_ref_hex: None,
                    peer_slot_hex: None,
                    device_group_id_hex: None,
                };
                Ok((Some(status), out_kind, out_content))
            }
            ExistingDeviceEvent::Ignored(_) => Ok((None, None, None)),
        }
    }

    pub fn pairing_answer_existing_device(
        &mut self,
        kp_event_id_hex: &str,
        kp_ref_hex: &str,
        now_secs: u64,
    ) -> Result<PairingStepOutcome, String> {
        self.last_known_now_secs = now_secs;
        let session_id = self
            .active_existing_session_id
            .ok_or_else(|| "no active pairing request to answer".to_string())?;
        let event_id = KeyPackageEventId::new(parse_hex_32("kp_event_id_hex", kp_event_id_hex)?);
        let kp_ref_bytes = hex::decode(kp_ref_hex.trim())
            .map_err(|e| format!("invalid kp_ref_hex: {e}"))?;
        let kp_ref = KeyPackageRef::new(kp_ref_bytes)
            .ok_or_else(|| "invalid KeyPackageRef length".to_string())?;
        let existing = self
            .pairing_existing
            .as_mut()
            .ok_or_else(|| "existing-device pairing state missing".to_string())?;
        let published = PublishedKeyPackage {
            event_id,
            key_package_ref: kp_ref,
        };
        let answer = existing
            .answer(&session_id, &published, now_secs)
            .map_err(|e| format!("pairing answer failed: {e}"))?;
        let msg = PairingMessage::Answer(answer);
        Ok((
            Some(MarmotPairingStatus {
                session_id_hex: hex::encode(session_id.as_bytes()),
                role: "existing_device".to_string(),
                phase: "answered".to_string(),
                sas_emojis: Vec::new(),
                peer_key_package_event_id_hex: Some(kp_event_id_hex.to_ascii_lowercase()),
                peer_key_package_ref_hex: Some(kp_ref_hex.to_ascii_lowercase()),
                peer_slot_hex: None,
                device_group_id_hex: None,
            }),
            Some(msg.kind()),
            Some(msg.to_content()),
        ))
    }

    pub fn pairing_confirm_sas(
        &mut self,
        device_group_id_hex: Option<&str>,
        now_secs: u64,
    ) -> Result<PairingStepOutcome, String> {
        self.last_known_now_secs = now_secs;
        if let Some(new_dev) = self.pairing_new.as_mut() {
            let res = new_dev
                .confirm_match(now_secs)
                .map_err(|e| format!("pairing confirm_match failed: {e}"))?;
            let session_id_hex = hex::encode(new_dev.session_id().as_bytes());
            match res {
                NewDeviceConfirmation::Waiting => {
                    return Ok((
                        Some(MarmotPairingStatus {
                            session_id_hex,
                            role: "new_device".to_string(),
                            phase: "waiting_for_peer_confirm".to_string(),
                            sas_emojis: Vec::new(),
                            peer_key_package_event_id_hex: None,
                            peer_key_package_ref_hex: None,
                            peer_slot_hex: new_dev
                                .existing_device_slot()
                                .map(|s| hex::encode(s.as_bytes())),
                            device_group_id_hex: None,
                        }),
                        None,
                        None,
                    ));
                }
                NewDeviceConfirmation::Linked { confirm, link } => {
                    let msg = PairingMessage::Confirm(confirm);
                    return Ok((
                        Some(MarmotPairingStatus {
                            session_id_hex,
                            role: "new_device".to_string(),
                            phase: "linked".to_string(),
                            sas_emojis: Vec::new(),
                            peer_key_package_event_id_hex: None,
                            peer_key_package_ref_hex: None,
                            peer_slot_hex: Some(hex::encode(link.existing_device_slot.as_bytes())),
                            device_group_id_hex: Some(hex::encode(link.device_group_id.as_slice())),
                        }),
                        Some(msg.kind()),
                        Some(msg.to_content()),
                    ));
                }
            }
        }

        let session_id = self
            .active_existing_session_id
            .ok_or_else(|| "no active pairing session to confirm".to_string())?;
        let gid = match device_group_id_hex {
            Some(h) if !h.trim().is_empty() => parse_group_id(h)?,
            _ => {
                let mut random_gid = [0u8; 32];
                getrandom::getrandom(&mut random_gid)
                    .map_err(|e| format!("entropy error creating device group id: {e}"))?;
                GroupId::new(random_gid.to_vec())
            }
        };
        let own_sig_bytes = self.engine()?.own_signature_key();
        let sig_key = SignatureKey::new(own_sig_bytes)
            .ok_or_else(|| "own MLS signature key length invalid".to_string())?;
        let existing = self
            .pairing_existing
            .as_mut()
            .ok_or_else(|| "existing-device pairing state missing".to_string())?;
        let confirm = existing
            .confirm_link(&session_id, gid.clone(), sig_key, now_secs)
            .map_err(|e| format!("pairing confirm_link failed: {e}"))?;
        let msg = PairingMessage::Confirm(confirm);
        Ok((
            Some(MarmotPairingStatus {
                session_id_hex: hex::encode(session_id.as_bytes()),
                role: "existing_device".to_string(),
                phase: "awaiting_new_device_confirm".to_string(),
                sas_emojis: Vec::new(),
                peer_key_package_event_id_hex: None,
                peer_key_package_ref_hex: None,
                peer_slot_hex: None,
                device_group_id_hex: Some(hex::encode(gid.as_slice())),
            }),
            Some(msg.kind()),
            Some(msg.to_content()),
        ))
    }

    pub fn pairing_cancel(&mut self) -> Result<PairingStepOutcome, String> {
        if let Some(mut new_dev) = self.pairing_new.take() {
            let cancel = new_dev.cancel().map(PairingMessage::Cancel);
            let (k, c) = match cancel {
                Some(m) => (Some(m.kind()), Some(m.to_content())),
                None => (None, None),
            };
            return Ok((None, k, c));
        }
        if let Some(session_id) = self.active_existing_session_id.take()
            && let Some(existing) = self.pairing_existing.as_mut()
        {
            let cancel = existing.cancel(&session_id).map(PairingMessage::Cancel);
            let (k, c) = match cancel {
                Some(m) => (Some(m.kind()), Some(m.to_content())),
                None => (None, None),
            };
            return Ok((None, k, c));
        }
        Ok((None, None, None))
    }
}

fn parse_epoch_from_snapshot_name(name: &str) -> Option<u64> {
    // MDK anchor snapshot names carry `epoch_<N>` or trailing numeric segment.
    for part in name.split(['_', '-', ':', '/']).rev() {
        if let Ok(ep) = part.parse::<u64>() {
            return Some(ep);
        }
    }
    None
}
