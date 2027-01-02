//! Pure-Rust Marmot (MIP-00..04 / MDK) wire types, constants, tag validators, and
//! Web Worker RPC protocol shared between `nostrblue-marmot`, `nostrblue-marmot-wasm`,
//! and the main app shell without pulling OpenMLS, ML-KEM, ML-DSA, or `k256` into main Web WASM.

use nostr::event::{Event, EventBuilder, Kind, Tag, UnsignedEvent};
use nostr::types::Timestamp;
use serde::{Deserialize, Serialize};
use url::Url;

/// Addressable Marmot KeyPackage kind (MIP-00).
pub const KIND_KEY_PACKAGE: u16 = 30443;

/// Legacy regular Marmot KeyPackage kind accepted read-only when reading older peers.
pub const KIND_LEGACY_KEY_PACKAGE: u16 = 443;

/// Post-quantum encrypted Marmot Welcome rumor kind (`MarmotPqWelcomeV1`) inside NIP-59 `1059`.
pub const KIND_PQ_WELCOME_RUMOR: u16 = 442;

/// Classical Marmot Welcome rumor kind delivered inside a NIP-59 kind-1059 gift wrap (MIP-02).
pub const KIND_WELCOME_RUMOR: u16 = 444;

/// Marmot encrypted group event kind (MIP-03).
pub const KIND_GROUP_MESSAGE: u16 = 445;

/// Unpublished canonical event kind signed to produce `0x8009` AccountIdentityProofV2.
pub const KIND_ACCOUNT_IDENTITY_PROOF: u16 = 450;

/// Unpublished canonical event kind signed to produce `0x8011` hybrid PQ AccountIdentityProofV3.
pub const KIND_ACCOUNT_IDENTITY_PROOF_V3: u16 = 490;

/// Private device-group KeyPackage request / hand-off / sibling Welcome kinds.
pub const KIND_PRIVATE_KP_REQUEST: u16 = 459;
pub const KIND_PRIVATE_KP_HANDOFF: u16 = 460;
pub const KIND_SIBLING_WELCOME: u16 = 461;

/// In-group ReInit KeyPackage request / offer inner kinds.
pub const KIND_REINIT_KP_REQUEST: u16 = 462;
pub const KIND_REINIT_KP_OFFER: u16 = 463;

/// MDK private group recovery control rumor kind carried inside NIP-59 `1059`.
pub const KIND_GROUP_RECOVERY_RUMOR: u16 = 1159;

/// Inner device-group small-state sync kinds (`475` updates, `476` broadcast request).
pub const KIND_SMALL_STATE_UPDATE: u16 = 475;
pub const KIND_SMALL_STATE_BROADCAST_REQUEST: u16 = 476;

/// Inner device-group account `0x8011` post-quantum ML-DSA-44 seed transfer kind.
pub const KIND_ACCOUNT_PQ_SEED: u16 = 478;

/// MIP-05 `marmot-push-v2` anonymous trigger (`446`) and MLS-internal gossip kinds (`447–449`).
pub const KIND_MIP05_TRIGGER: u16 = 446;
pub const KIND_MIP05_TOKEN_UPDATE: u16 = 447;
pub const KIND_MIP05_TOKEN_LIST: u16 = 448;
pub const KIND_MIP05_TOKEN_REMOVAL: u16 = 449;

/// Inner application event kinds encrypted inside MLS ApplicationMessages.
pub const KIND_INNER_DELETE: u16 = 5;
pub const KIND_INNER_REACTION: u16 = 7;
pub const KIND_INNER_CHAT_RUMOR: u16 = 9;
/// Unified predicate deciding whether an inner decrypted Marmot message counts
/// toward unread badges and read-cursor advancement (excludes reactions, edits,
/// deletions, poll votes, reports, system rows, invalidated branch rows,
/// scrubbed disappearing-message tombstones, and expired disappearing messages).
pub fn is_countable_marmot_unread_message(msg: &DecryptedMarmotMessage, now_secs: u64) -> bool {
    if msg.invalidated
        || msg.is_content_scrubbed()
        || msg.expires_at.is_some_and(|exp| exp <= now_secs)
    {
        return false;
    }
    matches!(
        msg.kind,
        KIND_INNER_CHAT_RUMOR
            | 14
            | 15
            | KIND_INNER_THREAD_REPLY
            | KIND_INNER_POLL
            | 31922
            | 31923
    )
}

/// Sentinel stored in [`DecryptedMarmotMessage::origin_commit_id`] when an
/// expired disappearing message has been scrubbed in-place into a durable
/// zero-content tombstone (preventing relay-backfill resurrection).
pub const MARMOT_SCRUBBED_TOMBSTONE_MARKER: &str = "scrubbed:expired";

/// Maximum permitted encrypted external `0xF2E1` ratchet-tree blob size (`16 MiB`).
pub const MAX_RATCHET_TREE_BLOB_SIZE_BYTES: u32 = 16 * 1024 * 1024;

/// Policy A inline Welcome size threshold (`64 KiB` sealed event size).
pub const RATCHET_TREE_INLINE_THRESHOLD_BYTES: usize = 64 * 1024;

/// Maximum Blossom upload endpoints for an outbound `0xF2E1` ratchet-tree blob.
pub const RATCHET_TREE_MAX_UPLOAD_ENDPOINTS: usize = 2;
pub const KIND_INNER_EDIT: u16 = 1009;
pub const KIND_INNER_POLL_RESPONSE: u16 = 1018;
pub const KIND_INNER_POLL: u16 = 1068;
pub const KIND_INNER_THREAD_REPLY: u16 = 1111;
pub const KIND_INNER_SYSTEM: u16 = 1210;
pub const KIND_INNER_REPORT: u16 = 1984;
pub const KIND_INNER_REVIEW: u16 = 1985;
pub const KIND_INNER_ADMIN_REMOVE: u16 = 4891;

/// Operated MLS ciphersuite IANA wire IDs.
pub const CIPHERSUITE_CLASSICAL_0X0001: u16 = 0x0001;
pub const CIPHERSUITE_PQ_0X0020: u16 = 0x0020;

pub const NOSTR_ROUTING_MAX_RELAYS: usize = 16;
pub const NOSTR_RELAY_URL_MAX_LEN: usize = 512;

fn default_ciphersuite() -> u16 {
    CIPHERSUITE_CLASSICAL_0X0001
}

/// Authenticated group lifecycle state (`0x800c` `marmot.group.lifecycle.v1`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupLifecycle {
    #[default]
    Active,
    Disbanded,
}

/// Incremental dirty-partition storage mutation emitted by `MarmotEngineStorage`
/// upon outermost transaction commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum StoragePartitionOp {
    PutAccount {
        bytes_b64: String,
        #[serde(default)]
        export_seq: u64,
    },
    PutGroup {
        group_id_hex: String,
        bytes_b64: String,
        #[serde(default)]
        export_seq: u64,
    },
    DeleteGroup {
        group_id_hex: String,
        #[serde(default)]
        export_seq: u64,
    },
    PutGroupAnchors {
        group_id_hex: String,
        bytes_b64: String,
        #[serde(default)]
        export_seq: u64,
    },
    DeleteGroupAnchors {
        group_id_hex: String,
        #[serde(default)]
        export_seq: u64,
    },
}

impl StoragePartitionOp {
    /// Monotonic export sequence stamped by `MarmotEngineStorage` when draining
    /// dirty partitions (`0` for legacy or synthetic ops without sequence ordering).
    pub fn export_seq(&self) -> u64 {
        match self {
            Self::PutAccount { export_seq, .. }
            | Self::PutGroup { export_seq, .. }
            | Self::DeleteGroup { export_seq, .. }
            | Self::PutGroupAnchors { export_seq, .. }
            | Self::DeleteGroupAnchors { export_seq, .. } => *export_seq,
        }
    }

    /// Logical partition key shared between Put and Delete variants of the same
    /// partition so out-of-order async commits can drop superseded writes safely.
    pub fn partition_key(&self) -> String {
        match self {
            Self::PutAccount { .. } => "account".to_string(),
            Self::PutGroup { group_id_hex, .. } | Self::DeleteGroup { group_id_hex, .. } => {
                format!("group:{group_id_hex}")
            }
            Self::PutGroupAnchors { group_id_hex, .. }
            | Self::DeleteGroupAnchors { group_id_hex, .. } => {
                format!("group_anchors:{group_id_hex}")
            }
        }
    }
}

/// Build canonical inline reply tags for a Marmot `kind 9` message per MDK
/// `overview/thread-messages.md`: emits BOTH `["e", target_id]` and
/// `["q", target_id]` so inline quote/reply previews render across all MDK
/// clients. Returns an empty `Vec` when `target_id` is blank.
pub fn build_marmot_reply_tags(target_id: &str) -> Vec<Vec<String>> {
    let trimmed = target_id.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let normalized = trimmed.to_ascii_lowercase();
    vec![
        vec!["e".to_string(), normalized.clone()],
        vec!["q".to_string(), normalized],
    ]
}

/// Hydrated encrypted partitions supplied to `MarmotWorkerRequest::Init`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadedMarmotPartitions {
    #[serde(default)]
    pub account_b64: Option<String>,
    /// Pairs of `(group_id_hex, bytes_b64)`.
    #[serde(default)]
    pub groups: Vec<(String, String)>,
    /// Rarely-mutated per-group anchor partitions `(group_id_hex, bytes_b64)`
    /// holding retained MLS snapshots and checkpoints independently of hot
    /// group traffic.
    #[serde(default)]
    pub group_anchors: Vec<(String, String)>,
}

/// Public summary of a joined or created Marmot MLS group.
/// Secret avatar encryption keys/nonces are redacted in `Debug`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotGroupSummary {
    pub mls_group_id_hex: String,
    pub nostr_group_id_hex: String,
    /// Prior rotated `0x8004` `nostr_group_id_hex` routes retained so live
    /// subscriptions and offline backfill continue receiving in-flight events
    /// addressed to pre-rotation `#h` tags.
    #[serde(default)]
    pub past_nostr_group_ids: Vec<String>,
    pub name: String,
    pub description: String,
    pub admin_pubkeys: Vec<String>,
    pub relays: Vec<String>,
    pub epoch: u64,
    pub members: Vec<String>,
    #[serde(default)]
    pub lifecycle: GroupLifecycle,
    #[serde(default)]
    pub encrypted_media_v2: bool,
    #[serde(default = "default_ciphersuite")]
    pub ciphersuite: u16,
    #[serde(default)]
    pub is_post_quantum: bool,
    #[serde(default)]
    pub retention_secs: u64,
    #[serde(default)]
    pub avatar_url: Option<String>,
    #[serde(default)]
    pub avatar_dim: Option<String>,
    #[serde(default)]
    pub avatar_thumbhash: Option<String>,
    #[serde(default)]
    pub encrypted_avatar_hash_hex: Option<String>,
    #[serde(default)]
    pub encrypted_avatar_media_type: Option<String>,
    #[serde(default)]
    pub encrypted_avatar_nonce_hex: Option<String>,
    #[serde(default)]
    pub blossom_endpoints: Vec<String>,
    #[serde(default)]
    pub can_disband: bool,
    #[serde(default)]
    pub can_reinit_to_pq: bool,
    #[serde(default)]
    pub is_device_group: bool,
    #[serde(default)]
    pub is_removed: bool,
    #[serde(default)]
    pub is_unrecoverable: bool,
    #[serde(default)]
    pub pending_confirmation: bool,
    #[serde(default)]
    pub welcomer_pubkey_hex: Option<String>,
    #[serde(default)]
    pub quarantined_reason: Option<String>,
    #[serde(default)]
    pub has_pending_commit: bool,
    #[serde(default)]
    pub reinit_successor_group_id_hex: Option<String>,
    /// Count of active MLS device leaves per account pubkey hex.
    #[serde(default)]
    pub member_device_counts: Vec<(String, u32)>,
}

impl std::fmt::Debug for MarmotGroupSummary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MarmotGroupSummary")
            .field("mls_group_id_hex", &self.mls_group_id_hex)
            .field("nostr_group_id_hex", &self.nostr_group_id_hex)
            .field("past_nostr_group_ids", &self.past_nostr_group_ids)
            .field("name_len", &self.name.len())
            .field("description_len", &self.description.len())
            .field("epoch", &self.epoch)
            .field("members_len", &self.members.len())
            .field("lifecycle", &self.lifecycle)
            .field("ciphersuite", &self.ciphersuite)
            .field("is_post_quantum", &self.is_post_quantum)
            .field("encrypted_avatar_hash_hex", &self.encrypted_avatar_hash_hex)
            .field(
                "encrypted_avatar_nonce_hex",
                &self.encrypted_avatar_nonce_hex.as_ref().map(|_| "[redacted]"),
            )
            .field("is_removed", &self.is_removed)
            .field("is_unrecoverable", &self.is_unrecoverable)
            .field("pending_confirmation", &self.pending_confirmation)
            .field("welcomer_pubkey_hex", &self.welcomer_pubkey_hex)
            .field("quarantined_reason", &self.quarantined_reason)
            .field("has_pending_commit", &self.has_pending_commit)
            .finish()
    }
}

impl MarmotGroupSummary {
    /// Post-quantum badge truthfulness predicate: only live, active, accepted,
    /// non-reinitialized `0x0020` groups may display a post-quantum badge.
    pub fn shows_post_quantum_badge(&self) -> bool {
        self.is_post_quantum
            && !self.is_removed
            && !self.pending_confirmation
            && self.lifecycle != GroupLifecycle::Disbanded
            && self.reinit_successor_group_id_hex.is_none()
    }
}

