//! Serializable partition structures for [`super::MarmotEngineStorage`].
//!
//! State is split into one `AccountPartition` plus one `GroupPartition` per MLS
//! group ID so incremental updates serialize and persist only the partitions
//! actually mutated by an engine call (`b"MDP1" || rmp_serde::to_vec_named`).

use cgka_traits::app_event::PendingAppMessageAuthority;
use cgka_traits::capabilities::{Capability, CapabilityRequirement, RequirementLevel};
use cgka_traits::convergence_pass::DurableConvergencePass;
use cgka_traits::engine::{GroupEvent, OutboundWelcome};
use cgka_traits::group_recovery::{GroupMemberRecovery, GroupRecoverySource};
use cgka_traits::group::{DisbandTombstone, Group, GroupReInitLineageEdge, InvitationAdmission};
use cgka_traits::maintenance::{
    DurableGroupEvolution, DurableTransportFanout, GroupMaintenanceState, KeyPackageLifecycleState,
    MaintenanceObligation, PeriodicMaintenancePolicy,
};
use cgka_traits::message::MessageRecord;
use cgka_traits::peeler::LocalWelcomeWrapKey;
use cgka_traits::ratchet_tree_reference::{
    OutboundRatchetTreeBlob, OutboundRatchetTreeBlobMetadata, OutboundRatchetTreeBlobState,
    RatchetTreeInviteCustodyRecord, RatchetTreeLocator, RatchetTreeReference,
};
use nostrblue_protocol::marmot_types::{
    MarmotOutboundWelcome, MarmotPendingWelcomeInfo, PeerPqKeyAlertSource,
};
use cgka_traits::storage::{
    AccountDeviceHistoryKey, AccountDeviceSignerBinding, ChangeNotDelivered, CommittedMembers,
    CommittedRoster, DeferredPeelGeneration, DeviceGroupWelcomeExpectation, DisbandCandidate,
    DisbandRequest, GroupStateCheckpointRef, IssuedPrivateKeyPackage, LeaveRequest,
    OwnCommitIntent, QueuedOutboundIntent, RosterRevision, RosterTagKey, SiblingAdd, StorageError,
    StorageResult, TransportGroupRoute,
};
use cgka_traits::transport::Timestamp;
use cgka_traits::transport_adapter::OutboundFanout;
use cgka_traits::types::{EpochId, GroupId, MemberId, MessageId};
use cgka_traits::welcome::PendingWelcome;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

pub const PARTITION_MAGIC: &[u8; 4] = b"MDP1";
pub const PARTITION_FORMAT_VERSION: u16 = 1;
pub const INGRESS_DEDUP_MARKER_CAPACITY: usize = 4_096;

pub fn encode_partition<T: Serialize>(value: &T) -> StorageResult<Vec<u8>> {
    let payload = rmp_serde::to_vec_named(value)
        .map_err(|e| StorageError::Serialization(format!("partition encode failed: {e}")))?;
    let mut out = Vec::with_capacity(PARTITION_MAGIC.len() + payload.len());
    out.extend_from_slice(PARTITION_MAGIC);
    out.extend_from_slice(&payload);
    Ok(out)
}

pub fn decode_partition<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> StorageResult<T> {
    let Some(body) = bytes.strip_prefix(PARTITION_MAGIC) else {
        return Err(StorageError::Serialization(
            "invalid Marmot partition magic header".into(),
        ));
    };
    rmp_serde::from_slice(body)
        .map_err(|e| StorageError::Serialization(format!("partition decode failed: {e}")))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredCapabilityRequirement {
    pub requires: Capability,
    pub level: RequirementLevel,
    pub description: String,
}

impl From<&CapabilityRequirement> for StoredCapabilityRequirement {
    fn from(value: &CapabilityRequirement) -> Self {
        Self {
            requires: value.requires,
            level: value.level.clone(),
            description: value.description.to_string(),
        }
    }
}

impl From<StoredCapabilityRequirement> for CapabilityRequirement {
    fn from(value: StoredCapabilityRequirement) -> Self {
        Self {
            requires: value.requires,
            level: value.level,
            description: intern_capability_description(value.description),
        }
    }
}

const MAX_INTERNED_CAP_DESCRIPTIONS: usize = 256;
const MAX_INTERNED_DESC_LEN: usize = 256;

fn intern_capability_description(description: String) -> &'static str {
    if description.len() > MAX_INTERNED_DESC_LEN {
        return "custom capability";
    }
    static INTERNER: OnceLock<Mutex<HashMap<String, &'static str>>> = OnceLock::new();
    let interner = INTERNER.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = interner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(&interned) = guard.get(description.as_str()) {
        return interned;
    }
    if guard.len() >= MAX_INTERNED_CAP_DESCRIPTIONS {
        return "custom capability";
    }
    let interned: &'static str = Box::leak(description.clone().into_boxed_str());
    guard.insert(description, interned);
    interned
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredInvitationAdmission {
    pub generation: [u8; 32],
    pub created_locally: bool,
    pub via_welcome: Option<MessageId>,
}

/// Durable app-projection confirmation state matching MDK `marmot-app`
/// (`pending_confirmation`, `declined`, `via_welcome_message_id_hex`, `welcomer_account_id_hex`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredGroupConfirmation {
    #[serde(default)]
    pub pending_confirmation: bool,
    #[serde(default)]
    pub declined: bool,
    #[serde(default)]
    pub decline_leave_pending: bool,
    #[serde(default)]
    pub via_welcome_message_id_hex: Option<String>,
    #[serde(default)]
    pub welcomer_account_id_hex: Option<String>,
}

