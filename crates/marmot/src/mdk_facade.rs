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

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use cgka_engine::account_identity_proof::{
    AccountIdentityProofRequest, AccountIdentityProofSigner, AccountIdentityProofV3Request,
    AccountIdentityProofV3Signer, MlDsa44ProofKeyPair, validate_v3_proof_for_key,
};
use cgka_engine::engine::{Ciphersuite, Engine, EngineBuilder, OsEntropy, SystemWallClock};
use cgka_engine::feature_registry::FeatureRegistry;
use cgka_engine::group_lifecycle::PreparedFoundingCreate;
use cgka_engine::key_package::{durably_owned_key_packages_with_validity, key_package_metadata};
use cgka_engine::private_key_packages::{
    PrivateKeyPackageHandOff, PrivateKeyPackageRequest, SiblingWelcome, partition_hand_off_batches,
    validate_received_private_key_package_for_ciphersuite,
};
use cgka_engine::ratchet_tree_blob::{RatchetTreeBlobKey, decrypt_and_verify_ratchet_tree_blob};
use cgka_engine::{RatchetTreeFetchInspection, is_post_quantum_ciphersuite_id};
use cgka_traits::app_components::{
    ACCOUNT_DEVICES_COMPONENT_ID, ACCOUNT_IDENTITY_PROOF_COMPONENT_ID,
    ACCOUNT_IDENTITY_PROOF_V3_COMPONENT_ID, AccountEntryV1, AppComponentData,
    BLOSSOM_LOCATOR_KIND_V1, DEVICE_ROSTER_COMPONENT_ID, DeviceEntryV1, DeviceRosterOperationV1,
    DeviceRosterUpdateV1, DeviceRosterV1, DeviceSettingsV1, DeviceSlotId, DeviceStatusV1,
    DeviceTagClaim, EncryptedMediaPolicyV2, GROUP_ADMIN_POLICY_COMPONENT_ID,
    GROUP_AVATAR_URL_COMPONENT_ID, GROUP_BLOSSOM_IMAGE_COMPONENT_ID,
    GROUP_ENCRYPTED_MEDIA_V1_COMPONENT_ID, GROUP_ENCRYPTED_MEDIA_V2_COMPONENT_ID,
    GROUP_MESSAGE_RETENTION_COMPONENT_ID, GROUP_REINIT_COMPONENT_ID, GroupAvatarUrlV1,
    GroupBlossomImageV1, LEAF_INSTANCE_COMPONENT_ID, ML_DSA_44_PUBLIC_KEY_LEN,
    ML_DSA_44_SIGNATURE_LEN, NOSTR_ROUTING_COMPONENT_ID, NOSTR_WELCOME_WRAP_KEY_COMPONENT_ID,
    NostrRoutingV1, PRIVATE_USE_APP_COMPONENT_ID_START, canonicalize_marmot_media_type,
    decode_device_roster_v1, decode_encrypted_media_policy_v1, decode_encrypted_media_policy_v2,
    decode_group_avatar_url_v1,
    decode_group_blossom_image_v1, decode_nostr_routing_v1, decode_quic_varint,
    default_group_components, derive_suite_slot_hex, encode_device_roster_update_v1,
    encode_device_roster_v1, encode_encrypted_media_policy_v2, encode_group_avatar_url_v1,
    encode_group_blossom_image_v1, encode_nostr_routing_v1, encode_quic_varint,
    reject_unsafe_group_avatar_contact_url, valid_sibling_welcome_relays,
};
use cgka_traits::app_event::{
    AppMessageRetentionDecision, MarmotAppEvent, group_system_event_material,
};
use cgka_traits::capabilities::{Capability, CapabilityRequirement, Feature, RequirementLevel};
use cgka_traits::engine::{
    CgkaEngine, ChosenGroup, CreateGroupOptions, CreateGroupRequest, EpochPin, ForwardedInvitation,
    FoundingLink, GroupEvent, KeyPackage, OutboundWelcome, SealedWelcome, SendIntent, SendResult,
    SiblingKeyPackage,
};
use cgka_traits::engine_state::{EpochState, PendingStateRef};
use cgka_traits::error::EngineError;
use cgka_traits::group::ProtocolProfile;
use cgka_traits::ingest::{
    IngestOutcome, InputRejectionCategory, LocalIngestState, PeeledContent, PeeledMessage,
};
use cgka_traits::maintenance::{
    GroupMaintenanceState, KeyPackageLifecycleState, MaintenancePhase,
};
use cgka_traits::message::{MessageState, StoredMessagePayload};
use cgka_traits::peeler::{InboxSealer, WelcomeReceivePolicy};
use cgka_traits::ratchet_tree_reference::{
    OutboundRatchetTreeBlobState, OutboundRatchetTreeMode, RatchetTreeLocator, RatchetTreeReference,
};
use cgka_traits::storage::{
    AccountDeviceSignerBinding, AccountDeviceSignerStorage, DeviceGroupWelcomeExpectation,
    GroupStorage, MaintenanceStorage, MessageStorage, OutboundIntentStorage,
    RatchetTreeCustodyStorage, StorageError, StorageProvider, WelcomeStorage,
};
use cgka_traits::transport::{Timestamp as MdkTimestamp, TransportEnvelope, TransportMessage};
use cgka_traits::types::{EpochId, GroupId, MemberId, MessageId};
use cgka_traits::welcome::SiblingWelcomeJoin;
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
    KIND_PRIVATE_KP_HANDOFF, KIND_PRIVATE_KP_REQUEST, KIND_REINIT_KP_OFFER,
    KIND_REINIT_KP_REQUEST, KIND_SIBLING_WELCOME, KIND_WELCOME_RUMOR, LoadedMarmotPartitions,
    MarmotAppInvalidation, MarmotAutoProposalItem, MarmotAutoPublishItem,
    MarmotCondemnedRatchetTreeBlob, MarmotConvergenceRelease, MarmotConvergenceResult,
    MarmotDeviceLinkResult, MarmotDiagnosticsSnapshot, MarmotDrainedEffects,
    MarmotEncryptedAppResult, MarmotEpochPin, MarmotGroupAlert, MarmotGroupMutationResult,
    MarmotGroupSummary, MarmotInboxIngestResult, MarmotInitResult, MarmotInspectedPeerKpSummary,
    MarmotMaintenancePlan, MarmotMutationResult, MarmotOutboundWelcome,
    MarmotOutstandingSentWelcome, MarmotOwnedKeyPackageHealth, MarmotPairingStatus,
    MarmotPendingSiblingRatchetTreeJoin, MarmotPendingWelcomeInfo, MarmotPreparedGroupAvatar,
    MarmotPreparedRatchetTreeBlob, MarmotProcessEventOutcome, MarmotProcessedEvent,
    MarmotReinitPhase2Result, MarmotReinitReadiness, MarmotRejoinUnwrapped, MarmotSasEmoji,
    MarmotSiblingWelcomeCarrierRef, MarmotStagedCommitResult, MarmotSystemRowInvalidation,
    StagedKeyPackageData, StoragePartitionOp, validate_nostr_relay_url,
};
use openmls_basic_credential::SignatureKeyPair;
use openmls_traits::crypto::OpenMlsCrypto;
use sha2::{Digest, Sha256};
use transport_nostr_peeler::{
    AccountGiftWrap, MarmotNostrSigner, MarmotSignerError, NostrInboxSealer, NostrMlsPeeler,
    NostrTransportEvent, SignerFuture,
};
use zeroize::{Zeroizing, Zeroize};

use crate::mdk_storage::MarmotEngineStorage;
use crate::mdk_storage::partitions::{
    StoredPendingRatchetTreeWelcome, StoredSiblingKeyPackage, StoredStashedSiblingWelcome,
};

const OPERATED_CIPHERSUITE_IDS: [u16; 2] = [CIPHERSUITE_CLASSICAL_0X0001, CIPHERSUITE_PQ_0X0020];
const GROUP_IMAGE_VERSION: &str = "marmot-group-image-v1";
const MAX_GROUP_IMAGE_BYTES: usize = 10 * 1024 * 1024;
const ACCOUNT_IDENTITY_PROOF_V2_FEATURE: Feature = Feature("account-identity-proof-v2");
const ACCOUNT_IDENTITY_PROOF_V3_FEATURE: Feature = Feature("account-identity-proof-v3");
const KEY_PACKAGE_CLIENT_NAME: &str = "nostr.blue";
const DEVICE_LINK_WELCOME_WINDOW_SECS: u64 = 10 * 60;

pub type PairingStepOutcome = (
    Option<MarmotPairingStatus>,
    Option<u16>,
    Option<String>,
    Vec<StoragePartitionOp>,
);
type ParsedPeerKpCandidate = (KeyPackage, cgka_engine::KeyPackageMetadata, String, u64);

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
    // Defense-in-depth at the MDK ingest boundary: verify BIP-340 event ID and
    // signature before handing any event (including DB/RPC/JSON inputs) to
    // `NostrTransportEvent::to_transport_message`, which does not verify signatures.
    event
        .verify()
        .map_err(|e| format!("Nostr event signature/ID verification failed: {e}"))?;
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