/// Outbound Welcome delivery produced by MDK group creation or member addition.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "delivery", rename_all = "snake_case")]
pub enum MarmotOutboundWelcome {
    /// Post-quantum `kind 442` Welcome already ephemerally wrapped as `kind 1059`
    /// inside `crates/marmot` (zero account signer prompt needed).
    PreWrapped {
        recipient_pubkey_hex: String,
        gift_wrap_event: Event,
        local_id_hex: String,
        /// Optional MDK binary `PqWelcomeRewrapMaterial` (base64) so relays
        /// demanding NIP-13 PoW can re-wrap off-UI-thread without re-sealing.
        #[serde(default)]
        rewrap_material_b64: Option<String>,
    },
    /// Classical `kind 444` Welcome rumor to be NIP-59 gift-wrapped by `BlueSigner`
    /// and published to `recipient_pubkey_hex`'s inbox relays.
    ClassicalRumor {
        recipient_pubkey_hex: String,
        rumor_444: UnsignedEvent,
        local_id_hex: String,
    },
}

impl MarmotOutboundWelcome {
    pub fn recipient_pubkey_hex(&self) -> &str {
        match self {
            Self::PreWrapped {
                recipient_pubkey_hex,
                ..
            }
            | Self::ClassicalRumor {
                recipient_pubkey_hex,
                ..
            } => recipient_pubkey_hex,
        }
    }

    pub fn local_id_hex(&self) -> &str {
        match self {
            Self::PreWrapped { local_id_hex, .. }
            | Self::ClassicalRumor { local_id_hex, .. } => local_id_hex,
        }
    }
}

/// Output of staging a peer addition to an MLS group: publish `commit_event_445`
/// to group relays first, confirm relay `OK`, call `confirm_published`,
/// and deliver every entry in `welcomes` to the peer's kind-10050 inbox relays.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AddMemberBundle {
    pub commit_event_445: Event,
    pub pending_ref: u64,
    pub welcomes: Vec<MarmotOutboundWelcome>,
    pub invited_pubkey_hex: String,
    pub new_epoch: u64,
    /// Present when Policy A selected out-of-band `0xF2E1` ratchet-tree
    /// delivery: upload `ciphertext_b64` to Blossom before publishing the
    /// Commit and sealing final Welcomes.
    #[serde(default)]
    pub external_ratchet_tree: Option<MarmotPreparedRatchetTreeBlob>,
}

/// Encrypted padded out-of-band `0xF2E1` ratchet-tree blob prepared by MDK for
/// Blossom upload (Policy A).
#[derive(Clone, Serialize, Deserialize)]
pub struct MarmotPreparedRatchetTreeBlob {
    pub group_id_hex: String,
    pub blob_sha256_hex: String,
    pub ciphertext_b64: String,
    pub upload_secret_key_hex: String,
    pub blob_size: u32,
    pub endpoints: Vec<String>,
    #[serde(default)]
    pub pending_ref: Option<u64>,
}

impl std::fmt::Debug for MarmotPreparedRatchetTreeBlob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MarmotPreparedRatchetTreeBlob")
            .field("group_id_hex", &self.group_id_hex)
            .field("blob_sha256_hex", &self.blob_sha256_hex)
            .field("blob_size", &self.blob_size)
            .field("endpoints", &self.endpoints)
            .field("pending_ref", &self.pending_ref)
            .field("upload_secret_key_hex", &"[redacted]")
            .finish()
    }
}

/// Health summary of this device's durably owned `kind 30443` KeyPackages
/// derived from MDK `durably_owned_key_packages_with_validity` + `MaintenanceStorage`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotOwnedKeyPackageHealth {
    #[serde(default)]
    pub owned_packages: Vec<StagedKeyPackageData>,
    #[serde(default)]
    pub primary_kp_ref_hex: Option<String>,
    #[serde(default)]
    pub primary_published_event_id_hex: Option<String>,
    #[serde(default)]
    pub secondary_kp_ref_hex: Option<String>,
    #[serde(default)]
    pub needs_rotation: bool,
    #[serde(default)]
    pub soonest_expiry_secs: Option<u64>,
    #[serde(default)]
    pub last_published_at: Option<u64>,
    /// Normalized relay URLs last confirmed per ciphersuite.
    #[serde(default)]
    pub published_relays_by_suite: Vec<(u16, Vec<String>)>,
    /// True when the current NIP-65 write/KP relay list differs from the
    /// last-published relay set so existing valid bundles should be republished.
    #[serde(default)]
    pub needs_republish_for_relay_change: bool,
    /// True when either no trusted device group exists or the primary KP ref
    /// is already committed in `entry.announced_key_package`.
    #[serde(default)]
    pub primary_announced_in_device_group: bool,
    /// Remaining seconds in the 15-minute secondary `0x0020` advertisement dwell
    /// inside a trusted device group before the first derived PQ KP may publish.
    #[serde(default)]
    pub secondary_dwell_remaining_secs: Option<u64>,
    /// Trusted `0x800e` device group ID hex, if any.
    #[serde(default)]
    pub trusted_device_group_id_hex: Option<String>,
}

/// Durable pending outbound fanout work item awaiting tail replication or
/// `CompletionUnknown` relay reconciliation.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarmotPendingOutboundFanout {
    pub message_id_hex: String,
    pub mls_group_id_hex: String,
    #[serde(default)]
    pub pending_ref: Option<u64>,
    #[serde(default)]
    pub is_confirmed: bool,
    pub event: Event,
    #[serde(default)]
    pub remaining_relays: Vec<String>,
    #[serde(default)]
    pub post_confirmation_welcomes: Vec<MarmotOutboundWelcome>,
}

/// Outcome of recording a tail-replication or recovery attempt on a durable
/// [`OutboundFanout`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarmotFanoutAttemptResult {
    pub confirmed_now: bool,
    pub fully_settled: bool,
    #[serde(default)]
    pub released_welcomes: Vec<MarmotOutboundWelcome>,
    #[serde(default)]
    pub groups: Option<Vec<MarmotGroupSummary>>,
    #[serde(default)]
    pub partition_ops: Vec<StoragePartitionOp>,
    #[serde(default)]
    pub effects: MarmotDrainedEffects,
}

/// Verified TLS-level inspection summary for one peer's published KeyPackages
/// after NIP-09 `kind 5` deletion filtering and MLS `Lifetime` validation.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotInspectedPeerKpSummary {
    pub valid_count: usize,
    pub legacy_or_obsolete_count: usize,
    pub incompatible_count: usize,
    pub has_post_quantum: bool,
    pub has_classical: bool,
    pub device_count: usize,
    pub all_devices_pq: bool,
}

/// Metadata for a pending unjoined Welcome held by MDK `WelcomeStorage`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotPendingWelcomeInfo {
    pub welcome_id_hex: String,
    pub mls_group_id_hex: String,
    pub group_name: String,
    pub group_description: String,
    pub welcomer_pubkey_hex: Option<String>,
    pub relays: Vec<String>,
    pub ciphersuite: u16,
    pub is_post_quantum: bool,
    pub requires_ratchet_tree_fetch: bool,
    pub ratchet_tree_urls: Vec<String>,
    pub ratchet_tree_sha256_hex: Option<String>,
    pub ratchet_tree_size: Option<u32>,
    pub is_rejoin: bool,
    pub created_at: u64,
}

/// Decrypted application or synthesized system event inside a Marmot MLS group.
/// Secret source-epoch `media_secret_hex` is redacted in `Debug`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecryptedMarmotMessage {
    /// Canonical inner rumor ID (or deterministic kind-1210 system event ID).
    pub event_id: String,
    /// Outer kind-445 event ID (for dedup / relay correlation / fork invalidation).
    #[serde(default)]
    pub outer_event_id: String,
    pub mls_group_id_hex: String,
    pub nostr_group_id_hex: String,
    pub sender_pubkey_hex: String,
    #[serde(default = "default_inner_kind")]
    pub kind: u16,
    #[serde(default)]
    pub tags: Vec<Vec<String>>,
    pub content: String,
    pub created_at: u64,
    pub epoch: u64,
    /// Absolute Unix expiry timestamp pinned from authenticated source-epoch `0x8005`.
    #[serde(default)]
    pub expires_at: Option<u64>,
    /// Disappearing-message duration (seconds) pinned at source epoch (`0` = disabled).
    #[serde(default)]
    pub retention_seconds: u64,
    /// Authenticated source-epoch admin authority (`Some(true)` authorizes `kind 4891` / `1985`).
    #[serde(default)]
    pub moderation_grant: Option<bool>,
    /// True if a convergence reorg invalidated the branch carrying this message.
    #[serde(default)]
    pub invalidated: bool,
    /// Commit ID that synthesized a `kind 1210` system row (for rollback/revalidation).
    #[serde(default)]
    pub origin_commit_id: Option<String>,
    /// Source-epoch `MLS-Exporter("marmot", "encrypted-media", 32)` hex captured at decrypt time.
    #[serde(default)]
    pub media_secret_hex: Option<String>,
}

impl DecryptedMarmotMessage {
    /// Returns `true` when this row is a durable in-place scrubbed tombstone
    /// (content, tags, and `media_secret_hex` erased after retention expiry).
    pub fn is_content_scrubbed(&self) -> bool {
        self.origin_commit_id.as_deref() == Some(MARMOT_SCRUBBED_TOMBSTONE_MARKER)
    }

    /// Scrub plaintext content, tags, and `media_secret_hex` in-place while
    /// retaining minimal routing/ID metadata as a durable tombstone so relay
    /// backfill or replays can never resurrect an expired message.
    pub fn scrub_expired_in_place(&mut self) {
        self.content.clear();
        self.content.shrink_to_fit();
        for tag in &mut self.tags {
            for item in tag.iter_mut() {
                item.clear();
            }
        }
        self.tags.clear();
        self.tags.shrink_to_fit();
        if let Some(ref mut sec) = self.media_secret_hex {
            sec.clear();
        }
        self.media_secret_hex = None;
        self.invalidated = true;
        self.origin_commit_id = Some(MARMOT_SCRUBBED_TOMBSTONE_MARKER.to_string());
    }

    /// Build a secret-redacted JSON object for diagnostic inspectors and
    /// copy-to-clipboard UI. Never emits `media_secret_hex`; tombstoned or
    /// scrubbed messages also mask `content` and `tags`.
    pub fn to_redacted_inspector_value(&self, is_deleted: bool) -> serde_json::Value {
        if is_deleted || self.is_content_scrubbed() {
            serde_json::json!({
                "event_id": self.event_id,
                "outer_event_id": self.outer_event_id,
                "mls_group_id_hex": self.mls_group_id_hex,
                "nostr_group_id_hex": self.nostr_group_id_hex,
                "sender_pubkey_hex": self.sender_pubkey_hex,
                "kind": self.kind,
                "created_at": self.created_at,
                "epoch": self.epoch,
                "deleted": true,
                "content": "[redacted]",
                "tags": [],
            })
        } else {
            serde_json::json!({
                "event_id": self.event_id,
                "outer_event_id": self.outer_event_id,
                "mls_group_id_hex": self.mls_group_id_hex,
                "nostr_group_id_hex": self.nostr_group_id_hex,
                "sender_pubkey_hex": self.sender_pubkey_hex,
                "kind": self.kind,
                "tags": self.tags,
                "content": self.content,
                "created_at": self.created_at,
                "epoch": self.epoch,
                "expires_at": self.expires_at,
                "retention_seconds": self.retention_seconds,
                "moderation_grant": self.moderation_grant,
                "invalidated": self.invalidated,
                "origin_commit_id": self.origin_commit_id,
                "has_media_secret": self.media_secret_hex.is_some(),
            })
        }
    }
}

impl std::fmt::Debug for DecryptedMarmotMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecryptedMarmotMessage")
            .field("event_id", &self.event_id)
            .field("outer_event_id", &self.outer_event_id)
            .field("mls_group_id_hex", &self.mls_group_id_hex)
            .field("sender_pubkey_hex", &self.sender_pubkey_hex)
            .field("kind", &self.kind)
            .field("created_at", &self.created_at)
            .field("epoch", &self.epoch)
            .field("invalidated", &self.invalidated)
            .field(
                "media_secret_hex",
                &self.media_secret_hex.as_ref().map(|_| "[redacted]"),
            )
            .finish()
    }
}

fn default_inner_kind() -> u16 {
    KIND_INNER_CHAT_RUMOR
}

/// Outcome of processing an incoming kind-445 Marmot group event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MarmotProcessedEvent {
    ApplicationMessage(Box<DecryptedMarmotMessage>),
    EpochAdvanced {
        mls_group_id_hex: String,
        new_epoch: u64,
        members: Vec<String>,
    },
    ProposalQueued {
        mls_group_id_hex: String,
    },
    /// Event was buffered by MDK convergence or deferred pending a future epoch.
    PeelDeferred {
        mls_group_id_hex: String,
        nostr_group_id_hex: String,
    },
    /// Event was temporarily refused due to a local resource limit or arrived
    /// for a group whose Welcome has not yet been processed; must remain
    /// eligible for exact-ID redelivery.
    Retryable {
        reason: String,
    },
    Ignored,
}

/// Pre-decrypted NIP-59 rejoin Welcome envelope supplied by the main-thread
/// `BlueSigner` when confirming a persisted rejoin offer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotRejoinUnwrapped {
    pub gift_wrap_json: String,
    pub seal_json: String,
    pub rumor_json: String,
    pub local_state_token_b64: String,
}

/// Auto-publish commit work drained from MDK after ingest/convergence.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarmotAutoPublishItem {
    pub mls_group_id_hex: String,
    pub pending_ref: u64,
    pub commit_event: Event,
    pub group_relays: Vec<String>,
    #[serde(default)]
    pub welcomes: Vec<MarmotOutboundWelcome>,
}

/// Standalone auto-proposal (e.g. re-proposed `SelfRemove`) drained from MDK.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarmotAutoProposalItem {
    pub mls_group_id_hex: String,
    pub proposal_event: Event,
    pub group_relays: Vec<String>,
}

/// Fork-selection invalidation of an application message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotAppInvalidation {
    pub mls_group_id_hex: String,
    pub outer_event_id_hex: String,
    pub reason: String,
}