/// Transition input for [`StoredGroupConfirmation::apply_confirmation_state`],
/// matching MDK `marmot-app/src/groups.rs` 1:1 with explicit durable `Declined`
/// separation (so a failed Leave can never promote a declined group to Known).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GroupConfirmationProjection {
    Preserve,
    PendingWithoutWelcome,
    Accepted,
    Declined {
        leave_pending: bool,
    },
    ReInitAutoAccepted {
        via_welcome_message_id_hex: String,
        welcomer_account_id_hex: Option<String>,
    },
    Welcome {
        explicitly_confirmed: bool,
        via_welcome_message_id_hex: String,
        welcomer_account_id_hex: Option<String>,
    },
}

impl StoredGroupConfirmation {
    /// Returns `true` when this group is still unaccepted (either awaiting
    /// confirmation or durably declined) and must stay behind the zero-fetch
    /// privacy wall.
    pub fn is_unaccepted(&self) -> bool {
        self.pending_confirmation || self.declined
    }

    /// Apply one confirmation state transition. Returns `true` iff the host
    /// should clear local archive intent (strictly for a non-replayed
    /// consented rejoin where `explicitly_confirmed == true`).
    pub fn apply_confirmation_state(&mut self, state: GroupConfirmationProjection) -> bool {
        match state {
            GroupConfirmationProjection::Preserve => false,
            GroupConfirmationProjection::PendingWithoutWelcome => {
                self.pending_confirmation = true;
                self.declined = false;
                self.decline_leave_pending = false;
                false
            }
            GroupConfirmationProjection::Accepted => {
                self.pending_confirmation = false;
                self.declined = false;
                self.decline_leave_pending = false;
                false
            }
            GroupConfirmationProjection::Declined { leave_pending } => {
                self.pending_confirmation = leave_pending;
                self.declined = true;
                self.decline_leave_pending = leave_pending;
                false
            }
            GroupConfirmationProjection::ReInitAutoAccepted {
                via_welcome_message_id_hex,
                welcomer_account_id_hex,
            } => {
                self.pending_confirmation = false;
                self.declined = false;
                self.decline_leave_pending = false;
                self.via_welcome_message_id_hex = Some(via_welcome_message_id_hex);
                if let Some(welcomer) = welcomer_account_id_hex {
                    self.welcomer_account_id_hex = Some(welcomer);
                }
                false
            }
            GroupConfirmationProjection::Welcome {
                explicitly_confirmed,
                via_welcome_message_id_hex,
                welcomer_account_id_hex,
            } => {
                // Short-circuit only on a true replay: an already-resolved
                // group (accepted or finalized decline) whose recorded welcome
                // id matches the incoming one. A genuine re-invite carries a
                // *different* `via_welcome` id and MUST re-surface as pending
                // even though MLS auto-joined.
                if !self.pending_confirmation
                    && self.via_welcome_message_id_hex.as_deref()
                        == Some(via_welcome_message_id_hex.as_str())
                {
                    return false;
                }
                self.pending_confirmation = !explicitly_confirmed;
                self.declined = false;
                self.decline_leave_pending = false;
                self.via_welcome_message_id_hex = Some(via_welcome_message_id_hex);
                self.welcomer_account_id_hex = welcomer_account_id_hex;
                explicitly_confirmed
            }
        }
    }
}

impl From<&InvitationAdmission> for StoredInvitationAdmission {
    fn from(v: &InvitationAdmission) -> Self {
        Self {
            generation: v.generation,
            created_locally: v.created_locally,
            via_welcome: v.via_welcome.clone(),
        }
    }
}

