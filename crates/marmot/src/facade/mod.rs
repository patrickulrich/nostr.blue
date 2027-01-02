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
use cgka_engine::reinit::PreparedReInitPhase2;
use cgka_engine::key_package::{durably_owned_key_packages_with_validity, key_package_metadata};
use cgka_engine::private_key_packages::{
    PrivateKeyPackageHandOff, PrivateKeyPackageRequest, SiblingWelcome, partition_hand_off_batches,
    validate_received_private_key_package_for_ciphersuite,
};
use cgka_engine::push_v2::{
    GroupPushV2Context, PushRecordV2VerificationInput, SignedPushRecordV2, VerifiedPushRecordV2,
};
use cgka_engine::ratchet_tree_blob::{
    RatchetTreeBlobError, RatchetTreeBlobKey, decrypt_and_verify_ratchet_tree_blob,
};
use cgka_engine::reinit::reinit_tombstone_encrypted_media_v2_blossom_endpoints;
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
    NostrRoutingV1, PRIVATE_USE_APP_COMPONENT_ID_START, RejectedSlotReasonV1, RejectedSlotV1,
    canonicalize_marmot_media_type,
    decode_device_roster_v1, decode_encrypted_media_policy_v1, decode_encrypted_media_policy_v2,
    decode_group_avatar_url_v1,
    decode_group_blossom_image_v1, decode_nostr_routing_v1, decode_quic_varint,
    default_group_components, derive_suite_slot_hex, encode_component_vectors,
    encode_device_roster_update_v1, encode_device_roster_v1, encode_encrypted_media_policy_v2,
    encode_group_avatar_url_v1, encode_group_blossom_image_v1, encode_nostr_routing_v1,
    encode_quic_varint, pq_pubkey_hash, reject_unsafe_group_avatar_contact_url,
    valid_sibling_welcome_relays,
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
    GroupMaintenanceState, KEY_PACKAGE_REPLACEMENT_GRACE_SECS, KeyPackageLifecycleState,
    MaintenancePhase, MaintenanceTrigger, PeriodicMaintenancePolicy,
    RetainedKeyPackagePrivateMaterial,
};
use cgka_traits::message::{MessageState, StoredMessagePayload};
use cgka_traits::peeler::{InboxSealer, WelcomeReceivePolicy};
use cgka_traits::ratchet_tree_reference::{
    OutboundRatchetTreeBlobState, OutboundRatchetTreeMode, RatchetTreeLocator, RatchetTreeReference,
};
use cgka_traits::storage::{
    AccountDeviceSignerBinding, AccountDeviceSignerStorage, DeviceGroupWelcomeExpectation,
    GroupStorage, MaintenanceStorage, MessageStorage, OutboundFanoutStorage,
    OutboundIntentStorage, RatchetTreeCustodyStorage, StorageError, StorageProvider,
    WelcomeStorage,
};
use cgka_traits::transport::{Timestamp as MdkTimestamp, TransportEnvelope, TransportMessage};
use cgka_traits::transport_adapter::{
    FanoutAcknowledgement, FanoutMlsState, FanoutPendingKind, OutboundFanout, TransportEndpoint,
    TransportEndpointFailure, TransportEndpointFailureKind, TransportPublishRequest,
    TransportPublishTarget,
};
use cgka_traits::types::{EpochId, GroupId, MemberId, MessageId};
use cgka_traits::welcome::SiblingWelcomeJoin;
use cgka_traits::push_notifications::{
    PUSH_NOTIFICATIONS_V2_CAPABILITY, PUSH_NOTIFICATIONS_V2_FEATURE, PushSignedRecordV2Payload,
};
use cgka_traits::{
    RATCHET_TREE_REFERENCE_CAPABILITY, RATCHET_TREE_REFERENCE_FEATURE, WallClock,
};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use marmot_pairing::{
    AccountKey, CancelReason, EndReason, ExistingDeviceEvent, ExistingDevicePairing,
    KeyPackageEventId, KeyPackageRef, NewDeviceConfirmation, NewDeviceEvent, NewDevicePairing,
    PairingMessage, PublishedKeyPackage, SessionId, SignatureKey, SlotId,
};
use nostr::prelude::{
    Event, EventBuilder, FinalizeUnsignedEvent, Keys, Kind, PublicKey, Tag,
    Timestamp as NostrTimestamp, UnsignedEvent,
};
use nostrblue_protocol::marmot_types::{
    AddMemberBundle, CIPHERSUITE_CLASSICAL_0X0001, CIPHERSUITE_PQ_0X0020, DecryptedMarmotMessage,
    GroupLifecycle, KIND_ACCOUNT_PQ_SEED, KIND_INNER_SYSTEM, KIND_KEY_PACKAGE,
    KIND_LEGACY_KEY_PACKAGE, KIND_MIP05_TOKEN_LIST, KIND_MIP05_TOKEN_REMOVAL,
    KIND_MIP05_TOKEN_UPDATE, KIND_PRIVATE_KP_HANDOFF, KIND_PRIVATE_KP_REQUEST,
    KIND_REINIT_KP_OFFER, KIND_REINIT_KP_REQUEST, KIND_SIBLING_WELCOME,
    KIND_SMALL_STATE_BROADCAST_REQUEST, KIND_SMALL_STATE_UPDATE, KIND_WELCOME_RUMOR,
    LoadedMarmotPartitions, MarmotAppInvalidation, MarmotAutoProposalItem, MarmotAutoPublishItem,
    MarmotCondemnedRatchetTreeBlob, MarmotConvergenceRelease, MarmotConvergenceResult,
    MarmotDeclinePendingResult, MarmotDeviceLinkResult, MarmotDiagnosticsSnapshot,
    MarmotDrainedEffects, MarmotEncryptedAppResult, MarmotEpochPin, MarmotFanoutAttemptResult,
    MarmotGroupAlert, MarmotGroupMutationResult, MarmotGroupSummary, MarmotHistoryImportBatch,
    MarmotHistoryImportProvenance, MarmotInboxIngestResult, MarmotInitResult,
    MarmotInspectedPeerKpSummary, MarmotLinkedDeviceInfo, MarmotMaintenancePlan,
    MarmotMutationResult, MarmotOutboundRecoveryRumor, MarmotOutboundWelcome,
    MarmotOutstandingSentWelcome, MarmotOwnedKeyPackageHealth, MarmotPairingStatus,
    MarmotPeerPqKeyAlert, MarmotPendingOutboundFanout, MarmotPendingSiblingRatchetTreeJoin,
    MarmotPendingWelcomeInfo, MarmotPreparedGroupAvatar, MarmotPreparedRatchetTreeBlob,
    MarmotProcessEventOutcome, MarmotProcessedEvent, MarmotReinitPhase2Result,
    MarmotReinitReadiness, MarmotRejoinStatusSnapshot, MarmotRejoinUnwrapped, MarmotSasEmoji,
    MarmotSiblingWelcomeCarrierRef, MarmotStagedCommitResult, MarmotSystemRowInvalidation,
    MAX_RATCHET_TREE_BLOB_SIZE_BYTES, StagedKeyPackageData, StoragePartitionOp,
    validate_nostr_relay_url,
};
use openmls_basic_credential::SignatureKeyPair;
use openmls_traits::crypto::OpenMlsCrypto;
use sha2::{Digest, Sha256};
use transport_nostr_peeler::{
    AccountGiftWrap, MarmotNostrSigner, MarmotSignerError, NostrInboxSealer, NostrMlsPeeler,
    NostrTransportEvent, SignerFuture, sealed_welcome_event_len,
};
use zeroize::{Zeroizing, Zeroize};