/// Fork-selection invalidation or revalidation of synthesized `kind 1210` system rows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotSystemRowInvalidation {
    pub mls_group_id_hex: String,
    pub commit_id_hex: String,
    pub restored: bool,
}

/// Structured group-level alert emitted from MDK `GroupEvent` variants so the
/// UI can surface actionable recovery/security notices.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotGroupAlert {
    pub mls_group_id_hex: String,
    /// Stable alert category: `unrecoverable`, `hydration_quarantined`,
    /// `hydration_recovered`, `pending_commit_recovered`,
    /// `queued_intent_refused`, `change_not_delivered`, `resource_refused`.
    pub kind: String,
    pub detail: String,
    #[serde(default)]
    pub reference_id_hex: Option<String>,
    #[serde(default)]
    pub created_at: u64,
}

/// Condemned outbound `0xF2E1` ratchet-tree blob whose remote Blossom copies
/// should be deleted using its per-blob ephemeral `upload_secret_key_hex`.
#[derive(Clone, Serialize, Deserialize)]
pub struct MarmotCondemnedRatchetTreeBlob {
    pub blob_sha256_hex: String,
    pub upload_secret_key_hex: String,
    pub locator_urls: Vec<String>,
}

impl std::fmt::Debug for MarmotCondemnedRatchetTreeBlob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MarmotCondemnedRatchetTreeBlob")
            .field("blob_sha256_hex", &self.blob_sha256_hex)
            .field("locator_urls", &self.locator_urls)
            .field("upload_secret_key_hex", &"[redacted]")
            .finish()
    }
}

/// Outbound `kind 1159` authenticated group-recovery rumor awaiting main-thread
/// NIP-59 gift-wrapping and delivery to `recipient_pubkey_hex`'s `kind 10050` inbox.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarmotOutboundRecoveryRumor {
    pub recipient_pubkey_hex: String,
    pub mls_group_id_hex: String,
    pub request_id_hex: String,
    pub rumor: UnsignedEvent,
}

/// Snapshot of automatic `kind 1159` group rejoin state for UI projection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotRejoinStatusSnapshot {
    pub mls_group_id_hex: String,
    /// `"inactive"` | `"pending"` | `"parked"`
    pub state: String,
    pub attempts: u32,
}

/// Work plan produced by MDK-aligned periodic maintenance (`RunMaintenancePass`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MarmotMaintenancePlan {
    /// Active groups whose post-join / 24–36d periodic PCS rotation is due now
    /// (after honoring quiet window, post-EOSE grace, and group-size jitter).
    #[serde(default)]
    pub due_self_update_groups: Vec<String>,
    /// Condemned outbound ratchet-tree blobs awaiting remote BUD-02 DELETE.
    #[serde(default)]
    pub condemned_ratchet_tree_blobs: Vec<MarmotCondemnedRatchetTreeBlob>,
    /// Classical (`0x0001`) groups ready to send an automatic `kind 462`
    /// Post-Quantum `ReInit` KeyPackage request.
    #[serde(default)]
    pub due_reinit_request_groups: Vec<String>,
    /// Classical (`0x0001`) groups whose automatic PQ `ReInit` Commit is due now.
    #[serde(default)]
    pub due_reinit_commit_groups: Vec<String>,
    /// Coordinator `SendIntent::RecoverMembers` commits staged for validated
    /// `kind 1159` recovery grants awaiting relay publication and Welcome delivery
    /// as `(mls_group_id_hex, staged_commit)`.
    #[serde(default)]
    pub due_recovery_commits: Vec<(String, MarmotStagedCommitResult)>,
    #[serde(default)]
    pub partition_ops: Vec<StoragePartitionOp>,
    #[serde(default)]
    pub effects: MarmotDrainedEffects,
}

/// Correlates an auto-emitted `kind 461` outer event in
/// `MarmotDrainedEffects::auto_app_messages` with its MDK owed sibling Welcome
/// ID and 32-byte carrier ID so delivery/failure is recorded only after relay
/// publication succeeds or fails.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotSiblingWelcomeCarrierRef {
    pub outer_event_id_hex: String,
    pub owed_id_hex: String,
    pub carrier_hex: String,
}

/// Admitted `kind 461` sibling Welcome carrying a `0xF2E1` external
/// ratchet-tree reference whose blob must be fetched unauthenticated from
/// Blossom before calling `CompleteSiblingRatchetTreeJoin`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotPendingSiblingRatchetTreeJoin {
    pub message_id_hex: String,
    pub ratchet_tree_urls: Vec<String>,
    pub ratchet_tree_sha256_hex: String,
}

/// Retained sealed outbound Welcome owed by MDK `Engine::outstanding_sent_welcomes`
/// for cold-restart delivery recovery.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarmotOutstandingSentWelcome {
    pub mls_group_id_hex: String,
    pub welcome_id_hex: String,
    pub recipient_pubkey_hex: String,
    pub gift_wrap_event: Event,
    #[serde(default)]
    pub rewrap_material_b64: Option<String>,
}

/// Side effects drained atomically from MDK after any engine transition.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MarmotDrainedEffects {
    #[serde(default)]
    pub messages: Vec<DecryptedMarmotMessage>,
    #[serde(default)]
    pub app_invalidations: Vec<MarmotAppInvalidation>,
    #[serde(default)]
    pub system_invalidations: Vec<MarmotSystemRowInvalidation>,
    #[serde(default)]
    pub auto_publishes: Vec<MarmotAutoPublishItem>,
    #[serde(default)]
    pub auto_proposals: Vec<MarmotAutoProposalItem>,
    #[serde(default)]
    pub pending_convergence_groups: Vec<String>,
    #[serde(default)]
    pub joined_group_ids: Vec<String>,
    /// `(mls_group_id_hex, voluntary)`
    #[serde(default)]
    pub terminated_group_ids: Vec<(String, bool)>,
    #[serde(default)]
    pub restored_group_ids: Vec<String>,
    /// Groups requiring immediate relay history resync (e.g. `PendingCommitRecovered`,
    /// `GroupHydrationRecovered`, `TransportObjectResourceRefused`).
    #[serde(default)]
    pub needs_resync_group_ids: Vec<String>,
    #[serde(default)]
    pub unrecoverable_group_ids: Vec<String>,
    /// `(mls_group_id_hex, reason)` for hydration-quarantined groups.
    #[serde(default)]
    pub quarantined_groups: Vec<(String, String)>,
    #[serde(default)]
    pub group_alerts: Vec<MarmotGroupAlert>,
    /// Pre-encrypted protocol application messages (`kind 460` private KP hand-off,
    /// `kind 461` sibling Welcome, `kind 463` ReInit KP offer) to publish onto
    /// `group_relays` immediately.
    #[serde(default)]
    pub auto_app_messages: Vec<(Event, Vec<String>)>,
    /// Carrier tracking metadata for `kind 461` entries inside `auto_app_messages`.
    #[serde(default)]
    pub auto_sibling_welcome_carriers: Vec<MarmotSiblingWelcomeCarrierRef>,
    /// Settled `Reinitialized` predecessor group IDs whose Phase 2 (`G_new`
    /// Epoch-1 creation & Welcome fanout) this device owes as `primary_creator`.
    #[serde(default)]
    pub owed_reinit_phase2_group_ids: Vec<String>,
    /// Hex IDs of MDK durable `pending_application_events` rows (`MessageReceived`
    /// / `GroupJoined`) to acknowledge via `AcknowledgePendingApplicationEvents`
    /// ONLY once the host has durably persisted them.
    #[serde(default)]
    pub pending_app_event_ids: Vec<String>,
    /// Admitted `kind 461` sibling Welcomes requiring an unauthenticated `0xF2E1`
    /// ratchet-tree blob fetch before joining.
    #[serde(default)]
    pub pending_sibling_ratchet_tree_joins: Vec<MarmotPendingSiblingRatchetTreeJoin>,
    /// True whenever MDK emitted an epoch advance, group state change, rollback,
    /// membership leaf removal, join, termination, restoration, or quarantine
    /// event so callers refresh `MARMOT_GROUPS` even when the same ingest also
    /// released buffered application messages.
    #[serde(default)]
    pub epoch_or_state_changed: bool,
    /// Hex transport event IDs released due to `TransportObjectResourceRefused`
    /// so the host evicts them from its in-memory `seen_events` set and lets
    /// history resync re-deliver them.
    #[serde(default)]
    pub released_transport_ids: Vec<String>,
    /// Groups whose local archive standing should be cleared after an explicit
    /// consented rejoin (`explicitly_confirmed == true`). Ordinary invitation
    /// acceptance and `ReInitAutoAccepted` preserve explicit archive intent.
    #[serde(default)]
    pub unarchive_group_ids: Vec<String>,
    /// True when pre-compromise `0x8011` peer PQ key pinning detected a change
    /// in unconfirmed peer PQ key alerts so the host refreshes UI alerts.
    #[serde(default)]
    pub peer_pq_key_alerts_changed: bool,
    /// Outbound NIP-59 `kind 1159` group-recovery rumors (`Request` / `Challenge`
    /// / `Grant`) awaiting main-thread gift-wrapping and peer inbox delivery.
    #[serde(default)]
    pub outbound_recovery_rumors: Vec<MarmotOutboundRecoveryRumor>,
    /// Updated automatic `kind 1159` rejoin statuses to project into `MARMOT_REJOIN_STATUS`.
    #[serde(default)]
    pub rejoin_statuses: Vec<MarmotRejoinStatusSnapshot>,
    /// Unsigned `kind 490` account identity proof v3 events that must be signed
    /// on the main thread after adopting a sibling-transferred `kind 478`
    /// account PQ seed (followed by `ApplyPqSeedProofs`).
    #[serde(default)]
    pub needs_pq_proof_resign: Vec<UnsignedEvent>,
    /// Timestamp bound to `needs_pq_proof_resign`.
    #[serde(default)]
    pub pq_proof_resign_created_at: u64,
    /// Winning sibling `kind 475` small-state updates (read cursors, pins,
    /// mutes, archives, and shared invitation decisions) to bridge into host state.
    #[serde(default)]
    pub applied_small_state_updates: Vec<MarmotSmallStateEvent>,
    /// True when unrecognized sign-in or compromise warning alerts changed.
    #[serde(default)]
    pub sign_in_alerts_changed: bool,
    /// Imported `kind 473` history provenance summaries for timeline notices/dividers.
    #[serde(default)]
    pub imported_history_batches: Vec<MarmotHistoryImportBatch>,
    /// Updated MIP-05 `marmot-push-v2` per-group gossip registry statuses.
    #[serde(default)]
    pub push_gossip_statuses: Vec<MarmotPushGossipGroupStatus>,
}

/// Summary of verified MIP-05 `marmot-push-v2` token gossip state for a group.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotPushGossipGroupStatus {
    pub mls_group_id_hex: String,
    pub active_peer_tokens: usize,
    pub own_announced: bool,
    pub v2_supported: bool,
}

/// Anonymous `8 + 1` CSPRNG-padded MIP-05 `kind 446` trigger gift-wrap batch
/// grouped by target push server for non-NIP-42 ephemeral delivery.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarmotPushTriggerBatch {
    pub server_pubkey_hex: String,
    #[serde(default)]
    pub relay_hint: Option<String>,
    pub gift_wrap_events: Vec<Event>,
}

/// Provenance source for imported `kind 473` chat history.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum MarmotHistoryImportProvenance {
    Device {
        slot_id_hex: String,
        #[serde(default)]
        label: Option<String>,
    },
    AnotherDevice,
    Backup,
}

/// Summary of one decrypted `kind 473` imported history batch for timeline provenance.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotHistoryImportBatch {
    pub mls_group_id_hex: String,
    pub provenance: MarmotHistoryImportProvenance,
    pub message_ids: Vec<String>,
    pub imported_at: u64,
    /// True while a Blossom overflow transfer for this chat is still downloading.
    #[serde(default)]
    pub in_progress: bool,
}

/// Winning `kind 475` small-state item received from a linked sibling device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "item", rename_all = "snake_case")]
pub enum MarmotSmallStateEvent {
    Read {
        mls_group_id_hex: String,
        read_at: u64,
        read_message_id_hex: String,
    },
    Pin {
        mls_group_id_hex: String,
        pinned: bool,
        version: u64,
    },
    Archive {
        mls_group_id_hex: String,
        archived: bool,
        version: u64,
    },
    Mute {
        mls_group_id_hex: String,
        muted: bool,
        version: u64,
    },
    InviteDecision {
        mls_group_id_hex: String,
        generation_hex: String,
        accepted: bool,
        version: u64,
    },
}

/// Local small-state change recorded on this device and replicated over `kind 475`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "item", rename_all = "snake_case")]
pub enum MarmotSmallStateLocalChange {
    Read {
        mls_group_id_hex: String,
        read_at: u64,
        read_message_id_hex: String,
    },
    Pin {
        mls_group_id_hex: String,
        pinned: bool,
    },
    Archive {
        mls_group_id_hex: String,
        archived: bool,
    },
    Mute {
        mls_group_id_hex: String,
        muted: bool,
    },
    InviteDecision {
        mls_group_id_hex: String,
        generation_hex: String,
        accepted: bool,
    },
}

/// Unrecognized `kind 30443` sign-in slot observed on relays outside the
/// trusted `0x800e` device roster.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotUnrecognizedSignIn {
    pub slot_id_hex: String,
    pub client: String,
    pub appeared_at: u64,
    pub last_seen_at: u64,
    pub before_this_device: bool,
    pub signed_in: bool,
    /// `"prompt"` | `"not_now"` | `"linked_elsewhere"` | `"rejected_elsewhere"`
    pub state: String,
    #[serde(default)]
    pub other_pq_key: bool,
}