fn extract_relays_from_rumor_json(rumor_json: &str) -> Vec<String> {
    let Ok(rumor) = UnsignedEvent::from_json(rumor_json) else {
        return Vec::new();
    };
    let mut relays = Vec::new();
    for tag in rumor.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(String::as_str) == Some("relays") {
            for url in slice.iter().skip(1) {
                let trimmed = url.trim();
                if validate_nostr_relay_url(trimmed).is_ok()
                    && !relays.iter().any(|existing: &String| existing == trimmed)
                {
                    relays.push(trimmed.to_string());
                }
            }
        }
    }
    relays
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
        RATCHET_TREE_REFERENCE_FEATURE,
        CapabilityRequirement {
            requires: RATCHET_TREE_REFERENCE_CAPABILITY,
            level: RequirementLevel::Optional,
            description: "external ratchet-tree reference receive support",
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
    // Only advertise components whose rules and runtime handlers this client
    // implements. Unimplemented optional components (such as 0x8006, QUIC,
    // PushV2) remain withheld.
    let mut ids: BTreeSet<u16> = default_group_components();
    for extra in [
        GROUP_BLOSSOM_IMAGE_COMPONENT_ID,
        NOSTR_ROUTING_COMPONENT_ID,
        GROUP_MESSAGE_RETENTION_COMPONENT_ID,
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
// Wall clock with atomic pin during one-time proof signing (avoids double build)
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct PinnableWallClock {
    /// `0` = live `SystemWallClock`; non-zero = pinned Unix seconds during proof signing.
    pinned_secs: Arc<AtomicU64>,
}

impl PinnableWallClock {
    fn live() -> Self {
        Self {
            pinned_secs: Arc::new(AtomicU64::new(0)),
        }
    }

    fn pinned(secs: u64) -> Self {
        Self {
            pinned_secs: Arc::new(AtomicU64::new(secs)),
        }
    }

    fn unpin(&self) {
        self.pinned_secs.store(0, Ordering::Release);
    }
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

impl WallClock for PinnableWallClock {
    fn now(&self) -> MdkTimestamp {
        let pinned = self.pinned_secs.load(Ordering::Acquire);
        if pinned != 0 {
            return MdkTimestamp(pinned);
        }
        SystemWallClock.now()
    }

    fn now_ms(&self) -> u64 {
        let pinned = self.pinned_secs.load(Ordering::Acquire);
        if pinned != 0 {
            return pinned.saturating_mul(1000);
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

#[derive(Clone)]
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
    prepared_founding_creates: HashMap<String, PreparedFoundingCreate<MarmotEngineStorage>>,
    staged_external_invite_welcomes: HashMap<u64, Vec<OutboundWelcome>>,
    commit_timestamps: HashMap<Vec<u8>, u64>,
    last_group_activity_secs: HashMap<Vec<u8>, u64>,
    pairing_new: Option<NewDevicePairing>,
    pairing_existing: Option<ExistingDevicePairing>,
    active_existing_session_id: Option<SessionId>,
    pending_pairing_device_group_id: Option<GroupId>,
    pairing_peer_ciphersuite: Option<Ciphersuite>,
    pairing_peer_slot: Option<(SessionId, String)>,
    in_flight_sibling_welcome_carriers: HashSet<Vec<u8>>,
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

    /// True when in-memory staged MLS operations (`PreparedFoundingCreate`,
    /// staged external-tree invite Welcomes, or any live group in
    /// `EpochState::PendingPublish`) cannot be safely discarded by a
    /// cross-tab partition reload.
    pub fn has_blocking_staged_state(&self) -> bool {
        if !self.prepared_founding_creates.is_empty()
            || !self.staged_external_invite_welcomes.is_empty()
        {
            return true;
        }
        if let Some(engine) = self.engine.as_ref()
            && let Ok(groups) = self.storage.list_groups()
        {
            for gid in groups {
                if matches!(
                    engine.epoch_state(&gid),
                    Some(EpochState::PendingPublish(_))
                ) {
                    return true;
                }
            }
        }
        false
    }

    /// Reload storage partitions written by another tab while preserving live
    /// in-memory pairing and auxiliary session state. Refuses destructive
    /// reload while staged MLS commits or external-tree operations are in
    /// flight, and leaves `self` untouched if reloading fails or lacks proofs.
    pub fn reload_partitions(
        &mut self,
        loaded: &LoadedMarmotPartitions,
        now_secs: u64,
    ) -> Result<MarmotInitResult, String> {
        if self.has_blocking_staged_state() {
            return Err(
                "Cannot reload Marmot partitions while a staged MLS commit or external-tree operation is in flight"
                    .to_string(),
            );
        }
        let (mut fresh, init_res) = Self::init(&self.pubkey_hex, loaded, now_secs)?;
        if self.engine.is_some() && !init_res.ready {
            return Err(
                "Reloaded Marmot partitions are missing account identity proofs; keeping live session"
                    .to_string(),
            );
        }
        fresh.pairing_new = self.pairing_new.take();
        fresh.pairing_existing = self.pairing_existing.take();
        fresh.active_existing_session_id = self.active_existing_session_id.take();
        fresh.pending_pairing_device_group_id = self.pending_pairing_device_group_id.take();
        fresh.pairing_peer_ciphersuite = self.pairing_peer_ciphersuite.take();
        fresh.pairing_peer_slot = self.pairing_peer_slot.take();
        fresh.in_flight_sibling_welcome_carriers =
            std::mem::take(&mut self.in_flight_sibling_welcome_carriers);
        for (wid, entry) in self.pending_ratchet_tree_welcomes.drain() {
            if !init_res
                .handled_welcome_ids
                .iter()
                .any(|h| h.eq_ignore_ascii_case(&wid))
            {
                fresh.pending_ratchet_tree_welcomes.entry(wid).or_insert(entry);
            }
        }
        for (cid, ts) in self.commit_timestamps.drain().take(4_096) {
            fresh.commit_timestamps.entry(cid).or_insert(ts);
        }
        for (gid, ts) in self.last_group_activity_secs.drain() {
            fresh
                .last_group_activity_secs
                .entry(gid)
                .and_modify(|cur| *cur = (*cur).max(ts))
                .or_insert(ts);
        }
        *self = fresh;
        Ok(init_res)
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
            prepared_founding_creates: HashMap::new(),
            staged_external_invite_welcomes: HashMap::new(),
            commit_timestamps: HashMap::new(),
            last_group_activity_secs: HashMap::new(),
            pairing_new: None,
            pairing_existing: None,
            active_existing_session_id: None,
            pending_pairing_device_group_id: None,
            pairing_peer_ciphersuite: None,
            pairing_peer_slot: None,
            in_flight_sibling_welcome_carriers: HashSet::new(),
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

        // Pin the clock atomically during build when verifying freshly signed
        // `kind 450` / `490` proofs, then unpin in place after `build()` so we
        // never pay for a redundant second `EngineBuilder::build()`.
        let pinnable_clock = PinnableWallClock::pinned(proof_created_at);
        let build_clock: Arc<dyn WallClock> = Arc::new(pinnable_clock.clone());
        let peeler_clock: Arc<dyn WallClock> = Arc::new(PinnableWallClock::live());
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
                pinnable_clock.unpin();
                // Ensure MDK `own_device_slot()` resolves our primary slot even
                // before the first relay publication finishes.
                if self
                    .storage
                    .key_package_lifecycle(CIPHERSUITE_CLASSICAL_0X0001)
                    .ok()
                    .flatten()
                    .is_none()
                {
                    let slot_state =
                        KeyPackageLifecycleState::slot_only(hex::encode(self.primary_kp_slot));
                    let _ = self
                        .storage
                        .put_key_package_lifecycle(CIPHERSUITE_CLASSICAL_0X0001, &slot_state);
                }
                let _ = engine.retire_non_current_key_packages();
                engine
                    .hydrate_all_stored_groups()
                    .map_err(|e| format!("failed to hydrate stored Marmot groups: {e}"))?;
                if let Ok(Some(trusted_dg)) = self.storage.trusted_device_group_id() {
                    let _ = engine.set_device_tag_group(Some(trusted_dg));
                }

                self.engine = Some(engine);
                let mut effects = self.drain_effects(self.last_known_now_secs)?;
                self.retry_stashed_sibling_welcomes(self.last_known_now_secs, &mut effects);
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
        // Primary classical slot (0x0001) first, then derived PQ slot (0x0020)
        // so publishers confirm primary slot availability before secondary slots.
        out.sort_by_key(|a| a.ciphersuite);
        out
    }

    pub fn list_owned_key_package_slots(&self) -> Vec<String> {
        let mut slots = Vec::new();
        for suite in OPERATED_CIPHERSUITE_IDS {
            let slot_id = if suite == CIPHERSUITE_CLASSICAL_0X0001 {
                hex::encode(self.primary_kp_slot)
            } else {
                derive_suite_slot_hex(&self.primary_kp_slot, suite)
            };
            if !slots.contains(&slot_id) {
                slots.push(slot_id);
            }
        }
        for kp in self.list_owned_key_packages(self.last_known_now_secs) {
            if !kp.slot_id.is_empty() && !slots.contains(&kp.slot_id) {
                slots.push(kp.slot_id);
            }
        }
        slots
    }

    /// Inspect durably owned KeyPackage validity + `MaintenanceStorage`
    /// `KeyPackageLifecycleState` so startup/post-Welcome can reuse/republish
    /// valid packages and rotate only when expired, missing, consumed, or withdrawn.
    pub fn check_own_key_package_health(&self, now_secs: u64) -> MarmotOwnedKeyPackageHealth {
        const REFRESH_LEAD_SECS: u64 = 7 * 24 * 60 * 60;
        let owned_validity =
            durably_owned_key_packages_with_validity(&self.storage, ProtocolProfile::Current).ok();
        let owned_packages = self.list_owned_key_packages(now_secs);
        let primary_kp_ref_hex = owned_packages
            .iter()
            .find(|kp| kp.ciphersuite == CIPHERSUITE_CLASSICAL_0X0001)
            .map(|kp| kp.kp_ref_hex.clone());
        let secondary_kp_ref_hex = owned_packages
            .iter()
            .find(|kp| kp.ciphersuite == CIPHERSUITE_PQ_0X0020)
            .map(|kp| kp.kp_ref_hex.clone());

        let mut soonest_expiry_secs = owned_validity
            .as_ref()
            .and_then(|v| v.changes_at.map(|ts| ts.0));
        let mut last_published_at: Option<u64> = None;
        let mut primary_published_event_id_hex: Option<String> = None;
        let mut needs_rotation =
            primary_kp_ref_hex.is_none() || secondary_kp_ref_hex.is_none();

        let check_now = now_secs.max(SystemWallClock.now().0);
        for suite in OPERATED_CIPHERSUITE_IDS {
            if let Ok(Some(lifecycle)) = self.storage.key_package_lifecycle(suite) {
                if suite == CIPHERSUITE_CLASSICAL_0X0001
                    && let Some(ref eid) = lifecycle.authored_event_id
                {
                    primary_published_event_id_hex = Some(hex::encode(eid.as_slice()));
                }
                if let Some(ts) = lifecycle.authored_event_created_at {
                    last_published_at =
                        Some(last_published_at.map_or(ts.0, |prev| prev.max(ts.0)));
                }
                if let Some(na) = lifecycle.current_not_after {
                    soonest_expiry_secs =
                        Some(soonest_expiry_secs.map_or(na.0, |prev| prev.min(na.0)));
                    if check_now.saturating_add(REFRESH_LEAD_SECS) >= na.0 {
                        needs_rotation = true;
                    }
                }
                if let Some(ref_at) = lifecycle.refresh_at
                    && check_now >= ref_at.0
                {
                    needs_rotation = true;
                }
                if lifecycle.slot_withdrawn_at.is_some() {
                    needs_rotation = true;
                }
                if lifecycle.current_key_package_ref.is_some()
                    && lifecycle.last_consumed_key_package_ref == lifecycle.current_key_package_ref
                {
                    needs_rotation = true;
                }
            }
        }
        if let Some(exp) = soonest_expiry_secs
            && check_now.saturating_add(REFRESH_LEAD_SECS) >= exp
        {
            needs_rotation = true;
        }

        MarmotOwnedKeyPackageHealth {
            owned_packages,
            primary_kp_ref_hex,
            primary_published_event_id_hex,
            secondary_kp_ref_hex,
            needs_rotation,
            soonest_expiry_secs,
            last_published_at,
        }
    }

    /// Record relay-confirmed publication of one ciphersuite's `kind 30443`
    /// KeyPackage in MDK `MaintenanceStorage` (`KeyPackageLifecycleState`).
    pub fn record_key_package_published(
        &mut self,
        ciphersuite: u16,
        event_id_hex: &str,
        kp_ref_hex: &str,
        published_at: u64,
    ) -> Result<Vec<StoragePartitionOp>, String> {
        const REFRESH_LEAD_SECS: u64 = 7 * 24 * 60 * 60;
        let normalized_ref = kp_ref_hex.trim().to_ascii_lowercase();
        let ref_bytes = hex::decode(&normalized_ref)
            .map_err(|e| format!("invalid kp_ref_hex `{kp_ref_hex}`: {e}"))?;
        let event_id_bytes = hex::decode(event_id_hex.trim())
            .map_err(|e| format!("invalid event_id_hex `{event_id_hex}`: {e}"))?;
        let slot_id = if ciphersuite == CIPHERSUITE_CLASSICAL_0X0001 {
            hex::encode(self.primary_kp_slot)
        } else {
            derive_suite_slot_hex(&self.primary_kp_slot, ciphersuite)
        };

        let owned = self
            .engine()?
            .durably_owned_key_packages()
            .map_err(|e| format!("failed listing owned KeyPackages: {e}"))?;
        let matched = owned.into_iter().find_map(|kp| {
            let meta = key_package_metadata(&kp).ok()?;
            if meta.key_package_ref_hex.eq_ignore_ascii_case(&normalized_ref) {
                Some((kp, meta))
            } else {
                None
            }
        });

        let mut state = self
            .storage
            .key_package_lifecycle(ciphersuite)
            .ok()
            .flatten()
            .unwrap_or_else(|| KeyPackageLifecycleState::slot_only(slot_id.clone()));
        state.stable_slot_id = slot_id;
        state.phase = MaintenancePhase::Complete;
        state.current_key_package_ref = Some(ref_bytes);
        state.authored_event_id = Some(MessageId::new(event_id_bytes));
        state.authored_event_created_at = Some(MdkTimestamp(published_at));
        state.slot_withdrawn_at = None;
        state.slot_withdrawal_pending_at = None;
        if let Some((kp, meta)) = matched {
            state.current_key_package = Some(kp);
            state.current_not_before = Some(MdkTimestamp(meta.not_before));
            state.current_not_after = Some(MdkTimestamp(meta.not_after));
            state.refresh_at = Some(MdkTimestamp(
                meta.not_after.saturating_sub(REFRESH_LEAD_SECS),
            ));
        }

        self.storage
            .put_key_package_lifecycle(ciphersuite, &state)
            .map_err(|e| format!("failed saving KeyPackageLifecycleState: {e}"))?;
        self.storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))
    }

    /// Delete an unexposed private KeyPackage bundle after definite relay
    /// publication rejection so orphaned HPKE bundles do not accumulate.
    pub fn delete_key_package(
        &mut self,
        kp_ref_hex: &str,
    ) -> Result<Vec<StoragePartitionOp>, String> {
        let normalized = kp_ref_hex.trim().to_ascii_lowercase();
        let owned = self
            .engine()?
            .durably_owned_key_packages()
            .map_err(|e| format!("failed listing owned KeyPackages: {e}"))?;
        if let Some(kp) = owned.into_iter().find(|kp| {
            key_package_metadata(kp)
                .ok()
                .is_some_and(|m| m.key_package_ref_hex.eq_ignore_ascii_case(&normalized))
        }) {
            self.engine_mut()?
                .delete_key_package(&kp)
                .map_err(|e| format!("delete_key_package failed: {e}"))?;
        }
        self.storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))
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
                // Publish primary classical 0x0001 slot FIRST, then derived PQ 0x0020 slot.
                Ciphersuite::MLS_128_DHKEMX25519_AES128GCM_SHA256_Ed25519,
                Ciphersuite::try_from(CIPHERSUITE_PQ_0X0020)
                    .map_err(|_| "PQ ciphersuite 0x0020 unavailable".to_string())?,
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
    // Peer KeyPackage parsing (kind 30443 / 443 + NIP-09 kind-5 filtering)
    // -----------------------------------------------------------------------

    /// Filter out peer KeyPackage events deleted by verified same-author NIP-09
    /// `kind 5` events referencing either `e` (exact event ID), `a`
    /// (`30443:<author>:<d-slot>`), or a primary slot whose derived secondary
    /// `0x0020` slot is also invalidated up to the deletion's `created_at`.
    fn filter_deleted_key_package_events<'a>(
        candidates: &'a [Event],
        deletion_events: &[Event],
    ) -> Vec<&'a Event> {
        let mut deleted_event_ids: BTreeSet<(String, String)> = BTreeSet::new();
        let mut deleted_slots_until: BTreeMap<(String, String), u64> = BTreeMap::new();

        for del in deletion_events {
            if del.kind != Kind::EventDeletion || del.verify().is_err() {
                continue;
            }
            let author = del.pubkey.to_hex().to_ascii_lowercase();
            let del_ts = del.created_at.as_secs();
            for tag in del.tags.iter() {
                let s = tag.as_slice();
                match s.first().map(String::as_str) {
                    Some("e") => {
                        if let Some(eid) = s.get(1) {
                            deleted_event_ids.insert((author.clone(), eid.to_ascii_lowercase()));
                        }
                    }
                    Some("a") => {
                        if let Some(coord) = s.get(1) {
                            let mut parts = coord.splitn(3, ':');
                            let kind_str = parts.next().unwrap_or_default();
                            let pk_str = parts.next().unwrap_or_default();
                            let slot = parts.next().unwrap_or_default();
                            if kind_str == KIND_KEY_PACKAGE.to_string()
                                && pk_str.eq_ignore_ascii_case(&author)
                                && !slot.is_empty()
                            {
                                let slot_norm = slot.to_string();
                                deleted_slots_until
                                    .entry((author.clone(), slot_norm.clone()))
                                    .and_modify(|prev| *prev = (*prev).max(del_ts))
                                    .or_insert(del_ts);
                                if let Ok(slot_bytes) = parse_hex_32("d-slot", &slot_norm) {
                                    for sec_suite in OPERATED_CIPHERSUITE_IDS
                                        .into_iter()
                                        .filter(|&id| id != CIPHERSUITE_CLASSICAL_0X0001)
                                    {
                                        let derived = derive_suite_slot_hex(&slot_bytes, sec_suite);
                                        deleted_slots_until
                                            .entry((author.clone(), derived))
                                            .and_modify(|prev| *prev = (*prev).max(del_ts))
                                            .or_insert(del_ts);
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        candidates
            .iter()
            .filter(|ev| {
                let author = ev.pubkey.to_hex().to_ascii_lowercase();
                if deleted_event_ids.contains(&(author.clone(), ev.id.to_hex())) {
                    return false;
                }
                let d_slot = ev.tags.iter().find_map(|t| {
                    let s = t.as_slice();
                    (s.first().map(String::as_str) == Some("d"))
                        .then(|| s.get(1).cloned())
                        .flatten()
                });
                if let Some(slot) = d_slot
                    && let Some(&del_ts) = deleted_slots_until.get(&(author, slot))
                    && ev.created_at.as_secs() <= del_ts
                {
                    return false;
                }
                true
            })
            .collect()
    }

    /// Deduplicate per `(author, d-slot)` and parse every surviving KeyPackage
    /// with verified MLS `Lifetime` (`not_before <= check_now < not_after`).
    fn parse_valid_peer_candidates(
        candidates: &[Event],
        deletion_events: &[Event],
        now_secs: u64,
    ) -> (Vec<ParsedPeerKpCandidate>, usize, usize) {
        let surviving = Self::filter_deleted_key_package_events(candidates, deletion_events);
        let mut best_by_slot: BTreeMap<(String, String), &Event> = BTreeMap::new();
        for ev in surviving {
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

        // OpenMLS stamps lifetimes with `SystemWallClock`, while tests may pass
        // a synthetic future timestamp to verify expiry; taking the max aligns both.
        let check_now = now_secs.max(SystemWallClock.now().0);
        let mut valid = Vec::new();
        let mut legacy_or_obsolete_count = 0usize;
        let mut incompatible_count = 0usize;

        for ((_, d_slot), ev) in best_by_slot {
            let bytes = match BASE64_STANDARD.decode(ev.content.trim().as_bytes()) {
                Ok(b) if !b.is_empty() => b,
                _ => match hex::decode(ev.content.trim()) {
                    Ok(b) if !b.is_empty() => b,
                    _ => {
                        incompatible_count += 1;
                        continue;
                    }
                },
            };
            let kp = KeyPackage::with_source_event_id(
                bytes,
                MessageId::new(ev.id.to_bytes().to_vec()),
            )
            .with_protocol_profile(ProtocolProfile::Current);
            let Ok(meta) = key_package_metadata(&kp) else {
                incompatible_count += 1;
                continue;
            };
            if ev.kind.as_u16() == KIND_LEGACY_KEY_PACKAGE
                || meta.protocol_profile != ProtocolProfile::Current
            {
                legacy_or_obsolete_count += 1;
                continue;
            }
            if !meta
                .credential_identity_hex
                .eq_ignore_ascii_case(&ev.pubkey.to_hex())
            {
                incompatible_count += 1;
                continue;
            }
            if check_now < meta.not_before || check_now >= meta.not_after {
                legacy_or_obsolete_count += 1;
                continue;
            }
            if !OPERATED_CIPHERSUITE_IDS.contains(&meta.ciphersuite) {
                incompatible_count += 1;
                continue;
            }
            valid.push((kp, meta, d_slot, ev.created_at.as_secs()));
        }

        (valid, legacy_or_obsolete_count, incompatible_count)
    }

    /// Map each valid KeyPackage to a logical device key that links a device's
    /// classical (`0x0001`) primary slot and PQ (`0x0020`) derived slot (or
    /// shared `0x8011` ML-DSA-44 pubkey) so multi-device suite selection never
    /// drops a peer's classical-only device.
    fn assign_logical_device_keys(valid: &[ParsedPeerKpCandidate]) -> Vec<String> {
        let mut derived_to_primary: BTreeMap<(String, String), String> = BTreeMap::new();
        for (_, meta, d_slot, _) in valid {
            if meta.ciphersuite == CIPHERSUITE_CLASSICAL_0X0001
                && let Ok(slot_bytes) = parse_hex_32("d-slot", d_slot)
            {
                let derived = derive_suite_slot_hex(&slot_bytes, CIPHERSUITE_PQ_0X0020);
                derived_to_primary.insert(
                    (meta.credential_identity_hex.to_ascii_lowercase(), derived),
                    d_slot.clone(),
                );
            }
        }
        valid
            .iter()
            .map(|(_, meta, d_slot, _)| {
                let author = meta.credential_identity_hex.to_ascii_lowercase();
                if let Some(ref pq_pk) = meta.pq_pubkey {
                    format!("{author}:pq:{}", hex::encode(pq_pk))
                } else if let Some(primary) =
                    derived_to_primary.get(&(author.clone(), d_slot.clone()))
                {
                    format!("{author}:slot:{primary}")
                } else {
                    format!("{author}:slot:{d_slot}")
                }
            })
            .collect()
    }

    /// TLS-level inspection of a peer's KeyPackages for composer readiness UI.
    pub fn inspect_peer_key_packages(
        candidates: &[Event],
        deletion_events: &[Event],
        now_secs: u64,
    ) -> MarmotInspectedPeerKpSummary {
        let (valid, legacy_or_obsolete_count, incompatible_count) =
            Self::parse_valid_peer_candidates(candidates, deletion_events, now_secs);
        let device_keys = Self::assign_logical_device_keys(&valid);
        let mut all_devices: BTreeSet<String> = BTreeSet::new();
        let mut pq_devices: BTreeSet<String> = BTreeSet::new();
        let mut has_post_quantum = false;
        let mut has_classical = false;
        for ((_, meta, _, _), dev_key) in valid.iter().zip(device_keys) {
            all_devices.insert(dev_key.clone());
            if meta.ciphersuite == CIPHERSUITE_PQ_0X0020 {
                has_post_quantum = true;
                pq_devices.insert(dev_key);
            } else if meta.ciphersuite == CIPHERSUITE_CLASSICAL_0X0001 {
                has_classical = true;
            }
        }
        let all_devices_pq = !all_devices.is_empty() && all_devices.is_subset(&pq_devices);
        MarmotInspectedPeerKpSummary {
            valid_count: valid.len(),
            legacy_or_obsolete_count,
            incompatible_count,
            has_post_quantum,
            has_classical,
            device_count: all_devices.len(),
            all_devices_pq,
        }
    }

    fn parse_peer_key_package_events(
        candidates: &[Event],
        deletion_events: &[Event],
        required_ciphersuite: Option<u16>,
        now_secs: u64,
    ) -> Result<Vec<KeyPackage>, String> {
        let (valid, _, _) =
            Self::parse_valid_peer_candidates(candidates, deletion_events, now_secs);
        let mut parsed: Vec<(KeyPackage, cgka_engine::KeyPackageMetadata, u64)> = valid
            .into_iter()
            .filter(|(_, meta, _, _)| {
                required_ciphersuite.is_none_or(|req_cs| meta.ciphersuite == req_cs)
            })
            .map(|(kp, meta, _, ts)| (kp, meta, ts))
            .collect();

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
        deletion_events: &[Event],
        now_secs: u64,
    ) -> Result<(u16, Vec<KeyPackage>), String> {
        if candidates.is_empty() {
            // Solo group uses requested suite or defaults to post-quantum 0x0020.
            return Ok((requested.unwrap_or(CIPHERSUITE_PQ_0X0020), Vec::new()));
        }

        // Device-preserving suite selection (matching MDK `pq_creator_selection`):
        // NEVER silently drop an invited peer or logical device whose KeyPackages
        // do not support the chosen ciphersuite.
        let (valid, _, _) =
            Self::parse_valid_peer_candidates(candidates, deletion_events, now_secs);
        if valid.is_empty() {
            return Err("no valid current-profile peer KeyPackages found".to_string());
        }
        let device_keys = Self::assign_logical_device_keys(&valid);
        let mut device_suites: BTreeMap<String, (String, BTreeSet<u16>)> = BTreeMap::new();
        for ((_, meta, _, _), dev_key) in valid.iter().zip(device_keys) {
            let entry = device_suites
                .entry(dev_key)
                .or_insert_with(|| (meta.credential_identity_hex.to_ascii_lowercase(), BTreeSet::new()));
            entry.1.insert(meta.ciphersuite);
        }

        let chosen_cs = select_founding_ciphersuite_for_devices(requested, &device_suites)?;
        let kps =
            Self::parse_peer_key_package_events(candidates, deletion_events, Some(chosen_cs), now_secs)?;
        Ok((chosen_cs, kps))
    }

    // -----------------------------------------------------------------------
    // Outbound Welcome conversion (PQ kind 442 pre-wrapped vs classical 444)
    // -----------------------------------------------------------------------

    fn convert_outbound_welcomes(
        &mut self,
        welcomes: Vec<OutboundWelcome>,
        now_secs: u64,
    ) -> Result<Vec<MarmotOutboundWelcome>, String> {
        let mut out = Vec::with_capacity(welcomes.len());
        let mut sealed_to_bind: Vec<SealedWelcome> = Vec::new();
        let mut release_bounds: BTreeMap<[u8; 32], (u64, u64)> = BTreeMap::new();
        let retention_secs = self
            .engine()
            .map(|e| e.ratchet_tree_custody().policy().retention_secs)
            .unwrap_or(7 * 24 * 60 * 60);
        let clock: Arc<dyn WallClock> = Arc::new(PinnableWallClock::pinned(now_secs));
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
                let (mut transport_msg, rewrap_material) =
                    futures::executor::block_on(sealer.seal_welcome_for_pow(&welcome, 0))
                        .map_err(|e| format!("failed sealing PQ kind-442 Welcome: {e}"))?;
                transport_msg.envelope = TransportEnvelope::Welcome {
                    recipient: welcome.recipient.clone(),
                };
                let gift_wrap_event = transport_message_to_nostr_event(&transport_msg)?;
                if let Ok(record) = self.storage.get_message(&welcome.local_id)
                    && let Ok(StoredMessagePayload::UnsealedWelcome {
                        ratchet_tree_pending,
                        ..
                    }) = StoredMessagePayload::decode(&record.payload)
                {
                    if let Some(pending) = ratchet_tree_pending {
                        let available_until = metadata
                            .ratchet_tree_reference
                            .as_ref()
                            .map(|r| r.available_until)
                            .unwrap_or_else(|| now_secs.saturating_add(retention_secs));
                        release_bounds
                            .entry(pending.blob_sha256)
                            .and_modify(|(min_rel, max_until)| {
                                *min_rel = (*min_rel).min(now_secs);
                                *max_until = (*max_until).max(available_until);
                            })
                            .or_insert((now_secs, available_until));
                    }
                    sealed_to_bind.push(SealedWelcome {
                        local_id: welcome.local_id.clone(),
                        message: transport_msg,
                        rewrap_material: rewrap_material.clone(),
                    });
                }
                out.push(MarmotOutboundWelcome::PreWrapped {
                    recipient_pubkey_hex,
                    gift_wrap_event,
                    local_id_hex,
                    rewrap_material_b64: rewrap_material.map(|b| BASE64_STANDARD.encode(&b)),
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

        if !sealed_to_bind.is_empty() {
            let releases: Vec<([u8; 32], u64, u64)> = release_bounds
                .into_iter()
                .map(|(sha, (released_at, available_until))| (sha, released_at, available_until))
                .collect();
            self.engine_mut()?
                .bind_sealed_ratchet_tree_welcomes(&sealed_to_bind, &releases, None)
                .map_err(|e| format!("bind_sealed_ratchet_tree_welcomes failed: {e}"))?;
        }

        Ok(out)
    }

    /// Bind a main-thread-sealed classical (`kind 444`) NIP-59 gift-wrap
    /// Welcome onto its MDK `UnsealedWelcome` row, atomically releasing any
    /// attached `0xF2E1` external ratchet-tree blob to `Released`.
    pub fn bind_sealed_welcome(
        &mut self,
        local_id_hex: &str,
        recipient_pubkey_hex: &str,
        gift_wrap_event: &Event,
        rewrap_material_b64: Option<&str>,
        now_secs: u64,
    ) -> Result<Vec<StoragePartitionOp>, String> {
        self.last_known_now_secs = now_secs.max(self.last_known_now_secs);
        let local_id_bytes = hex::decode(local_id_hex.trim())
            .map_err(|e| format!("invalid local_id_hex `{local_id_hex}`: {e}"))?;
        let local_id = MessageId::new(local_id_bytes);
        let recipient = parse_member_id(recipient_pubkey_hex)?;

        let record = match self.storage.get_message(&local_id) {
            Ok(rec) => rec,
            Err(StorageError::NotFound) => {
                // Idempotent when already bound under the sealed transport ID.
                return Ok(Vec::new());
            }
            Err(e) => return Err(format!("failed reading unsealed Welcome row: {e}")),
        };
        let Ok(StoredMessagePayload::UnsealedWelcome {
            ratchet_tree_pending,
            ..
        }) = StoredMessagePayload::decode(&record.payload)
        else {
            return Ok(Vec::new());
        };

        let mut transport_msg = nostr_event_to_transport_message(gift_wrap_event)?;
        transport_msg.envelope = TransportEnvelope::Welcome { recipient };
        let rewrap_material = match rewrap_material_b64 {
            Some(b64) if !b64.is_empty() => Some(
                BASE64_STANDARD
                    .decode(b64.as_bytes())
                    .map_err(|e| format!("invalid rewrap_material_b64: {e}"))?,
            ),
            _ => None,
        };

        let mut releases = Vec::new();
        if let Some(pending) = ratchet_tree_pending {
            let retention_secs = self
                .engine()?
                .ratchet_tree_custody()
                .policy()
                .retention_secs;
            let available_until = self
                .storage
                .get_outbound_ratchet_tree_blob(&pending.blob_sha256)
                .ok()
                .flatten()
                .and_then(|b| b.available_until)
                .unwrap_or_else(|| now_secs.saturating_add(retention_secs));
            releases.push((pending.blob_sha256, now_secs, available_until));
        }

        let sealed = SealedWelcome {
            local_id,
            message: transport_msg,
            rewrap_material,
        };
        self.engine_mut()?
            .bind_sealed_ratchet_tree_welcomes(&[sealed], &releases, None)
            .map_err(|e| format!("bind_sealed_ratchet_tree_welcomes failed: {e}"))?;
        self.storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))
    }

    /// Mark a bound outbound Welcome as delivered in MDK (`MessageState::Processed`).
    pub fn mark_outbound_welcome_delivered(
        &mut self,
        welcome_id_hex: &str,
    ) -> Result<Vec<StoragePartitionOp>, String> {
        let id_bytes = hex::decode(welcome_id_hex.trim())
            .map_err(|e| format!("invalid welcome_id_hex `{welcome_id_hex}`: {e}"))?;
        let wid = MessageId::new(id_bytes);
        if let Err(err) = self.engine()?.mark_sent_welcome_delivered(&wid) {
            // Idempotent if already marked delivered, superseded, or untracked.
            let settled_or_missing = matches!(
                err,
                EngineError::Storage(StorageError::NotFound) | EngineError::Backend(_)
            );
            if !settled_or_missing {
                return Err(format!("mark_sent_welcome_delivered failed: {err}"));
            }
        }
        self.storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))
    }

    /// List retained sealed outbound Welcomes owed by MDK for cold-restart
    /// delivery recovery, first sealing/binding any stranded PQ unsealed rows.
    pub fn list_outstanding_sent_welcomes(
        &mut self,
        now_secs: u64,
    ) -> Result<(Vec<MarmotOutstandingSentWelcome>, Vec<StoragePartitionOp>), String> {
        self.last_known_now_secs = now_secs.max(self.last_known_now_secs);
        // Best-effort seal & bind of any stranded PQ unsealed owed Welcomes.
        if let Ok((unsealed, _)) = self
            .engine()
            .and_then(|e| e.unsealed_owed_welcomes_with_refs().map_err(|err| err.to_string()))
        {
            let pq_unsealed: Vec<OutboundWelcome> = unsealed
                .into_iter()
                .filter_map(|(mut welcome, pending_rt)| {
                    let is_pq = welcome
                        .metadata
                        .as_ref()
                        .is_some_and(|m| m.pq_wrap.is_some());
                    if !is_pq {
                        return None;
                    }
                    if let Some(pending) = pending_rt {
                        let blob = self
                            .storage
                            .get_outbound_ratchet_tree_blob(&pending.blob_sha256)
                            .ok()??;
                        if blob.locators.is_empty()
                            || blob.state == OutboundRatchetTreeBlobState::Condemned
                        {
                            return None;
                        }
                        let retention_secs = self
                            .engine()
                            .ok()?
                            .ratchet_tree_custody()
                            .policy()
                            .retention_secs;
                        let until = blob
                            .available_until
                            .unwrap_or_else(|| now_secs.saturating_add(retention_secs));
                        let rt_ref = blob.to_reference(until).ok()?;
                        if let Some(meta) = welcome.metadata.as_mut() {
                            meta.ratchet_tree_reference = Some(rt_ref);
                        }
                    }
                    Some(welcome)
                })
                .collect();
            if !pq_unsealed.is_empty() {
                let _ = self.convert_outbound_welcomes(pq_unsealed, now_secs);
            }
        }

        let outstanding = self
            .engine()?
            .outstanding_sent_welcomes()
            .map_err(|e| format!("outstanding_sent_welcomes failed: {e}"))?;
        let mut out = Vec::with_capacity(outstanding.len());
        for (gid, msg) in outstanding {
            let TransportEnvelope::Welcome { recipient } = &msg.envelope else {
                continue;
            };
            let Ok(gift_wrap_event) = transport_message_to_nostr_event(&msg) else {
                continue;
            };
            let rewrap_material_b64 = self
                .engine()
                .ok()
                .and_then(|e| e.outbound_welcome_rewrap_material(&msg.id).ok().flatten())
                .map(|bytes| BASE64_STANDARD.encode(&bytes));
            out.push(MarmotOutstandingSentWelcome {
                mls_group_id_hex: hex::encode(gid.as_slice()),
                welcome_id_hex: hex::encode(msg.id.as_slice()),
                recipient_pubkey_hex: hex::encode(recipient.as_slice()),
                gift_wrap_event,
                rewrap_material_b64,
            });
        }
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
        Ok((out, partition_ops))
    }

    /// Re-wrap an outbound PQ (`kind 442`) or classical (`kind 13` seal) Welcome
    /// with NIP-13 proof-of-work off the UI thread using MDK's
    /// `NostrInboxSealer::rewrap_welcome_with_pow` (capped at MDK's
    /// `MAX_GIFT_WRAP_POW_DIFFICULTY = 22`).
    pub fn rewrap_welcome_with_pow(
        &self,
        recipient_pubkey_hex: &str,
        base_gift_wrap_json: &str,
        rewrap_material_b64: &str,
        pow_difficulty: u8,
        now_secs: u64,
    ) -> Result<Event, String> {
        let capped_pow = pow_difficulty.min(transport_nostr_peeler::MAX_GIFT_WRAP_POW_DIFFICULTY);
        if capped_pow == 0 {
            return Event::from_json(base_gift_wrap_json)
                .map_err(|e| format!("invalid base_gift_wrap_json: {e}"));
        }
        let recipient = parse_member_id(recipient_pubkey_hex)?;
        let material = BASE64_STANDARD
            .decode(rewrap_material_b64.as_bytes())
            .map_err(|e| format!("invalid rewrap_material_b64: {e}"))?;
        let base_ev = Event::from_json(base_gift_wrap_json)
            .map_err(|e| format!("invalid base_gift_wrap_json: {e}"))?;
        let mut transport_msg = nostr_event_to_transport_message(&base_ev)?;
        transport_msg.envelope = TransportEnvelope::Welcome { recipient };

        let clock: Arc<dyn WallClock> = Arc::new(PinnableWallClock::pinned(now_secs));
        let sealer = NostrInboxSealer::new(
            Arc::new(PreDecryptedMarmotSigner::pubkey_only(self.pubkey)),
            clock,
        );
        let rewrapped = futures::executor::block_on(sealer.rewrap_welcome_with_pow(
            &transport_msg,
            Some(&material),
            capped_pow,
        ))
        .map_err(|e| format!("MDK rewrap_welcome_with_pow({capped_pow}) failed: {e}"))?
        .ok_or_else(|| "MDK rewrap_welcome_with_pow returned None".to_string())?;
        transport_message_to_nostr_event(&rewrapped)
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

        let quarantined_reason = engine
            .quarantined_groups()
            .into_iter()
            .find(|(q_gid, _)| q_gid == gid)
            .map(|(_, reason)| format!("{reason:?}"));

        // Read app components in one batched call when the group is live and unquarantined.
        let component_ids = [
            NOSTR_ROUTING_COMPONENT_ID,
            GROUP_ADMIN_POLICY_COMPONENT_ID,
            GROUP_MESSAGE_RETENTION_COMPONENT_ID,
            GROUP_AVATAR_URL_COMPONENT_ID,
            GROUP_BLOSSOM_IMAGE_COMPONENT_ID,
            GROUP_ENCRYPTED_MEDIA_V2_COMPONENT_ID,
            GROUP_ENCRYPTED_MEDIA_V1_COMPONENT_ID,
        ];
        let components =
            if !is_disbanded && !group.removed && !group.unrecoverable && quarantined_reason.is_none()
            {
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
            .filter(|a| !a.url.is_empty() && reject_unsafe_group_avatar_contact_url(&a.url).is_ok())
            .map(|a| a.url.clone());
        let avatar_dim = avatar_v1
            .as_ref()
            .filter(|_| avatar_url.is_some())
            .filter(|a| !a.dim.is_empty())
            .and_then(|a| String::from_utf8(a.dim.clone()).ok());
        let avatar_thumbhash = avatar_v1
            .as_ref()
            .filter(|_| avatar_url.is_some())
            .filter(|a| !a.thumbhash.is_empty())
            .map(|a| BASE64_STANDARD.encode(&a.thumbhash));

        let blossom_img = components[4]
            .as_deref()
            .and_then(|b| decode_group_blossom_image_v1(b).ok())
            .filter(|img| img.is_present());
        let encrypted_avatar_hash_hex = blossom_img
            .as_ref()
            .map(|img| hex::encode(&img.image_hash));
        let encrypted_avatar_media_type = blossom_img.as_ref().map(|img| img.media_type.clone());
        let encrypted_avatar_nonce_hex = blossom_img
            .as_ref()
            .map(|img| hex::encode(&img.image_nonce));

        let media_v2 = components[5]
            .as_deref()
            .and_then(|b| decode_encrypted_media_policy_v2(b).ok());
        let media_v1 = components[6]
            .as_deref()
            .and_then(|b| decode_encrypted_media_policy_v1(b).ok());
        let requires_v2 = group
            .required_capabilities
            .app_components
            .contains(GROUP_ENCRYPTED_MEDIA_V2_COMPONENT_ID);
        let requires_v1 = group
            .required_capabilities
            .app_components
            .contains(GROUP_ENCRYPTED_MEDIA_V1_COMPONENT_ID);
        let encrypted_media_v2 = select_group_encrypted_media_v2(
            media_v2.is_some(),
            requires_v2,
            media_v1.is_some(),
            requires_v1,
        );
        let blossom_endpoints: Vec<String> = if encrypted_media_v2 {
            media_v2
                .map(|m| {
                    m.default_blob_endpoints
                        .into_iter()
                        .map(|ep| ep.base_url)
                        .collect()
                })
                .or_else(|| {
                    media_v1.map(|m| {
                        m.default_blob_endpoints
                            .into_iter()
                            .map(|ep| ep.base_url)
                            .collect()
                    })
                })
                .unwrap_or_default()
        } else {
            media_v1
                .map(|m| {
                    m.default_blob_endpoints
                        .into_iter()
                        .map(|ep| ep.base_url)
                        .collect()
                })
                .unwrap_or_default()
        };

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
            encrypted_avatar_nonce_hex,
            blossom_endpoints,
            can_disband,
            can_reinit_to_pq,
            is_device_group,
            is_removed: group.removed,
            is_unrecoverable: group.unrecoverable,
            pending_confirmation: false,
            quarantined_reason,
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
        if let Ok(persisted_rt) = self.storage.list_pending_ratchet_tree_welcomes() {
            for entry in persisted_rt {
                if !out
                    .iter()
                    .any(|existing| existing.welcome_id_hex == entry.info.welcome_id_hex)
                {
                    out.push(entry.info.clone());
                }
            }
        }
        if let Ok(stored) = self.storage.list_welcomes() {
            for pw in stored {
                let wid = hex::encode(pw.message_id.as_slice());
                let (is_rejoin, welcomer_pubkey_hex) = match &pw.rejoin {
                    Some(r) => (true, Some(hex::encode(r.welcomer.as_slice()))),
                    None => (false, None),
                };
                if let Some(existing) = out.iter_mut().find(|existing| existing.welcome_id_hex == wid)
                {
                    if is_rejoin {
                        existing.is_rejoin = true;
                    }
                    if existing.welcomer_pubkey_hex.is_none() {
                        existing.welcomer_pubkey_hex = welcomer_pubkey_hex;
                    }
                    continue;
                }
                let existing_summary = self.extract_group_summary(&pw.group_id).ok();
                let group_name = existing_summary
                    .as_ref()
                    .map(|g| g.name.clone())
                    .or_else(|| self.storage.get_group(&pw.group_id).ok().map(|g| g.name))
                    .unwrap_or_else(|| "Encrypted Group".to_string());
                let group_description = existing_summary
                    .as_ref()
                    .map(|g| g.description.clone())
                    .or_else(|| {
                        self.storage
                            .get_group(&pw.group_id)
                            .ok()
                            .map(|g| g.description)
                    })
                    .unwrap_or_default();
                let relays = existing_summary
                    .as_ref()
                    .map(|g| g.relays.clone())
                    .unwrap_or_default();
                let ciphersuite = existing_summary
                    .as_ref()
                    .map(|g| g.ciphersuite)
                    .unwrap_or(CIPHERSUITE_CLASSICAL_0X0001);
                let is_post_quantum = existing_summary
                    .as_ref()
                    .map(|g| g.is_post_quantum)
                    .unwrap_or_else(|| is_post_quantum_ciphersuite_id(ciphersuite));
                let created_at = serde_json::from_slice::<TransportMessage>(&pw.welcome_bytes)
                    .ok()
                    .and_then(|tm| transport_message_to_nostr_event(&tm).ok())
                    .map(|ev| ev.created_at.as_secs())
                    .unwrap_or(self.last_known_now_secs);
                let rt_meta = self
                    .storage
                    .get_pending_ratchet_tree_welcome(&wid)
                    .ok()
                    .flatten();
                let (
                    requires_ratchet_tree_fetch,
                    ratchet_tree_urls,
                    ratchet_tree_sha256_hex,
                    ratchet_tree_size,
                ) = match rt_meta {
                    Some(stored_rt) => (
                        true,
                        stored_rt.info.ratchet_tree_urls.clone(),
                        stored_rt.info.ratchet_tree_sha256_hex.clone(),
                        stored_rt.info.ratchet_tree_size,
                    ),
                    None => (false, Vec::new(), None, None),
                };
                out.push(MarmotPendingWelcomeInfo {
                    welcome_id_hex: wid,
                    mls_group_id_hex: hex::encode(pw.group_id.as_slice()),
                    group_name,
                    group_description,
                    welcomer_pubkey_hex,
                    relays,
                    ciphersuite,
                    is_post_quantum,
                    requires_ratchet_tree_fetch,
                    ratchet_tree_urls,
                    ratchet_tree_sha256_hex,
                    ratchet_tree_size,
                    is_rejoin,
                    created_at,
                });
            }
        }
        out
    }

    fn resolve_commit_timestamp(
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
        let mut worker_ack_ids: Vec<MessageId> = Vec::new();

        for ev in events {
            match ev {
                GroupEvent::MessageReceived {
                    group_id,
                    message_id,
                    sender,
                    sender_leaf_index,
                    epoch,
                    payload,
                    retention,
                    authority,
                    encrypted_media_secret,
                } => {
                    let sender_hex = hex::encode(sender.as_slice());
                    if let Ok(app_ev) = MarmotAppEvent::decode(&payload)
                        && app_ev.validate_sender(&sender_hex).is_ok()
                    {
                        let inner_kind = app_ev.kind as u16;
                        if inner_kind == KIND_REINIT_KP_REQUEST {
                            if let Some(leaf_idx) = sender_leaf_index {
                                let is_self_leaf = self
                                    .engine()
                                    .ok()
                                    .and_then(|e| e.own_leaf_index(&group_id).ok())
                                    .is_some_and(|own| own == leaf_idx);
                                if !is_self_leaf
                                    && let Ok(Some(SendResult::ApplicationMessage { msg, .. })) =
                                        self.engine_mut().and_then(|e| {
                                            e.respond_to_reinit_request(
                                                &group_id, leaf_idx, &sender, &app_ev,
                                            )
                                            .map_err(|err| err.to_string())
                                        })
                                    && let Ok(outer_ev) = transport_message_to_nostr_event(&msg)
                                {
                                    let relays = self
                                        .extract_group_summary(&group_id)
                                        .map(|g| g.relays)
                                        .unwrap_or_default();
                                    effects.auto_app_messages.push((outer_ev, relays));
                                }
                            }
                            worker_ack_ids.push(message_id);
                            continue;
                        }
                        if inner_kind == KIND_REINIT_KP_OFFER {
                            // Valid kind-463 ReInit offers are stored inside MDK's
                            // `group.reinit_offers` during ingest; keep them out of chat.
                            worker_ack_ids.push(message_id);
                            continue;
                        }
                        if matches!(
                            inner_kind,
                            KIND_PRIVATE_KP_REQUEST | KIND_PRIVATE_KP_HANDOFF | KIND_SIBLING_WELCOME
                        ) {
                            let is_trusted_dg = self
                                .storage
                                .trusted_device_group_id()
                                .ok()
                                .flatten()
                                .as_ref()
                                == Some(&group_id);
                            let should_ack = if is_trusted_dg {
                                self.handle_device_group_control_message(
                                    &group_id,
                                    &message_id,
                                    epoch,
                                    sender_leaf_index,
                                    inner_kind,
                                    &app_ev,
                                    now_secs,
                                    &mut effects,
                                )
                            } else {
                                true
                            };
                            if should_ack {
                                worker_ack_ids.push(message_id);
                            }
                            continue;
                        }
                        let (nostr_group_id_hex, _) = self.nostr_group_id_for_group(&group_id);
                        let (retention_seconds, expires_at) = match retention {
                            Some(AppMessageRetentionDecision {
                                retention_seconds,
                                expires_at,
                            }) => (retention_seconds, expires_at),
                            None => (0, None),
                        };
                        let outer_event_id = hex::encode(message_id.as_slice());
                        if !effects.pending_app_event_ids.contains(&outer_event_id) {
                            effects.pending_app_event_ids.push(outer_event_id.clone());
                        }
                        effects.messages.push(DecryptedMarmotMessage {
                            event_id: app_ev.id,
                            outer_event_id,
                            mls_group_id_hex: hex::encode(group_id.as_slice()),
                            nostr_group_id_hex,
                            sender_pubkey_hex: sender_hex,
                            kind: inner_kind,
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
                    } else {
                        // Malformed or invalid-sender inner payload can never project;
                        // acknowledge immediately so it does not replay forever.
                        worker_ack_ids.push(message_id);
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
                        let commit_created_at = self.resolve_commit_timestamp(
                            &group_id,
                            origin_commit_id.as_ref(),
                            now_secs,
                        );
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
                            created_at: commit_created_at,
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
                GroupEvent::GroupJoined {
                    group_id,
                    via_welcome,
                    ..
                } => {
                    effects
                        .joined_group_ids
                        .push(hex::encode(group_id.as_slice()));
                    let welcome_id_hex = hex::encode(via_welcome.as_slice());
                    if !effects.pending_app_event_ids.contains(&welcome_id_hex) {
                        effects.pending_app_event_ids.push(welcome_id_hex);
                    }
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
                GroupEvent::GroupUnrecoverable { group_id } => {
                    let gid_hex = hex::encode(group_id.as_slice());
                    if !effects.unrecoverable_group_ids.contains(&gid_hex) {
                        effects.unrecoverable_group_ids.push(gid_hex.clone());
                    }
                    effects.group_alerts.push(MarmotGroupAlert {
                        mls_group_id_hex: gid_hex,
                        kind: "unrecoverable".to_string(),
                        detail: "Group encryption state diverged past its retained recovery window and requires a rejoin invitation or local reset.".to_string(),
                        reference_id_hex: None,
                        created_at: now_secs,
                    });
                }
                GroupEvent::GroupHydrationQuarantined { group_id, reason } => {
                    let gid_hex = hex::encode(group_id.as_slice());
                    let reason_str = format!("{reason:?}");
                    effects
                        .quarantined_groups
                        .push((gid_hex.clone(), reason_str.clone()));
                    effects.group_alerts.push(MarmotGroupAlert {
                        mls_group_id_hex: gid_hex,
                        kind: "hydration_quarantined".to_string(),
                        detail: format!("Group quarantined on open ({reason_str}); retry hydration to recover."),
                        reference_id_hex: None,
                        created_at: now_secs,
                    });
                }
                GroupEvent::GroupHydrationRecovered {
                    group_id,
                    recovered_epoch,
                } => {
                    let gid_hex = hex::encode(group_id.as_slice());
                    if !effects.needs_resync_group_ids.contains(&gid_hex) {
                        effects.needs_resync_group_ids.push(gid_hex.clone());
                    }
                    effects.group_alerts.push(MarmotGroupAlert {
                        mls_group_id_hex: gid_hex,
                        kind: "hydration_recovered".to_string(),
                        detail: format!("Group recovered at epoch {} — resyncing relays.", recovered_epoch.0),
                        reference_id_hex: None,
                        created_at: now_secs,
                    });
                }
                GroupEvent::PendingCommitRecovered {
                    group_id,
                    recovered_epoch,
                } => {
                    let gid_hex = hex::encode(group_id.as_slice());
                    if !effects.needs_resync_group_ids.contains(&gid_hex) {
                        effects.needs_resync_group_ids.push(gid_hex.clone());
                    }
                    effects.group_alerts.push(MarmotGroupAlert {
                        mls_group_id_hex: gid_hex,
                        kind: "pending_commit_recovered".to_string(),
                        detail: format!("Cleared an interrupted pending commit at epoch {} — resyncing group history.", recovered_epoch.0),
                        reference_id_hex: None,
                        created_at: now_secs,
                    });
                }
                GroupEvent::QueuedIntentRefused {
                    group_id,
                    intent_id,
                    intent_kind,
                    reason,
                    ..
                } => {
                    effects.group_alerts.push(MarmotGroupAlert {
                        mls_group_id_hex: hex::encode(group_id.as_slice()),
                        kind: "queued_intent_refused".to_string(),
                        detail: format!("Queued group action `{intent_kind}` could not be applied ({reason})."),
                        reference_id_hex: Some(hex::encode(intent_id.as_slice())),
                        created_at: now_secs,
                    });
                }
                GroupEvent::GroupChangeNotDelivered {
                    group_id,
                    commit_id,
                    intent_kind,
                    reason,
                } => {
                    effects.group_alerts.push(MarmotGroupAlert {
                        mls_group_id_hex: hex::encode(group_id.as_slice()),
                        kind: "change_not_delivered".to_string(),
                        detail: format!("Group change `{intent_kind}` was not delivered to relays ({reason}) and was rolled back."),
                        reference_id_hex: Some(hex::encode(commit_id.as_slice())),
                        created_at: now_secs,
                    });
                }
                GroupEvent::TransportObjectResourceRefused {
                    group_id,
                    message_id,
                    resource,
                } => {
                    let gid_hex = hex::encode(group_id.as_slice());
                    if !effects.needs_resync_group_ids.contains(&gid_hex) {
                        effects.needs_resync_group_ids.push(gid_hex.clone());
                    }
                    effects.group_alerts.push(MarmotGroupAlert {
                        mls_group_id_hex: gid_hex,
                        kind: "resource_refused".to_string(),
                        detail: format!("Deferred group event exceeded local buffer ({resource:?}); scheduling resync."),
                        reference_id_hex: Some(hex::encode(message_id.as_slice())),
                        created_at: now_secs,
                    });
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

        if !worker_ack_ids.is_empty() {
            let _ = self
                .storage
                .delete_pending_application_events(&worker_ack_ids);
        }

        // If any chat group transitioned to removed or unrecoverable, retry
        // held stashed sibling Welcomes immediately.
        if !effects.terminated_group_ids.is_empty() || !effects.unrecoverable_group_ids.is_empty() {
            self.retry_stashed_sibling_welcomes(now_secs, &mut effects);
        }

        // Flush any owed sibling Welcomes (`kind 461`) into our trusted device group.
        self.flush_owed_sibling_welcomes(now_secs, &mut effects);

        // Surface any settled `Reinitialized` predecessor groups whose Phase 2
        // (`G_new` Epoch-1 creation & Welcome fanout) this device owes as `primary_creator`.
        if let Ok(owed_reinit) = self
            .engine()
            .and_then(|e| e.reinit_phase2_owed_group_ids().map_err(|err| err.to_string()))
        {
            for gid in owed_reinit {
                let gid_hex = hex::encode(gid.as_slice());
                if !effects.owed_reinit_phase2_group_ids.contains(&gid_hex) {
                    effects.owed_reinit_phase2_group_ids.push(gid_hex);
                }
            }
        }

        Ok(effects)
    }

    fn activate_joined_device_group_if_needed(&mut self, gid: &GroupId) {
        // Never overwrite an already-established trusted device group.
        if self
            .storage
            .trusted_device_group_id()
            .ok()
            .flatten()
            .is_some()
        {
            return;
        }
        // If a SAS pairing expectation named a specific device group ID, only
        // that exact group ID may become the trusted device group.
        if let Some(ref expected) = self.pending_pairing_device_group_id
            && expected != gid
        {
            return;
        }
        let self_id = MemberId::new(self.pubkey.to_bytes().to_vec());
        let is_valid_own_dg = self.storage.get_group(gid).ok().is_some_and(|g| {
            g.required_capabilities
                .app_components
                .contains(DEVICE_ROSTER_COMPONENT_ID)
                && !g.members.is_empty()
                && g.members.iter().all(|m| m.id == self_id)
        });
        if is_valid_own_dg {
            let _ = self.storage.set_trusted_device_group_id(Some(gid));
            if let Ok(engine) = self.engine_mut() {
                let _ = engine.set_device_tag_group(Some(gid.clone()));
            }
            self.pending_pairing_device_group_id = None;
        }
    }

    /// Verify that the MLS leaf sending a device-group control message (`459`,
    /// `460`, or `461`) at `epoch` carries a valid `0x800f` device tag bound to
    /// `claimed_from`, and that `claimed_from` is another active/listed sibling
    /// slot in `roster` (never self, never untagged, never a removed slot).
    fn verify_device_group_sender(
        &self,
        device_group_id: &GroupId,
        roster: &DeviceRosterV1,
        epoch: EpochId,
        sender_leaf_index: Option<u32>,
        claimed_from: &DeviceSlotId,
    ) -> bool {
        if *claimed_from == self.primary_kp_slot || !roster.devices.contains_key(claimed_from) {
            return false;
        }
        let Some(leaf_idx) = sender_leaf_index else {
            return false;
        };
        let claim = self.engine().ok().and_then(|e| {
            e.member_device_tag_claim_at(device_group_id, epoch, leaf_idx, roster)
                .ok()
                .flatten()
        });
        matches!(claim, Some(DeviceTagClaim::Device(slot)) if slot == *claimed_from)
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_device_group_control_message(
        &mut self,
        device_group_id: &GroupId,
        message_id: &MessageId,
        epoch: EpochId,
        sender_leaf_index: Option<u32>,
        inner_kind: u16,
        app_ev: &MarmotAppEvent,
        now_secs: u64,
        effects: &mut MarmotDrainedEffects,
    ) -> bool {
        let Ok((roster, dg_suite)) = self.engine().and_then(|e| {
            let bytes = e
                .app_component(device_group_id, DEVICE_ROSTER_COMPONENT_ID)
                .map_err(|err| err.to_string())?
                .ok_or_else(|| "missing device roster".to_string())?;
            let roster = decode_device_roster_v1(&bytes)?;
            let suite = e
                .group_ciphersuite(device_group_id)
                .map_err(|err| err.to_string())?;
            Ok((roster, suite))
        }) else {
            return false;
        };
        if !roster.devices.contains_key(&self.primary_kp_slot) {
            return true;
        }
        let group_relays = self
            .extract_group_summary(device_group_id)
            .map(|g| g.relays)
            .unwrap_or_default();
        match inner_kind {
            KIND_PRIVATE_KP_REQUEST => {
                let Ok(req) = PrivateKeyPackageRequest::decode(&app_ev.content) else {
                    return true;
                };
                if req.to != self.primary_kp_slot
                    || !self.verify_device_group_sender(
                        device_group_id,
                        &roster,
                        epoch,
                        sender_leaf_index,
                        &req.from,
                    )
                {
                    return true;
                }
                let Ok(suite) = Ciphersuite::try_from(req.ciphersuite) else {
                    return true;
                };
                let issued_count = self
                    .engine_mut()
                    .and_then(|e| {
                        e.issue_private_key_packages_for_ciphersuite(
                            &req.from,
                            req.want as usize,
                            Some(message_id),
                            now_secs,
                            suite,
                        )
                        .map_err(|err| err.to_string())
                    })
                    .unwrap_or(0);
                if issued_count == 0 {
                    return true;
                }
                let Ok(all_issued) = self
                    .engine()
                    .and_then(|e| e.issued_private_key_packages().map_err(|err| err.to_string()))
                else {
                    return true;
                };
                let unqueued: Vec<_> = all_issued
                    .into_iter()
                    .filter(|r| {
                        r.recipient_slot == req.from
                            && !r.hand_off_queued
                            && r.not_after > now_secs
                            && cgka_engine::private_key_packages::private_key_package_ciphersuite_id(
                                &r.key_package,
                            ) == Some(req.ciphersuite)
                    })
                    .collect();
                if unqueued.is_empty() {
                    return true;
                }
                let batches = partition_hand_off_batches(&unqueued, |r| r.key_package.len());
                let mut queued_refs = Vec::new();
                for batch in batches {
                    let hand_off = PrivateKeyPackageHandOff {
                        from: self.primary_kp_slot,
                        to: req.from,
                        key_packages: batch
                            .iter()
                            .map(|r| {
                                KeyPackage::new(r.key_package.clone())
                                    .with_protocol_profile(ProtocolProfile::Current)
                            })
                            .collect(),
                    };
                    let Ok(encoded) = hand_off.encode() else {
                        continue;
                    };
                    let inner_ev = MarmotAppEvent::new(
                        self.pubkey_hex.clone(),
                        now_secs,
                        u64::from(KIND_PRIVATE_KP_HANDOFF),
                        Vec::new(),
                        BASE64_STANDARD.encode(&encoded),
                    );
                    let Ok(payload) = inner_ev.encode() else {
                        continue;
                    };
                    if let Ok(SendResult::ApplicationMessage { msg, .. }) =
                        self.engine_mut().and_then(|e| {
                            e.send(SendIntent::AppMessage {
                                group_id: device_group_id.clone(),
                                payload,
                                expected_epoch: None,
                                only_to_members: None,
                            })
                            .map_err(|err| err.to_string())
                        })
                        && let Ok(outer_ev) = transport_message_to_nostr_event(&msg)
                    {
                        effects
                            .auto_app_messages
                            .push((outer_ev, group_relays.clone()));
                        for rec in batch {
                            queued_refs.push(rec.key_package_ref.clone());
                        }
                    }
                }
                if !queued_refs.is_empty()
                    && let Ok(engine) = self.engine_mut()
                {
                    let _ = engine.set_private_key_package_hand_offs_queued(&queued_refs, true);
                }
                true
            }
            KIND_PRIVATE_KP_HANDOFF => {
                let Ok(raw) = BASE64_STANDARD.decode(app_ev.content.as_bytes()) else {
                    return true;
                };
                let Ok(hand_off) = PrivateKeyPackageHandOff::decode(&raw) else {
                    return true;
                };
                if hand_off.to != self.primary_kp_slot
                    || !self.verify_device_group_sender(
                        device_group_id,
                        &roster,
                        epoch,
                        sender_leaf_index,
                        &hand_off.from,
                    )
                {
                    return true;
                }
                let account_id = MemberId::new(self.pubkey.to_bytes().to_vec());
                let mut valid_items = Vec::new();
                for kp in &hand_off.key_packages {
                    if let Ok(meta) = validate_received_private_key_package_for_ciphersuite(
                        kp,
                        &account_id,
                        &roster,
                        &hand_off.from,
                        now_secs,
                        dg_suite,
                    ) {
                        valid_items.push(StoredSiblingKeyPackage {
                            ciphersuite: meta.ciphersuite,
                            kp_ref_hex: meta.key_package_ref_hex,
                            key_package_bytes: kp.bytes().to_vec(),
                            not_after: meta.not_after,
                        });
                    }
                }
                if !valid_items.is_empty() {
                    let _ = self.storage.store_received_sibling_key_packages(
                        &hex::encode(hand_off.from),
                        valid_items,
                        now_secs,
                    );
                }
                true
            }
            KIND_SIBLING_WELCOME => {
                let Ok(raw) = BASE64_STANDARD.decode(app_ev.content.as_bytes()) else {
                    return true;
                };
                let Ok(sw) = SiblingWelcome::decode(&raw) else {
                    return true;
                };
                if sw.to != self.primary_kp_slot
                    || !self.verify_device_group_sender(
                        device_group_id,
                        &roster,
                        epoch,
                        sender_leaf_index,
                        &sw.from,
                    )
                {
                    return true;
                }
                if !valid_sibling_welcome_relays(&sw.relays) {
                    return true;
                }
                let kp_issued_to_sender = self
                    .engine()
                    .ok()
                    .and_then(|e| e.issued_private_key_packages().ok())
                    .is_some_and(|issued| {
                        issued.iter().any(|rec| {
                            rec.key_package_ref == sw.key_package_ref
                                && rec.recipient_slot == sw.from
                        })
                    });
                if !kp_issued_to_sender {
                    return true;
                }
                let message_id_hex = hex::encode(message_id.as_slice());

                // External ratchet-tree (`0xF2E1`) sibling Welcome: inspect
                // non-consumingly and either stash as `Held` or queue unauth
                // Blossom fetch on the host before calling
                // `join_sibling_welcome_with_ratchet_tree`.
                if let Some(rt_ref) = sw.ratchet_tree.clone() {
                    if rt_ref.validate().is_err() || now_secs >= rt_ref.available_until {
                        return true;
                    }
                    let inspection = match self.engine().and_then(|e| {
                        e.inspect_sibling_welcome_for_ratchet_tree_fetch(
                            message_id,
                            &sw,
                            Some(MdkTimestamp(app_ev.created_at)),
                        )
                        .map_err(|err| err.to_string())
                    }) {
                        Ok(insp) => insp,
                        Err(_) => return false,
                    };
                    match inspection {
                        RatchetTreeFetchInspection::Ready { .. } => {
                            let stashed = self
                                .storage
                                .put_stashed_sibling_welcome(StoredStashedSiblingWelcome {
                                    message_id_hex: message_id_hex.clone(),
                                    raw_content: raw,
                                    created_at: app_ev.created_at,
                                    received_at: now_secs,
                                    held_group_id_hex: None,
                                })
                                .is_ok();
                            if stashed {
                                let urls: Vec<String> = rt_ref
                                    .locators
                                    .iter()
                                    .map(|loc| loc.value.clone())
                                    .collect();
                                if !effects
                                    .pending_sibling_ratchet_tree_joins
                                    .iter()
                                    .any(|p| p.message_id_hex == message_id_hex)
                                {
                                    effects.pending_sibling_ratchet_tree_joins.push(
                                        MarmotPendingSiblingRatchetTreeJoin {
                                            message_id_hex,
                                            ratchet_tree_urls: urls,
                                            ratchet_tree_sha256_hex: hex::encode(
                                                rt_ref.blob_sha256,
                                            ),
                                        },
                                    );
                                }
                            }
                            return stashed;
                        }
                        RatchetTreeFetchInspection::SiblingHeld { group_id } => {
                            return self
                                .storage
                                .put_stashed_sibling_welcome(StoredStashedSiblingWelcome {
                                    message_id_hex,
                                    raw_content: raw,
                                    created_at: app_ev.created_at,
                                    received_at: now_secs,
                                    held_group_id_hex: Some(hex::encode(group_id.as_slice())),
                                })
                                .is_ok();
                        }
                        RatchetTreeFetchInspection::AlreadyProcessed { .. }
                        | RatchetTreeFetchInspection::Rejected(_) => return true,
                    }
                }

                // Inline ratchet-tree sibling Welcome.
                match self.engine_mut().and_then(|e| {
                    e.join_sibling_welcome(
                        message_id,
                        &sw,
                        Some(MdkTimestamp(app_ev.created_at)),
                    )
                    .map_err(|err| err.to_string())
                }) {
                    Ok(SiblingWelcomeJoin::Settled(_)) => {
                        self.drain_nested_sibling_join_events(effects);
                        true
                    }
                    Ok(SiblingWelcomeJoin::Held { group_id }) => self
                        .storage
                        .put_stashed_sibling_welcome(StoredStashedSiblingWelcome {
                            message_id_hex,
                            raw_content: raw,
                            created_at: app_ev.created_at,
                            received_at: now_secs,
                            held_group_id_hex: Some(hex::encode(group_id.as_slice())),
                        })
                        .is_ok(),
                    Err(_) => self
                        .storage
                        .put_stashed_sibling_welcome(StoredStashedSiblingWelcome {
                            message_id_hex,
                            raw_content: raw,
                            created_at: app_ev.created_at,
                            received_at: now_secs,
                            held_group_id_hex: None,
                        })
                        .is_ok(),
                }
            }
            _ => true,
        }
    }

    fn drain_nested_sibling_join_events(&mut self, effects: &mut MarmotDrainedEffects) {
        if let Ok(engine) = self.engine_mut() {
            for nested in engine.drain_events() {
                if let GroupEvent::GroupJoined {
                    group_id,
                    via_welcome,
                    ..
                } = nested
                {
                    let gid_hex = hex::encode(group_id.as_slice());
                    if !effects.joined_group_ids.contains(&gid_hex) {
                        effects.joined_group_ids.push(gid_hex);
                    }
                    let wid_hex = hex::encode(via_welcome.as_slice());
                    if !effects.pending_app_event_ids.contains(&wid_hex) {
                        effects.pending_app_event_ids.push(wid_hex);
                    }
                }
            }
        }
    }

    /// Retry durable stashed `kind 461` sibling Welcomes (`Held` waiting for an
    /// active chat copy to become removed/unrecoverable, or awaiting `0xF2E1`
    /// ratchet-tree blob fetch).
    fn retry_stashed_sibling_welcomes(
        &mut self,
        now_secs: u64,
        effects: &mut MarmotDrainedEffects,
    ) {
        let Ok(stashed) = self.storage.list_stashed_sibling_welcomes() else {
            return;
        };
        if stashed.is_empty() {
            return;
        }
        let issued = self
            .engine()
            .and_then(|e| e.issued_private_key_packages().map_err(|err| err.to_string()))
            .unwrap_or_default();

        for mut record in stashed {
            let (Ok(sw), Ok(carrier_bytes)) = (
                SiblingWelcome::decode(&record.raw_content),
                hex::decode(&record.message_id_hex),
            ) else {
                let _ = self
                    .storage
                    .remove_stashed_sibling_welcome(&record.message_id_hex);
                continue;
            };
            let carrier_id = MessageId::new(carrier_bytes);
            // Join only while the carrier message is still delivered (`Processed`).
            match self.storage.get_message(&carrier_id) {
                Ok(msg) if msg.state == MessageState::Processed => {}
                Ok(_) | Err(StorageError::NotFound) => {
                    let _ = self
                        .storage
                        .remove_stashed_sibling_welcome(&record.message_id_hex);
                    continue;
                }
                Err(_) => continue,
            }

            if let Some(ref held_gid_hex) = record.held_group_id_hex {
                let kp_held = issued.iter().any(|rec| {
                    rec.key_package_ref == sw.key_package_ref
                        && rec.recipient_slot == sw.from
                        && now_secs < rec.not_after
                });
                let Ok(held_gid_bytes) = hex::decode(held_gid_hex) else {
                    let _ = self
                        .storage
                        .remove_stashed_sibling_welcome(&record.message_id_hex);
                    continue;
                };
                let held_gid = GroupId::new(held_gid_bytes);
                if !kp_held || self.storage.is_group_forgotten(&held_gid).unwrap_or(false) {
                    let _ = self
                        .storage
                        .remove_stashed_sibling_welcome(&record.message_id_hex);
                    continue;
                }
                match self.storage.get_group(&held_gid) {
                    Ok(g) if g.disbanded.is_some() => {
                        let _ = self
                            .storage
                            .remove_stashed_sibling_welcome(&record.message_id_hex);
                        continue;
                    }
                    Ok(g) if g.removed || g.unrecoverable => {}
                    Ok(_) | Err(_) => continue,
                }
            }

            if let Some(rt_ref) = sw.ratchet_tree.clone() {
                if rt_ref.validate().is_err() || now_secs >= rt_ref.available_until {
                    let _ = self
                        .storage
                        .remove_stashed_sibling_welcome(&record.message_id_hex);
                    continue;
                }
                match self.engine().and_then(|e| {
                    e.inspect_sibling_welcome_for_ratchet_tree_fetch(
                        &carrier_id,
                        &sw,
                        Some(MdkTimestamp(record.created_at)),
                    )
                    .map_err(|err| err.to_string())
                }) {
                    Ok(RatchetTreeFetchInspection::Ready { .. }) => {
                        if record.held_group_id_hex.is_some() {
                            record.held_group_id_hex = None;
                            let _ = self.storage.put_stashed_sibling_welcome(record.clone());
                        }
                        if !effects
                            .pending_sibling_ratchet_tree_joins
                            .iter()
                            .any(|p| p.message_id_hex == record.message_id_hex)
                        {
                            effects.pending_sibling_ratchet_tree_joins.push(
                                MarmotPendingSiblingRatchetTreeJoin {
                                    message_id_hex: record.message_id_hex,
                                    ratchet_tree_urls: rt_ref
                                        .locators
                                        .iter()
                                        .map(|l| l.value.clone())
                                        .collect(),
                                    ratchet_tree_sha256_hex: hex::encode(rt_ref.blob_sha256),
                                },
                            );
                        }
                    }
                    Ok(RatchetTreeFetchInspection::SiblingHeld { group_id }) => {
                        record.held_group_id_hex = Some(hex::encode(group_id.as_slice()));
                        let _ = self.storage.put_stashed_sibling_welcome(record);
                    }
                    Ok(
                        RatchetTreeFetchInspection::AlreadyProcessed { .. }
                        | RatchetTreeFetchInspection::Rejected(_),
                    ) => {
                        let _ = self
                            .storage
                            .remove_stashed_sibling_welcome(&record.message_id_hex);
                    }
                    Err(_) => {}
                }
                continue;
            }

            match self.engine_mut().and_then(|e| {
                e.join_sibling_welcome(
                    &carrier_id,
                    &sw,
                    Some(MdkTimestamp(record.created_at)),
                )
                .map_err(|err| err.to_string())
            }) {
                Ok(SiblingWelcomeJoin::Settled(_)) => {
                    let _ = self
                        .storage
                        .remove_stashed_sibling_welcome(&record.message_id_hex);
                    self.drain_nested_sibling_join_events(effects);
                }
                Ok(SiblingWelcomeJoin::Held { group_id }) => {
                    record.held_group_id_hex = Some(hex::encode(group_id.as_slice()));
                    let _ = self.storage.put_stashed_sibling_welcome(record);
                }
                Err(_) => {}
            }
        }
    }

    /// Complete a stashed `0xF2E1` external ratchet-tree sibling Welcome join
    /// once the host fetches the encrypted ratchet-tree blob unauthenticated.
    pub fn complete_sibling_ratchet_tree_join(
        &mut self,
        message_id_hex: &str,
        ratchet_tree_blob_b64: &str,
    ) -> Result<MarmotMutationResult, String> {
        let normalized = message_id_hex.trim().to_ascii_lowercase();
        let Some(mut stashed) = self
            .storage
            .get_stashed_sibling_welcome(&normalized)
            .map_err(|e| format!("failed reading stashed sibling Welcome: {e}"))?
        else {
            return Ok(MarmotMutationResult {
                identity_pubkey_hex: self.pubkey_hex.clone(),
                groups: None,
                pending_welcomes: None,
                partition_ops: Vec::new(),
                effects: MarmotDrainedEffects::default(),
            });
        };
        let carrier_bytes = hex::decode(&stashed.message_id_hex)
            .map_err(|e| format!("invalid stashed sibling message_id_hex: {e}"))?;
        let carrier_id = MessageId::new(carrier_bytes);

        match self.storage.get_message(&carrier_id) {
            Ok(msg) if msg.state == MessageState::Processed => {}
            Ok(_) | Err(StorageError::NotFound) => {
                let _ = self.storage.remove_stashed_sibling_welcome(&normalized);
                let partition_ops = self
                    .storage
                    .take_dirty_partition_ops()
                    .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
                return Ok(MarmotMutationResult {
                    identity_pubkey_hex: self.pubkey_hex.clone(),
                    groups: None,
                    pending_welcomes: None,
                    partition_ops,
                    effects: MarmotDrainedEffects::default(),
                });
            }
            Err(e) => return Err(format!("failed checking sibling Welcome carrier: {e}")),
        }

        let sw = SiblingWelcome::decode(&stashed.raw_content)
            .map_err(|e| format!("invalid stashed SiblingWelcome payload: {e}"))?;
        let rt_ref = sw
            .ratchet_tree
            .clone()
            .ok_or_else(|| "stashed SiblingWelcome missing 0xF2E1 ratchet_tree".to_string())?;
        let inspection = self
            .engine()?
            .inspect_sibling_welcome_for_ratchet_tree_fetch(
                &carrier_id,
                &sw,
                Some(MdkTimestamp(stashed.created_at)),
            )
            .map_err(|e| format!("inspect_sibling_welcome_for_ratchet_tree_fetch failed: {e}"))?;
        let tree_key = match inspection {
            RatchetTreeFetchInspection::Ready { tree_key, .. } => tree_key,
            RatchetTreeFetchInspection::SiblingHeld { group_id } => {
                stashed.held_group_id_hex = Some(hex::encode(group_id.as_slice()));
                let _ = self.storage.put_stashed_sibling_welcome(stashed);
                let partition_ops = self
                    .storage
                    .take_dirty_partition_ops()
                    .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
                return Ok(MarmotMutationResult {
                    identity_pubkey_hex: self.pubkey_hex.clone(),
                    groups: None,
                    pending_welcomes: None,
                    partition_ops,
                    effects: MarmotDrainedEffects::default(),
                });
            }
            RatchetTreeFetchInspection::AlreadyProcessed { .. }
            | RatchetTreeFetchInspection::Rejected(_) => {
                let _ = self.storage.remove_stashed_sibling_welcome(&normalized);
                let partition_ops = self
                    .storage
                    .take_dirty_partition_ops()
                    .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
                return Ok(MarmotMutationResult {
                    identity_pubkey_hex: self.pubkey_hex.clone(),
                    groups: None,
                    pending_welcomes: None,
                    partition_ops,
                    effects: MarmotDrainedEffects::default(),
                });
            }
        };

        let blob_bytes = BASE64_STANDARD
            .decode(ratchet_tree_blob_b64.as_bytes())
            .map_err(|e| format!("invalid sibling ratchet_tree_blob_b64: {e}"))?;
        let tree_tls = decrypt_and_verify_ratchet_tree_blob(&blob_bytes, &rt_ref, &tree_key)
            .map_err(|e| format!("sibling ratchet-tree blob verification failed: {e}"))?;

        let joined = self
            .engine_mut()?
            .join_sibling_welcome_with_ratchet_tree(
                &carrier_id,
                &sw,
                Some(MdkTimestamp(stashed.created_at)),
                Some(&tree_tls),
            )
            .map_err(|e| format!("join_sibling_welcome_with_ratchet_tree failed: {e}"))?;

        match joined {
            SiblingWelcomeJoin::Held { group_id } => {
                stashed.held_group_id_hex = Some(hex::encode(group_id.as_slice()));
                let _ = self.storage.put_stashed_sibling_welcome(stashed);
            }
            SiblingWelcomeJoin::Settled(_) => {
                let _ = self.storage.remove_stashed_sibling_welcome(&normalized);
            }
        }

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

    pub fn mark_sibling_welcome_delivered(
        &mut self,
        owed_id_hex: &str,
        carrier_hex: &str,
    ) -> Result<Vec<StoragePartitionOp>, String> {
        let owed_id = MessageId::new(
            hex::decode(owed_id_hex.trim())
                .map_err(|e| format!("invalid owed_id_hex `{owed_id_hex}`: {e}"))?,
        );
        let carrier = hex::decode(carrier_hex.trim())
            .map_err(|e| format!("invalid carrier_hex `{carrier_hex}`: {e}"))?;
        self.in_flight_sibling_welcome_carriers.remove(&carrier);
        self.engine()?
            .sibling_welcome_delivered(&owed_id, &carrier)
            .map_err(|e| format!("sibling_welcome_delivered failed: {e}"))?;
        self.storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))
    }

    pub fn mark_sibling_welcome_send_failed(
        &mut self,
        owed_id_hex: &str,
        carrier_hex: &str,
    ) -> Result<Vec<StoragePartitionOp>, String> {
        let owed_id = MessageId::new(
            hex::decode(owed_id_hex.trim())
                .map_err(|e| format!("invalid owed_id_hex `{owed_id_hex}`: {e}"))?,
        );
        let carrier = hex::decode(carrier_hex.trim())
            .map_err(|e| format!("invalid carrier_hex `{carrier_hex}`: {e}"))?;
        self.in_flight_sibling_welcome_carriers.remove(&carrier);
        self.engine()?
            .sibling_welcome_send_failed(&owed_id, &carrier)
            .map_err(|e| format!("sibling_welcome_send_failed failed: {e}"))?;
        self.storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))
    }

    fn flush_owed_sibling_welcomes(&mut self, now_secs: u64, effects: &mut MarmotDrainedEffects) {
        let Ok(Some(device_group_id)) = self.storage.trusted_device_group_id() else {
            return;
        };
        let Ok(owed_list) = self.engine().and_then(|e| {
            e.owed_sibling_welcomes(MdkTimestamp(now_secs))
                .map_err(|err| err.to_string())
        }) else {
            return;
        };
        if owed_list.is_empty() {
            return;
        }
        let Ok(dg_record) = self.storage.get_group(&device_group_id) else {
            return;
        };
        let Ok(pin) = self.engine().and_then(|e| {
            let base_pin = e
                .epoch_pin(&device_group_id)
                .map_err(|err| err.to_string())?;
            Ok(EpochPin {
                epoch: dg_record.epoch,
                ..base_pin
            })
        }) else {
            return;
        };
        let group_relays = self
            .extract_group_summary(&device_group_id)
            .map(|g| g.relays)
            .unwrap_or_default();
        for owed in owed_list {
            if let Some(existing_carrier) = &owed.carrier {
                if self
                    .in_flight_sibling_welcome_carriers
                    .contains(existing_carrier)
                {
                    continue;
                }
                // Recover orphaned carrier left behind by a previous crashed or
                // interrupted session so the sibling Welcome is not stuck forever.
                let cleared = self
                    .engine()
                    .and_then(|e| {
                        e.sibling_welcome_send_failed(&owed.id, existing_carrier)
                            .map_err(|err| err.to_string())
                    })
                    .unwrap_or(false);
                if !cleared {
                    continue;
                }
            }
            let inner_ev = MarmotAppEvent::new(
                self.pubkey_hex.clone(),
                now_secs,
                u64::from(KIND_SIBLING_WELCOME),
                Vec::new(),
                BASE64_STANDARD.encode(&owed.content),
            );
            let Ok(carrier_bytes) = hex::decode(&inner_ev.id) else {
                continue;
            };
            let Ok(payload) = inner_ev.encode() else {
                continue;
            };
            let carried = self
                .engine()
                .and_then(|e| {
                    e.carry_sibling_welcome(&owed.id, &carrier_bytes)
                        .map_err(|err| err.to_string())
                })
                .unwrap_or(false);
            if !carried {
                continue;
            }
            match self.engine_mut().and_then(|e| {
                e.send(SendIntent::AppMessage {
                    group_id: device_group_id.clone(),
                    payload,
                    expected_epoch: Some(pin),
                    only_to_members: None,
                })
                .map_err(|err| err.to_string())
            }) {
                Ok(SendResult::ApplicationMessage { msg, .. }) => {
                    if let Ok(outer_ev) = transport_message_to_nostr_event(&msg) {
                        let outer_event_id_hex = outer_ev.id.to_hex();
                        self.in_flight_sibling_welcome_carriers
                            .insert(carrier_bytes.clone());
                        effects
                            .auto_app_messages
                            .push((outer_ev, group_relays.clone()));
                        effects
                            .auto_sibling_welcome_carriers
                            .push(MarmotSiblingWelcomeCarrierRef {
                                outer_event_id_hex,
                                owed_id_hex: hex::encode(owed.id.as_slice()),
                                carrier_hex: hex::encode(&carrier_bytes),
                            });
                    } else if let Ok(engine) = self.engine() {
                        let _ = engine.sibling_welcome_send_failed(&owed.id, &carrier_bytes);
                    }
                }
                _ => {
                    if let Ok(engine) = self.engine() {
                        let _ = engine.sibling_welcome_send_failed(&owed.id, &carrier_bytes);
                    }
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Group lifecycle: create, invite, confirm, fail, leave, forget, metadata
    // -----------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn build_create_group_inputs(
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

        let (req, options, _) = Self::build_create_group_inputs(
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
        let (req, options, clean_blossom) = Self::build_create_group_inputs(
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
        let prepared = self
            .engine()?
            .prepare_founding_create_reference(req, options)
            .map_err(|e| format!("prepare_founding_create_reference failed: {e}"))?;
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
        let group_cs = u16::from(
            self.engine()?
                .group_ciphersuite(&gid)
                .map_err(|e| format!("cannot read group ciphersuite: {e}"))?,
        );
        let summary = self.extract_group_summary(&gid)?;
        let group_relays = summary.relays.clone();
        let blossom_endpoints = summary.blossom_endpoints.clone();
        let key_packages =
            Self::parse_peer_key_package_events(candidates, deletion_events, Some(group_cs), now_secs)?;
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
                self.staged_external_invite_welcomes
                    .insert(pending.as_u64(), raw_welcomes);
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
            .staged_external_invite_welcomes
            .remove(&pending_ref)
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
        self.staged_external_invite_welcomes.remove(&pending_ref);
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
                    media_secret_hex,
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
        let _ = self.storage.remove_pending_ratchet_tree_welcome(&normalized);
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
        let clock: Arc<dyn WallClock> = Arc::new(PinnableWallClock::pinned(now_secs));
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
                            let relays = extract_relays_from_rumor_json(rumor_json);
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
                                relays,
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
                                is_rejoin: self.storage.get_group(&group_id).is_ok(),
                                created_at: now_secs,
                            };
                            let persisted = StoredPendingRatchetTreeWelcome {
                                welcome_id_hex: welcome_id_hex.clone(),
                                gift_wrap_json: gift_wrap_json.to_string(),
                                seal_json: seal_json.to_string(),
                                rumor_json: rumor_json.to_string(),
                                tree_key: *tree_key.as_bytes(),
                                reference: rt_ref.clone(),
                                info: info.clone(),
                            };
                            let _ = self.storage.put_pending_ratchet_tree_welcome(persisted);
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
                            let partition_ops = self
                                .storage
                                .take_dirty_partition_ops()
                                .unwrap_or_default();
                            return Ok(MarmotInboxIngestResult {
                                outcome: "needs_ratchet_tree_fetch".to_string(),
                                welcome: Some(info),
                                auto_joined_group: None,
                                groups: None,
                                pending_welcomes: self.list_pending_welcomes(),
                                partition_ops,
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
                for joined_hex in &effects.joined_group_ids {
                    if let Ok(joined_gid) = parse_group_id(joined_hex) {
                        self.activate_joined_device_group_if_needed(&joined_gid);
                    }
                }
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

    pub fn load_stored_rejoin_welcome(
        &self,
        welcome_id_hex: &str,
    ) -> Result<(String, String, String), String> {
        let normalized = welcome_id_hex.trim().to_ascii_lowercase();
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
        let gift_wrap_json = transport_message_to_nostr_event(&msg)?.as_json();
        let token_b64 = BASE64_STANDARD.encode(&rejoin.local_state_token);
        Ok((normalized, gift_wrap_json, token_b64))
    }

    /// Inspect an unwrapped stored rejoin Welcome using
    /// `Engine::inspect_rejoin_welcome_for_ratchet_tree_fetch` so the host can
    /// fetch any `0xF2E1` external ratchet-tree blob before confirming rejoin.
    pub fn inspect_rejoin_welcome_ratchet_tree(
        &self,
        welcome_id_hex: &str,
        rejoin_unwrapped: MarmotRejoinUnwrapped,
    ) -> Result<(bool, Vec<String>, Option<String>), String> {
        let normalized = welcome_id_hex.trim().to_ascii_lowercase();
        let wid_bytes = hex::decode(&normalized)
            .map_err(|e| format!("invalid welcome_id_hex `{normalized}`: {e}"))?;
        let wid = MessageId::new(wid_bytes);
        let token_bytes = BASE64_STANDARD
            .decode(rejoin_unwrapped.local_state_token_b64.as_bytes())
            .map_err(|e| format!("invalid local_state_token_b64: {e}"))?;
        let stored_msg = self
            .engine()?
            .stored_welcome(&wid, &token_bytes)
            .map_err(|e| format!("stored_welcome failed: {e}"))?;
        let gift_wrap = Event::from_json(&rejoin_unwrapped.gift_wrap_json)
            .map_err(|e| format!("invalid rejoin gift_wrap_json: {e}"))?;
        let seal_content = Event::from_json(&rejoin_unwrapped.seal_json)
            .ok()
            .map(|ev| ev.content);
        let pre_signer = Arc::new(PreDecryptedMarmotSigner::for_gift_wrap(
            self.pubkey,
            gift_wrap.content.clone(),
            rejoin_unwrapped.seal_json,
            seal_content,
            rejoin_unwrapped.rumor_json,
        ));
        let clock: Arc<dyn WallClock> =
            Arc::new(PinnableWallClock::pinned(self.last_known_now_secs));
        let sealer = NostrInboxSealer::new(pre_signer, clock)
            .with_welcome_wrap_key_source(Arc::new(self.storage.clone()))
            .with_welcome_receive_policy(WelcomeReceivePolicy::Transitional);
        let opened = futures::executor::block_on(sealer.open_account_gift_wrap(&stored_msg))
            .map_err(|e| format!("MDK open_account_gift_wrap for rejoin inspect failed: {e}"))?;
        let peeled = match opened {
            AccountGiftWrap::Welcome(peeled, _) => *peeled,
            _ => return Err("stored rejoin gift wrap did not unseal as a Welcome".to_string()),
        };
        let rt_ref_opt = match &peeled.content {
            PeeledContent::Welcome {
                ratchet_tree_reference,
                ..
            } => ratchet_tree_reference.clone(),
            _ => None,
        };
        let Some(rt_ref) = rt_ref_opt else {
            return Ok((false, Vec::new(), None));
        };
        let inspection = self
            .engine()?
            .inspect_rejoin_welcome_for_ratchet_tree_fetch(&stored_msg, &peeled)
            .map_err(|e| format!("inspect_rejoin_welcome_for_ratchet_tree_fetch failed: {e}"))?;
        match inspection {
            RatchetTreeFetchInspection::Ready { .. } => {
                let urls: Vec<String> = rt_ref
                    .locators
                    .iter()
                    .map(|loc| loc.value.clone())
                    .collect();
                Ok((true, urls, Some(hex::encode(rt_ref.blob_sha256))))
            }
            other => Err(format!(
                "rejoin external ratchet-tree Welcome not ready: {other:?}"
            )),
        }
    }

    pub fn accept_pending_welcome(
        &mut self,
        welcome_id_hex: &str,
        ratchet_tree_blob_b64: Option<String>,
        rejoin_unwrapped: Option<MarmotRejoinUnwrapped>,
    ) -> Result<MarmotGroupMutationResult, String> {
        let normalized = welcome_id_hex.trim().to_ascii_lowercase();

        // Case 1: External ratchet-tree Welcome staged in memory OR persisted in
        // `AccountPartition` across page reloads / worker restarts. Keep both
        // intact until `join_welcome_with_ratchet_tree` succeeds so transient
        // fetch/decrypt errors never destroy the invitation.
        let pending_rt_opt = if let Some(cached) = self.pending_ratchet_tree_welcomes.get(&normalized).cloned() {
            Some(cached)
        } else if let Ok(Some(stored)) = self.storage.get_pending_ratchet_tree_welcome(&normalized) {
            let gift_wrap = Event::from_json(&stored.gift_wrap_json)
                .map_err(|e| format!("invalid persisted 0xF2E1 gift_wrap_json: {e}"))?;
            let seal_content = Event::from_json(&stored.seal_json).ok().map(|ev| ev.content);
            let msg = nostr_event_to_transport_message(&gift_wrap)?;
            let pre_signer = Arc::new(PreDecryptedMarmotSigner::for_gift_wrap(
                self.pubkey,
                gift_wrap.content.clone(),
                stored.seal_json.clone(),
                seal_content,
                stored.rumor_json.clone(),
            ));
            let clock: Arc<dyn WallClock> =
                Arc::new(PinnableWallClock::pinned(self.last_known_now_secs));
            let sealer = NostrInboxSealer::new(pre_signer, clock)
                .with_welcome_wrap_key_source(Arc::new(self.storage.clone()))
                .with_welcome_receive_policy(WelcomeReceivePolicy::Transitional);
            let opened = futures::executor::block_on(sealer.open_account_gift_wrap(&msg))
                .map_err(|e| format!("re-opening persisted 0xF2E1 Welcome failed: {e}"))?;
            let peeled = match opened {
                AccountGiftWrap::Welcome(peeled, _) => *peeled,
                _ => {
                    return Err(
                        "persisted 0xF2E1 gift wrap did not unseal as a Welcome".to_string()
                    );
                }
            };
            Some(PendingRatchetTreeWelcome {
                msg,
                peeled,
                tree_key: RatchetTreeBlobKey::from_bytes(stored.tree_key),
                reference: stored.reference.clone(),
                info: stored.info.clone(),
            })
        } else {
            None
        };

        if let Some(pending) = pending_rt_opt {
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

            let join_res = self.engine_mut()?.join_welcome_with_ratchet_tree(
                pending.msg.clone(),
                pending.peeled.clone(),
                Some(&tree_tls),
            );
            let gid = match join_res {
                Ok(gid) => gid,
                Err(EngineError::InvalidTransition(ref t))
                    if t.from == "ActiveMember" && t.to == "JoinWelcome" =>
                {
                    // Explicit user acceptance of a `0xF2E1` Welcome targeting an
                    // existing group: MDK just recorded the rejoin offer token, so
                    // complete the consented rejoin immediately with the verified tree.
                    let token = self
                        .storage
                        .list_welcomes()
                        .map_err(|e| format!("failed listing rejoin offer: {e}"))?
                        .into_iter()
                        .find(|w| w.message_id == pending.msg.id)
                        .and_then(|w| w.rejoin.map(|r| r.local_state_token))
                        .ok_or_else(|| {
                            "rejoin confirmation required but stored offer missing".to_string()
                        })?;
                    self.engine_mut()?
                        .confirm_group_rejoin_with_ratchet_tree(
                            &pending.msg.id,
                            &token,
                            pending.peeled,
                            Some(&tree_tls),
                        )
                        .map_err(|e| format!("confirm_group_rejoin_with_ratchet_tree failed: {e}"))?
                }
                Err(e) => {
                    return Err(format!("join_welcome_with_ratchet_tree failed: {e}"));
                }
            };
            self.pending_ratchet_tree_welcomes.remove(&normalized);
            let _ = self.storage.remove_pending_ratchet_tree_welcome(&normalized);
            let _ = self.storage.mark_welcome_handled(normalized);
            self.activate_joined_device_group_if_needed(&gid);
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
        let unwrapped = rejoin_unwrapped.ok_or_else(|| {
            "rejoin welcome requires unwrapped gift-wrap material (call LoadStoredRejoinWelcome first)"
                .to_string()
        })?;
        let token_bytes = BASE64_STANDARD
            .decode(unwrapped.local_state_token_b64.as_bytes())
            .map_err(|e| format!("invalid local_state_token_b64: {e}"))?;
        if token_bytes != rejoin.local_state_token {
            return Err("rejoin local_state_token is stale; refresh pending welcomes".to_string());
        }
        // Re-verify the stored welcome matches the live branch token.
        let stored_msg = self
            .engine()?
            .stored_welcome(&wid, &token_bytes)
            .map_err(|e| format!("stored_welcome failed: {e}"))?;
        let gift_wrap = Event::from_json(&unwrapped.gift_wrap_json)
            .map_err(|e| format!("invalid rejoin gift_wrap_json: {e}"))?;
        let seal_content = Event::from_json(&unwrapped.seal_json)
            .ok()
            .map(|ev| ev.content);
        let pre_signer = Arc::new(PreDecryptedMarmotSigner::for_gift_wrap(
            self.pubkey,
            gift_wrap.content.clone(),
            unwrapped.seal_json,
            seal_content,
            unwrapped.rumor_json,
        ));
        let clock: Arc<dyn WallClock> =
            Arc::new(PinnableWallClock::pinned(self.last_known_now_secs));
        let sealer = NostrInboxSealer::new(pre_signer, clock)
            .with_welcome_wrap_key_source(Arc::new(self.storage.clone()))
            .with_welcome_receive_policy(WelcomeReceivePolicy::Transitional);
        let opened = futures::executor::block_on(sealer.open_account_gift_wrap(&stored_msg))
            .map_err(|e| format!("MDK open_account_gift_wrap for rejoin failed: {e}"))?;
        let peeled = match opened {
            AccountGiftWrap::Welcome(peeled, _) => *peeled,
            _ => return Err("stored rejoin gift wrap did not unseal as a Welcome".to_string()),
        };

        let tree_tls_opt = if let Some(blob_b64) = ratchet_tree_blob_b64 {
            let rt_ref = match &peeled.content {
                PeeledContent::Welcome {
                    ratchet_tree_reference: Some(rt),
                    ..
                } => rt.clone(),
                _ => {
                    return Err(
                        "ratchet_tree_blob_b64 provided for rejoin Welcome without 0xF2E1 reference"
                            .to_string(),
                    );
                }
            };
            let inspection = self
                .engine()?
                .inspect_rejoin_welcome_for_ratchet_tree_fetch(&stored_msg, &peeled)
                .map_err(|e| {
                    format!("rejoin inspect_rejoin_welcome_for_ratchet_tree_fetch failed: {e}")
                })?;
            let tree_key = match inspection {
                RatchetTreeFetchInspection::Ready { tree_key, .. } => tree_key,
                other => {
                    return Err(format!(
                        "rejoin external ratchet-tree Welcome not ready: {other:?}"
                    ));
                }
            };
            let blob_bytes = BASE64_STANDARD
                .decode(blob_b64.as_bytes())
                .map_err(|e| format!("invalid ratchet_tree_blob_b64: {e}"))?;
            Some(
                decrypt_and_verify_ratchet_tree_blob(&blob_bytes, &rt_ref, &tree_key)
                    .map_err(|e| format!("rejoin ratchet-tree blob verification failed: {e}"))?,
            )
        } else {
            None
        };

        let gid = self
            .engine_mut()?
            .confirm_group_rejoin_with_ratchet_tree(
                &wid,
                &token_bytes,
                peeled,
                tree_tls_opt.as_deref(),
            )
            .map_err(|e| format!("confirm_group_rejoin failed: {e}"))?;
        let _ = self.storage.mark_welcome_handled(normalized);
        self.activate_joined_device_group_if_needed(&gid);
        let summary = self.extract_group_summary(&gid)?;
        let effects = self.drain_effects(self.last_known_now_secs)?;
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
            self.last_group_activity_secs.insert(
                gid.as_slice().to_vec(),
                self.last_known_now_secs.max(event_ts),
            );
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
    ) -> Result<MarmotMutationResult, String> {
        let gid = parse_group_id(mls_group_id_hex)?;
        let recovered = self
            .engine_mut()?
            .retry_hydrate_quarantined_group(&gid)
            .map_err(|e| format!("retry_hydrate_quarantined_group failed: {e}"))?;
        if !recovered {
            return Err("Group hydration recovery requires a full session reopen".to_string());
        }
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

    /// Evaluate MDK-aligned periodic maintenance across all active groups:
    /// - Enrolls groups in `GroupMaintenanceState` (`MaintenanceStorage`) with
    ///   deterministic 24–36d periodic PCS rotation windows.
    /// - Enforces quiet window (>= 60s since last group activity / post-EOSE grace)
    ///   and group-size-scaled jitter (up to 15 minutes) so multi-member groups
    ///   never storm commits simultaneously on join or reconnect.
    /// - Reconciles `RatchetTreeCustodyStorage` and returns condemned outbound
    ///   `0xF2E1` blobs awaiting remote Blossom BUD-02 DELETE.
    pub fn run_maintenance_pass(
        &mut self,
        now_secs: u64,
    ) -> Result<MarmotMaintenancePlan, String> {
        const QUIET_WINDOW_SECS: u64 = 60;
        const PERIODIC_MIN_SECS: u64 = 24 * 24 * 60 * 60;
        const PERIODIC_SPAN_SECS: u64 = 12 * 24 * 60 * 60;
        const MAX_SIZE_JITTER_SECS: u64 = 15 * 60;

        self.last_known_now_secs = now_secs;
        let _ = self.engine()?.ratchet_tree_custody().reconcile(now_secs);

        let mut due_self_update_groups = Vec::new();
        let records = self.storage.list_group_records().unwrap_or_default();
        for record in records {
            if record.disbanded.is_some() || record.removed || record.unrecoverable {
                continue;
            }
            let gid = &record.id;
            let gid_hex = hex::encode(gid.as_slice());
            if self
                .engine()
                .ok()
                .is_some_and(|e| e.quarantined_groups().iter().any(|(q, _)| q == gid))
            {
                continue;
            }
            if matches!(
                self.engine().ok().and_then(|e| e.epoch_state(gid)),
                Some(EpochState::PendingPublish(_))
            ) {
                continue;
            }

            let member_count = self
                .engine()
                .ok()
                .and_then(|e| e.members(gid).ok())
                .map(|m| m.len())
                .unwrap_or(record.members.len())
                .max(1);
            let max_jitter = ((member_count as u64).saturating_mul(15)).min(MAX_SIZE_JITTER_SECS);
            let mut h = Sha256::new();
            h.update(b"marmot-maintenance-jitter-v1");
            h.update(self.pubkey_hex.as_bytes());
            h.update(gid.as_slice());
            let digest = h.finalize();
            let seed = u64::from_be_bytes(digest[..8].try_into().unwrap_or([0; 8]));
            let group_jitter_secs = if max_jitter > 0 {
                seed % (max_jitter + 1)
            } else {
                0
            };

            let mut state = self
                .storage
                .group_maintenance(gid)
                .ok()
                .flatten()
                .unwrap_or_else(|| GroupMaintenanceState {
                    group_id: gid.clone(),
                    enrolled_at: Some(MdkTimestamp(now_secs)),
                    periodic_enrolled: true,
                    last_own_leaf_rotation_at: None,
                    next_periodic_rotation_at: None,
                    leaf_refresh_due_at: None,
                    post_join_history: None,
                    reinit_request: None,
                    reinit_candidates: Vec::new(),
                    reinit_auto_upgrade: None,
                });

            let mut state_dirty = false;
            if state.enrolled_at.is_none() {
                state.enrolled_at = Some(MdkTimestamp(now_secs));
                state.periodic_enrolled = true;
                state_dirty = true;
            }
            if state.next_periodic_rotation_at.is_none() {
                let period = PERIODIC_MIN_SECS.saturating_add(seed % (PERIODIC_SPAN_SECS + 1));
                let anchor = state
                    .last_own_leaf_rotation_at
                    .or(state.enrolled_at)
                    .map(|t| t.0)
                    .unwrap_or(now_secs);
                state.next_periodic_rotation_at = Some(MdkTimestamp(anchor.saturating_add(period)));
                state_dirty = true;
            }
            if state_dirty {
                let _ = self.storage.put_group_maintenance(&state);
            }

            let last_act = self
                .last_group_activity_secs
                .get(gid.as_slice())
                .copied()
                .unwrap_or(0);
            let quiet_elapsed = now_secs.saturating_sub(last_act) >= QUIET_WINDOW_SECS;
            if !quiet_elapsed {
                continue;
            }

            let enrolled_at = state.enrolled_at.map(|t| t.0).unwrap_or(now_secs);
            let post_join_due = state.last_own_leaf_rotation_at.is_none()
                && record.join_epoch.0 > 0
                && now_secs >= enrolled_at.saturating_add(QUIET_WINDOW_SECS + group_jitter_secs);
            let periodic_due = state.periodic_enrolled
                && state
                    .next_periodic_rotation_at
                    .is_some_and(|due| now_secs >= due.0.saturating_add(group_jitter_secs));

            if post_join_due || periodic_due {
                due_self_update_groups.push(gid_hex);
            }
        }

        let condemned_ratchet_tree_blobs: Vec<MarmotCondemnedRatchetTreeBlob> = self
            .storage
            .list_outbound_ratchet_tree_blobs(None, Some(OutboundRatchetTreeBlobState::Condemned))
            .unwrap_or_default()
            .into_iter()
            .filter_map(|blob| {
                let locator_urls: Vec<String> = blob
                    .locators
                    .iter()
                    .map(|loc| loc.value.clone())
                    .collect();
                if locator_urls.is_empty() {
                    let _ = self
                        .storage
                        .delete_outbound_ratchet_tree_blob(&blob.blob_sha256);
                    return None;
                }
                Some(MarmotCondemnedRatchetTreeBlob {
                    blob_sha256_hex: hex::encode(blob.blob_sha256),
                    upload_secret_key_hex: hex::encode(blob.upload_secret_key),
                    locator_urls,
                })
            })
            .collect();

        let mut effects = self.drain_effects(now_secs)?;
        self.retry_stashed_sibling_welcomes(now_secs, &mut effects);
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;

        Ok(MarmotMaintenancePlan {
            due_self_update_groups,
            condemned_ratchet_tree_blobs,
            partition_ops,
            effects,
        })
    }

    pub fn mark_group_maintenance_rotated(
        &mut self,
        mls_group_id_hex: &str,
        now_secs: u64,
    ) -> Result<Vec<StoragePartitionOp>, String> {
        const PERIODIC_MIN_SECS: u64 = 24 * 24 * 60 * 60;
        const PERIODIC_SPAN_SECS: u64 = 12 * 24 * 60 * 60;
        let gid = parse_group_id(mls_group_id_hex)?;
        let mut h = Sha256::new();
        h.update(b"marmot-periodic-next-v1");
        h.update(gid.as_slice());
        h.update(now_secs.to_be_bytes());
        let digest = h.finalize();
        let seed = u64::from_be_bytes(digest[..8].try_into().unwrap_or([0; 8]));
        let period = PERIODIC_MIN_SECS.saturating_add(seed % (PERIODIC_SPAN_SECS + 1));

        let mut state = self
            .storage
            .group_maintenance(&gid)
            .ok()
            .flatten()
            .unwrap_or_else(|| GroupMaintenanceState {
                group_id: gid.clone(),
                enrolled_at: Some(MdkTimestamp(now_secs)),
                periodic_enrolled: true,
                last_own_leaf_rotation_at: None,
                next_periodic_rotation_at: None,
                leaf_refresh_due_at: None,
                post_join_history: None,
                reinit_request: None,
                reinit_candidates: Vec::new(),
                reinit_auto_upgrade: None,
            });
        state.periodic_enrolled = true;
        state.last_own_leaf_rotation_at = Some(MdkTimestamp(now_secs));
        state.next_periodic_rotation_at = Some(MdkTimestamp(now_secs.saturating_add(period)));
        self.storage
            .put_group_maintenance(&state)
            .map_err(|e| format!("failed saving GroupMaintenanceState: {e}"))?;
        self.storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))
    }

    pub fn mark_ratchet_tree_blob_deleted(
        &mut self,
        blob_sha256_hex: &str,
    ) -> Result<Vec<StoragePartitionOp>, String> {
        let sha = parse_hex_32("blob_sha256_hex", blob_sha256_hex)?;
        self.storage
            .delete_outbound_ratchet_tree_blob(&sha)
            .map_err(|e| format!("delete_outbound_ratchet_tree_blob failed: {e}"))?;
        self.storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))
    }

    pub fn get_group_sync_cursors(&self) -> Result<Vec<(String, String, u64)>, String> {
        self.storage
            .get_group_sync_cursors()
            .map_err(|e| format!("get_group_sync_cursors failed: {e}"))
    }

    pub fn update_group_sync_cursors(
        &mut self,
        updates: &[(String, String, u64)],
    ) -> Result<Vec<StoragePartitionOp>, String> {
        let changed = self
            .storage
            .update_group_sync_cursors(updates)
            .map_err(|e| format!("update_group_sync_cursors failed: {e}"))?;
        if !changed {
            return Ok(Vec::new());
        }
        self.storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))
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
        let plaintext =
            nostrblue_protocol::media_strip::strip_media_metadata(&raw_plaintext, &canonical);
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
            competing_requests: false,
            ready_to_link_group: false,
        };
        Ok((Some(status), Some(kind), Some(content), Vec::new()))
    }

    fn persist_device_group_welcome_expectation(
        &mut self,
        link: &marmot_pairing::ConfirmedLink,
        now_secs: u64,
    ) -> Result<Vec<StoragePartitionOp>, String> {
        let expectation = DeviceGroupWelcomeExpectation {
            group_id: link.device_group_id.clone(),
            sender_signature_key: link.welcome_sender_key.as_slice().to_vec(),
            key_package_ref: link.key_package_ref.as_slice().to_vec(),
            expires_at: now_secs.saturating_add(DEVICE_LINK_WELCOME_WINDOW_SECS),
        };
        self.engine_mut()?
            .expect_device_group_welcome(&expectation)
            .map_err(|e| format!("expect_device_group_welcome failed: {e}"))?;
        self.pending_pairing_device_group_id = Some(link.device_group_id.clone());
        self.storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting pairing expectation partition ops: {e}"))
    }

    fn withdraw_pending_device_group_expectation(&mut self) -> Vec<StoragePartitionOp> {
        if let Some(gid) = self.pending_pairing_device_group_id.take() {
            if let Ok(engine) = self.engine_mut() {
                let _ = engine.withdraw_device_group_welcome(&gid);
            }
            return self
                .storage
                .take_dirty_partition_ops()
                .unwrap_or_default();
        }
        Vec::new()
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

            let (phase, outbound, linked_for_expect, is_ended) = match ev {
                NewDeviceEvent::Reveal(reveal) => (
                    "comparing".to_string(),
                    Some(PairingMessage::Reveal(reveal)),
                    None,
                    false,
                ),
                NewDeviceEvent::PeerConfirmed => ("peer_confirmed".to_string(), None, None, false),
                NewDeviceEvent::Linked { confirm, link } => (
                    "linked".to_string(),
                    Some(PairingMessage::Confirm(confirm)),
                    Some(link),
                    false,
                ),
                NewDeviceEvent::Ended { cancel, .. } => (
                    "ended".to_string(),
                    cancel.map(PairingMessage::Cancel),
                    None,
                    true,
                ),
                NewDeviceEvent::Ignored(_) => return Ok((None, None, None, Vec::new())),
            };
            let partition_ops = if let Some(ref link) = linked_for_expect {
                // Persist `DeviceGroupWelcomeExpectation` BEFORE returning `Confirm (455)`.
                let ops = self.persist_device_group_welcome_expectation(link, now_secs)?;
                self.pairing_new = None;
                ops
            } else if is_ended {
                self.pairing_new = None;
                self.withdraw_pending_device_group_expectation()
            } else {
                Vec::new()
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
                    device_group_id_hex: linked_for_expect
                        .as_ref()
                        .map(|l| hex::encode(l.device_group_id.as_slice()))
                        .or(device_group_id_hex),
                    competing_requests: false,
                    ready_to_link_group: false,
                }),
                out_kind,
                out_content,
                partition_ops,
            ));
        }

        let account = AccountKey::new(self.pubkey.to_bytes());
        let own_slot = SlotId::new(self.primary_kp_slot);
        let existing = self
            .pairing_existing
            .get_or_insert_with(|| ExistingDevicePairing::new(account, own_slot));
        let ev = existing.receive(&msg, created_at, now_secs);

        match ev {
            ExistingDeviceEvent::Requested {
                session_id,
                competing,
            } => {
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
                    competing_requests: competing,
                    ready_to_link_group: false,
                };
                Ok((Some(status), None, None, Vec::new()))
            }
            ExistingDeviceEvent::CodeReady { session_id } => {
                self.active_existing_session_id = Some(session_id);
                let sas_emojis = existing
                    .code(&session_id, now_secs)
                    .map(Self::sas_to_dtos)
                    .unwrap_or_default();
                let competing = existing.competing_requests(now_secs);
                let status = MarmotPairingStatus {
                    session_id_hex: hex::encode(session_id.as_bytes()),
                    role: "existing_device".to_string(),
                    phase: "comparing".to_string(),
                    sas_emojis,
                    peer_key_package_event_id_hex: None,
                    peer_key_package_ref_hex: None,
                    peer_slot_hex: None,
                    device_group_id_hex: None,
                    competing_requests: competing,
                    ready_to_link_group: false,
                };
                Ok((Some(status), None, None, Vec::new()))
            }
            ExistingDeviceEvent::Linked(link) => {
                let own_slot_hex = hex::encode(self.primary_kp_slot);
                let peer_slot_hex = self
                    .pairing_peer_slot
                    .take()
                    .filter(|(sid, _)| *sid == link.session_id)
                    .map(|(_, slot)| slot)
                    .filter(|slot| !slot.eq_ignore_ascii_case(&own_slot_hex));
                let status = MarmotPairingStatus {
                    session_id_hex: hex::encode(link.session_id.as_bytes()),
                    role: "existing_device".to_string(),
                    phase: "linked".to_string(),
                    sas_emojis: Vec::new(),
                    peer_key_package_event_id_hex: Some(hex::encode(
                        link.key_package_event_id.as_bytes(),
                    )),
                    peer_key_package_ref_hex: Some(hex::encode(link.key_package_ref.as_slice())),
                    peer_slot_hex,
                    device_group_id_hex: Some(hex::encode(link.device_group_id.as_slice())),
                    competing_requests: false,
                    ready_to_link_group: true,
                };
                Ok((Some(status), None, None, Vec::new()))
            }
            ExistingDeviceEvent::Ended {
                session_id, cancel, ..
            } => {
                if self
                    .pairing_peer_slot
                    .as_ref()
                    .is_some_and(|(sid, _)| *sid == session_id)
                {
                    self.pairing_peer_slot = None;
                }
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
                    competing_requests: false,
                    ready_to_link_group: false,
                };
                Ok((Some(status), out_kind, out_content, Vec::new()))
            }
            ExistingDeviceEvent::Ignored(_) => Ok((None, None, None, Vec::new())),
        }
    }

    pub fn pairing_answer_existing_device(
        &mut self,
        kp_event_id_hex: &str,
        kp_ref_hex: &str,
        peer_kp_event: Option<Event>,
        now_secs: u64,
    ) -> Result<PairingStepOutcome, String> {
        self.last_known_now_secs = now_secs;
        let session_id = self
            .active_existing_session_id
            .ok_or_else(|| "no active pairing request to answer".to_string())?;

        // When the caller supplies the fetched kind-30443 event from relays,
        // verify its BIP-340 signature, account ownership, TLS KeyPackage, and
        // exact KeyPackageRef before answering the pairing request.
        let (verified_eid_hex, verified_ref_hex, peer_slot_hex) = if let Some(ev) = peer_kp_event {
            if ev.verify().is_err() {
                return Err("new device KeyPackage event failed BIP-340 signature check".to_string());
            }
            if !ev.pubkey.to_hex().eq_ignore_ascii_case(&self.pubkey_hex) {
                return Err("new device KeyPackage event belongs to a different account".to_string());
            }
            let (parsed, _, _) =
                Self::parse_valid_peer_candidates(std::slice::from_ref(&ev), &[], now_secs);
            let Some((_, meta, slot_id, _)) = parsed.into_iter().next() else {
                return Err("new device KeyPackage is invalid or expired".to_string());
            };
            if !meta.credential_identity_hex.eq_ignore_ascii_case(&self.pubkey_hex) {
                return Err("new device KeyPackage credential does not match account".to_string());
            }
            let suite = Ciphersuite::try_from(meta.ciphersuite)
                .map_err(|_| format!("unsupported KeyPackage ciphersuite 0x{:04x}", meta.ciphersuite))?;
            let parsed_peer_slot = parse_hex_32("peer_slot_hex", &slot_id)?;
            if parsed_peer_slot == self.primary_kp_slot {
                return Err(
                    "cannot pair a device with its own primary slot (peer_slot matches primary_kp_slot)"
                        .to_string(),
                );
            }
            self.pairing_peer_ciphersuite = Some(suite);
            (ev.id.to_hex(), meta.key_package_ref_hex, Some(slot_id.to_ascii_lowercase()))
        } else {
            self.pairing_peer_ciphersuite = None;
            (
                kp_event_id_hex.trim().to_ascii_lowercase(),
                kp_ref_hex.trim().to_ascii_lowercase(),
                None,
            )
        };

        let event_id = KeyPackageEventId::new(parse_hex_32("kp_event_id_hex", &verified_eid_hex)?);
        let kp_ref_bytes = hex::decode(&verified_ref_hex)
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
        self.pairing_peer_slot = peer_slot_hex
            .as_ref()
            .map(|slot| (session_id, slot.clone()));
        let msg = PairingMessage::Answer(answer);
        Ok((
            Some(MarmotPairingStatus {
                session_id_hex: hex::encode(session_id.as_bytes()),
                role: "existing_device".to_string(),
                phase: "answered".to_string(),
                sas_emojis: Vec::new(),
                peer_key_package_event_id_hex: Some(verified_eid_hex),
                peer_key_package_ref_hex: Some(verified_ref_hex),
                peer_slot_hex,
                device_group_id_hex: None,
                competing_requests: false,
                ready_to_link_group: false,
            }),
            Some(msg.kind()),
            Some(msg.to_content()),
            Vec::new(),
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
            let peer_slot_hex = new_dev
                .existing_device_slot()
                .map(|s| hex::encode(s.as_bytes()));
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
                            peer_slot_hex,
                            device_group_id_hex: None,
                            competing_requests: false,
                            ready_to_link_group: false,
                        }),
                        None,
                        None,
                        Vec::new(),
                    ));
                }
                NewDeviceConfirmation::Linked { confirm, link } => {
                    // Persist `DeviceGroupWelcomeExpectation` BEFORE publishing `Confirm (455)`.
                    let partition_ops =
                        self.persist_device_group_welcome_expectation(&link, now_secs)?;
                    self.pairing_new = None;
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
                            competing_requests: false,
                            ready_to_link_group: false,
                        }),
                        Some(msg.kind()),
                        Some(msg.to_content()),
                        partition_ops,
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
                if let Ok(Some(existing_dg)) = self.storage.trusted_device_group_id() {
                    existing_dg
                } else {
                    let mut random_gid = [0u8; 32];
                    getrandom::getrandom(&mut random_gid)
                        .map_err(|e| format!("entropy error creating device group id: {e}"))?;
                    GroupId::new(random_gid.to_vec())
                }
            }
        };
        // Resolve exact MLS signature key for the target device group's ciphersuite
        // (existing device group's suite or the verified peer KeyPackage's suite).
        let target_suite = self
            .engine()?
            .group_ciphersuite(&gid)
            .ok()
            .or(self.pairing_peer_ciphersuite)
            .unwrap_or(Ciphersuite::MLS_128_DHKEMX25519_AES128GCM_SHA256_Ed25519);
        let own_sig_bytes = self
            .engine()?
            .own_signature_key_for_ciphersuite(target_suite)
            .map_err(|e| format!("failed resolving own signature key for {target_suite:?}: {e}"))?;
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
                competing_requests: false,
                ready_to_link_group: false,
            }),
            Some(msg.kind()),
            Some(msg.to_content()),
            Vec::new(),
        ))
    }

    pub fn pairing_cancel(&mut self) -> Result<PairingStepOutcome, String> {
        let partition_ops = self.withdraw_pending_device_group_expectation();
        self.pairing_peer_ciphersuite = None;
        self.pairing_peer_slot = None;
        if let Some(mut new_dev) = self.pairing_new.take() {
            let cancel = new_dev.cancel().map(PairingMessage::Cancel);
            let (k, c) = match cancel {
                Some(m) => (Some(m.kind()), Some(m.to_content())),
                None => (None, None),
            };
            return Ok((None, k, c, partition_ops));
        }
        if let Some(session_id) = self.active_existing_session_id.take()
            && let Some(existing) = self.pairing_existing.as_mut()
        {
            let cancel = existing.cancel(&session_id).map(PairingMessage::Cancel);
            let (k, c) = match cancel {
                Some(m) => (Some(m.kind()), Some(m.to_content())),
                None => (None, None),
            };
            return Ok((None, k, c, partition_ops));
        }
        Ok((None, None, None, partition_ops))
    }

    /// Found the account's `0x800e` device group (with `CreateGroupOptions::chosen`
    /// and `FoundingLink`) or commit `SendIntent::LinkDevice` into an existing
    /// device group once SAS pairing reaches `Linked`.
    pub fn pairing_link_device_commit(
        &mut self,
        device_group_id_hex: &str,
        peer_kp_event: Event,
        peer_slot_hex: &str,
        relays: Vec<String>,
        now_secs: u64,
    ) -> Result<MarmotDeviceLinkResult, String> {
        self.last_known_now_secs = now_secs;
        let gid = parse_group_id(device_group_id_hex)?;
        if peer_kp_event.verify().is_err() {
            return Err("peer KeyPackage event failed BIP-340 signature verification".to_string());
        }
        if !peer_kp_event
            .pubkey
            .to_hex()
            .eq_ignore_ascii_case(&self.pubkey_hex)
        {
            return Err("peer KeyPackage event does not belong to this account".to_string());
        }
        let (parsed, _, _) = Self::parse_valid_peer_candidates(&[peer_kp_event], &[], now_secs);
        let Some((peer_kp, peer_meta, parsed_slot_id, _)) = parsed.into_iter().next() else {
            return Err("peer KeyPackage is invalid or expired".to_string());
        };
        let slot_hex = if peer_slot_hex.trim().is_empty() {
            parsed_slot_id
        } else {
            peer_slot_hex.trim().to_ascii_lowercase()
        };
        let peer_slot: DeviceSlotId = parse_hex_32("peer_slot_hex", &slot_hex)?;
        if peer_slot == self.primary_kp_slot {
            return Err(
                "cannot link device to its own primary slot (peer_slot matches primary_kp_slot)"
                    .to_string(),
            );
        }
        let peer_kp_ref_bytes = hex::decode(&peer_meta.key_package_ref_hex)
            .map_err(|e| format!("invalid peer key_package_ref_hex: {e}"))?;
        let mut peer_rename_id = [0u8; 16];
        getrandom::getrandom(&mut peer_rename_id)
            .map_err(|e| format!("entropy error: {e}"))?;
        let peer_entry = DeviceEntryV1 {
            label: "Linked Device".to_string(),
            rename_id: Some(peer_rename_id),
            client: KEY_PACKAGE_CLIENT_NAME.to_string(),
            platform: "linked".to_string(),
            linked_at: now_secs,
            linked_by: Some(self.primary_kp_slot),
            settings: DeviceSettingsV1 {
                add_to_all_chats: true,
                bring_history: false,
                keep_while_inactive: true,
            },
            status: DeviceStatusV1::Active,
            announced_key_package: Some(peer_kp_ref_bytes),
            tag_signature_key: Some(peer_meta.leaf_signature_key.clone()),
            history_key: None,
        };
        let roster_update = encode_device_roster_update_v1(
            &DeviceRosterUpdateV1::new(vec![DeviceRosterOperationV1::SetDevice(
                peer_slot,
                peer_entry,
            )])
            .map_err(|e| format!("invalid device roster update: {e}"))?,
        )
        .map_err(|e| format!("failed encoding device roster update: {e}"))?;

        let deliver_until = MdkTimestamp(now_secs.saturating_add(DEVICE_LINK_WELCOME_WINDOW_SECS));

        // Existing device group -> stage `SendIntent::LinkDevice` commit.
        if self.storage.get_group(&gid).is_ok() {
            let send_res = self
                .engine_mut()?
                .send(SendIntent::LinkDevice {
                    group_id: gid.clone(),
                    key_package: peer_kp,
                    roster_update,
                    deliver_until,
                })
                .map_err(|e| format!("SendIntent::LinkDevice failed: {e}"))?;
            let (commit_event_445, pending_ref, raw_welcomes) = match send_res {
                SendResult::GroupEvolution {
                    msg,
                    welcomes,
                    pending,
                } => (
                    Some(transport_message_to_nostr_event(&msg)?),
                    Some(pending.as_u64()),
                    welcomes,
                ),
                other => {
                    return Err(format!("unexpected SendResult for LinkDevice: {other:?}"));
                }
            };
            let welcomes = self.convert_outbound_welcomes(raw_welcomes, now_secs)?;
            let _ = self.storage.set_trusted_device_group_id(Some(&gid));
            let _ = self.engine_mut()?.set_device_tag_group(Some(gid.clone()));
            let group_relays = self
                .extract_group_summary(&gid)
                .map(|g| g.relays)
                .unwrap_or_default();
            let effects = self.drain_effects(now_secs)?;
            let groups = self.list_groups();
            let partition_ops = self
                .storage
                .take_dirty_partition_ops()
                .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
            return Ok(MarmotDeviceLinkResult {
                is_founding: false,
                device_group_id_hex: hex::encode(gid.as_slice()),
                commit_event_445,
                pending_ref,
                welcomes,
                group_relays,
                groups,
                partition_ops,
                effects,
            });
        }

        // Founding a new `0x800e` device group with `CreateGroupOptions::chosen` + `FoundingLink`.
        let suite = Ciphersuite::try_from(peer_meta.ciphersuite).map_err(|_| {
            format!(
                "unsupported device group ciphersuite 0x{:04x}",
                peer_meta.ciphersuite
            )
        })?;
        let own_sig_key = self
            .engine()?
            .own_signature_key_for_ciphersuite(suite)
            .map_err(|e| format!("failed resolving founder signature key: {e}"))?;
        let mut leaf_tag_key = [0u8; 32];
        getrandom::getrandom(&mut leaf_tag_key).map_err(|e| format!("entropy error: {e}"))?;
        let mut founder_rename_id = [0u8; 16];
        getrandom::getrandom(&mut founder_rename_id).map_err(|e| format!("entropy error: {e}"))?;
        let own_announced_kp = self
            .storage
            .key_package_lifecycle(CIPHERSUITE_CLASSICAL_0X0001)
            .ok()
            .flatten()
            .and_then(|l| l.current_key_package_ref);
        let mut devices = BTreeMap::new();
        devices.insert(
            self.primary_kp_slot,
            DeviceEntryV1 {
                label: "Primary Device".to_string(),
                rename_id: Some(founder_rename_id),
                client: KEY_PACKAGE_CLIENT_NAME.to_string(),
                platform: "primary".to_string(),
                linked_at: now_secs,
                linked_by: None,
                settings: DeviceSettingsV1 {
                    add_to_all_chats: true,
                    bring_history: false,
                    keep_while_inactive: true,
                },
                status: DeviceStatusV1::Active,
                announced_key_package: own_announced_kp,
                tag_signature_key: Some(own_sig_key),
                history_key: None,
            },
        );
        let initial_roster = DeviceRosterV1 {
            leaf_tag_key: Zeroizing::new(leaf_tag_key),
            devices,
            rejected_slots: BTreeMap::new(),
            account: AccountEntryV1::default(),
        };
        let roster_bytes = encode_device_roster_v1(&initial_roster)
            .map_err(|e| format!("failed encoding founding DeviceRosterV1: {e}"))?;
        leaf_tag_key.zeroize();

        let clean_relays: Vec<String> = relays
            .into_iter()
            .map(|r| r.trim().to_string())
            .filter(|r| validate_nostr_relay_url(r).is_ok())
            .collect();
        if clean_relays.is_empty() {
            return Err("at least one valid relay URL is required to found a device group".to_string());
        }
        let mut nostr_gid = [0u8; 32];
        getrandom::getrandom(&mut nostr_gid).map_err(|e| format!("entropy error: {e}"))?;
        let routing_bytes = encode_nostr_routing_v1(&NostrRoutingV1 {
            nostr_group_id: nostr_gid,
            relays: clean_relays.clone(),
        })
        .map_err(|e| format!("failed encoding NostrRoutingV1: {e}"))?;

        let req = CreateGroupRequest {
            name: "Linked Devices".to_string(),
            description: "Encrypted account device sync group".to_string(),
            members: vec![peer_kp],
            required_features: Vec::new(),
            app_components: vec![
                AppComponentData {
                    component_id: NOSTR_ROUTING_COMPONENT_ID,
                    data: routing_bytes,
                },
                AppComponentData {
                    component_id: DEVICE_ROSTER_COMPONENT_ID,
                    data: roster_bytes,
                },
            ],
            initial_admins: Vec::new(),
        };
        let options = CreateGroupOptions {
            ciphersuite: Some(u16::from(suite)),
            optional_app_components: Vec::new(),
            siblings: Vec::new(),
            chosen: Some(ChosenGroup {
                group_id: gid.clone(),
                link: Some(FoundingLink {
                    welcome_deliver_until: deliver_until,
                    roster_update: Some(roster_update),
                }),
            }),
        };

        let (created_gid, send_res) = self
            .engine_mut()?
            .create_group_with_options(req, options, None, None)
            .map_err(|e| format!("founding device group failed: {e}"))?;
        let raw_welcomes = match send_res {
            SendResult::FoundingGroupCreated { welcomes } => welcomes,
            other => {
                return Err(format!(
                    "unexpected SendResult founding device group: {other:?}"
                ));
            }
        };
        let welcomes = self.convert_outbound_welcomes(raw_welcomes, now_secs)?;
        self.storage
            .set_trusted_device_group_id(Some(&created_gid))
            .map_err(|e| format!("failed storing trusted_device_group_id: {e}"))?;
        let _ = self
            .engine_mut()?
            .set_device_tag_group(Some(created_gid.clone()));
        let effects = self.drain_effects(now_secs)?;
        let groups = self.list_groups();
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
        Ok(MarmotDeviceLinkResult {
            is_founding: true,
            device_group_id_hex: hex::encode(created_gid.as_slice()),
            commit_event_445: None,
            pending_ref: None,
            welcomes,
            group_relays: clean_relays,
            groups,
            partition_ops,
            effects,
        })
    }

    /// Encrypt and stage an inner `kind 459` `PrivateKeyPackageRequest` inside
    /// the trusted `0x800e` device group. When `target_slot_hex` is empty,
    /// selects the first active non-self sibling slot in the device roster.
    pub fn device_group_request_private_key_packages(
        &mut self,
        device_group_id_hex: &str,
        target_slot_hex: &str,
        ciphersuite: u16,
        want: u32,
        now_secs: u64,
    ) -> Result<MarmotEncryptedAppResult, String> {
        self.last_known_now_secs = now_secs;
        let to_slot: DeviceSlotId = if target_slot_hex.trim().is_empty() {
            let dg_gid = parse_group_id(device_group_id_hex)?;
            let bytes = self
                .engine()?
                .app_component(&dg_gid, DEVICE_ROSTER_COMPONENT_ID)
                .map_err(|e| format!("failed reading device roster: {e}"))?
                .ok_or_else(|| "device group is missing 0x800e DeviceRoster".to_string())?;
            let roster = decode_device_roster_v1(&bytes)?;
            roster
                .devices
                .iter()
                .find(|(slot, entry)| {
                    **slot != self.primary_kp_slot && entry.status == DeviceStatusV1::Active
                })
                .map(|(slot, _)| *slot)
                .ok_or_else(|| "no active sibling device found in device roster".to_string())?
        } else {
            parse_hex_32("target_slot_hex", target_slot_hex)?
        };
        let req = PrivateKeyPackageRequest {
            from: self.primary_kp_slot,
            to: to_slot,
            want: want.clamp(1, 100),
            ciphersuite,
        };
        self.encrypt_group_app_event(
            device_group_id_hex,
            KIND_PRIVATE_KP_REQUEST,
            req.encode(),
            Vec::new(),
            now_secs,
            None,
            None,
            None,
        )
    }

    /// Stage `SendIntent::AddOwnAccountDevices` on an existing `0x800d` chat
    /// group using validated sibling KeyPackages received over inner `kind 460`.
    pub fn device_group_add_own_devices_to_chat(
        &mut self,
        chat_group_id_hex: &str,
        now_secs: u64,
    ) -> Result<MarmotStagedCommitResult, String> {
        self.last_known_now_secs = now_secs;
        let gid = parse_group_id(chat_group_id_hex)?;
        let suite = u16::from(
            self.engine()?
                .group_ciphersuite(&gid)
                .map_err(|e| format!("failed reading chat ciphersuite: {e}"))?,
        );
        let taken = self
            .storage
            .take_received_sibling_key_packages_for_ciphersuite(suite, now_secs)
            .map_err(|e| format!("failed loading sibling KeyPackages: {e}"))?;
        if taken.is_empty() {
            return Err("no validated sibling private KeyPackages available for this chat's ciphersuite".to_string());
        }
        let mut eligible = Vec::new();
        let mut returned = Vec::new();
        for (slot_hex, stored_kp) in taken {
            let Ok(slot) = parse_hex_32("sibling_slot", &slot_hex) else {
                continue;
            };
            let sibling = SiblingKeyPackage {
                slot,
                key_package: KeyPackage::new(stored_kp.key_package_bytes.clone())
                    .with_protocol_profile(ProtocolProfile::Current),
            };
            let refusal = self
                .engine()?
                .sibling_add_refusal(&gid, &sibling)
                .map_err(|e| format!("sibling_add_refusal failed: {e}"))?;
            if refusal.is_none() {
                eligible.push((slot_hex, stored_kp, sibling));
            } else {
                returned.push((slot_hex, stored_kp));
            }
        }
        if !returned.is_empty() {
            let _ = self
                .storage
                .restore_received_sibling_key_packages(returned, now_secs);
        }
        if eligible.is_empty() {
            return Err("all linked sibling devices are already in this chat or not yet ready".to_string());
        }
        let siblings: Vec<SiblingKeyPackage> =
            eligible.iter().map(|(_, _, s)| s.clone()).collect();
        match self.engine_mut()?.send(SendIntent::AddOwnAccountDevices {
            group_id: gid.clone(),
            siblings,
            forwarded: ForwardedInvitation::default(),
        }) {
            Ok(send_res) => self.send_result_to_staged_commit(&gid, send_res, now_secs),
            Err(err) => {
                let restore: Vec<_> = eligible
                    .into_iter()
                    .map(|(slot_hex, kp, _)| (slot_hex, kp))
                    .collect();
                let _ = self
                    .storage
                    .restore_received_sibling_key_packages(restore, now_secs);
                Err(format!("AddOwnAccountDevices failed: {err}"))
            }
        }
    }

    // -----------------------------------------------------------------------
    // Post-Quantum `ReInit` (`0x8010`, inner `kind 462`/`463`, Phase 1 & Phase 2)
    // -----------------------------------------------------------------------

    pub fn get_reinit_readiness(
        &self,
        mls_group_id_hex: &str,
        target_ciphersuite: u16,
    ) -> Result<MarmotReinitReadiness, String> {
        let gid = parse_group_id(mls_group_id_hex)?;
        let suite = Ciphersuite::try_from(target_ciphersuite)
            .map_err(|_| format!("unsupported target ciphersuite 0x{target_ciphersuite:04x}"))?;
        let r = self
            .engine()?
            .reinit_readiness(&gid, suite)
            .map_err(|e| format!("reinit_readiness failed: {e}"))?;
        Ok(MarmotReinitReadiness {
            target_ciphersuite: u16::from(r.target_ciphersuite),
            total_leaves: r.total_leaves,
            capability_ready_leaves: r.capability_ready_leaves,
            offer_required_leaves: r.offer_required_leaves,
            offer_ready_leaves: r.offer_ready_leaves,
            all_capabilities_ready: r.all_capabilities_ready,
            all_offers_ready: r.all_offers_ready,
        })
    }

    pub fn request_reinit_key_packages(
        &mut self,
        mls_group_id_hex: &str,
        target_ciphersuite: u16,
        now_secs: u64,
    ) -> Result<MarmotEncryptedAppResult, String> {
        self.last_known_now_secs = now_secs;
        let gid = parse_group_id(mls_group_id_hex)?;
        let suite = Ciphersuite::try_from(target_ciphersuite)
            .map_err(|_| format!("unsupported target ciphersuite 0x{target_ciphersuite:04x}"))?;
        let send_res = self
            .engine_mut()?
            .send_reinit_key_package_request(&gid, suite, None)
            .map_err(|e| format!("send_reinit_key_package_request failed: {e}"))?;
        let group_relays = self
            .extract_group_summary(&gid)
            .map(|g| g.relays)
            .unwrap_or_default();
        let (outer_event, queued_intent_id_hex) = match send_res {
            SendResult::ApplicationMessage { msg, .. } => {
                (Some(transport_message_to_nostr_event(&msg)?), None)
            }
            SendResult::Queued { intent_id, .. } => (None, Some(hex::encode(intent_id.as_slice()))),
            other => {
                return Err(format!(
                    "unexpected SendResult for send_reinit_key_package_request: {other:?}"
                ));
            }
        };
        let effects = self.drain_effects(now_secs)?;
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
        Ok(MarmotEncryptedAppResult {
            outer_event,
            local_msg: None,
            queued_intent_id_hex,
            group_relays,
            identity_pubkey_hex: self.pubkey_hex.clone(),
            partition_ops,
            effects,
        })
    }

    pub fn stage_reinit_commit(
        &mut self,
        mls_group_id_hex: &str,
        target_ciphersuite: u16,
        now_secs: u64,
    ) -> Result<MarmotStagedCommitResult, String> {
        self.last_known_now_secs = now_secs;
        let gid = parse_group_id(mls_group_id_hex)?;
        let suite = Ciphersuite::try_from(target_ciphersuite)
            .map_err(|_| format!("unsupported target ciphersuite 0x{target_ciphersuite:04x}"))?;
        let transition = self
            .engine()?
            .reinit_upgrade_account_proof_transition(&gid, suite)
            .map_err(|e| format!("reinit_upgrade_account_proof_transition failed: {e}"))?;
        let send_res = self
            .engine_mut()?
            .prepare_reinit_commit_with_account_proof_transition(&gid, suite, None, transition)
            .map_err(|e| format!("prepare_reinit_commit failed: {e}"))?;
        self.send_result_to_staged_commit(&gid, send_res, now_secs)
    }

    pub fn complete_reinit_phase2(
        &mut self,
        old_group_id_hex: &str,
        now_secs: u64,
    ) -> Result<MarmotReinitPhase2Result, String> {
        self.last_known_now_secs = now_secs;
        let old_gid = parse_group_id(old_group_id_hex)?;
        let out = self
            .engine_mut()?
            .complete_reinit_phase2(&old_gid)
            .map_err(|e| format!("complete_reinit_phase2 failed: {e}"))?;
        let welcomes = self.convert_outbound_welcomes(out.welcomes, now_secs)?;
        let new_group = self.extract_group_summary(&out.new_group_id)?;
        let effects = self.drain_effects(now_secs)?;
        let groups = self.list_groups();
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
        Ok(MarmotReinitPhase2Result {
            old_group_id_hex: hex::encode(out.old_group_id.as_slice()),
            new_group,
            welcomes,
            groups,
            partition_ops,
            effects,
        })
    }
}