use crate::mdk_storage::MarmotEngineStorage;
use crate::mdk_storage::partitions::{
    StoredPendingRatchetTreeWelcome, StoredSiblingKeyPackage, StoredStashedSiblingWelcome,
};


mod device_group;
mod groups;
pub mod history;
pub mod key_packages;
mod maintenance;
mod messages;
mod pairing;
pub mod pq_seed;
mod push_gossip;
mod recovery;
mod reinit;
mod sign_in_alerts;
pub mod small_state;
mod welcomes;
pub use history::KIND_HISTORY_DELIVERY;
const OPERATED_CIPHERSUITE_IDS: [u16; 2] = [CIPHERSUITE_CLASSICAL_0X0001, CIPHERSUITE_PQ_0X0020];
const GROUP_IMAGE_VERSION: &str = "marmot-group-image-v1";
const MAX_GROUP_IMAGE_BYTES: usize = 10 * 1024 * 1024;
const ACCOUNT_IDENTITY_PROOF_V2_FEATURE: Feature = Feature("account-identity-proof-v2");
const ACCOUNT_IDENTITY_PROOF_V3_FEATURE: Feature = Feature("account-identity-proof-v3");
const KEY_PACKAGE_CLIENT_NAME: &str = "nostr.blue";
const DEVICE_LINK_WELCOME_WINDOW_SECS: u64 = 10 * 60;
/// Clock-skew grace added to `RatchetTreeReference::available_until` deadlines,
/// matching MDK `RatchetTreeFetchBudgets::default().clock_skew_secs`.
pub(super) const RATCHET_TREE_DEADLINE_CLOCK_SKEW_SECS: u64 = 300;