impl From<StoredInvitationAdmission> for InvitationAdmission {
    fn from(v: StoredInvitationAdmission) -> Self {
        Self {
            generation: v.generation,
            created_locally: v.created_locally,
            via_welcome: v.via_welcome,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredCommittedRoster {
    pub revision: u64,
    pub members: Vec<MemberId>,
}

impl StoredCommittedRoster {
    pub fn to_committed_roster(&self) -> CommittedRoster {
        CommittedRoster {
            revision: RosterRevision(self.revision),
            members: CommittedMembers::from_ids(self.members.iter().cloned()),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct StoredWelcomeWrapKey {
    pub key_package_ref: Vec<u8>,
    pub kem_id: u16,
    pub wrap_pk: Vec<u8>,
    pub wrap_sk: Vec<u8>,
    pub created_at: u64,
    #[serde(default)]
    pub not_after: Option<u64>,
    pub delivery_kind: u8,
}

impl From<&LocalWelcomeWrapKey> for StoredWelcomeWrapKey {
    fn from(k: &LocalWelcomeWrapKey) -> Self {
        Self {
            key_package_ref: k.key_package_ref.clone(),
            kem_id: k.kem_id,
            wrap_pk: k.wrap_pk.clone(),
            wrap_sk: k.wrap_sk.as_slice().to_vec(),
            created_at: k.created_at.0,
            not_after: k.not_after.map(|t| t.0),
            delivery_kind: k.delivery_kind,
        }
    }
}

impl StoredWelcomeWrapKey {
    pub fn to_local(&self) -> LocalWelcomeWrapKey {
        LocalWelcomeWrapKey {
            key_package_ref: self.key_package_ref.clone(),
            kem_id: self.kem_id,
            wrap_pk: self.wrap_pk.clone(),
            wrap_sk: Zeroizing::new(self.wrap_sk.clone()),
            created_at: Timestamp(self.created_at),
            not_after: self.not_after.map(Timestamp),
            delivery_kind: self.delivery_kind,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct StoredHistoryKey {
    pub marmot_identity: Vec<u8>,
    pub ciphersuite: u16,
    pub public_key: Vec<u8>,
    pub private_key: Vec<u8>,
}

impl From<&AccountDeviceHistoryKey> for StoredHistoryKey {
    fn from(k: &AccountDeviceHistoryKey) -> Self {
        Self {
            marmot_identity: k.marmot_identity.as_slice().to_vec(),
            ciphersuite: k.ciphersuite,
            public_key: k.public_key.clone(),
            private_key: k.private_key.as_slice().to_vec(),
        }
    }
}

impl StoredHistoryKey {
    pub fn to_history_key(&self) -> AccountDeviceHistoryKey {
        AccountDeviceHistoryKey {
            marmot_identity: MemberId::new(self.marmot_identity.clone()),
            ciphersuite: self.ciphersuite,
            public_key: self.public_key.clone(),
            private_key: Zeroizing::new(self.private_key.clone()),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredRatchetTreeBlob {
    pub blob_sha256: [u8; 32],
    pub blob_size: u32,
    pub group_id: GroupId,
    pub source_epoch: EpochId,
    pub target_epoch: EpochId,
    pub origin_commit_id: Option<MessageId>,
    pub ciphertext: Vec<u8>,
    pub upload_secret_key: [u8; 32],
    pub locators: Vec<RatchetTreeLocator>,
    pub attempted_locators: Vec<RatchetTreeLocator>,
    pub state: OutboundRatchetTreeBlobState,
    pub created_at: u64,
    pub uploaded_at: Option<u64>,
    pub available_until: Option<u64>,
    pub last_verified_at: Option<u64>,
    pub repair_attempts: u32,
    pub delete_attempts: u32,
    pub next_retry_at: Option<u64>,
    pub condemn_reason: Option<String>,
}

impl Drop for StoredRatchetTreeBlob {
    fn drop(&mut self) {
        self.upload_secret_key.zeroize();
    }
}

impl From<&OutboundRatchetTreeBlob> for StoredRatchetTreeBlob {
    fn from(b: &OutboundRatchetTreeBlob) -> Self {
        Self {
            blob_sha256: b.blob_sha256,
            blob_size: b.blob_size,
            group_id: b.group_id.clone(),
            source_epoch: b.source_epoch,
            target_epoch: b.target_epoch,
            origin_commit_id: b.origin_commit_id.clone(),
            ciphertext: b.ciphertext.clone(),
            upload_secret_key: b.upload_secret_key,
            locators: b.locators.clone(),
            attempted_locators: b.attempted_locators.clone(),
            state: b.state,
            created_at: b.created_at,
            uploaded_at: b.uploaded_at,
            available_until: b.available_until,
            last_verified_at: b.last_verified_at,
            repair_attempts: b.repair_attempts,
            delete_attempts: b.delete_attempts,
            next_retry_at: b.next_retry_at,
            condemn_reason: b.condemn_reason.clone(),
        }
    }
}

impl StoredRatchetTreeBlob {
    pub fn to_outbound(&self) -> OutboundRatchetTreeBlob {
        OutboundRatchetTreeBlob {
            blob_sha256: self.blob_sha256,
            blob_size: self.blob_size,
            group_id: self.group_id.clone(),
            source_epoch: self.source_epoch,
            target_epoch: self.target_epoch,
            origin_commit_id: self.origin_commit_id.clone(),
            ciphertext: self.ciphertext.clone(),
            upload_secret_key: self.upload_secret_key,
            locators: self.locators.clone(),
            attempted_locators: self.attempted_locators.clone(),
            state: self.state,
            created_at: self.created_at,
            uploaded_at: self.uploaded_at,
            available_until: self.available_until,
            last_verified_at: self.last_verified_at,
            repair_attempts: self.repair_attempts,
            delete_attempts: self.delete_attempts,
            next_retry_at: self.next_retry_at,
            condemn_reason: self.condemn_reason.clone(),
        }
    }

    pub fn to_metadata(&self) -> OutboundRatchetTreeBlobMetadata {
        OutboundRatchetTreeBlobMetadata {
            blob_sha256: self.blob_sha256,
            blob_size: self.blob_size,
            group_id: self.group_id.clone(),
            source_epoch: self.source_epoch,
            target_epoch: self.target_epoch,
            origin_commit_id: self.origin_commit_id.clone(),
            locators: self.locators.clone(),
            attempted_locators: self.attempted_locators.clone(),
            state: self.state,
            created_at: self.created_at,
            uploaded_at: self.uploaded_at,
            available_until: self.available_until,
            last_verified_at: self.last_verified_at,
            repair_attempts: self.repair_attempts,
            delete_attempts: self.delete_attempts,
            next_retry_at: self.next_retry_at,
            condemn_reason: self.condemn_reason.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredRosterTagKey {
    pub slot: [u8; 32],
    pub tag_signature_key: Vec<u8>,
    pub held_as_removed: bool,
    pub last_seen_at: u64,
    pub seen_seq: u64,
}

impl StoredRosterTagKey {
    pub fn to_roster_tag_key(&self) -> RosterTagKey {
        RosterTagKey {
            slot: self.slot,
            tag_signature_key: self.tag_signature_key.clone(),
            held_as_removed: self.held_as_removed,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredSiblingAdd {
    pub group_id: GroupId,
    pub slot: [u8; 32],
    pub added_at: u64,
}

impl From<&SiblingAdd> for StoredSiblingAdd {
    fn from(v: &SiblingAdd) -> Self {
        Self {
            group_id: v.group_id.clone(),
            slot: v.slot,
            added_at: v.added_at,
        }
    }
}

impl StoredSiblingAdd {
    pub fn to_sibling_add(&self) -> SiblingAdd {
        SiblingAdd {
            group_id: self.group_id.clone(),
            slot: self.slot,
            added_at: self.added_at,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForgottenGroupRecord {
    pub forgotten_at: u64,
    pub awaiting_welcome: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredTransportRoute {
    pub group_id: GroupId,
    pub source_epoch: EpochId,
}

impl StoredTransportRoute {
    pub fn to_route(&self, transport_group_id: Vec<u8>) -> TransportGroupRoute {
        TransportGroupRoute {
            transport_group_id,
            group_id: self.group_id.clone(),
            source_epoch: self.source_epoch,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredPendingAppEvent {
    pub message_id: MessageId,
    pub message_insert_order: u64,
    pub event: GroupEvent,
}

/// Snapshot of a group's state (either full or state-scoped).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredGroupSnapshot {
    pub group: Group,
    pub convergence_policy: Option<Vec<u8>>,
    pub validated_tree_marker: Option<Vec<u8>>,
    pub openmls_group_values: BTreeMap<Vec<u8>, Vec<u8>>,
    /// Present only for full snapshots (`create_group_snapshot`); `None` for
    /// state-scoped snapshots (`create_group_state_snapshot`).
    pub messages: Option<Vec<MessageRecord>>,
    /// Original global monotonic insert orders for `messages` so full-snapshot
    /// restore preserves cross-group ordering without resetting orders to `1..N`.
    #[serde(default)]
    pub message_insert_orders: Option<Vec<(Vec<u8>, u64)>>,
    pub queued_outbound_intents: Option<Vec<QueuedOutboundIntent>>,
    /// Retained only for backward-compatible deserialization of pre-fix
    /// snapshots; never populated on new captures and never applied on restore
    /// (MDK contract: surviving live outbox rows are preserved, discarded
    /// messages' outbox rows are pruned).
    #[serde(default)]
    pub pending_application_events: Option<Vec<StoredPendingAppEvent>>,
    pub fingerprint: [u8; 32],
}

/// Branch-addressed canonical group-state checkpoint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredGroupCheckpoint {
    pub meta: GroupStateCheckpointRef,
    pub group: Group,
    pub validated_tree_marker: Option<Vec<u8>>,
    pub openmls_group_values: BTreeMap<Vec<u8>, Vec<u8>>,
}

/// Persisted `0xF2E1` external ratchet-tree Welcome awaiting explicit user
/// acceptance and Blossom blob download. Stored inside `AccountPartition` so
/// pending invitations survive page reloads and worker restarts without
/// auto-fetching untrusted URLs.
#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct StoredPendingRatchetTreeWelcome {
    pub welcome_id_hex: String,
    pub gift_wrap_json: String,
    pub seal_json: String,
    pub rumor_json: String,
    pub tree_key: [u8; 32],
    #[zeroize(skip)]
    pub reference: RatchetTreeReference,
    #[zeroize(skip)]
    pub info: MarmotPendingWelcomeInfo,
    /// Authenticated predecessor `encrypted-media.v2` Blossom endpoints, populated
    /// strictly when `RatchetTreeFetchInspection::Ready` matched a `ReInit`
    /// predecessor that is already accepted (`!pending_confirmation && !declined`).
    #[serde(default)]
    #[zeroize(skip)]
    pub reinit_predecessor_blossom_endpoints: Vec<String>,
}

/// Validated single-use private KeyPackage handed off by a linked sibling over
/// inner `kind 460` inside the trusted `0x800e` device group.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredSiblingKeyPackage {
    pub ciphersuite: u16,
    pub kp_ref_hex: String,
    pub key_package_bytes: Vec<u8>,
    pub not_after: u64,
}

/// Durable stashed `kind 461` sibling Welcome awaiting either chat copy
/// removal/unrecoverable (`held_group_id_hex.is_some()`) or external `0xF2E1`
/// ratchet-tree blob fetch before joining.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredStashedSiblingWelcome {
    pub message_id_hex: String,
    pub raw_content: Vec<u8>,
    pub created_at: u64,
    #[serde(default)]
    pub received_at: u64,
    #[serde(default)]
    pub held_group_id_hex: Option<String>,
}

/// Pinned SHA-256 hash of a peer account's verified `0x8011` ML-DSA-44 public key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredPeerPqPin {
    pub pq_key_hash: [u8; 32],
    #[serde(default)]
    pub pinned_at: u64,
    #[serde(default)]
    pub superseded: bool,
}

/// Baseline scanned leaf record for pre-compromise peer PQ key pinning.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredGroupLeafPqKey {
    pub leaf_index: u32,
    pub account_id_hex: String,
    #[serde(default)]
    pub pq_key_hash: Option<[u8; 32]>,
    #[serde(default)]
    pub downgraded: bool,
    #[serde(default)]
    pub incarnation_epoch: u64,
    #[serde(default)]
    pub held: bool,
    #[serde(default)]
    pub signature_key_hash: [u8; 32],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoredGroupRecoveryRole {
    Recipient,
    Coordinator,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoredGroupRecoveryPhase {
    Request,
    Challenge,
    Grant,
    AwaitWelcome,
    Publishing,
    Complete,
    Parked,
}

/// Durable `kind 1159` authenticated group-recovery handshake record persisted
/// inside `AccountPartition` (Recipient & Coordinator roles).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredGroupRecoveryRecord {
    pub group_id_hex: String,
    pub role: StoredGroupRecoveryRole,
    pub request_id: [u8; 32],
    pub peer_pubkey_hex: String,
    pub phase: StoredGroupRecoveryPhase,
    pub expires_at: u64,
    pub retry_at: u64,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default)]
    pub total_attempts: u32,
    #[serde(default)]
    pub native_epoch: Option<u64>,
    #[serde(default)]
    pub candidate_set_hash: Option<[u8; 32]>,
    #[serde(default)]
    pub device_key_hash: Option<[u8; 32]>,
    #[serde(default)]
    pub source: Option<GroupRecoverySource>,
    #[serde(default)]
    pub grant: Option<GroupMemberRecovery>,
    #[serde(default)]
    pub commit_cooldown_until: Option<u64>,
    #[serde(default)]
    pub created_at: u64,
}

/// Durable `kind 475` small-state item persisted inside `AccountPartition`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredSmallStateItem {
    pub chat: String,
    /// `"read"` | `"pin"` | `"archive"` | `"mute"`
    pub item: String,
    pub version: u64,
    pub change_id: String,
    pub encoded_value: String,
    #[serde(default)]
    pub owed: bool,
}

/// Durable `kind 475` shared invitation accept/decline decision persisted
/// inside `AccountPartition` (`item == "invite"`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredSmallStateInviteDecision {
    pub chat: String,
    pub generation_hex: String,
    pub version: u64,
    pub change_id: String,
    pub accepted: bool,
    #[serde(default)]
    pub owed: bool,
}

/// Broadcast schedule for `kind 475` / `kind 476` small-state recovery.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredSmallStateSchedule {
    #[serde(default)]
    pub started: bool,
    #[serde(default)]
    pub request_owed: bool,
    #[serde(default)]
    pub answer_owed: bool,
    #[serde(default)]
    pub last_broadcast_at: Option<u64>,
    #[serde(default)]
    pub last_broadcast_tip: Option<u64>,
    #[serde(default)]
    pub last_broadcast_devices: Vec<String>,
}

/// Durable record for an observed `kind 30443` sign-in slot outside our roster.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredUnrecognizedSignIn {
    pub slot_id_hex: String,
    #[serde(default)]
    pub client: String,
    pub appeared_at: u64,
    pub last_seen_at: u64,
    #[serde(default)]
    pub before_this_device: bool,
    #[serde(default = "default_true_bool")]
    pub signed_in: bool,
    /// `"prompt"` | `"not_now"` | `"rejected"` | `"dismissed_elsewhere"`
    #[serde(default)]
    pub answer: String,
    #[serde(default)]
    pub answered_at: Option<u64>,
    #[serde(default)]
    pub other_pq_key: bool,
}

fn default_true_bool() -> bool {
    true
}

/// Durable compromise warning record (rejected sign-in or foreign own-slot KP).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredCompromiseWarning {
    /// `"rejected_sign_in"` | `"foreign_own_slot_kp"`
    pub reason: String,
    pub slot_id_hex: String,
    #[serde(default)]
    pub key_package_ref_hex: Option<String>,
    pub occurred_at: u64,
    #[serde(default)]
    pub seen: bool,
    #[serde(default)]
    pub detail: String,
}

/// Persisted local device MIP-05 `marmot-push-v2` registration config so the
/// engine/worker can automatically announce (`kind 447`) on group join/accept
/// and rotate/remove (`kind 449`) on leaf rotation or departure.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct StoredLocalPushConfigV2 {
    pub platform: String,
    pub token_utf8: String,
    pub server_pubkey_hex: String,
    pub server_kem_pk_hex: String,
    #[serde(default)]
    pub relay_hint: Option<String>,
    #[serde(default)]
    pub updated_at: u64,
}

/// Verified per-group `marmot-push-v2` token record keyed canonically by
/// `(member_id_hex, leaf_index, leaf_instance_id_hex, leaf_sig_key_hash_hex)`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredPushTokenRecordV2 {
    pub member_id_hex: String,
    pub leaf_index: u32,
    pub leaf_instance_id_hex: String,
    pub leaf_sig_key_hash_hex: String,
    pub platform: String,
    pub token_fingerprint: String,
    pub server_pubkey_hex: String,
    #[serde(default)]
    pub relay_hint: Option<String>,
    /// Exact `2,170`-byte `XWingDraft06` `EncryptedTokenV2` chunk (Base64).
    pub encrypted_token_b64: String,
    pub owner_ts: u64,
    pub owner_sig_b64: String,
    pub record_digest_v2_hex: String,
}

/// Verified per-group `marmot-push-v2` removal tombstone (`kind 449`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredPushTokenTombstoneV2 {
    pub member_id_hex: String,
    pub leaf_index: u32,
    pub leaf_instance_id_hex: String,
    pub leaf_sig_key_hash_hex: String,
    pub platform: String,
    pub token_fingerprint: String,
    pub server_pubkey_hex: String,
    pub owner_ts: u64,
    pub owner_sig_b64: String,
    pub record_digest_v2_hex: String,
}

/// Persisted `kind 478` account PQ seed transfer hold / adoption state.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredPqSeedState {
    /// `true` once this device holds the account's canonical `0x8011` seed
    /// (founded the PQ device group, adopted a `kind 478` transfer, or already
    /// matched the linker's leaf `0x8011` key).
    #[serde(default)]
    pub holds_account_key: bool,
    /// Unix timestamp until which private KP issuance (`kind 459` replies) is
    /// held while waiting for `kind 478` seed transfer after joining a PQ
    /// device group (`SEED_HOLD_SECS = 3600`).
    #[serde(default)]
    pub seed_hold_until: Option<u64>,
    /// Newly adopted 32-byte ML-DSA-44 seed awaiting main-thread `kind 490`
    /// proof signing (`ApplyPqSeedProofs`). Cleared once proofs are applied.
    #[serde(default)]
    pub pending_adopted_seed: Option<[u8; 32]>,
    /// Device slots that have already been sent the account PQ seed (in-memory
    /// repeat schedule drives retries; persisted set records settled handoffs).
    #[serde(default)]
    pub seed_sent_slots: BTreeMap<String, u64>,
}

/// Persisted peer `0x8011` PQ key conflict or downgrade alert.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredPeerPqKeyAlert {
    pub account_id_hex: String,
    #[serde(default)]
    pub observed_pq_key_hash: Option<[u8; 32]>,
    #[serde(default)]
    pub pinned_pq_key_hash: Option<[u8; 32]>,
    #[serde(default)]
    pub group_id_hex: Option<String>,
    #[serde(default)]
    pub leaf_index: Option<u32>,
    pub source: PeerPqKeyAlertSource,
    #[serde(default)]
    pub first_seen_at: u64,
    #[serde(default)]
    pub dismissed: bool,
}

fn default_next_message_insert_order() -> u64 {
    1
}

/// Account-wide partition serialized atomically when account-scoped records change.
#[derive(Clone, Serialize, Deserialize)]
pub struct AccountPartition {
    pub format_version: u16,
    /// Deterministic 32-byte FIPS 204 seed for this account's local ML-DSA-44 `0x8011` keypair.
    #[serde(default)]
    pub ml_dsa_seed: Option<[u8; 32]>,
    /// Stable 32-byte primary KeyPackage `d`-slot ID for this device.
    #[serde(default)]
    pub primary_kp_slot: Option<[u8; 32]>,
    /// Account-scoped OpenMLS entries (`KeyPackage`, `Psk`, `EncryptionKeyPair`, `SignatureKeyPair`).
    #[serde(default)]
    pub openmls_account_values: BTreeMap<Vec<u8>, Vec<u8>>,
    /// Local `0x8014` PQ welcome wrap keys keyed by raw `KeyPackageRef` bytes.
    #[serde(default)]
    pub welcome_wrap_keys: BTreeMap<Vec<u8>, StoredWelcomeWrapKey>,
    #[serde(default)]
    pub account_device_signers: BTreeMap<Vec<u8>, AccountDeviceSignerBinding>,
    #[serde(default)]
    pub account_device_history_keys: BTreeMap<(Vec<u8>, u16), StoredHistoryKey>,
    #[serde(default)]
    pub device_group_welcome_expectations: BTreeMap<Vec<u8>, DeviceGroupWelcomeExpectation>,
    #[serde(default)]
    pub welcomes: BTreeMap<Vec<u8>, PendingWelcome>,
    #[serde(default)]
    pub pending_ratchet_tree_welcomes: BTreeMap<String, StoredPendingRatchetTreeWelcome>,
    #[serde(default)]
    pub handled_welcome_ids: Vec<String>,
    #[serde(default)]
    pub features: BTreeMap<String, StoredCapabilityRequirement>,
    #[serde(default)]
    pub disband_tombstones: BTreeMap<Vec<u8>, DisbandTombstone>,
    #[serde(default)]
    pub reinit_lineage: Vec<GroupReInitLineageEdge>,
    #[serde(default)]
    pub forgotten_groups: BTreeMap<Vec<u8>, ForgottenGroupRecord>,
    #[serde(default)]
    pub transport_routes: BTreeMap<Vec<u8>, StoredTransportRoute>,
    #[serde(default)]
    pub outbound_fanouts: Vec<OutboundFanout>,
    #[serde(default)]
    pub ingress_dedup_markers: VecDeque<Vec<u8>>,
    #[serde(default)]
    pub key_package_lifecycles: BTreeMap<u16, KeyPackageLifecycleState>,
    #[serde(default)]
    pub maintenance_obligations: Vec<MaintenanceObligation>,
    #[serde(default)]
    pub group_evolutions: Vec<DurableGroupEvolution>,
    #[serde(default)]
    pub transport_fanouts: Vec<DurableTransportFanout>,
    #[serde(default)]
    pub periodic_maintenance_policy: PeriodicMaintenancePolicy,
    #[serde(default)]
    pub issued_private_key_packages: Vec<IssuedPrivateKeyPackage>,
    #[serde(default)]
    pub sibling_adds: Vec<StoredSiblingAdd>,
    #[serde(default)]
    pub outbound_ratchet_tree_blobs: BTreeMap<[u8; 32], StoredRatchetTreeBlob>,
    #[serde(default)]
    pub ratchet_tree_invite_custody: BTreeMap<String, RatchetTreeInviteCustodyRecord>,
    #[serde(default)]
    pub pending_ref_high_water: u64,
    #[serde(default)]
    pub committed_roster_revision_counter: u64,
    /// Account-wide globally monotonic message insert order so cross-group
    /// `list_pending_application_events` ordering matches MDK SQLite AUTOINCREMENT.
    #[serde(default = "default_next_message_insert_order")]
    pub next_message_insert_order: u64,
    /// Durable per-`(mls_group_id_hex, normalized_relay_url)` high-water `created_at`
    /// cursors so group sync fetches incremental deltas rather than full history.
    #[serde(default)]
    pub group_sync_cursors: BTreeMap<(String, String), u64>,
    /// MLS group ID (lowercase hex) of this account's trusted `0x800e` device
    /// group, restored into `Engine::set_device_tag_group` on every reopen.
    #[serde(default)]
    pub trusted_device_group_id_hex: Option<String>,
    /// Validated single-use private sibling KeyPackages received over inner
    /// `kind 460`, keyed by lowercase sender `DeviceSlotId` hex.
    #[serde(default)]
    pub received_sibling_key_packages: BTreeMap<String, Vec<StoredSiblingKeyPackage>>,
    /// Durable stashed `kind 461` sibling Welcomes (`Held` or awaiting `0xF2E1`
    /// ratchet-tree blob fetch), keyed by lowercase carrier message ID hex.
    #[serde(default)]
    pub stashed_sibling_welcomes: BTreeMap<String, StoredStashedSiblingWelcome>,
    /// Local invitation acceptance/decline decisions keyed by
    /// `InvitationAdmission::generation` (`true` = accepted, `false` = declined)
    /// so sibling/ReInit joins inherit prior decisions accurately.
    #[serde(default)]
    pub confirmed_invitation_generations: BTreeMap<[u8; 32], bool>,
    /// Durable staged external ratchet-tree (`0xF2E1`) invite Welcomes keyed by
    /// `pending_ref` so worker restart mid-upload never orphans staged Welcomes.
    #[serde(default)]
    pub staged_external_invite_welcomes: BTreeMap<u64, Vec<OutboundWelcome>>,
    /// Pre-compromise `0x8011` ML-DSA-44 peer key pins keyed by lowercase
    /// peer account pubkey hex.
    #[serde(default)]
    pub peer_pq_key_pins: BTreeMap<String, Vec<StoredPeerPqPin>>,
    /// Baseline scanned peer leaves per lowercase MLS group ID hex.
    #[serde(default)]
    pub group_leaf_pq_keys: BTreeMap<String, Vec<StoredGroupLeafPqKey>>,
    /// Groups that have been scanned at least once for `0x8011` peer PQ keys.
    #[serde(default)]
    pub group_pq_key_scanned: BTreeSet<String>,
    /// Persisted peer `0x8011` PQ key conflict / downgrade alerts.
    #[serde(default)]
    pub peer_pq_key_alerts: Vec<StoredPeerPqKeyAlert>,
    /// Full post-confirmation outbound Welcomes (`PreWrapped` + `ClassicalRumor`)
    /// held across cold restarts for `CompletionUnknown` commit fanouts, keyed
    /// by lowercase outer commit `message_id_hex`.
    #[serde(default)]
    pub pending_fanout_welcomes: BTreeMap<String, Vec<MarmotOutboundWelcome>>,
    /// Timestamp when this device's own leaf in `(device_group_id_hex, ciphersuite)`
    /// was first observed advertising a secondary ciphersuite (`0x0020`), used
    /// to enforce the 15-minute secondary advertisement dwell before first publish.
    #[serde(default)]
    pub secondary_advertised_since: BTreeMap<(String, u16), u64>,
    /// Normalized relay URLs that last confirmed each ciphersuite's `kind 30443`
    /// KeyPackage so NIP-65 write-relay changes trigger automatic republication.
    #[serde(default)]
    pub kp_published_relays: BTreeMap<u16, Vec<String>>,
    /// Durable `kind 1159` authenticated group-recovery handshake records
    /// (Recipient & Coordinator roles).
    #[serde(default)]
    pub group_recoveries: Vec<StoredGroupRecoveryRecord>,
    /// Account-wide `0x8011` PQ seed transfer (`kind 478`) hold & adoption state.
    #[serde(default)]
    pub pq_seed_state: StoredPqSeedState,
    /// Replicated small-state items (`kind 475`: read/pin/archive/mute) keyed by `(chat, item)`.
    #[serde(default)]
    pub small_state_items: BTreeMap<(String, String), StoredSmallStateItem>,
    /// Replicated shared invitation decisions (`kind 475` `item == "invite"`) keyed by `(chat, generation_hex)`.
    #[serde(default)]
    pub small_state_invites: BTreeMap<(String, String), StoredSmallStateInviteDecision>,
    /// Small-state broadcast & request recovery schedule (`kind 475`/`476`).
    #[serde(default)]
    pub small_state_schedule: StoredSmallStateSchedule,
    /// Whether this device has completed its initial `kind 30443` sign-in baseline scan.
    #[serde(default)]
    pub sign_in_baseline_taken: bool,
    /// Observed unrecognized `kind 30443` slots keyed by lowercase slot hex.
    #[serde(default)]
    pub unrecognized_sign_ins: BTreeMap<String, StoredUnrecognizedSignIn>,
    /// Observed compromise warning records (rejected sign-ins & foreign own-slot KPs).
    #[serde(default)]
    pub compromise_warnings: Vec<StoredCompromiseWarning>,
    /// Local device's MIP-05 `marmot-push-v2` configuration (if enabled).
    #[serde(default)]
    pub local_push_v2_config: Option<StoredLocalPushConfigV2>,
}

impl Default for AccountPartition {
    fn default() -> Self {
        Self {
            format_version: PARTITION_FORMAT_VERSION,
            ml_dsa_seed: None,
            primary_kp_slot: None,
            openmls_account_values: BTreeMap::new(),
            welcome_wrap_keys: BTreeMap::new(),
            account_device_signers: BTreeMap::new(),
            account_device_history_keys: BTreeMap::new(),
            device_group_welcome_expectations: BTreeMap::new(),
            welcomes: BTreeMap::new(),
            pending_ratchet_tree_welcomes: BTreeMap::new(),
            handled_welcome_ids: Vec::new(),
            features: BTreeMap::new(),
            disband_tombstones: BTreeMap::new(),
            reinit_lineage: Vec::new(),
            forgotten_groups: BTreeMap::new(),
            transport_routes: BTreeMap::new(),
            outbound_fanouts: Vec::new(),
            ingress_dedup_markers: VecDeque::new(),
            key_package_lifecycles: BTreeMap::new(),
            maintenance_obligations: Vec::new(),
            group_evolutions: Vec::new(),
            transport_fanouts: Vec::new(),
            periodic_maintenance_policy: PeriodicMaintenancePolicy::default(),
            issued_private_key_packages: Vec::new(),
            sibling_adds: Vec::new(),
            outbound_ratchet_tree_blobs: BTreeMap::new(),
            ratchet_tree_invite_custody: BTreeMap::new(),
            pending_ref_high_water: 0,
            committed_roster_revision_counter: 0,
            next_message_insert_order: default_next_message_insert_order(),
            group_sync_cursors: BTreeMap::new(),
            trusted_device_group_id_hex: None,
            received_sibling_key_packages: BTreeMap::new(),
            stashed_sibling_welcomes: BTreeMap::new(),
            confirmed_invitation_generations: BTreeMap::new(),
            staged_external_invite_welcomes: BTreeMap::new(),
            peer_pq_key_pins: BTreeMap::new(),
            group_leaf_pq_keys: BTreeMap::new(),
            group_pq_key_scanned: BTreeSet::new(),
            peer_pq_key_alerts: Vec::new(),
            pending_fanout_welcomes: BTreeMap::new(),
            secondary_advertised_since: BTreeMap::new(),
            kp_published_relays: BTreeMap::new(),
            group_recoveries: Vec::new(),
            pq_seed_state: StoredPqSeedState::default(),
            small_state_items: BTreeMap::new(),
            small_state_invites: BTreeMap::new(),
            small_state_schedule: StoredSmallStateSchedule::default(),
            sign_in_baseline_taken: false,
            unrecognized_sign_ins: BTreeMap::new(),
            compromise_warnings: Vec::new(),
            local_push_v2_config: None,
        }
    }
}

/// Rarely-mutated per-group anchor partition serialized independently of hot
/// chat traffic so sending/receiving application messages does not re-encode
/// retained MLS snapshots and checkpoints.
#[derive(Clone, Serialize, Deserialize)]
pub struct GroupAnchorsPartition {
    pub format_version: u16,
    #[serde(default)]
    pub snapshots: BTreeMap<String, StoredGroupSnapshot>,
    #[serde(default)]
    pub checkpoints: BTreeMap<String, StoredGroupCheckpoint>,
}

impl Default for GroupAnchorsPartition {
    fn default() -> Self {
        Self {
            format_version: PARTITION_FORMAT_VERSION,
            snapshots: BTreeMap::new(),
            checkpoints: BTreeMap::new(),
        }
    }
}

/// Per-group partition serialized independently so mutating one group never rewrites others.
#[derive(Clone, Serialize, Deserialize)]
pub struct GroupPartition {
    pub format_version: u16,
    #[serde(default)]
    pub group: Option<Group>,
    #[serde(default)]
    pub invitation_admission: Option<StoredInvitationAdmission>,
    #[serde(default)]
    pub confirmation: StoredGroupConfirmation,
    #[serde(default)]
    pub committed_roster: Option<StoredCommittedRoster>,
    /// Group-scoped OpenMLS entries (`Tree`, `GroupContext`, `GroupState`, `EpochSecrets`, etc.).
    #[serde(default)]
    pub openmls_group_values: BTreeMap<Vec<u8>, Vec<u8>>,
    /// Retained protocol/convergence messages in strict insertion (arrival) order.
    #[serde(default)]
    pub messages: Vec<MessageRecord>,
    #[serde(default)]
    pub next_message_insert_order: u64,
    /// `message_id_bytes -> insert_order` for O(1) pending-event ordering.
    #[serde(default)]
    pub message_insert_orders: BTreeMap<Vec<u8>, u64>,
    #[serde(default)]
    pub pending_application_events: Vec<StoredPendingAppEvent>,
    #[serde(default)]
    pub pending_application_authority: BTreeMap<Vec<u8>, PendingAppMessageAuthority>,
    #[serde(default)]
    pub processed_transport_ids: BTreeSet<Vec<u8>>,
    /// Legacy inline snapshots/checkpoints kept readable for backward
    /// compatibility; newly persisted partitions store these in
    /// [`GroupAnchorsPartition`] so hot writes keep these maps empty.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub snapshots: BTreeMap<String, StoredGroupSnapshot>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub checkpoints: BTreeMap<String, StoredGroupCheckpoint>,
    #[serde(default)]
    pub queued_outbound_intents: Vec<QueuedOutboundIntent>,
    #[serde(default)]
    pub own_commit_intents: Vec<OwnCommitIntent>,
    #[serde(default)]
    pub changes_not_delivered: Vec<ChangeNotDelivered>,
    #[serde(default)]
    pub leave_request: Option<LeaveRequest>,
    #[serde(default)]
    pub disband_request: Option<DisbandRequest>,
    #[serde(default)]
    pub disband_candidates: Vec<DisbandCandidate>,
    #[serde(default)]
    pub convergence_policy: Option<Vec<u8>>,
    #[serde(default)]
    pub validated_tree_marker: Option<Vec<u8>>,
    #[serde(default)]
    pub convergence_pass: Option<DurableConvergencePass>,
    #[serde(default)]
    pub deferred_peel_generation: Option<DeferredPeelGeneration>,
    #[serde(default)]
    pub group_maintenance: Option<GroupMaintenanceState>,
    #[serde(default)]
    pub roster_tag_keys: Vec<StoredRosterTagKey>,
    #[serde(default)]
    pub roster_tag_key_seq: u64,
    /// Last observed protocol or chat activity Unix timestamp for this group,
    /// persisted so app restarts honor the 60s maintenance quiet window.
    #[serde(default)]
    pub last_group_activity_secs: u64,
    /// Verified MIP-05 `marmot-push-v2` token records keyed by canonical 4-tuple
    /// `(member_id_hex, leaf_index, leaf_instance_id_hex, leaf_sig_key_hash_hex)`.
    #[serde(default)]
    pub push_v2_tokens: BTreeMap<(String, u32, String, String), StoredPushTokenRecordV2>,
    /// Verified MIP-05 `marmot-push-v2` removal tombstones keyed by canonical 4-tuple.
    #[serde(default)]
    pub push_v2_tombstones: BTreeMap<(String, u32, String, String), StoredPushTokenTombstoneV2>,
    /// Last own `(leaf_instance_id_hex, token_fingerprint)` announced via `kind 447`
    /// so leaf or token rotations trigger fresh re-announcement.
    #[serde(default)]
    pub push_v2_own_announced_binding: Option<(String, String)>,
}

impl Default for GroupPartition {
    fn default() -> Self {
        Self {
            format_version: PARTITION_FORMAT_VERSION,
            group: None,
            invitation_admission: None,
            confirmation: StoredGroupConfirmation::default(),
            committed_roster: None,
            openmls_group_values: BTreeMap::new(),
            messages: Vec::new(),
            next_message_insert_order: 1,
            message_insert_orders: BTreeMap::new(),
            pending_application_events: Vec::new(),
            pending_application_authority: BTreeMap::new(),
            processed_transport_ids: BTreeSet::new(),
            snapshots: BTreeMap::new(),
            checkpoints: BTreeMap::new(),
            queued_outbound_intents: Vec::new(),
            own_commit_intents: Vec::new(),
            changes_not_delivered: Vec::new(),
            leave_request: None,
            disband_request: None,
            disband_candidates: Vec::new(),
            convergence_policy: None,
            validated_tree_marker: None,
            convergence_pass: None,
            deferred_peel_generation: None,
            group_maintenance: None,
            roster_tag_keys: Vec::new(),
            roster_tag_key_seq: 0,
            last_group_activity_secs: 0,
            push_v2_tokens: BTreeMap::new(),
            push_v2_tombstones: BTreeMap::new(),
            push_v2_own_announced_binding: None,
        }
    }
}