fn parse_epoch_from_snapshot_name(name: &str) -> Option<u64> {
    // Match MDK's exact retained-anchor naming prefix (`openmls-retained-anchor-<epoch>`)
    // rather than fuzzily parsing trailing digits from unrelated snapshot names.
    name.strip_prefix("openmls-retained-anchor-")?.parse::<u64>().ok()
}

fn format_short_peer_list(peers: &BTreeSet<String>) -> String {
    peers
        .iter()
        .map(|pk| &pk[..pk.len().min(12)])
        .collect::<Vec<_>>()
        .join(", ")
}

/// Choose a single founding ciphersuite that covers EVERY invited logical device
/// without silently omitting any PQ-only or classical-only peer/device.
fn select_founding_ciphersuite_for_devices(
    requested: Option<u16>,
    device_suites: &BTreeMap<String, (String, BTreeSet<u16>)>,
) -> Result<u16, String> {
    if device_suites.is_empty() {
        return Err("no valid current-profile peer KeyPackages found".to_string());
    }
    if let Some(cs) = requested {
        let mut incompatible_peers: BTreeSet<String> = BTreeSet::new();
        for (account, suites) in device_suites.values() {
            if !suites.contains(&cs) {
                incompatible_peers.insert(account.clone());
            }
        }
        if !incompatible_peers.is_empty() {
            return Err(format!(
                "cannot create group with ciphersuite 0x{cs:04x}: invited peer(s) [{}] have device(s) without a compatible 0x{cs:04x} KeyPackage",
                format_short_peer_list(&incompatible_peers),
            ));
        }
        return Ok(cs);
    }

    let all_support_pq = device_suites
        .values()
        .all(|(_, suites)| suites.contains(&CIPHERSUITE_PQ_0X0020));
    if all_support_pq {
        return Ok(CIPHERSUITE_PQ_0X0020);
    }

    let all_support_classical = device_suites
        .values()
        .all(|(_, suites)| suites.contains(&CIPHERSUITE_CLASSICAL_0X0001));
    if all_support_classical {
        return Ok(CIPHERSUITE_CLASSICAL_0X0001);
    }

    let mut pq_only_peers: BTreeSet<String> = BTreeSet::new();
    let mut classical_only_peers: BTreeSet<String> = BTreeSet::new();
    for (account, suites) in device_suites.values() {
        if !suites.contains(&CIPHERSUITE_CLASSICAL_0X0001) {
            pq_only_peers.insert(account.clone());
        }
        if !suites.contains(&CIPHERSUITE_PQ_0X0020) {
            classical_only_peers.insert(account.clone());
        }
    }
    Err(format!(
        "cannot negotiate a common MLS ciphersuite for all invitees without dropping peers: PQ-only peer(s) [{}] vs classical-only peer(s) [{}]",
        format_short_peer_list(&pq_only_peers),
        format_short_peer_list(&classical_only_peers),
    ))
}