pub(super) fn is_ratchet_tree_deadline_expired(available_until: u64, now_secs: u64) -> bool {
    now_secs > available_until.saturating_add(RATCHET_TREE_DEADLINE_CLOCK_SKEW_SECS)
}

pub(super) fn is_permanent_welcome_rejection(err: &EngineError) -> bool {
    matches!(
        err,
        EngineError::InvalidWelcome
            | EngineError::WelcomeNotAddressedToThisDevice
            | EngineError::MissingWelcomeKeyPackage
            | EngineError::WelcomeAuthorBlocked
            | EngineError::UnsupportedCiphersuite { .. }
            | EngineError::InvalidAccountIdentityProof(_)
            | EngineError::InvalidCredentialIdentity(_)
            | EngineError::UnexpectedDeviceGroupWelcome
            | EngineError::SiblingWelcomePredatesForget
            | EngineError::ReInitPredecessorMismatch
            | EngineError::ReInitLeafMismatch
            | EngineError::ReInitAuthorizationFailed(_)
    )
}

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
        0x0020 => {
            "MLS_128_MLKEM768X25519_CHACHA20POLY1305_SHA384_MLDSA44 (0x0020 PQ)".to_string()
        }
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

pub(crate) fn app_feature_registry() -> FeatureRegistry {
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
        PUSH_NOTIFICATIONS_V2_FEATURE,
        CapabilityRequirement {
            requires: PUSH_NOTIFICATIONS_V2_CAPABILITY,
            level: RequirementLevel::Optional,
            description: "MIP-05 marmot-push-v2 (0xF2E3) per-leaf push notification capability",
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
    // implements. Unimplemented optional components (such as 0x8006, QUIC)
    // remain withheld.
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

    fn pin(&self, secs: u64) {
        self.pinned_secs.store(secs, Ordering::Release);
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
    reinit_predecessor_blossom_endpoints: Vec<String>,
}

/// Typed outcome of [`MdkAccountSession::accept_pending_welcome_with_outcome`].
pub enum AcceptPendingWelcomeOutcome {
    Joined(Box<MarmotGroupMutationResult>),
    RejoinOfferCreated {
        group_id_hex: String,
        welcome_id_hex: String,
        pending_welcomes: Vec<MarmotPendingWelcomeInfo>,
        partition_ops: Vec<StoragePartitionOp>,
        effects: Box<MarmotDrainedEffects>,
    },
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
    prepared_reinit_phase2: HashMap<String, PreparedReInitPhase2<MarmotEngineStorage>>,
    commit_timestamps: HashMap<Vec<u8>, u64>,
    last_group_activity_secs: HashMap<Vec<u8>, u64>,
    pairing_new: Option<NewDevicePairing>,
    pairing_existing: Option<ExistingDevicePairing>,
    active_existing_session_id: Option<SessionId>,
    pending_pairing_device_group_id: Option<GroupId>,
    pairing_peer_ciphersuite: Option<Ciphersuite>,
    pairing_peer_slot: Option<(SessionId, String)>,
    pairing_started_at: Option<u64>,
    in_flight_sibling_welcome_carriers: HashSet<Vec<u8>>,
    build_clock: Option<PinnableWallClock>,
    pq_seed_repeat_attempts: HashMap<String, u32>,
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

    pub(super) fn effective_now_secs(&self) -> u64 {
        self.last_known_now_secs.max(SystemWallClock.now().0)
    }

    /// True when in-memory staged MLS operations (`PreparedFoundingCreate`,
    /// `PreparedReInitPhase2`, staged external-tree invite Welcomes, or any
    /// live group in `EpochState::PendingPublish`) cannot be safely discarded
    /// by a cross-tab partition reload.
    pub fn has_blocking_staged_state(&self) -> bool {
        if !self.prepared_founding_creates.is_empty()
            || !self.prepared_reinit_phase2.is_empty()
            || self.storage.has_staged_external_invite_welcomes()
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
        let min_export_seq = self.storage.current_export_seq();
        let (mut fresh, init_res) =
            Self::init_with_min_export_seq(&self.pubkey_hex, loaded, now_secs, min_export_seq)?;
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
        fresh.pairing_started_at = self.pairing_started_at.take();
        fresh.pq_seed_repeat_attempts = std::mem::take(&mut self.pq_seed_repeat_attempts);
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

    pub(super) fn engine(&self) -> Result<&Engine<MarmotEngineStorage>, String> {
        self.engine
            .as_ref()
            .ok_or_else(|| "MDK engine awaiting account identity proofs (call SupplySignedProofs)".to_string())
    }

    pub(super) fn engine_mut(&mut self) -> Result<&mut Engine<MarmotEngineStorage>, String> {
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
        Self::init_with_min_export_seq(pubkey_hex, loaded, now_secs, 0)
    }

    fn init_with_min_export_seq(
        pubkey_hex: &str,
        loaded: &LoadedMarmotPartitions,
        now_secs: u64,
        min_export_seq: u64,
    ) -> Result<(Self, MarmotInitResult), String> {
        let normalized_pk = pubkey_hex.trim().to_ascii_lowercase();
        let pk_bytes = parse_hex_32("pubkey_hex", &normalized_pk)?;
        let pubkey = PublicKey::from_slice(&pk_bytes)
            .map_err(|e| format!("invalid account pubkey: {e}"))?;

        let storage =
            MarmotEngineStorage::from_loaded_partitions_with_seq(loaded, min_export_seq)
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
            prepared_reinit_phase2: HashMap::new(),
            commit_timestamps: HashMap::new(),
            last_group_activity_secs: HashMap::new(),
            pairing_new: None,
            pairing_existing: None,
            active_existing_session_id: None,
            pending_pairing_device_group_id: None,
            pairing_peer_ciphersuite: None,
            pairing_peer_slot: None,
            pairing_started_at: None,
            in_flight_sibling_welcome_carriers: HashSet::new(),
            build_clock: None,
            pq_seed_repeat_attempts: HashMap::new(),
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

    pub(super) fn collect_missing_proof_events(&self, now_secs: u64) -> Result<Vec<UnsignedEvent>, String> {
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

    pub(super) fn try_finish_engine_build(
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

                self.build_clock = Some(pinnable_clock);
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
    // Group summary, pending welcomes, diagnostics, and effect draining
    // -----------------------------------------------------------------------

    pub(super) fn nostr_group_id_for_group(&self, gid: &GroupId) -> (String, Vec<String>) {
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

    pub(super) fn extract_group_summary(&self, gid: &GroupId) -> Result<MarmotGroupSummary, String> {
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

        let conf = self.storage.get_group_confirmation(gid);
        let pending_confirmation = if is_device_group {
            false
        } else {
            conf.pending_confirmation || (conf.declined && conf.decline_leave_pending)
        };
        let is_removed = group.removed || (!is_device_group && conf.declined && !conf.decline_leave_pending);
        let welcomer_pubkey_hex = conf.welcomer_account_id_hex;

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
            is_removed,
            is_unrecoverable: group.unrecoverable,
            pending_confirmation,
            welcomer_pubkey_hex,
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
        let now_secs = self.effective_now_secs();
        let mut out = Vec::new();
        for pw in self.pending_ratchet_tree_welcomes.values() {
            if is_ratchet_tree_deadline_expired(pw.reference.available_until, now_secs) {
                continue;
            }
            out.push(pw.info.clone());
        }
        if let Ok(persisted_rt) = self.storage.list_pending_ratchet_tree_welcomes() {
            for entry in persisted_rt {
                if is_ratchet_tree_deadline_expired(entry.reference.available_until, now_secs) {
                    continue;
                }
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


    pub(super) fn project_group_events(
        &mut self,
        events: Vec<GroupEvent>,
        now_secs: u64,
        effects: &mut MarmotDrainedEffects,
        worker_ack_ids: &mut Vec<MessageId>,
        pq_scans: &mut Vec<(GroupId, bool)>,
    ) {
        let mut note_pq_scan = |gid: &GroupId, is_join: bool| {
            if let Some((_, existing_join)) = pq_scans.iter_mut().find(|(g, _)| g == gid) {
                if is_join {
                    *existing_join = true;
                }
            } else {
                pq_scans.push((gid.clone(), is_join));
            }
        };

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
                            KIND_MIP05_TOKEN_UPDATE
                                | KIND_MIP05_TOKEN_LIST
                                | KIND_MIP05_TOKEN_REMOVAL
                        ) {
                            self.handle_incoming_push_gossip(
                                &group_id,
                                inner_kind,
                                &app_ev,
                                now_secs,
                                effects,
                            );
                            worker_ack_ids.push(message_id);
                            continue;
                        }
                        if matches!(
                            inner_kind,
                            KIND_PRIVATE_KP_REQUEST
                                | KIND_PRIVATE_KP_HANDOFF
                                | KIND_SIBLING_WELCOME
                                | KIND_HISTORY_DELIVERY
                                | KIND_SMALL_STATE_UPDATE
                                | KIND_SMALL_STATE_BROADCAST_REQUEST
                                | KIND_ACCOUNT_PQ_SEED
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
                                    effects,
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
                        let has_imeta = app_ev
                            .tags
                            .iter()
                            .any(|t| t.first().map(String::as_str) == Some("imeta"));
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
                            media_secret_hex: if has_imeta {
                                encrypted_media_secret.map(|s| hex::encode(s.as_bytes()))
                            } else {
                                None
                            },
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
                    effects.epoch_or_state_changed = true;
                    note_pq_scan(&group_id, false);
                    let member_added =
                        matches!(change, cgka_traits::engine::GroupStateChange::MemberAdded { .. });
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
                    self.prune_stale_push_tokens_for_group(&group_id, now_secs, effects);
                    if member_added {
                        self.emit_push_v2_snapshot_for_group(&group_id, None, now_secs, effects);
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
                    note_pq_scan(&group_id, false);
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
                    note_pq_scan(&group_id, false);
                    effects.system_invalidations.push(MarmotSystemRowInvalidation {
                        mls_group_id_hex: hex::encode(group_id.as_slice()),
                        commit_id_hex: hex::encode(revalidated_commit_id.as_slice()),
                        restored: true,
                    });
                }
                GroupEvent::GroupJoined {
                    group_id,
                    via_welcome,
                    welcomer,
                    explicitly_confirmed,
                    forwarded,
                } => {
                    effects.epoch_or_state_changed = true;
                    // Activate any freshly joined `0x800e` device group BEFORE
                    // `flush_owed_sibling_welcomes` runs at the end of `drain_effects`.
                    self.activate_joined_device_group_if_needed(&group_id, now_secs);
                    let gid_hex = hex::encode(group_id.as_slice());
                    if !effects.joined_group_ids.contains(&gid_hex) {
                        effects.joined_group_ids.push(gid_hex.clone());
                    }
                    let welcome_id_hex = hex::encode(via_welcome.as_slice());
                    if !effects.pending_app_event_ids.contains(&welcome_id_hex) {
                        effects.pending_app_event_ids.push(welcome_id_hex.clone());
                    }
                    let welcomer_hex = forwarded
                        .inviter
                        .map(hex::encode)
                        .or_else(|| welcomer.as_ref().map(|m| hex::encode(m.as_slice())));
                    let is_device_group = self
                        .storage
                        .trusted_device_group_id()
                        .ok()
                        .flatten()
                        .as_ref()
                        == Some(&group_id)
                        || self.storage.get_group(&group_id).ok().is_some_and(|g| {
                            g.required_capabilities
                                .app_components
                                .contains(DEVICE_ROSTER_COMPONENT_ID)
                        });
                    // Enforce `0x8011` PQ key pinning BEFORE clearing `pending_confirmation`
                    // on `explicitly_confirmed`, `ReInitAutoAccepted`, or `inherited_accepted`.
                    let has_pq_conflict = if is_device_group {
                        false
                    } else {
                        match self.peer_pq_leaves(&group_id) {
                            Ok(leaves) => self
                                .storage
                                .pq_key_conflicts_for_leaves(&leaves)
                                .map(|c| !c.is_empty())
                                .unwrap_or(true),
                            Err(_) => true,
                        }
                    };
                    let inherited_accepted = forwarded.confirmed
                        || self
                            .storage
                            .invitation_admission(&group_id)
                            .ok()
                            .flatten()
                            .and_then(|adm| {
                                self.storage
                                    .get_invitation_generation_decision(&adm.generation)
                            })
                            == Some(true);
                    let projection = if is_device_group {
                        crate::mdk_storage::partitions::GroupConfirmationProjection::Accepted
                    } else if has_pq_conflict {
                        crate::mdk_storage::partitions::GroupConfirmationProjection::Welcome {
                            explicitly_confirmed: false,
                            via_welcome_message_id_hex: welcome_id_hex,
                            welcomer_account_id_hex: welcomer_hex,
                        }
                    } else if explicitly_confirmed {
                        crate::mdk_storage::partitions::GroupConfirmationProjection::Welcome {
                            explicitly_confirmed: true,
                            via_welcome_message_id_hex: welcome_id_hex,
                            welcomer_account_id_hex: welcomer_hex,
                        }
                    } else if self.storage.is_predecessor_accepted_for_reinit(&group_id)
                        || inherited_accepted
                    {
                        crate::mdk_storage::partitions::GroupConfirmationProjection::ReInitAutoAccepted {
                            via_welcome_message_id_hex: welcome_id_hex,
                            welcomer_account_id_hex: welcomer_hex,
                        }
                    } else {
                        crate::mdk_storage::partitions::GroupConfirmationProjection::Welcome {
                            explicitly_confirmed: false,
                            via_welcome_message_id_hex: welcome_id_hex,
                            welcomer_account_id_hex: welcomer_hex,
                        }
                    };
                    let record_gen_decision = explicitly_confirmed && !has_pq_conflict;
                    if let Ok(should_unarchive) = self.storage.with_transaction(|tx| {
                        let unarchive = tx.apply_group_confirmation(&group_id, projection)?;
                        if record_gen_decision
                            && let Some(adm) = tx.invitation_admission(&group_id)?
                        {
                            tx.set_invitation_generation_decision(adm.generation, true)?;
                        }
                        Ok::<bool, StorageError>(unarchive)
                    }) && should_unarchive
                        && !effects.unarchive_group_ids.contains(&gid_hex)
                    {
                        effects.unarchive_group_ids.push(gid_hex);
                    }
                    note_pq_scan(&group_id, true);
                    if !is_device_group && !self.storage.get_group_confirmation(&group_id).is_unaccepted() {
                        self.emit_push_v2_announce_for_group(&group_id, now_secs, effects);
                    }
                }
                GroupEvent::LocalGroupCopyTerminated {
                    group_id,
                    voluntary,
                } => {
                    effects.epoch_or_state_changed = true;
                    note_pq_scan(&group_id, false);
                    effects
                        .terminated_group_ids
                        .push((hex::encode(group_id.as_slice()), voluntary));
                }
                GroupEvent::LocalGroupCopyRestored { group_id } => {
                    effects.epoch_or_state_changed = true;
                    note_pq_scan(&group_id, true);
                    effects
                        .restored_group_ids
                        .push(hex::encode(group_id.as_slice()));
                }
                GroupEvent::GroupUnrecoverable { group_id } => {
                    effects.epoch_or_state_changed = true;
                    note_pq_scan(&group_id, false);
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
                    effects.epoch_or_state_changed = true;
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
                    effects.epoch_or_state_changed = true;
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
                    effects.epoch_or_state_changed = true;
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
                GroupEvent::GroupCreated { group_id } => {
                    effects.epoch_or_state_changed = true;
                    note_pq_scan(&group_id, false);
                    let _ = self.storage.with_transaction(|tx| {
                        tx.apply_group_confirmation(
                            &group_id,
                            crate::mdk_storage::partitions::GroupConfirmationProjection::Accepted,
                        )?;
                        if let Some(adm) = tx.invitation_admission(&group_id)? {
                            tx.set_invitation_generation_decision(adm.generation, true)?;
                        }
                        Ok::<(), StorageError>(())
                    });
                }
                GroupEvent::EpochChanged { group_id, .. }
                | GroupEvent::CommitRolledBack { group_id, .. }
                | GroupEvent::GroupMemberLeavesRemoved { group_id, .. } => {
                    effects.epoch_or_state_changed = true;
                    note_pq_scan(&group_id, false);
                    self.prune_stale_push_tokens_for_group(&group_id, now_secs, effects);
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
                    let msg_id_hex = hex::encode(message_id.as_slice());
                    if !effects.needs_resync_group_ids.contains(&gid_hex) {
                        effects.needs_resync_group_ids.push(gid_hex.clone());
                    }
                    if !effects.released_transport_ids.contains(&msg_id_hex) {
                        effects.released_transport_ids.push(msg_id_hex.clone());
                    }
                    effects.group_alerts.push(MarmotGroupAlert {
                        mls_group_id_hex: gid_hex,
                        kind: "resource_refused".to_string(),
                        detail: format!("Deferred group event exceeded local buffer ({resource:?}); scheduling resync."),
                        reference_id_hex: Some(msg_id_hex),
                        created_at: now_secs,
                    });
                }
            }
        }
    }

    pub(super) fn drain_effects(&mut self, now_secs: u64) -> Result<MarmotDrainedEffects, String> {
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
        let mut pq_scans: Vec<(GroupId, bool)> = Vec::new();
        self.project_group_events(
            events,
            now_secs,
            &mut effects,
            &mut worker_ack_ids,
            &mut pq_scans,
        );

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

        // Persist acks and pre-compromise `0x8011` peer PQ key scans atomically
        // within one storage transaction so partial projection never persists.
        let pq_changed = self
            .storage
            .with_transaction(|tx| -> Result<bool, StorageError> {
                if !worker_ack_ids.is_empty() {
                    tx.delete_pending_application_events(&worker_ack_ids)?;
                }
                let mut alerts_changed = false;
                for (scan_gid, is_join) in &pq_scans {
                    if self.scan_peer_pq_keys_for_group(scan_gid, *is_join, now_secs) {
                        alerts_changed = true;
                    }
                }
                Ok(alerts_changed)
            })
            .unwrap_or(false);
        if pq_changed {
            effects.peer_pq_key_alerts_changed = true;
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

    // -----------------------------------------------------------------------
    // MIP-05 marmot-push-v2 MLS leaf signing, verification & group policy
    // -----------------------------------------------------------------------

    /// Read canonical ratchet-tree push-v2 context (`is_pq_ciphersuite`,
    /// `requires_account_identity_proof_v3`, `0x8013` leaf instances, `0xF2E3`
    /// leaf advertisement) for a live group.
    pub fn group_push_v2_context(
        &self,
        mls_group_id_hex: &str,
    ) -> Result<GroupPushV2Context, String> {
        let gid = parse_group_id(mls_group_id_hex)?;
        self.engine()?
            .group_push_v2_context(&gid)
            .map_err(|e| format!("group_push_v2_context failed: {e}"))
    }

    /// Check whether `gid` (or its resolved `ReInit` lineage head) is this
    /// account's trusted `0x800e` Device Group.
    pub(super) fn is_device_group_id(&self, gid: &GroupId) -> bool {
        self.storage
            .trusted_device_group_id()
            .ok()
            .flatten()
            .as_ref()
            == Some(gid)
            || self.storage.get_group(gid).ok().is_some_and(|g| {
                g.required_capabilities
                    .app_components
                    .contains(DEVICE_ROSTER_COMPONENT_ID)
            })
    }

    /// Zero-fetch privacy wall (`P0-27`): refuse outbound MLS mutations or
    /// network-triggering group operations while `gid` (or its resolved
    /// `ReInit` lineage head) is awaiting invitation confirmation or declined.
    pub(super) fn ensure_group_accepted(&self, gid: &GroupId, op: &str) -> Result<(), String> {
        let head = self.resolve_reinit_head(gid);
        if self.is_device_group_id(gid) || self.is_device_group_id(&head) {
            return Ok(());
        }
        if self.storage.get_group_confirmation(gid).is_unaccepted()
            || self.storage.get_group_confirmation(&head).is_unaccepted()
        {
            return Err(format!(
                "Refusing {op}: group invitation is pending confirmation or declined"
            ));
        }
        Ok(())
    }

    /// Check whether MIP-05 push token gossip (`447–449`) is permitted for this
    /// group. Refuses groups awaiting invitation acceptance (`pending_confirmation`),
    /// declined invitations, disbanded groups, or removed groups (resolved
    /// through `ReInit` lineage head).
    pub fn can_gossip_push_tokens_for_group(&self, mls_group_id_hex: &str) -> Result<bool, String> {
        let gid = parse_group_id(mls_group_id_hex)?;
        let head = self.resolve_reinit_head(&gid);
        let group = self
            .storage
            .get_group(&head)
            .map_err(|e| format!("unknown group: {e}"))?;
        let unaccepted = !self.is_device_group_id(&head)
            && (self.storage.get_group_confirmation(&gid).is_unaccepted()
                || self.storage.get_group_confirmation(&head).is_unaccepted());
        Ok(crate::push_v2::ensure_gossip_allowed_for_group(
            unaccepted,
            group.disbanded.is_some(),
            group.removed,
        )
        .is_ok())
    }

    /// Sign a `PushSignedRecordV2` using the active own MLS leaf signature key
    /// via RFC 9420 §5.1.2 `SignWithLabel("MarmotPushRecordV2", ...)` (zero
    /// Nostr signer prompts). Refuses while `pending_confirmation` or declined.
    pub fn sign_push_record_v2(
        &self,
        mls_group_id_hex: &str,
        platform: u8,
        server_pubkey_hex: &str,
        token_fingerprint: [u8; 12],
        owner_ts: u64,
        payload: PushSignedRecordV2Payload<'_>,
    ) -> Result<SignedPushRecordV2, String> {
        let gid = parse_group_id(mls_group_id_hex)?;
        let head = self.resolve_reinit_head(&gid);
        let group = self
            .storage
            .get_group(&head)
            .map_err(|e| format!("unknown group: {e}"))?;
        let unaccepted = !self.is_device_group_id(&head)
            && (self.storage.get_group_confirmation(&gid).is_unaccepted()
                || self.storage.get_group_confirmation(&head).is_unaccepted());
        crate::push_v2::ensure_gossip_allowed_for_group(
            unaccepted,
            group.disbanded.is_some(),
            group.removed,
        )?;
        let server_pubkey = parse_hex_32("server_pubkey_hex", server_pubkey_hex)?;
        self.engine()?
            .sign_push_record_v2(&head, platform, server_pubkey, token_fingerprint, owner_ts, payload)
            .map_err(|e| format!("Engine::sign_push_record_v2 failed: {e}"))
    }

    /// Verify an inbound `marmot-push-v2` record signature against the group's
    /// current canonical ratchet tree and `LeafNode[0x8013]`.
    pub fn verify_push_record_v2(
        &self,
        mls_group_id_hex: &str,
        input: &PushRecordV2VerificationInput<'_>,
        signature: &[u8],
    ) -> Result<Option<VerifiedPushRecordV2>, String> {
        let gid = parse_group_id(mls_group_id_hex)?;
        self.engine()?
            .verify_push_record_v2(&gid, input, signature)
            .map_err(|e| format!("Engine::verify_push_record_v2 failed: {e}"))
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