/// High-severity compromise warning item indicating account key activity outside
/// the trusted device roster or inside this device's own KeyPackage slot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotCompromiseWarningItem {
    /// `"rejected_sign_in"` | `"foreign_own_slot_kp"` | `"peer_pq_key_alert"`
    pub reason: String,
    pub slot_id_hex: String,
    #[serde(default)]
    pub key_package_ref_hex: Option<String>,
    pub occurred_at: u64,
    pub detail: String,
}

/// Combined sign-in and compromise warning alert snapshot for UI banners/modals.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotSignInAlertsSnapshot {
    #[serde(default)]
    pub unrecognized_sign_ins: Vec<MarmotUnrecognizedSignIn>,
    #[serde(default)]
    pub compromise_warnings: Vec<MarmotCompromiseWarningItem>,
}

/// Read-only device-group security & account `0x8011` PQ key convergence snapshot.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotDeviceSecuritySummary {
    #[serde(default)]
    pub account_pq_key_hash_hex: Option<String>,
    #[serde(default)]
    pub device_group_ciphersuite: Option<u16>,
    #[serde(default)]
    pub device_group_post_quantum: bool,
    #[serde(default)]
    pub pq_seed_hold_active: bool,
    #[serde(default)]
    pub pq_seed_hold_remaining_secs: u64,
    /// `(slot_id_hex, verified_pq_key_hash_hex)` for every device in the trusted roster.
    #[serde(default)]
    pub device_pq_key_hashes: Vec<(String, Option<String>)>,
}

/// Where a peer `0x8011` post-quantum identity key conflict alert was observed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerPqKeyAlertSource {
    KeyPackage,
    Welcome,
    Commit,
}

/// Unconfirmed peer `0x8011` ML-DSA-44 post-quantum identity key conflict or
/// downgrade alert (mirroring MDK `marmot-app::PeerPqKeyAlert`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotPeerPqKeyAlert {
    pub account_id_hex: String,
    /// SHA-256 of the observed ML-DSA-44 key (lowercase hex), or `None` when a
    /// pinned peer appeared without `0x8011`.
    pub observed_pq_key_hash_hex: Option<String>,
    /// SHA-256 of a pinned ML-DSA-44 key for this peer (lowercase hex).
    pub pinned_pq_key_hash_hex: Option<String>,
    pub group_id_hex: Option<String>,
    pub leaf_index: Option<u32>,
    pub source: PeerPqKeyAlertSource,
    pub first_seen_at: u64,
}

/// Linked device entry projected from this account's trusted `0x800e` Device
/// Group roster (`DeviceRosterV1`) for `/marmot/devices`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotLinkedDeviceInfo {
    pub device_group_id_hex: String,
    pub slot_id_hex: String,
    pub label: String,
    pub client: String,
    pub platform: String,
    pub linked_at: u64,
    pub is_self: bool,
    pub add_to_all_chats: bool,
    pub bring_history: bool,
    pub keep_while_inactive: bool,
    pub status: String,
    pub has_leaf_in_device_group: bool,
    pub leaf_signature_key_hex: Option<String>,
}

/// Per-relay health snapshot projected from `RELAY_HEALTH` for `/marmot/:id/info`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotRelayHealthStatus {
    pub url: String,
    pub connected: bool,
    pub consecutive_failures: u32,
    pub quarantine_count: u32,
}

/// Serializable representation of a staged kind-30443 KeyPackage event builder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedKeyPackageData {
    pub kind: u16,
    pub content: String,
    pub tags: Vec<Vec<String>>,
    pub created_at: u64,
    pub kp_ref_hex: String,
    pub identity_pubkey_hex: String,
    #[serde(default = "default_ciphersuite")]
    pub ciphersuite: u16,
    #[serde(default)]
    pub slot_id: String,
}

impl StagedKeyPackageData {
    pub fn into_event_builder(self) -> Result<EventBuilder, String> {
        let parsed_tags: Vec<Tag> = self
            .tags
            .iter()
            .map(Tag::parse)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("invalid staged KeyPackage tag: {e}"))?;
        Ok(EventBuilder::new(Kind::Custom(self.kind), self.content)
            .tags(parsed_tags)
            .custom_created_at(Timestamp::from(self.created_at)))
    }
}

/// Epoch pin (`EpochPin`) returned by MDK so media uploads bind to an exact branch/epoch.
/// Secret `media_secret_hex` is redacted in `Debug`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotEpochPin {
    pub epoch: u64,
    pub identity_hex: String,
    pub member_pubkeys: Vec<String>,
    pub media_secret_hex: String,
    pub encrypted_media_v2: bool,
}

impl std::fmt::Debug for MarmotEpochPin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MarmotEpochPin")
            .field("epoch", &self.epoch)
            .field("identity_hex", &self.identity_hex)
            .field("member_count", &self.member_pubkeys.len())
            .field("media_secret_hex", &"[redacted]")
            .field("encrypted_media_v2", &self.encrypted_media_v2)
            .finish()
    }
}

/// Prepared encrypted `0x8002` group avatar upload ready for Blossom PUT.
/// Secret encryption key, nonce, and ephemeral upload secret key are redacted in `Debug`.
#[derive(Clone, Serialize, Deserialize)]
pub struct MarmotPreparedGroupAvatar {
    pub ciphertext_b64: String,
    pub image_hash_hex: String,
    pub image_key_hex: String,
    pub image_nonce_hex: String,
    pub image_upload_key_hex: String,
    pub media_type: String,
}

impl std::fmt::Debug for MarmotPreparedGroupAvatar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MarmotPreparedGroupAvatar")
            .field("image_hash_hex", &self.image_hash_hex)
            .field("media_type", &self.media_type)
            .field("image_key_hex", &"[redacted]")
            .field("image_nonce_hex", &"[redacted]")
            .field("image_upload_key_hex", &"[redacted]")
            .finish()
    }
}

/// Developer MLS diagnostics snapshot for `/marmot/:group_id/info`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotDiagnosticsSnapshot {
    pub mls_group_id_hex: String,
    pub nostr_group_id_hex: String,
    pub past_nostr_group_ids: Vec<String>,
    pub epoch: u64,
    pub ciphersuite: u16,
    pub ciphersuite_name: String,
    pub is_post_quantum: bool,
    pub required_extensions: Vec<u16>,
    pub required_proposals: Vec<u16>,
    pub required_app_components: Vec<u16>,
    pub upgradeable_extensions: Vec<u16>,
    pub upgradeable_proposals: Vec<u16>,
    pub upgradeable_app_components: Vec<u16>,
    pub own_leaf_index: Option<u32>,
    pub member_count: usize,
    pub leaf_count: usize,
    pub has_pending_commit: bool,
    pub has_deferred_peels: bool,
    pub convergence_delay_ms: Option<u64>,
    pub quarantined_reason: Option<String>,
    pub can_reinit_to_pq: bool,
}

/// One queued/regenerated outbound item released by `AdvanceConvergence`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MarmotConvergenceRelease {
    ApplicationMessage {
        outer_event: Event,
        local_msg: Box<DecryptedMarmotMessage>,
        group_relays: Vec<String>,
        queued_intent_id_hex: Option<String>,
    },
    Proposal {
        proposal_event: Event,
        group_relays: Vec<String>,
        queued_intent_id_hex: Option<String>,
    },
    GroupEvolution {
        commit_event: Event,
        pending_ref: u64,
        welcomes: Vec<MarmotOutboundWelcome>,
        group_relays: Vec<String>,
    },
}

/// SAS emoji entry returned by `marmot-pairing`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotSasEmoji {
    pub symbol: String,
    pub description: String,
}

/// Status of an active `marmot-pairing` SAS device-linking session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotPairingStatus {
    pub session_id_hex: String,
    pub role: String,
    pub phase: String,
    pub sas_emojis: Vec<MarmotSasEmoji>,
    #[serde(default)]
    pub peer_key_package_event_id_hex: Option<String>,
    pub peer_key_package_ref_hex: Option<String>,
    pub peer_slot_hex: Option<String>,
    pub device_group_id_hex: Option<String>,
    #[serde(default)]
    pub competing_requests: bool,
    #[serde(default)]
    pub ready_to_link_group: bool,
    /// Explicit failure/termination reason (`"codes_differ"`, `"cancelled_elsewhere"`, `"timed_out"`).
    #[serde(default)]
    pub failure_reason: Option<String>,
    /// Unix seconds when this pending pairing session started (for 1h expiry).
    #[serde(default)]
    pub started_at: Option<u64>,
}

/// Output of founding or linking a new device into the account's `0x800e`
/// device group after SAS verification completes.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarmotDeviceLinkResult {
    pub is_founding: bool,
    pub device_group_id_hex: String,
    #[serde(default)]
    pub commit_event_445: Option<Event>,
    #[serde(default)]
    pub pending_ref: Option<u64>,
    #[serde(default)]
    pub welcomes: Vec<MarmotOutboundWelcome>,
    #[serde(default)]
    pub group_relays: Vec<String>,
    #[serde(default)]
    pub groups: Vec<MarmotGroupSummary>,
    #[serde(default)]
    pub partition_ops: Vec<StoragePartitionOp>,
    #[serde(default)]
    pub effects: MarmotDrainedEffects,
}

/// Aggregate privacy-safe post-quantum `ReInit` (`0x8010`) readiness summary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotReinitReadiness {
    pub target_ciphersuite: u16,
    pub total_leaves: usize,
    pub capability_ready_leaves: usize,
    pub offer_required_leaves: usize,
    pub offer_ready_leaves: usize,
    pub all_capabilities_ready: bool,
    pub all_offers_ready: bool,
}

/// Outcome of staging a decline on a pending MLS group invitation (`W2-P1-11`).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum MarmotDeclinePendingResult {
    /// Account is an active MLS-tree admin alongside ≥1 other live admin and
    /// must explicitly confirm stepping down before publishing `StepDownAndLeave`.
    AdminStepDownRequired {
        resolved_group_id_hex: String,
        active_admin_count: usize,
    },
    /// Account is the sole live MLS-tree admin (`AdminDepletion`): MLS `Leave`
    /// cannot proceed; caller should offer zero-contact local forget.
    AdminDepletion {
        resolved_group_id_hex: String,
    },
    /// Group is durably marked `Declined` (never `Accepted`) with Leave staged
    /// for relay confirmation before `FinalizeDeclinedGroupInvitation`.
    StagedLeave {
        resolved_group_id_hex: String,
        staged: Box<MarmotStagedCommitResult>,
    },
}

/// Output of `primary_creator`'s Phase-2 `ReInit` successor creation (`G_new`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarmotReinitPhase2Result {
    pub old_group_id_hex: String,
    pub new_group: MarmotGroupSummary,
    #[serde(default)]
    pub welcomes: Vec<MarmotOutboundWelcome>,
    #[serde(default)]
    pub groups: Vec<MarmotGroupSummary>,
    #[serde(default)]
    pub partition_ops: Vec<StoragePartitionOp>,
    #[serde(default)]
    pub effects: MarmotDrainedEffects,
}

/// Validate a Nostr relay URL for `marmot.transport.nostr.routing.v1` (`0x8004`).
pub fn validate_nostr_relay_url(raw: &str) -> Result<(), String> {
    if raw.is_empty() || raw.len() > NOSTR_RELAY_URL_MAX_LEN {
        return Err(format!("invalid relay URL length: {raw}"));
    }
    let parsed = Url::parse(raw).map_err(|e| format!("invalid relay URL `{raw}`: {e}"))?;
    match parsed.scheme() {
        "wss" => Ok(()),
        "ws" => {
            let host = parsed.host_str().unwrap_or_default();
            if host == "localhost" || host == "127.0.0.1" || host == "::1" || host == "[::1]" {
                Ok(())
            } else {
                Err(format!("plaintext ws:// relay URL must be loopback: {raw}"))
            }
        }
        other => Err(format!("unsupported relay scheme `{other}` in `{raw}`")),
    }
}

/// Validate the exact kind-445 tag shape and return the 64-char lowercase hex
/// Nostr routing group ID (`h` tag).
pub fn validate_kind_445_tags(event: &Event) -> Result<String, String> {
    if event.kind.as_u16() != KIND_GROUP_MESSAGE {
        return Err(format!(
            "expected kind {KIND_GROUP_MESSAGE}, got {}",
            event.kind.as_u16()
        ));
    }

    let mut group_id_hex: Option<String> = None;
    let mut saw_expiration = false;

    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        let Some(name) = slice.first().map(String::as_str) else {
            return Err("kind-445 tag must not be empty".to_string());
        };
        match name {
            "h" => {
                if group_id_hex.is_some() {
                    return Err("kind-445 event must contain exactly one h tag".to_string());
                }
                if slice.len() != 2 {
                    return Err("kind-445 h tag must have exactly 2 elements".to_string());
                }
                let val = &slice[1];
                if val.len() != 64
                    || !val
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                {
                    return Err("kind-445 h tag must be 32 bytes of lowercase hex".to_string());
                }
                group_id_hex = Some(val.clone());
            }
            "expiration" => {
                if saw_expiration {
                    return Err(
                        "kind-445 event must contain at most one expiration tag".to_string(),
                    );
                }
                if slice.len() != 2 || slice[1].parse::<u64>().is_err() {
                    return Err(
                        "kind-445 expiration tag must be an unsigned Unix timestamp".to_string(),
                    );
                }
                saw_expiration = true;
            }
            other => {
                return Err(format!(
                    "kind-445 event contains disallowed tag `{other}`"
                ));
            }
        }
    }

    group_id_hex.ok_or_else(|| "kind-445 event is missing required h tag".to_string())
}