/// Determine whether a group should emit `encrypted-media-v2` (`true`) or
/// `encrypted-media-v1` (`false`) based on its `0x800b` (V2) and `0x8008` (V1)
/// components/capabilities.
fn select_group_encrypted_media_v2(
    has_v2_component: bool,
    requires_v2: bool,
    has_v1_component: bool,
    requires_v1: bool,
) -> bool {
    has_v2_component || requires_v2 || !(has_v1_component || requires_v1)
}

#[cfg(test)]
mod founding_and_media_policy_tests {
    use super::*;

    fn suites(list: &[u16]) -> BTreeSet<u16> {
        list.iter().copied().collect()
    }

    #[test]
    fn choose_founding_ciphersuite_never_silently_drops_pq_only_peers() {
        let alice = "aa".repeat(32);
        let bob = "bb".repeat(32);

        // Mixed PQ-only Alice + classical-only Bob MUST error instead of dropping Alice.
        let mut mixed = BTreeMap::new();
        mixed.insert("dev-a".to_string(), (alice.clone(), suites(&[CIPHERSUITE_PQ_0X0020])));
        mixed.insert("dev-b".to_string(), (bob.clone(), suites(&[CIPHERSUITE_CLASSICAL_0X0001])));
        let err = select_founding_ciphersuite_for_devices(None, &mixed)
            .expect_err("incompatible mixed invitees must fail rather than drop PQ-only peer");
        assert!(err.contains(&alice[..12]), "error should name PQ-only peer: {err}");
        assert!(err.contains(&bob[..12]), "error should name classical-only peer: {err}");

        // Explicit classical request with a PQ-only peer must also fail naming Alice.
        let explicit_err =
            select_founding_ciphersuite_for_devices(Some(CIPHERSUITE_CLASSICAL_0X0001), &mixed)
                .expect_err("explicit classical must fail when peer is PQ-only");
        assert!(explicit_err.contains(&alice[..12]), "got: {explicit_err}");

        // Dual-suite Alice + PQ-only Bob negotiates PQ 0x0020 cleanly.
        let mut all_pq = BTreeMap::new();
        all_pq.insert(
            "dev-a".to_string(),
            (alice.clone(), suites(&[CIPHERSUITE_PQ_0X0020, CIPHERSUITE_CLASSICAL_0X0001])),
        );
        all_pq.insert("dev-b".to_string(), (bob.clone(), suites(&[CIPHERSUITE_PQ_0X0020])));
        assert_eq!(
            select_founding_ciphersuite_for_devices(None, &all_pq).unwrap(),
            CIPHERSUITE_PQ_0X0020
        );

        // Dual-suite Alice + classical-only Bob negotiates classical 0x0001 preserving both.
        let mut all_classical = BTreeMap::new();
        all_classical.insert(
            "dev-a".to_string(),
            (alice, suites(&[CIPHERSUITE_PQ_0X0020, CIPHERSUITE_CLASSICAL_0X0001])),
        );
        all_classical.insert("dev-b".to_string(), (bob, suites(&[CIPHERSUITE_CLASSICAL_0X0001])));
        assert_eq!(
            select_founding_ciphersuite_for_devices(None, &all_classical).unwrap(),
            CIPHERSUITE_CLASSICAL_0X0001
        );
    }

