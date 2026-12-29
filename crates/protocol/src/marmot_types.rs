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

/// Inner application event kinds encrypted inside MLS ApplicationMessages.
pub const KIND_INNER_DELETE: u16 = 5;
pub const KIND_INNER_REACTION: u16 = 7;
pub const KIND_INNER_CHAT_RUMOR: u16 = 9;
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
    },
    PutGroup {
        group_id_hex: String,
        bytes_b64: String,
    },
    DeleteGroup {
        group_id_hex: String,
    },
}

/// Hydrated encrypted partitions supplied to `MarmotWorkerRequest::Init`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadedMarmotPartitions {
    #[serde(default)]
    pub account_b64: Option<String>,
    /// Pairs of `(group_id_hex, bytes_b64)`.
    #[serde(default)]
    pub groups: Vec<(String, String)>,
}

/// Public summary of a joined or created Marmot MLS group.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
    pub encrypted_avatar_key_hex: Option<String>,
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
    pub quarantined_reason: Option<String>,
    #[serde(default)]
    pub has_pending_commit: bool,
    #[serde(default)]
    pub reinit_successor_group_id_hex: Option<String>,
    /// Count of active MLS device leaves per account pubkey hex.
    #[serde(default)]
    pub member_device_counts: Vec<(String, u32)>,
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
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
    Ignored,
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
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotEpochPin {
    pub epoch: u64,
    pub identity_hex: String,
    pub member_pubkeys: Vec<String>,
    pub media_secret_hex: String,
    pub encrypted_media_v2: bool,
}

/// Prepared encrypted `0x8002` group avatar upload ready for Blossom PUT.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarmotPreparedGroupAvatar {
    pub ciphertext_b64: String,
    pub image_hash_hex: String,
    pub image_key_hex: String,
    pub image_nonce_hex: String,
    pub image_upload_key_hex: String,
    pub media_type: String,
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
    /// Generate fresh `kind 30443` KeyPackages for all operated ciphersuites (`[0x0020, 0x0001]`)
    /// or one specific ciphersuite (`Some(0x0020)` / `Some(0x0001)`).
    GenerateKeyPackages {
        ciphersuite: Option<u16>,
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
        ciphersuite: Option<u16>,
        #[serde(default)]
        retention_secs: Option<u64>,
        #[serde(default)]
        blossom_endpoints: Vec<String>,
        now_secs: u64,
    },
    /// Stage adding peer device KeyPackage events (`kind 30443` / `443`) to an existing group.
    StageAddMember {
        mls_group_id_hex: String,
        candidates: Vec<Event>,
        #[serde(default)]
        initial_admins: Vec<String>,
        now_secs: u64,
    },
    /// Confirm that a staged commit (`pending_ref`) was accepted by relays.
    ConfirmPublished {
        mls_group_id_hex: String,
        pending_ref: u64,
    },
    /// Roll back a staged commit (`pending_ref`) that failed relay publication.
    PublishFailed {
        mls_group_id_hex: String,
        pending_ref: u64,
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
    /// externally downloaded ratchet-tree blob bytes for `0xF2E1`).
    AcceptPendingWelcome {
        welcome_id_hex: String,
        #[serde(default)]
        ratchet_tree_blob_b64: Option<String>,
    },
    /// Process one incoming `kind 445` group event through MDK `Engine::ingest`.
    ProcessGroupEvent {
        event: Event,
    },
    /// Advance MDK convergence for a group (or all groups when `None`) and return
    /// any released sends + next cutoff timer delay.
    AdvanceConvergence {
        mls_group_id_hex: Option<String>,
    },
    /// Query the remaining convergence cutoff delay for a group.
    PrepareConvergenceDelay {
        mls_group_id_hex: String,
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
        now_secs: u64,
    },
    /// Confirm the displayed 7-emoji SAS code on the active pairing session.
    PairingConfirmSas {
        device_group_id_hex: Option<String>,
        now_secs: u64,
    },
    /// Cancel any active pairing session.
    PairingCancel,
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
    GroupMutation(Box<MarmotGroupMutationResult>),
    StagedAddMember {
        bundle: Box<AddMemberBundle>,
        group_relays: Vec<String>,
        partition_ops: Vec<StoragePartitionOp>,
        effects: MarmotDrainedEffects,
    },
    EpochPin(MarmotEpochPin),
    EncryptedApp(Box<MarmotEncryptedAppResult>),
    CandidateMediaSecrets {
        secrets: Vec<(u64, String)>,
    },
    StagedCommit(Box<MarmotStagedCommitResult>),
    ProcessedEvent(Box<MarmotProcessEventOutcome>),
    InboxIngest(Box<MarmotInboxIngestResult>),
    Convergence(Box<MarmotConvergenceResult>),
    ConvergenceDelay {
        delay_ms: Option<u64>,
        partition_ops: Vec<StoragePartitionOp>,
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
    },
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
}