/// Validate a kind-`444` Welcome rumor's tags per the Marmot inbox spec.
pub fn validate_kind_444_welcome_tags(rumor: &UnsignedEvent) -> Result<(), String> {
    if rumor.kind.as_u16() != KIND_WELCOME_RUMOR {
        return Err(format!(
            "expected Welcome rumor kind {KIND_WELCOME_RUMOR}, got {}",
            rumor.kind.as_u16()
        ));
    }
    let mut e_count = 0usize;
    let mut i_count = 0usize;
    let mut valid_relays_tag = false;

    for tag in rumor.tags.iter() {
        let slice = tag.as_slice();
        let Some(name) = slice.first().map(String::as_str) else {
            continue;
        };
        match name {
            "e" => {
                e_count += 1;
                if slice.len() < 2
                    || slice[1].len() != 64
                    || !slice[1].bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return Err("Welcome rumor `e` tag must be 64-char hex event ID".to_string());
                }
            }
            "i" => {
                i_count += 1;
                if slice.len() < 2
                    || slice[1].len() < 2
                    || slice[1].len() > 128
                    || slice[1].len() % 2 != 0
                    || !slice[1].bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return Err("Welcome rumor `i` tag must be hex KeyPackageRef".to_string());
                }
            }
            "relays" => {
                let raw_relays: Vec<String> = slice.iter().skip(1).cloned().collect();
                if raw_relays.is_empty() || raw_relays.len() > NOSTR_ROUTING_MAX_RELAYS {
                    return Err(format!(
                        "Welcome rumor `relays` tag must contain 1..={NOSTR_ROUTING_MAX_RELAYS} URLs"
                    ));
                }
                for r in &raw_relays {
                    let trimmed = r.trim();
                    validate_nostr_relay_url(trimmed).map_err(|e| {
                        format!("Welcome rumor `relays` tag contains invalid relay URL: {e}")
                    })?;
                }
                valid_relays_tag = true;
            }
            _ => {}
        }
    }

    if e_count > 1 || i_count > 1 {
        return Err("Welcome rumor must not contain duplicate `e` or `i` tags".to_string());
    }
    if (e_count == 1 && i_count == 1) || (e_count == 0 && i_count == 0) {
        return Err("Welcome rumor must contain exactly one of `e` or `i` tags (XOR)".to_string());
    }
    if !valid_relays_tag {
        return Err("Welcome rumor is missing required `relays` tag".to_string());
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Web Worker Sidecar & Native Engine RPC Protocol
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarmotInitResult {
    pub identity_pubkey_hex: String,
    /// `true` once MDK `Engine` is built and hydrated; `false` when external signer
    /// must sign `needs_proofs` (`kind 450` / `kind 490`) and call `SupplySignedProofs`.
    pub ready: bool,
    #[serde(default)]
    pub needs_proofs: Vec<UnsignedEvent>,
    #[serde(default)]
    pub proof_created_at: u64,
    #[serde(default)]
    pub groups: Vec<MarmotGroupSummary>,
    #[serde(default)]
    pub handled_welcome_ids: Vec<String>,
    #[serde(default)]
    pub active_kp_ref_hex: Option<String>,
    #[serde(default)]
    pub owned_key_packages: Vec<StagedKeyPackageData>,
    #[serde(default)]
    pub pending_welcomes: Vec<MarmotPendingWelcomeInfo>,
    #[serde(default)]
    pub partition_ops: Vec<StoragePartitionOp>,
    #[serde(default)]
    pub effects: MarmotDrainedEffects,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarmotMutationResult {
    pub identity_pubkey_hex: String,
    #[serde(default)]
    pub groups: Option<Vec<MarmotGroupSummary>>,
    #[serde(default)]
    pub pending_welcomes: Option<Vec<MarmotPendingWelcomeInfo>>,
    #[serde(default)]
    pub partition_ops: Vec<StoragePartitionOp>,
    #[serde(default)]
    pub effects: MarmotDrainedEffects,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarmotGroupMutationResult {
    pub summary: MarmotGroupSummary,
    pub identity_pubkey_hex: String,
    pub groups: Vec<MarmotGroupSummary>,
    #[serde(default)]
    pub welcomes: Vec<MarmotOutboundWelcome>,
    #[serde(default)]
    pub partition_ops: Vec<StoragePartitionOp>,
    #[serde(default)]
    pub effects: MarmotDrainedEffects,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarmotEncryptedAppResult {
    pub outer_event: Option<Event>,
    pub local_msg: Option<DecryptedMarmotMessage>,
    pub queued_intent_id_hex: Option<String>,
    pub group_relays: Vec<String>,
    pub identity_pubkey_hex: String,
    #[serde(default)]
    pub partition_ops: Vec<StoragePartitionOp>,
    #[serde(default)]
    pub effects: MarmotDrainedEffects,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarmotStagedCommitResult {
    pub commit_event: Option<Event>,
    pub pending_ref: Option<u64>,
    pub queued_intent_id_hex: Option<String>,
    pub no_change: bool,
    pub target_epoch: u64,
    pub group_relays: Vec<String>,
    #[serde(default)]
    pub welcomes: Vec<MarmotOutboundWelcome>,
    #[serde(default)]
    pub partition_ops: Vec<StoragePartitionOp>,
    #[serde(default)]
    pub effects: MarmotDrainedEffects,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarmotProcessEventOutcome {
    pub outcome: Result<MarmotProcessedEvent, String>,
    pub is_joined_nostr_group: bool,
    #[serde(default)]
    pub groups: Option<Vec<MarmotGroupSummary>>,
    #[serde(default)]
    pub partition_ops: Vec<StoragePartitionOp>,
    #[serde(default)]
    pub effects: MarmotDrainedEffects,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarmotInboxIngestResult {
    pub outcome: String,
    pub welcome: Option<MarmotPendingWelcomeInfo>,
    pub auto_joined_group: Option<MarmotGroupSummary>,
    #[serde(default)]
    pub groups: Option<Vec<MarmotGroupSummary>>,
    #[serde(default)]
    pub pending_welcomes: Vec<MarmotPendingWelcomeInfo>,
    #[serde(default)]
    pub partition_ops: Vec<StoragePartitionOp>,
    #[serde(default)]
    pub effects: MarmotDrainedEffects,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarmotConvergenceResult {
    pub releases: Vec<MarmotConvergenceRelease>,
    pub next_cutoff_delay_ms: Option<u64>,
    #[serde(default)]
    pub groups: Vec<MarmotGroupSummary>,
    #[serde(default)]
    pub partition_ops: Vec<StoragePartitionOp>,
    #[serde(default)]
    pub effects: MarmotDrainedEffects,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum MarmotWorkerRequest {
    /// Initialize or re-hydrate an account session from encrypted partitions.
    Init {
        pubkey_hex: String,
        loaded: LoadedMarmotPartitions,
        now_secs: u64,
    },
    /// Supply signed `kind 450` / `kind 490` proof events requested by `Init` (`ready == false`).
    SupplySignedProofs {
        signed_events: Vec<Event>,
        proof_created_at: u64,
    },
    /// Reload updated partitions written by another browser tab before mutating.
    ReloadPartitions {
        loaded: LoadedMarmotPartitions,
        now_secs: u64,
    },
    Reset,
    /// Generate fresh `kind 30443` KeyPackages for all operated ciphersuites (`[0x0001, 0x0020]`)
    /// or one specific ciphersuite (`Some(0x0001)` / `Some(0x0020)`).
    GenerateKeyPackages {
        ciphersuite: Option<u16>,
        now_secs: u64,
    },
    /// Inspect durably owned KeyPackage validity & `KeyPackageLifecycleState`
    /// to decide whether startup/post-Welcome can reuse/republish existing KPs
    /// or needs a fresh rotation.
    CheckOwnKeyPackageHealth {
        now_secs: u64,
        #[serde(default)]
        current_relays: Vec<String>,
    },
    /// Record relay-confirmed publication of one ciphersuite's `kind 30443`
    /// KeyPackage in `MaintenanceStorage` (`KeyPackageLifecycleState`).
    RecordKeyPackagePublished {
        ciphersuite: u16,
        event_id_hex: String,
        kp_ref_hex: String,
        published_at: u64,
        #[serde(default)]
        published_relays: Vec<String>,
    },
    /// Delete an unexposed private KeyPackage bundle after definite relay rejection.
    DeleteKeyPackage {
        kp_ref_hex: String,
    },
    /// Parse & validate a peer's fetched KeyPackage events (with NIP-09 `kind 5`
    /// deletion filtering + TLS `Lifetime` validation) inside MDK.
    InspectPeerKeyPackages {
        candidates: Vec<Event>,
        #[serde(default)]
        deletion_events: Vec<Event>,
        now_secs: u64,
    },
    /// Re-wrap an outbound PQ (`442`) or classical (`444`) Welcome with NIP-13
    /// PoW inside the worker / blocking thread using MDK's `rewrap_welcome_with_pow`
    /// without re-prompting `BlueSigner`.
    RewrapWelcomeWithPow {
        recipient_pubkey_hex: String,
        base_gift_wrap_json: String,
        rewrap_material_b64: String,
        pow_difficulty: u8,
        now_secs: u64,
    },
    /// Create a new Marmot MLS group (optionally inviting founding peers from `candidates`).
    CreateGroup {
        name: String,
        description: String,
        relays: Vec<String>,
        extra_admins: Vec<String>,
        #[serde(default)]
        founding_member_kps: Vec<Event>,
        #[serde(default)]
        deletion_events: Vec<Event>,
        #[serde(default)]
        ciphersuite: Option<u16>,
        #[serde(default)]
        retention_secs: Option<u64>,
        #[serde(default)]
        blossom_endpoints: Vec<String>,
        now_secs: u64,
    },
    /// Phase 1 of Policy A `0xF2E1` founding group create: prepare encrypted
    /// ratchet-tree blob for Blossom upload before committing the group.
    PrepareCreateGroupExternalTree {
        name: String,
        description: String,
        relays: Vec<String>,
        extra_admins: Vec<String>,
        #[serde(default)]
        founding_member_kps: Vec<Event>,
        #[serde(default)]
        deletion_events: Vec<Event>,
        #[serde(default)]
        ciphersuite: Option<u16>,
        #[serde(default)]
        retention_secs: Option<u64>,
        #[serde(default)]
        blossom_endpoints: Vec<String>,
        now_secs: u64,
    },
    /// Phase 2 of Policy A `0xF2E1` founding group create: attach uploaded
    /// Blossom locators and commit the founding group + external-tree Welcomes.
    CommitCreateGroupExternalTree {
        blob_sha256_hex: String,
        uploaded_locators: Vec<String>,
        now_secs: u64,
    },
    /// Abort a prepared `0xF2E1` founding create if Blossom upload failed.
    AbortCreateGroupExternalTree {
        blob_sha256_hex: String,
        reason: String,
    },
    /// Stage adding peer device KeyPackage events (`kind 30443` / `443`) to an existing group.
    StageAddMember {
        mls_group_id_hex: String,
        candidates: Vec<Event>,
        #[serde(default)]
        deletion_events: Vec<Event>,
        #[serde(default)]
        initial_admins: Vec<String>,
        #[serde(default)]
        use_external_ratchet_tree: bool,
        now_secs: u64,
    },
    /// Attach uploaded Blossom locators to a staged `ExternalReference` invite
    /// commit and return final Welcomes carrying the `0xF2E1` `ratchet_tree` tag.
    AttachRatchetTreeLocatorsAndFinalizeInvite {
        mls_group_id_hex: String,
        blob_sha256_hex: String,
        uploaded_locators: Vec<String>,
        pending_ref: u64,
        now_secs: u64,
    },
    /// Confirm that a staged commit (`pending_ref`) was accepted by relays.
    ConfirmPublished {
        mls_group_id_hex: String,
        pending_ref: u64,
        #[serde(default)]
        acked_relays: Vec<String>,
        #[serde(default)]
        target_relays: Vec<String>,
        #[serde(default)]
        commit_event: Option<Event>,
        #[serde(default)]
        now_secs: u64,
    },
    /// Roll back a staged commit (`pending_ref`) that failed relay publication
    /// without exposing any wire frame to any relay.
    PublishFailed {
        mls_group_id_hex: String,
        pending_ref: u64,
        #[serde(default)]
        now_secs: u64,
    },
    /// Record durable `OutboundFanout` exposure when a staged commit hits
    /// `CompletionUnknown` (transport/timeout/disconnect after bytes may have
    /// been written). Prevents unsafe rollback until relay reconciliation and
    /// persists `post_confirmation_welcomes` across cold restarts.
    RecordCommitUnknown {
        mls_group_id_hex: String,
        pending_ref: u64,
        commit_event: Event,
        target_relays: Vec<String>,
        /// Per-relay failure details `(relay_url, reason, possibly_exposed)`.
        #[serde(default)]
        failed_relays: Vec<(String, String, bool)>,
        /// Outbound Welcomes withheld until this commit confirms on relays.
        #[serde(default)]
        post_confirmation_welcomes: Vec<MarmotOutboundWelcome>,
        #[serde(default)]
        now_secs: u64,
    },
    /// List pending or confirmed-with-tail-targets [`OutboundFanout`] entries due
    /// for replication or reconciliation.
    ListPendingOutboundFanouts {
        now_secs: u64,
    },
    /// Record per-relay publish outcomes for an active [`OutboundFanout`],
    /// promoting any newly acknowledged pending commit and returning released
    /// post-confirmation Welcomes.
    RecordOutboundFanoutAttempt {
        message_id_hex: String,
        #[serde(default)]
        acked_relays: Vec<String>,
        #[serde(default)]
        rejected_relays: Vec<(String, String)>,
        #[serde(default)]
        ambiguous_relays: Vec<(String, String)>,
        now_secs: u64,
    },
    /// Confirm a regenerated standalone queued outbound intent was accepted by relays.
    ConfirmQueuedOutboundIntent {
        intent_id_hex: String,
    },
    /// Re-arm a regenerated standalone queued outbound intent after relay publish failure.
    RetryQueuedOutboundIntent {
        mls_group_id_hex: String,
        intent_id_hex: String,
    },
    /// Read exact `EpochPin` + media exporter secret before uploading encrypted media.
    GetEpochPin {
        mls_group_id_hex: String,
    },
    /// Encrypt an inner application event (`kind 9`/`7`/`5`/`1009`/`1111`/`1068`/`1018`/`1984`/`1985`/`4891`).
    EncryptGroupAppEvent {
        mls_group_id_hex: String,
        inner_kind: u16,
        content: String,
        tags: Vec<Vec<String>>,
        now_secs: u64,
        #[serde(default)]
        expected_epoch: Option<u64>,
        #[serde(default)]
        expected_epoch_identity_hex: Option<String>,
        #[serde(default)]
        only_to_members: Option<Vec<String>>,
    },
    /// Export candidate `(epoch, secret_hex)` media secrets for decrypting `imeta` attachments.
    CandidateMediaSecrets {
        mls_group_id_hex: String,
    },
    /// Stage a PCS leaf key rotation (`SendIntent::SelfUpdate`).
    StageSelfUpdate {
        mls_group_id_hex: String,
        now_secs: u64,
    },
    /// Stage removing a member account from the group (`SendIntent::RemoveMembers`).
    StageRemoveMember {
        mls_group_id_hex: String,
        target_pubkey_hex: String,
        now_secs: u64,
    },
    /// Stage updating group metadata, relays, admins, retention (`0x8005`), avatar (`0x8002`/`0x8007`), or disband.
    StageUpdateGroupMetadata {
        mls_group_id_hex: String,
        name: Option<String>,
        description: Option<String>,
        relays: Option<Vec<String>>,
        admin_pubkeys: Option<Vec<String>>,
        #[serde(default)]
        retention_secs: Option<u64>,
        #[serde(default)]
        avatar_url: Option<Option<String>>,
        #[serde(default)]
        avatar_dim: Option<String>,
        #[serde(default)]
        avatar_thumbhash: Option<String>,
        #[serde(default)]
        encrypted_avatar: Option<Option<MarmotPreparedGroupAvatar>>,
        #[serde(default)]
        blossom_endpoints: Option<Vec<String>>,
        disband: bool,
        now_secs: u64,
    },
    /// Request leaving a group (`StepDownAndLeave` for admins when supported, `Leave` for members).
    LeaveGroup {
        mls_group_id_hex: String,
        step_down_if_admin: bool,
        now_secs: u64,
    },
    /// Locally forget a group and record its reset cutoff.
    ForgetLocalGroup {
        mls_group_id_hex: String,
        now_secs: u64,
    },
    /// Mark a Welcome ID as handled/dismissed (and decline any pending Welcome row).
    MarkWelcomeHandled {
        welcome_id_hex: String,
        #[serde(default)]
        now_secs: u64,
    },
    /// Ingest a NIP-59 `kind 1059` gift wrap already unwrapped once by `dms/sync.rs`
    /// (rumor kind `442`, `444`, `461`, or `1159`).
    IngestInboxGiftWrap {
        gift_wrap_json: String,
        seal_json: String,
        rumor_json: String,
        now_secs: u64,
    },
    /// Join a pending Welcome stored by `IngestInboxGiftWrap` (optionally supplying
    /// externally downloaded ratchet-tree blob bytes for `0xF2E1` or pre-decrypted
    /// rejoin gift-wrap material for persisted rejoin offers).
    AcceptPendingWelcome {
        welcome_id_hex: String,
        #[serde(default)]
        ratchet_tree_blob_b64: Option<String>,
        #[serde(default)]
        rejoin_unwrapped: Option<MarmotRejoinUnwrapped>,
        #[serde(default)]
        now_secs: u64,
    },
    /// Fetch the stored sealed rejoin Welcome gift wrap + branch-binding token
    /// so the main thread can unseal it once with `BlueSigner` before calling
    /// `AcceptPendingWelcome`.
    LoadStoredRejoinWelcome {
        welcome_id_hex: String,
    },
    /// List deterministic `d`-tag slot IDs for all durably owned `kind 30443`
    /// KeyPackages on this device (used for NIP-09 `kind 5` slot cleanup on
    /// account wipe).
    ListOwnedKeyPackageSlots,
    /// Process one incoming `kind 445` group event through MDK `Engine::ingest`.
    ProcessGroupEvent {
        event: Event,
        #[serde(default)]
        now_secs: u64,
    },
    /// Advance MDK convergence for a group (or all groups when `None`) and return
    /// any released sends + next cutoff timer delay.
    AdvanceConvergence {
        mls_group_id_hex: Option<String>,
        #[serde(default)]
        now_secs: u64,
    },
    /// Query the remaining convergence cutoff delay for a group.
    PrepareConvergenceDelay {
        mls_group_id_hex: String,
    },
    /// Attempt to recover a hydration-quarantined group via MDK `retry_hydrate_quarantined_group`.
    RetryGroupHydration {
        mls_group_id_hex: String,
        #[serde(default)]
        now_secs: u64,
    },
    /// Evaluate MDK-aligned periodic maintenance (`GroupMaintenanceState` +
    /// quiet window + group-size-scaled jitter + 24–36d PCS rotation + condemned
    /// `0xF2E1` ratchet-tree blob reconciliation).
    RunMaintenancePass {
        now_secs: u64,
    },
    /// Record that a periodic/post-join PCS rotation succeeded for a group.
    MarkGroupMaintenanceRotated {
        mls_group_id_hex: String,
        now_secs: u64,
    },
    /// Mark a condemned outbound ratchet-tree blob deleted locally after BUD-02 DELETE.
    MarkRatchetTreeBlobDeleted {
        blob_sha256_hex: String,
        #[serde(default)]
        now_secs: u64,
    },
    /// Read persisted per-`(mls_group_id_hex, relay_url)` high-water sync cursors.
    GetGroupSyncCursors,
    /// Monotonically advance persisted `(mls_group_id_hex, relay_url)` high-water sync cursors.
    UpdateGroupSyncCursors {
        updates: Vec<(String, String, u64)>,
    },
    /// Encrypt a group avatar image under `0x8002` (`marmot-group-image-v1\0<mime>`).
    PrepareGroupAvatar {
        plaintext_b64: String,
        media_type: String,
    },
    /// Decrypt a `0x8002` encrypted group avatar blob fetched from Blossom.
    DecryptGroupAvatar {
        mls_group_id_hex: String,
        ciphertext_b64: String,
    },
    /// Fetch developer MLS diagnostics for a group.
    GetGroupDiagnostics {
        mls_group_id_hex: String,
    },
    /// Upgrade a group's required capabilities to all currently supported capabilities.
    UpgradeGroupCapabilities {
        mls_group_id_hex: String,
        #[serde(default)]
        now_secs: u64,
    },
    /// Start a new-device SAS pairing session (`marmot-pairing`) returning the `PairingRequest` JSON content.
    PairingStartNewDevice {
        kp_event_id_hex: String,
        kp_ref_hex: String,
        now_secs: u64,
    },
    /// Process an inbound pairing message JSON for either NewDevice or ExistingDevice role.
    PairingHandleMessage {
        kind: u16,
        content: String,
        created_at: u64,
        now_secs: u64,
    },
    /// Answer a live pairing request on an existing device after validating the new device's KeyPackage.
    PairingAnswerExistingDevice {
        kp_event_id_hex: String,
        kp_ref_hex: String,
        #[serde(default)]
        peer_kp_event: Option<Event>,
        now_secs: u64,
    },
    /// Confirm the displayed 7-emoji SAS code on the active pairing session.
    PairingConfirmSas {
        device_group_id_hex: Option<String>,
        now_secs: u64,
    },
    /// Cancel any active pairing session.
    PairingCancel,
    /// Found a new `0x800e` device group (with `FoundingLink`) or stage
    /// `SendIntent::LinkDevice` into an existing device group once SAS pairing
    /// reaches `Linked`.
    PairingLinkDeviceCommit {
        device_group_id_hex: String,
        peer_kp_event: Event,
        peer_slot_hex: String,
        relays: Vec<String>,
        now_secs: u64,
        #[serde(default)]
        own_label: Option<String>,
        #[serde(default)]
        own_platform: Option<String>,
        #[serde(default)]
        peer_label: Option<String>,
        #[serde(default)]
        peer_platform: Option<String>,
        #[serde(default)]
        add_to_all_chats: Option<bool>,
        #[serde(default)]
        bring_history: Option<bool>,
    },
    /// Report a SAS emoji mismatch (`CodesDiffer`) on the active pairing session.
    PairingReportSasMismatch {
        now_secs: u64,
    },
    /// Send an inner `kind 459` private KeyPackage request inside the trusted
    /// device group to replenish stock from a linked sibling device.
    DeviceGroupRequestPrivateKeyPackages {
        device_group_id_hex: String,
        target_slot_hex: String,
        ciphersuite: u16,
        want: u32,
        now_secs: u64,
    },
    /// Stage `SendIntent::AddOwnAccountDevices` on an existing `0x800d` chat
    /// group using validated single-use sibling KeyPackages received over
    /// inner `kind 460` hand-offs.
    DeviceGroupAddOwnDevicesToChat {
        chat_group_id_hex: String,
        now_secs: u64,
    },
    /// Inspect aggregate post-quantum `ReInit` (`0x8010`) readiness for a group.
    GetReinitReadiness {
        mls_group_id_hex: String,
        target_ciphersuite: u16,
    },
    /// Broadcast an inner `kind 462` ReInit KeyPackage request inside `G_old`.
    RequestReinitKeyPackages {
        mls_group_id_hex: String,
        target_ciphersuite: u16,
        now_secs: u64,
    },
    /// Stage a Phase-1 sole-proposal `ReInit` Commit (`0x0001 -> target_ciphersuite`) on `G_old`.
    StageReinitCommit {
        mls_group_id_hex: String,
        target_ciphersuite: u16,
        now_secs: u64,
    },
    /// Execute Phase 2 as `primary_creator` after `G_old` settles into
    /// `Reinitialized`, founding Epoch-1 `G_new` and producing Epoch-1 Welcomes.
    CompleteReinitPhase2 {
        old_group_id_hex: String,
        now_secs: u64,
    },
    /// Measure whether Phase 2 of a settled `0x8010` ReInit should use an
    /// external `0xF2E1` ratchet tree against the estimated **sealed** Welcome
    /// event size (Policy A `64 KiB` threshold), returning predecessor tombstone
    /// `encrypted-media.v2` Blossom endpoints (tier 1) alongside the decision.
    MeasureReinitPhase2NeedsExternalTree {
        old_group_id_hex: String,
        inline_threshold_bytes: usize,
    },
    /// Step 1 of external `0xF2E1` ReInit Phase 2: prepare the encrypted
    /// ratchet-tree blob for Blossom upload before committing `G_new`.
    PrepareReinitPhase2ExternalTree {
        old_group_id_hex: String,
        blossom_endpoints: Vec<String>,
        now_secs: u64,
    },
    /// Step 2 of external `0xF2E1` ReInit Phase 2: attach uploaded Blossom
    /// locators and commit `G_new` + Epoch-1 Welcomes (returning dirty
    /// `partition_ops` even on error so Web IndexedDB persists blob condemnation
    /// and staged `G_new` cleanup).
    CommitReinitPhase2ExternalTree {
        blob_sha256_hex: String,
        uploaded_locators: Vec<String>,
        now_secs: u64,
    },
    /// Abort a prepared external `0xF2E1` ReInit Phase 2, condemning the staged
    /// blob and exporting dirty `partition_ops`.
    AbortReinitPhase2ExternalTree {
        blob_sha256_hex: String,
        reason: String,
    },
    /// Read predecessor-authenticated `ReInit` Blossom endpoints trusted for a
    /// pending `0xF2E1` Welcome (strictly empty for non-`ReInit` / Rejoin /
    /// unaccepted-predecessor Welcomes).
    GetWelcomeTrustedBlossomEndpoints {
        welcome_id_hex: String,
    },
    /// Statelessly validate a MIP-05 `marmot-push-v2` server configuration,
    /// including a trial `XWingDraft06` HPKE `seal` verifying `enc.len() == 1120`.
    ValidateMip05ServerConfig {
        server_pubkey_hex: String,
        server_kem_pk_hex: String,
        #[serde(default)]
        server_key_id_hex: String,
        #[serde(default)]
        relay_hint: Option<String>,
    },
    /// Evaluate MIP-05 `marmot-push-v2` anti-downgrade & `pending_confirmation`
    /// gossip policy for a group.
    PushV2CheckGroupPolicy {
        mls_group_id_hex: String,
    },
    /// Encrypt a platform device token (`"apns"` or `"fcm"`) into an exact
    /// `2,170`-byte `XWingDraft06` `EncryptedTokenV2` chunk.
    PushV2EncryptToken {
        platform: String,
        token_utf8: String,
        server_pubkey_hex: String,
        server_kem_pk_hex: String,
        #[serde(default)]
        server_key_id_hex: String,
        #[serde(default)]
        relay_hint: Option<String>,
    },
    /// Build `8 + 1` CSPRNG-padded anonymous NIP-59 `kind 446` trigger gift wraps.
    PushV2BuildTriggerGiftWraps {
        server_pubkey_hex: String,
        chunks_b64: Vec<String>,
        now_secs: u64,
    },
    /// Re-mark partitions dirty in `MarmotEngineStorage` when `commit_partition_ops`
    /// fails so subsequent saves never drop unpersisted mutations.
    RestoreDirtyPartitionOps {
        ops: Vec<StoragePartitionOp>,
    },
    /// Acknowledge durably persisted `pending_application_events` rows in MDK storage.
    AcknowledgePendingApplicationEvents {
        ids: Vec<String>,
    },
    /// Record that a `kind 461` sibling Welcome carrier reached relays.
    MarkSiblingWelcomeDelivered {
        owed_id_hex: String,
        carrier_hex: String,
    },
    /// Clear a `kind 461` sibling Welcome carrier after relay publication failed.
    MarkSiblingWelcomeSendFailed {
        owed_id_hex: String,
        carrier_hex: String,
    },
    /// Complete a stashed `0xF2E1` sibling Welcome join once its Blossom blob is downloaded.
    CompleteSiblingRatchetTreeJoin {
        message_id_hex: String,
        ratchet_tree_blob_b64: String,
        #[serde(default)]
        now_secs: u64,
    },
    /// Bind a main-thread-sealed classical (`kind 444`) NIP-59 gift-wrap Welcome
    /// onto its MDK `UnsealedWelcome` row (releasing any `0xF2E1` ratchet-tree
    /// blob atomically via `Engine::bind_sealed_ratchet_tree_welcomes`).
    BindSealedWelcome {
        local_id_hex: String,
        recipient_pubkey_hex: String,
        gift_wrap_event: Event,
        #[serde(default)]
        rewrap_material_b64: Option<String>,
        now_secs: u64,
    },
    /// Mark a bound outbound Welcome delivered in MDK (`Engine::mark_sent_welcome_delivered`).
    MarkOutboundWelcomeDelivered {
        welcome_id_hex: String,
    },
    /// List retained sealed outbound Welcomes still owed by MDK (`Engine::outstanding_sent_welcomes`).
    ListOutstandingSentWelcomes {
        now_secs: u64,
    },
    /// Inspect an unwrapped stored rejoin Welcome using `inspect_rejoin_welcome_for_ratchet_tree_fetch`
    /// to check whether an external `0xF2E1` ratchet-tree blob must be fetched first.
    InspectRejoinWelcomeRatchetTree {
        welcome_id_hex: String,
        rejoin_unwrapped: MarmotRejoinUnwrapped,
    },
    /// Accept an unsolicited MLS group currently awaiting user confirmation in
    /// Requests (`pending_confirmation == true`), preserving explicit archive
    /// standing and recording the local invitation generation decision.
    AcceptPendingGroupInvitation {
        mls_group_id_hex: String,
        #[serde(default)]
        now_secs: u64,
    },
    /// Phase 1 of declining an unsolicited MLS group invitation
    /// (`pending_confirmation == true`): validates live MLS-tree admin status,
    /// requires explicit `confirm_admin_step_down` if stepping down alongside
    /// other admins, marks durable `Declined` state (never `Accepted`), and
    /// stages MLS `Leave` / `StepDownAndLeave`.
    DeclinePendingGroupInvitation {
        mls_group_id_hex: String,
        #[serde(default)]
        confirm_admin_step_down: bool,
        #[serde(default)]
        now_secs: u64,
    },
    /// Phase 2 of declining a pending MLS group invitation: commits terminal
    /// `Declined` state and `set_invitation_generation_decision(gen, false)`
    /// ONLY after MLS Leave settles on relays.
    FinalizeDeclinedGroupInvitation {
        mls_group_id_hex: String,
        #[serde(default)]
        now_secs: u64,
    },
    /// Zero-contact local decline ("Ignore & Forget" / unreachable-relay
    /// fallback) for a pending or declined group invitation: persists
    /// `set_invitation_generation_decision(gen, false)` and invokes
    /// `Engine::forget_group_local(&gid)` with zero relay traffic.
    DeclinePendingGroupInvitationLocal {
        mls_group_id_hex: String,
        #[serde(default)]
        now_secs: u64,
    },
    /// List unconfirmed `0x8011` peer post-quantum identity key alerts.
    ListPeerPqKeyAlerts,
    /// Confirm an observed peer `0x8011` ML-DSA-44 key (or `None` to clear pin
    /// and accept missing `0x8011`), resolving conflicts for `account_id_hex`.
    ConfirmPeerPqKey {
        account_id_hex: String,
        #[serde(default)]
        observed_pq_key_hash_hex: Option<String>,
        #[serde(default)]
        now_secs: u64,
    },
    /// Dismiss alerts for an observed peer `0x8011` key without modifying pins.
    DismissPeerPqKeyAlert {
        account_id_hex: String,
        #[serde(default)]
        observed_pq_key_hash_hex: Option<String>,
        #[serde(default)]
        now_secs: u64,
    },
    /// List devices registered in this account's trusted `0x800e` Device Group.
    ListLinkedDevices,
    /// Stage `SendIntent::ReplaceDeviceEntry` to update a linked device's label
    /// or sync settings in the trusted `0x800e` Device Group.
    UpdateLinkedDeviceEntry {
        device_group_id_hex: String,
        slot_id_hex: String,
        label: String,
        add_to_all_chats: bool,
        bring_history: bool,
        keep_while_inactive: bool,
        #[serde(default)]
        now_secs: u64,
    },
    /// Stage `SendIntent::UnlinkDevice` to remove a linked sibling device from
    /// the trusted `0x800e` Device Group and its roster.
    UnlinkDevice {
        device_group_id_hex: String,
        slot_id_hex: String,
        #[serde(default)]
        now_secs: u64,
    },
    /// Stage `SendIntent::RemoveOwnAccountDevices` to remove another leaf of
    /// this account from a chat group.
    RemoveOwnAccountDevices {
        chat_group_id_hex: String,
        leaf_signature_keys_hex: Vec<String>,
        #[serde(default)]
        now_secs: u64,
    },
    /// Stage a `0x800e` Device Roster commit setting `announced_key_package`
    /// to `kp_ref_hex` before publishing a replacement primary `kind 30443` KP.
    /// Returns `OptionalStagedCommit(None)` when no trusted device group exists
    /// or `kp_ref_hex` is already announced.
    StageAnnounceKeyPackage {
        kp_ref_hex: String,
        #[serde(default)]
        now_secs: u64,
    },
    /// Explicitly start or resume an automatic `kind 1159` rejoin episode for
    /// an unrecoverable group copy.
    RetryGroupRejoin {
        mls_group_id_hex: String,
        #[serde(default)]
        now_secs: u64,
    },
    /// Apply freshly signed `kind 490` `AccountIdentityProofV3` events after
    /// adopting an account PQ seed received via inner `kind 478`.
    ApplyPqSeedProofs {
        signed_events: Vec<Event>,
        proof_created_at: u64,
    },
    /// Record a local small-state mutation (read, pin, archive, mute, invite
    /// decision) and encrypt an outbound `kind 475` update if a trusted device
    /// group is active.
    RecordSmallStateChange {
        change: MarmotSmallStateLocalChange,
        #[serde(default)]
        now_secs: u64,
    },
    /// Inspect observed own `kind 30443` events from relays against the trusted
    /// `0x800e` roster, `announced_key_package`, and own slot to detect
    /// unrecognized sign-ins and foreign own-slot publications.
    InspectOwnKeyPackageSlots {
        observed_events: Vec<Event>,
        complete: bool,
        #[serde(default)]
        now_secs: u64,
    },
    /// Respond to an unrecognized sign-in (`"not_now"`, `"reject"`, `"dismiss"`).
    /// `"reject"` also stages a `SetRejectedSlot(NotMe)` commit when a trusted
    /// device group is active.
    RespondToUnrecognizedSignIn {
        slot_id_hex: String,
        action: String,
        #[serde(default)]
        now_secs: u64,
    },
    /// Dismiss the current compromise warning on this device only.
    DismissCompromiseWarning {
        #[serde(default)]
        now_secs: u64,
    },
    /// Read current unrecognized sign-in and compromise warning alerts.
    GetSignInAlerts {
        #[serde(default)]
        now_secs: u64,
    },
    /// Read device-group security & account `0x8011` PQ key convergence snapshot.
    GetDeviceSecuritySummary {
        #[serde(default)]
        now_secs: u64,
    },
    /// Reset/untrust a broken or unrecoverable `0x800e` device group locally so
    /// the user can cleanly re-link or found a fresh device group.
    ResetDeviceGroupForRepair {
        #[serde(default)]
        now_secs: u64,
    },
    /// Configure or clear this device's MIP-05 `marmot-push-v2` local push
    /// endpoint/server KEM config and emit `kind 447` announces (or `449` removals)
    /// across accepted active groups.
    PushV2SetLocalDeviceConfig {
        enabled: bool,
        platform: String,
        token_utf8: String,
        server_pubkey_hex: String,
        server_kem_pk_hex: String,
        #[serde(default)]
        relay_hint: Option<String>,
        #[serde(default)]
        now_secs: u64,
    },
    /// Emit a `kind 447` MIP-05 push-v2 announce for an accepted group (suppressed
    /// while `pending_confirmation` or declined).
    PushV2AnnounceForGroup {
        mls_group_id_hex: String,
        #[serde(default)]
        now_secs: u64,
    },
    /// Emit pre-departure `kind 449` MIP-05 push-v2 removals for one group (before
    /// `SelfRemove`) or all active groups (before sign-out).
    PushV2PrepareDepartureRemovals {
        #[serde(default)]
        mls_group_id_hex: Option<String>,
        #[serde(default)]
        now_secs: u64,
    },
    /// Build `8 + 1` CSPRNG-padded anonymous NIP-59 `kind 446` trigger gift-wrap
    /// batches grouped by `server_pubkey_hex` for all verified peer tokens in a group.
    PushV2BuildGroupTriggers {
        mls_group_id_hex: String,
        #[serde(default)]
        now_secs: u64,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "resp", content = "data", rename_all = "snake_case")]
pub enum MarmotWorkerResponse {
    Ok,
    Bool {
        value: bool,
    },
    Init(Box<MarmotInitResult>),
    Mutation(Box<MarmotMutationResult>),
    KeyPackages {
        packages: Vec<StagedKeyPackageData>,
        partition_ops: Vec<StoragePartitionOp>,
    },
    KeyPackageHealth(Box<MarmotOwnedKeyPackageHealth>),
    InspectedPeerKeyPackages(MarmotInspectedPeerKpSummary),
    RewrappedWelcome {
        gift_wrap_event: Event,
    },
    PreparedCreateGroupExternalTree {
        blob: Box<MarmotPreparedRatchetTreeBlob>,
        partition_ops: Vec<StoragePartitionOp>,
    },
    FinalizedExternalInvite {
        welcomes: Vec<MarmotOutboundWelcome>,
        partition_ops: Vec<StoragePartitionOp>,
    },
    GroupMutation(Box<MarmotGroupMutationResult>),
    /// Returned by `AcceptPendingWelcome` when a fetched `0xF2E1` Welcome
    /// targets an already-active local MLS group: external host consent only
    /// consented to the Blossom fetch, so the user must separately confirm
    /// replacing their active branch via the newly recorded Rejoin Offer.
    RejoinOfferCreated {
        group_id_hex: String,
        welcome_id_hex: String,
        #[serde(default)]
        pending_welcomes: Vec<MarmotPendingWelcomeInfo>,
        #[serde(default)]
        partition_ops: Vec<StoragePartitionOp>,
        #[serde(default)]
        effects: Box<MarmotDrainedEffects>,
    },
    DeclinePendingInvite(Box<MarmotDeclinePendingResult>),
    StagedAddMember {
        bundle: Box<AddMemberBundle>,
        group_relays: Vec<String>,
        partition_ops: Vec<StoragePartitionOp>,
        effects: Box<MarmotDrainedEffects>,
    },
    EpochPin(MarmotEpochPin),
    EncryptedApp(Box<MarmotEncryptedAppResult>),
    CandidateMediaSecrets {
        secrets: Vec<(u64, String)>,
    },
    StagedCommit(Box<MarmotStagedCommitResult>),
    ProcessedEvent(Box<MarmotProcessEventOutcome>),
    InboxIngest(Box<MarmotInboxIngestResult>),
    StoredRejoinWelcome {
        welcome_id_hex: String,
        gift_wrap_json: String,
        local_state_token_b64: String,
    },
    OwnedKeyPackageSlots {
        slot_ids: Vec<String>,
    },
    Convergence(Box<MarmotConvergenceResult>),
    ConvergenceDelay {
        delay_ms: Option<u64>,
        partition_ops: Vec<StoragePartitionOp>,
    },
    MaintenancePlan(Box<MarmotMaintenancePlan>),
    GroupSyncCursors {
        cursors: Vec<(String, String, u64)>,
    },
    PreparedGroupAvatar(MarmotPreparedGroupAvatar),
    DecryptedGroupAvatar {
        plaintext_b64: String,
        media_type: String,
    },
    Diagnostics(Box<MarmotDiagnosticsSnapshot>),
    PairingStep {
        status: Option<MarmotPairingStatus>,
        outbound_kind: Option<u16>,
        outbound_content: Option<String>,
        #[serde(default)]
        partition_ops: Vec<StoragePartitionOp>,
    },
    DeviceLink(Box<MarmotDeviceLinkResult>),
    ReinitReadiness(MarmotReinitReadiness),
    ReinitPhase2(Box<MarmotReinitPhase2Result>),
    ReinitPhase2ExternalTreeMeasure {
        needs_external_tree: bool,
        max_sealed_welcome_bytes: usize,
        #[serde(default)]
        predecessor_blossom_endpoints: Vec<String>,
    },
    PreparedReinitPhase2ExternalTree {
        blob: Box<MarmotPreparedRatchetTreeBlob>,
        partition_ops: Vec<StoragePartitionOp>,
    },
    ReinitPhase2CommitOutcome {
        result: Result<Box<MarmotReinitPhase2Result>, String>,
        #[serde(default)]
        partition_ops: Vec<StoragePartitionOp>,
    },
    WelcomeTrustedBlossomEndpoints {
        endpoints: Vec<String>,
    },
    Mip05ServerConfigValidated {
        server_pubkey_hex: String,
        server_key_id_hex: String,
        relay_hint: Option<String>,
    },
    PushV2GroupPolicy {
        v1_allowed: bool,
        gossip_allowed: bool,
        gossip_reason: Option<String>,
        is_pq_ciphersuite: bool,
        all_leaves_advertise_push_v2: bool,
    },
    PushV2EncryptedToken {
        encrypted_token_b64: String,
        server_key_id_hex: String,
        chunk_bytes: usize,
    },
    PushV2TriggerGiftWraps {
        gift_wrap_events: Vec<Event>,
    },
    OutstandingSentWelcomes {
        welcomes: Vec<MarmotOutstandingSentWelcome>,
        /// Classical (`kind 444`) unsealed owed Welcomes recovered from storage
        /// as `(mls_group_id_hex, ClassicalRumor)` so the host seals and binds
        /// them through `BlueSigner` on startup recovery.
        #[serde(default)]
        unsealed_classical: Vec<(String, MarmotOutboundWelcome)>,
        #[serde(default)]
        partition_ops: Vec<StoragePartitionOp>,
    },
    RejoinRatchetTreeFetch {
        requires_fetch: bool,
        ratchet_tree_urls: Vec<String>,
        ratchet_tree_sha256_hex: Option<String>,
    },
    PeerPqKeyAlerts {
        alerts: Vec<MarmotPeerPqKeyAlert>,
    },
    LinkedDevices {
        devices: Vec<MarmotLinkedDeviceInfo>,
    },
    OptionalStagedCommit(Option<Box<MarmotStagedCommitResult>>),
    PendingOutboundFanouts {
        items: Vec<MarmotPendingOutboundFanout>,
        #[serde(default)]
        partition_ops: Vec<StoragePartitionOp>,
    },
    FanoutAttemptResult(Box<MarmotFanoutAttemptResult>),
    RejoinStatus {
        status: MarmotRejoinStatusSnapshot,
        #[serde(default)]
        partition_ops: Vec<StoragePartitionOp>,
        #[serde(default)]
        effects: Box<MarmotDrainedEffects>,
    },
    SignInAlerts {
        snapshot: MarmotSignInAlertsSnapshot,
        #[serde(default)]
        partition_ops: Vec<StoragePartitionOp>,
        #[serde(default)]
        effects: Box<MarmotDrainedEffects>,
    },
    SignInActionResult {
        snapshot: MarmotSignInAlertsSnapshot,
        #[serde(default)]
        staged_commit: Option<Box<MarmotStagedCommitResult>>,
        #[serde(default)]
        partition_ops: Vec<StoragePartitionOp>,
        #[serde(default)]
        effects: Box<MarmotDrainedEffects>,
    },
    DeviceSecuritySummary(Box<MarmotDeviceSecuritySummary>),
    PushV2GroupTriggerBatches {
        batches: Vec<MarmotPushTriggerBatch>,
    },
}

/// Sanitize a hostname string by stripping Unicode BiDi control characters and
/// ASCII/Unicode control characters.
fn sanitize_host_display_chars(raw: &str) -> String {
    raw.chars()
        .filter(|&c| {
            !matches!(
                c,
                '\u{061C}'
                    | '\u{200E}'
                    | '\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2066}'..='\u{2069}'
            ) && !c.is_control()
        })
        .collect()
}

/// Pure-Rust RFC 3492 Punycode label decoder for the body after `xn--`.
fn decode_punycode_label(encoded: &str) -> Option<String> {
    const BASE: u32 = 36;
    const TMIN: u32 = 1;
    const TMAX: u32 = 26;
    const SKEW: u32 = 38;
    const DAMP: u32 = 700;
    const INITIAL_BIAS: u32 = 72;
    const INITIAL_N: u32 = 128;

    fn adapt(mut delta: u32, num_points: u32, first_time: bool) -> u32 {
        delta = if first_time { delta / DAMP } else { delta >> 1 };
        delta += delta / num_points;
        let mut k = 0u32;
        while delta > ((BASE - TMIN) * TMAX) / 2 {
            delta /= BASE - TMIN;
            k += BASE;
        }
        k + (((BASE - TMIN + 1) * delta) / (delta + SKEW))
    }

    let (basic, rest) = match encoded.rfind('-') {
        Some(pos) => (&encoded[..pos], &encoded[pos + 1..]),
        None => ("", encoded),
    };
    if !basic.is_ascii() {
        return None;
    }
    let mut output: Vec<char> = basic.chars().collect();
    let bytes = rest.as_bytes();
    let mut idx = 0usize;
    let mut n = INITIAL_N;
    let mut i = 0u32;
    let mut bias = INITIAL_BIAS;

    while idx < bytes.len() {
        let oldi = i;
        let mut w = 1u32;
        let mut k = BASE;
        loop {
            if idx >= bytes.len() {
                return None;
            }
            let b = bytes[idx];
            idx += 1;
            let digit = match b {
                b'a'..=b'z' => u32::from(b - b'a'),
                b'A'..=b'Z' => u32::from(b - b'A'),
                b'0'..=b'9' => u32::from(b - b'0') + 26,
                _ => return None,
            };
            i = i.checked_add(digit.checked_mul(w)?)?;
            let t = if k <= bias {
                TMIN
            } else if k >= bias + TMAX {
                TMAX
            } else {
                k - bias
            };
            if digit < t {
                break;
            }
            w = w.checked_mul(BASE - t)?;
            k = k.checked_add(BASE)?;
        }
        let out_len_plus_1 = u32::try_from(output.len().checked_add(1)?).ok()?;
        bias = adapt(i - oldi, out_len_plus_1, oldi == 0);
        n = n.checked_add(i / out_len_plus_1)?;
        i %= out_len_plus_1;
        let ch = char::from_u32(n)?;
        output.insert(i as usize, ch);
        i = i.checked_add(1)?;
    }

    Some(output.into_iter().collect())
}

fn decode_idn_host_unicode(ascii_host: &str) -> String {
    ascii_host
        .split('.')
        .map(|label| {
            if label.len() > 4 && label[..4].eq_ignore_ascii_case("xn--") {
                decode_punycode_label(&label[4..])
                    .map(|decoded| sanitize_host_display_chars(&decoded))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| label.to_string())
            } else {
                label.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(".")
}

/// Format an untrusted remote host label (`host` or `host:port`) for explicit
/// click-to-load / `0xF2E1` consent prompts (`W2-P1-12`):
/// - Strips Unicode BiDi and control characters,
/// - Wraps in LTR isolation marks (`\u{2066}...\u{2069}`),
/// - Displays **both** Unicode and ASCII punycode (`unicode (xn--...)`) whenever
///   an IDN label differs from its ASCII punycode form so homograph domains are
///   always immediately visible.
pub fn format_untrusted_host_display(raw_url: &str) -> Option<String> {
    let parsed = crate::validation::parse_http_url(raw_url.trim())?;
    let host_raw = parsed.host_str()?;
    let ascii_sanitized = sanitize_host_display_chars(host_raw);
    if ascii_sanitized.is_empty() {
        return None;
    }
    let unicode_sanitized = decode_idn_host_unicode(&ascii_sanitized);
    let ascii_host_port = match parsed.port() {
        Some(port) => format!("{ascii_sanitized}:{port}"),
        None => ascii_sanitized.clone(),
    };
    if !unicode_sanitized.eq_ignore_ascii_case(&ascii_sanitized) {
        let unicode_host_port = match parsed.port() {
            Some(port) => format!("{unicode_sanitized}:{port}"),
            None => unicode_sanitized,
        };
        Some(format!("\u{2066}{unicode_host_port} ({ascii_host_port})\u{2069}"))
    } else {
        Some(format!("\u{2066}{ascii_host_port}\u{2069}"))
    }
}

/// Canonical `(scheme, lowercase_host, port)` origin tuple for HTTPS Blossom URLs.
pub fn normalized_https_origin_key(raw_url: &str) -> Option<(String, String, u16)> {
    let parsed = url::Url::parse(raw_url.trim()).ok()?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    if scheme != "https" {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    let port = parsed.port_or_known_default().unwrap_or(443);
    Some((scheme, host, port))
}

/// Returns `true` iff `raw_url` is a public HTTPS URL whose canonical origin
/// matches any entry in `trusted_servers`.
pub fn is_url_on_trusted_blossom_origin(raw_url: &str, trusted_servers: &[String]) -> bool {
    let trimmed = raw_url.trim();
    if !crate::validation::is_public_media_url(trimmed) {
        return false;
    }
    let Some(origin) = normalized_https_origin_key(trimmed) else {
        return false;
    };
    trusted_servers
        .iter()
        .filter_map(|s| normalized_https_origin_key(s))
        .any(|trusted| trusted == origin)
}

/// Extract deduplicated, punycode- and BiDi-safe untrusted host labels for an
/// external-tree (`0xF2E1`) Welcome's `ratchet_tree_urls` (`W2-P1-12`).
///
/// Any dial-safe public HTTPS locator whose canonical origin is NOT in
/// `trusted_servers` is returned so `/marmot` and `/dms` share identical
/// untrusted-host consent behavior.
pub fn untrusted_ratchet_tree_hosts(urls: &[String], trusted_servers: &[String]) -> Vec<String> {
    let mut hosts: Vec<String> = Vec::new();
    for raw in urls {
        let trimmed = raw.trim();
        if !crate::validation::is_public_media_url(trimmed) {
            continue;
        }
        if is_url_on_trusted_blossom_origin(trimmed, trusted_servers) {
            continue;
        }
        if let Some(display_host) = format_untrusted_host_display(trimmed)
            && !hosts.contains(&display_host)
        {
            hosts.push(display_host);
        }
    }
    hosts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marmot_worker_response_roundtrips_without_kind_field_collision() {
        let resp = MarmotWorkerResponse::KeyPackages {
            packages: vec![StagedKeyPackageData {
                kind: KIND_KEY_PACKAGE,
                content: "deadbeef".to_string(),
                tags: vec![vec!["d".to_string(), "kp".to_string()]],
                created_at: 1_700_000_000,
                kp_ref_hex: "00".repeat(32),
                identity_pubkey_hex: "11".repeat(32),
                ciphersuite: CIPHERSUITE_PQ_0X0020,
                slot_id: "aa".repeat(32),
            }],
            partition_ops: vec![StoragePartitionOp::PutAccount {
                bytes_b64: "TURQMQA=".to_string(),
                export_seq: 1,
            }],
        };
        let encoded = serde_json::to_string(&resp).expect("serialize KeyPackages");
        let decoded: MarmotWorkerResponse =
            serde_json::from_str(&encoded).expect("deserialize KeyPackages");
        match decoded {
            MarmotWorkerResponse::KeyPackages {
                packages,
                partition_ops,
            } => {
                assert_eq!(packages.len(), 1);
                assert_eq!(packages[0].kind, KIND_KEY_PACKAGE);
                assert_eq!(packages[0].ciphersuite, CIPHERSUITE_PQ_0X0020);
                assert_eq!(partition_ops.len(), 1);
            }
            other => panic!("unexpected variant: {other:?}"),
        }
    }

    #[test]
    fn redacted_inspector_never_leaks_media_secret_hex() {
        let sentinel = "deadbeefcafebabe0123456789abcdef0123456789abcdef0123456789abcdef";
        let msg = DecryptedMarmotMessage {
            event_id: "ev1".into(),
            outer_event_id: "outer1".into(),
            mls_group_id_hex: "aa".repeat(32),
            nostr_group_id_hex: "bb".repeat(32),
            sender_pubkey_hex: "cc".repeat(32),
            kind: KIND_INNER_CHAT_RUMOR,
            tags: vec![vec!["imeta".into(), "url https://example.com/a".into()]],
            content: "hello".into(),
            created_at: 1_700_000_000,
            epoch: 3,
            expires_at: None,
            retention_seconds: 0,
            moderation_grant: None,
            invalidated: false,
            origin_commit_id: None,
            media_secret_hex: Some(sentinel.into()),
        };
        let active_json = serde_json::to_string(&msg.to_redacted_inspector_value(false)).unwrap();
        assert!(!active_json.contains(sentinel));
        assert!(!active_json.contains("media_secret_hex"));
        assert!(active_json.contains("\"has_media_secret\":true"));

        let deleted_json = serde_json::to_string(&msg.to_redacted_inspector_value(true)).unwrap();
        assert!(!deleted_json.contains(sentinel));
        assert!(!deleted_json.contains("media_secret_hex"));
        assert!(!deleted_json.contains("imeta"));
    }

    #[test]
    fn format_untrusted_host_display_shows_both_unicode_and_ascii_punycode() {
        let plain = format_untrusted_host_display("https://blossom.example/blob")
            .expect("plain ascii host");
        assert_eq!(plain, "\u{2066}blossom.example\u{2069}");

        let puny = format_untrusted_host_display("https://xn--pple-43d.example:8443/blob.png")
            .expect("punycode host");
        assert_eq!(
            puny,
            "\u{2066}\u{0430}pple.example:8443 (xn--pple-43d.example:8443)\u{2069}"
        );

        let unicode_input = format_untrusted_host_display("https://m\u{00fc}nchen.example/tree")
            .expect("unicode idn host");
        assert_eq!(
            unicode_input,
            "\u{2066}m\u{00fc}nchen.example (xn--mnchen-3ya.example)\u{2069}"
        );
    }

    #[test]
    fn untrusted_ratchet_tree_hosts_filters_trusted_and_non_public_urls() {
        let urls = vec![
            "https://trusted.example/abc".to_string(),
            "https://xn--pple-43d.example:9443/tree".to_string(),
            "https://127.0.0.1/local".to_string(),
            "http://plain.example/insecure".to_string(),
        ];
        let trusted = vec!["https://trusted.example".to_string()];
        let untrusted = untrusted_ratchet_tree_hosts(&urls, &trusted);
        assert_eq!(
            untrusted,
            vec!["\u{2066}\u{0430}pple.example:9443 (xn--pple-43d.example:9443)\u{2069}".to_string()]
        );
    }

    #[test]
    fn build_marmot_reply_tags_emits_both_e_and_q_tags() {
        assert!(build_marmot_reply_tags("   ").is_empty());
        let target = "ABCD".repeat(16);
        let tags = build_marmot_reply_tags(&target);
        assert_eq!(
            tags,
            vec![
                vec!["e".to_string(), target.to_ascii_lowercase()],
                vec!["q".to_string(), target.to_ascii_lowercase()],
            ]
        );
    }
}