    #[test]
    fn v1_only_0x8008_groups_select_encrypted_media_v1() {
        assert!(!select_group_encrypted_media_v2(false, false, true, false));
        assert!(!select_group_encrypted_media_v2(false, false, false, true));
        assert!(select_group_encrypted_media_v2(true, false, true, true));
        assert!(select_group_encrypted_media_v2(false, true, false, false));
        assert!(select_group_encrypted_media_v2(false, false, false, false));
    }

    #[test]
    fn existing_device_linked_reports_peer_slot_and_rejects_self_link() {
        use nostr::event::FinalizeEvent;
        use nostr::key::Keys;

        let init_ready = |keys: &Keys, now: u64| -> MdkAccountSession {
            let pk_hex = keys.public_key().to_hex();
            let (mut session, init) =
                MdkAccountSession::init(&pk_hex, &LoadedMarmotPartitions::default(), now)
                    .expect("init session");
            let signed: Vec<Event> = init
                .needs_proofs
                .into_iter()
                .map(|u| nostr::event::SignEvent::sign_event(keys, u).expect("sign proof"))
                .collect();
            let res = session
                .supply_signed_proofs(signed, init.proof_created_at)
                .expect("supply proofs");
            assert!(res.ready);
            session
        };

        let now = 1_740_000_000u64;
        let account_keys = Keys::generate();
        let mut existing_dev = init_ready(&account_keys, now);
        let mut new_dev = init_ready(&account_keys, now);

        let existing_own_slot_hex = hex::encode(existing_dev.primary_kp_slot);
        let (new_kps, _) = new_dev.generate_key_packages(None, now + 1).unwrap();
        let new_primary = new_kps
            .iter()
            .find(|k| k.ciphersuite == CIPHERSUITE_CLASSICAL_0X0001)
            .expect("new_dev primary KP");
        let new_kp_event = new_primary
            .clone()
            .into_event_builder()
            .unwrap()
            .finalize(&account_keys)
            .unwrap();
        let new_kp_eid = new_kp_event.id.to_hex();
        let new_kp_ref = new_primary.kp_ref_hex.clone();
        let new_dev_slot_hex = new_primary.slot_id.to_ascii_lowercase();
        assert_ne!(existing_own_slot_hex, new_dev_slot_hex);

        // Also generate existing_dev's own KP event to verify self-pairing is rejected.
        let (own_kps, _) = existing_dev.generate_key_packages(None, now + 1).unwrap();
        let own_primary = own_kps
            .iter()
            .find(|k| k.ciphersuite == CIPHERSUITE_CLASSICAL_0X0001)
            .expect("existing_dev primary KP");
        let own_kp_event = own_primary
            .clone()
            .into_event_builder()
            .unwrap()
            .finalize(&account_keys)
            .unwrap();

        // 1. Run pairing handshake up to ExistingDeviceEvent::Linked.
        let (_, req_k, req_c, _) = new_dev
            .pairing_start_new_device(&new_kp_eid, &new_kp_ref, now + 2)
            .expect("start new_dev");
        let _ = existing_dev
            .pairing_handle_message(req_k.unwrap(), &req_c.unwrap(), now + 2, now + 3)
            .expect("existing receives request");

        // Answering with own KeyPackage slot must be rejected.
        let self_answer_err = existing_dev
            .pairing_answer_existing_device(
                &own_kp_event.id.to_hex(),
                &own_primary.kp_ref_hex,
                Some(own_kp_event),
                now + 3,
            )
            .expect_err("cannot pair a device with its own primary slot");
        assert!(
            self_answer_err.contains("own primary slot"),
            "unexpected error: {self_answer_err}"
        );

        // Answer with the genuine new_dev KeyPackage.
        let (st_ans, ans_k, ans_c, _) = existing_dev
            .pairing_answer_existing_device(
                &new_kp_eid,
                &new_kp_ref,
                Some(new_kp_event.clone()),
                now + 4,
            )
            .expect("existing answers");
        assert_eq!(
            st_ans.unwrap().peer_slot_hex.as_deref(),
            Some(new_dev_slot_hex.as_str())
        );

        let (_, rev_k, rev_c, _) = new_dev
            .pairing_handle_message(ans_k.unwrap(), &ans_c.unwrap(), now + 4, now + 5)
            .expect("new_dev handles answer");
        let _ = existing_dev
            .pairing_handle_message(rev_k.unwrap(), &rev_c.unwrap(), now + 5, now + 6)
            .expect("existing handles reveal");
        let (st_c1, c1_k, c1_c, _) = existing_dev
            .pairing_confirm_sas(None, now + 7)
            .expect("existing confirms SAS");
        let device_gid = st_c1.unwrap().device_group_id_hex.expect("device_gid");
        let _ = new_dev
            .pairing_handle_message(c1_k.unwrap(), &c1_c.unwrap(), now + 7, now + 8)
            .expect("new_dev handles peer confirm");
        let (_, c2_k, c2_c, _) = new_dev
            .pairing_confirm_sas(None, now + 9)
            .expect("new_dev confirms SAS");

        // ExistingDeviceEvent::Linked MUST report the newly linked peer's slot,
        // NOT existing_dev's own `existing_device_slot`!
        let (st_linked, _, _, _) = existing_dev
            .pairing_handle_message(c2_k.unwrap(), &c2_c.unwrap(), now + 9, now + 10)
            .expect("existing reaches Linked");
        let st_linked = st_linked.expect("linked status");
        assert_eq!(st_linked.phase, "linked");
        assert_eq!(
            st_linked.peer_slot_hex.as_deref(),
            Some(new_dev_slot_hex.as_str()),
            "ExistingDeviceEvent::Linked must report peer slot, not own existing_device_slot"
        );
        assert_ne!(
            st_linked.peer_slot_hex.as_deref(),
            Some(existing_own_slot_hex.as_str())
        );

        // 2. Attempting to commit a link with peer_slot == self.primary_kp_slot MUST fail.
        let self_commit_err = existing_dev
            .pairing_link_device_commit(
                &device_gid,
                new_kp_event,
                &existing_own_slot_hex,
                vec!["wss://relay.example.com".into()],
                now + 11,
            )
            .expect_err("pairing_link_device_commit must reject peer_slot == primary_kp_slot");
        assert!(
            self_commit_err.contains("own primary slot"),
            "unexpected error: {self_commit_err}"
        );
    }
}
