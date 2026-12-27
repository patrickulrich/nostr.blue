//! Pure-Rust Marmot (MIP-00..04) wire types, constants, tag validators, and
//! Web Worker RPC protocol shared between `nostrblue-marmot`, `nostrblue-marmot-wasm`,
//! and the main app shell without pulling OpenMLS or `k256` into main Web WASM.

use nostr::event::{Event, EventBuilder, Kind, Tag, UnsignedEvent};
use nostr::types::Timestamp;
use serde::{Deserialize, Serialize};
use url::Url;

/// Addressable Marmot KeyPackage kind (MIP-00).
pub const KIND_KEY_PACKAGE: u16 = 30443;

/// Legacy regular Marmot KeyPackage kind accepted read-only when reading older peers.
pub const KIND_LEGACY_KEY_PACKAGE: u16 = 443;

/// Marmot Welcome rumor kind delivered inside a NIP-59 kind-1059 gift wrap (MIP-02).
pub const KIND_WELCOME_RUMOR: u16 = 444;

/// Marmot encrypted group event kind (MIP-03).
pub const KIND_GROUP_MESSAGE: u16 = 445;

/// Unpublished canonical event kind signed to produce `0x8009` AccountIdentityProofV2.
pub const KIND_ACCOUNT_IDENTITY_PROOF: u16 = 450;

/// Inner application event kinds encrypted inside MLS ApplicationMessages.
pub const KIND_INNER_CHAT_RUMOR: u16 = 9;
pub const KIND_INNER_REACTION: u16 = 7;
pub const KIND_INNER_DELETE: u16 = 5;
pub const KIND_INNER_EDIT: u16 = 1009;
pub const KIND_INNER_SYSTEM: u16 = 1210;

pub const NOSTR_ROUTING_MAX_RELAYS: usize = 16;
pub const NOSTR_RELAY_URL_MAX_LEN: usize = 512;

/// Authenticated group lifecycle state (`0x800c` `marmot.group.lifecycle.v1`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GroupLifecycle {
    #[default]
    Active,
    Disbanded,
}

/// Public summary of a joined or created Marmot MLS group.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarmotGroupSummary {
    pub mls_group_id_hex: String,
    pub nostr_group_id_hex: String,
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
}

/// Output of staging a peer addition to an MLS group: publish `commit_event_445`
/// to group relays first, confirm relay `OK`, call `commit_pending`,
/// and NIP-59 gift-wrap `welcome_rumor_444` to the peer's kind-10050 inbox relays.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AddMemberBundle {
    pub commit_event_445: Event,
    pub welcome_rumor_444: UnsignedEvent,
    pub invited_pubkey_hex: String,
    pub new_epoch: u64,
}

/// Decrypted application event inside a Marmot MLS group (`kind 9`, `7`, `5`, `1009`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecryptedMarmotMessage {
    /// Canonical inner rumor ID (falls back to outer event ID for legacy records).
    pub event_id: String,
    /// Outer kind-445 event ID (for dedup / relay correlation).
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
}

fn default_inner_kind() -> u16 {
    KIND_INNER_CHAT_RUMOR
}

/// Outcome of processing an incoming kind-445 Marmot group event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MarmotProcessedEvent {
    ApplicationMessage(DecryptedMarmotMessage),
    EpochAdvanced {
        mls_group_id_hex: String,
        new_epoch: u64,
        members: Vec<String>,
    },
    ProposalQueued {
        mls_group_id_hex: String,
    },
    /// Outer ChaCha20-Poly1305 peel failed for a joined group (likely future epoch
    /// awaiting an intervening Commit). Callers should buffer ONLY this variant.
    PeelDeferred {
        mls_group_id_hex: String,
        nostr_group_id_hex: String,
    },
    Ignored,
}

/// Serializable representation of a staged kind-30443 KeyPackage event builder.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StagedKeyPackageData {
    pub kind: u16,
    pub content: String,
    pub tags: Vec<Vec<String>>,
    pub created_at: u64,
    pub kp_ref_hex: String,
    pub identity_pubkey_hex: String,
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
                    || slice[1].len() != 64
                    || !slice[1].bytes().all(|b| b.is_ascii_hexdigit())
                {
                    return Err(
                        "Welcome rumor `i` tag must be 64-char hex KeyPackageRef".to_string(),
                    );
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
// Web Worker Sidecar RPC Protocol (`crates/marmot-wasm` <-> `marmot_store`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarmotInitResult {
    pub identity_pubkey_hex: String,
    pub groups: Vec<MarmotGroupSummary>,
    pub handled_welcome_ids: Vec<String>,
    pub snapshot: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarmotMutationResult {
    pub identity_pubkey_hex: String,
    pub groups: Option<Vec<MarmotGroupSummary>>,
    pub snapshot: Option<String>,
    pub snapshot_deferred_pending_commit: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarmotGroupMutationResult {
    pub summary: MarmotGroupSummary,
    pub identity_pubkey_hex: String,
    pub groups: Vec<MarmotGroupSummary>,
    pub snapshot: Option<String>,
    pub snapshot_deferred_pending_commit: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarmotEncryptedAppResult {
    pub outer_event: Event,
    pub local_msg: DecryptedMarmotMessage,
    pub group_relays: Vec<String>,
    pub identity_pubkey_hex: String,
    pub snapshot: Option<String>,
    pub snapshot_deferred_pending_commit: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarmotStagedCommitResult {
    pub commit_event: Event,
    pub target_epoch: u64,
    pub group_relays: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarmotEventBatchItem {
    pub event: Event,
    pub outcome: Result<MarmotProcessedEvent, String>,
    pub is_joined_nostr_group: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarmotProcessEventOutcome {
    pub outcome: Result<MarmotProcessedEvent, String>,
    pub is_joined_nostr_group: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum MarmotWorkerRequest {
    Init {
        pubkey_hex: String,
        saved_snapshot: Option<String>,
        now_secs: u64,
    },
    Reset,
    EnsureIdentityProofRequest {
        now_secs: u64,
    },
    SetSignedAccountIdentityProof {
        signed_event: Event,
    },
    StageKeyPackageEvent {
        now_secs: u64,
    },
    DiscardStagedKeyPackage {
        kp_ref_hex: String,
    },
    CommitKeyPackageRotation {
        kp_ref_hex: String,
        now_secs: u64,
    },
    CreateGroup {
        name: String,
        description: String,
        relays: Vec<String>,
        extra_admins: Vec<String>,
    },
    StageAddMember {
        mls_group_id_hex: String,
        candidates: Vec<Event>,
        now_secs: u64,
    },
    CommitPending {
        mls_group_id_hex: String,
    },
    AbortPendingCommit {
        mls_group_id_hex: String,
        export_if_clean: bool,
    },
    NeedsReplayRotation {
        mls_group_id_hex: String,
    },
    EncryptGroupAppEventAtEpoch {
        mls_group_id_hex: String,
        inner_kind: u16,
        content: String,
        tags: Vec<Vec<String>>,
        now_secs: u64,
        expected_epoch: Option<u64>,
    },
    ExportMediaSecret {
        mls_group_id_hex: String,
    },
    CandidateMediaSecrets {
        mls_group_id_hex: String,
    },
    HasCommittablePendingProposals {
        mls_group_id_hex: String,
    },
    StageCommitPendingProposals {
        mls_group_id_hex: String,
        now_secs: u64,
    },
    StageSelfUpdate {
        mls_group_id_hex: String,
        now_secs: u64,
    },
    StageRemoveMember {
        mls_group_id_hex: String,
        target_pubkey_hex: String,
        now_secs: u64,
    },
    StageUpdateGroupMetadata {
        mls_group_id_hex: String,
        name: Option<String>,
        description: Option<String>,
        relays: Option<Vec<String>>,
        admin_pubkeys: Option<Vec<String>>,
        disband: bool,
        now_secs: u64,
    },
    CreateSelfRemove {
        mls_group_id_hex: String,
        now_secs: u64,
    },
    ForgetLocalGroup {
        mls_group_id_hex: String,
    },
    MarkWelcomeHandled {
        wrap_event_id: String,
    },
    JoinFromWelcome {
        rumor: UnsignedEvent,
        wrap_event_id: String,
    },
    ProcessGroupEvent {
        event: Event,
    },
    FinishIncomingBatch {
        state_changed: bool,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "resp", content = "data", rename_all = "snake_case")]
pub enum MarmotWorkerResponse {
    Ok,
    Bool {
        value: bool,
    },
    Init(MarmotInitResult),
    IdentityProofRequest {
        unsigned_event: Option<UnsignedEvent>,
    },
    Mutation(MarmotMutationResult),
    StagedKeyPackage(StagedKeyPackageData),
    GroupMutation(MarmotGroupMutationResult),
    StagedAddMember {
        bundle: AddMemberBundle,
        group_relays: Vec<String>,
    },
    EncryptedApp(MarmotEncryptedAppResult),
    MediaSecret {
        epoch: u64,
        secret_hex: String,
    },
    CandidateMediaSecrets {
        secrets: Vec<(u64, String)>,
    },
    StagedCommit(MarmotStagedCommitResult),
    StagedCommitOpt {
        staged: Option<MarmotStagedCommitResult>,
    },
    SelfRemove {
        event: Event,
        group_relays: Vec<String>,
    },
    ProcessedEvent(MarmotProcessEventOutcome),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marmot_worker_response_roundtrips_without_kind_field_collision() {
        let resp = MarmotWorkerResponse::StagedKeyPackage(StagedKeyPackageData {
            kind: KIND_KEY_PACKAGE,
            content: "deadbeef".to_string(),
            tags: vec![vec!["d".to_string(), "kp".to_string()]],
            created_at: 1_700_000_000,
            kp_ref_hex: "00".repeat(32),
            identity_pubkey_hex: "11".repeat(32),
        });
        let encoded = serde_json::to_string(&resp).expect("serialize StagedKeyPackage");
        let decoded: MarmotWorkerResponse =
            serde_json::from_str(&encoded).expect("deserialize StagedKeyPackage");
        match decoded {
            MarmotWorkerResponse::StagedKeyPackage(data) => {
                assert_eq!(data.kind, KIND_KEY_PACKAGE);
                assert_eq!(data.content, "deadbeef");
            }
            other => panic!("unexpected variant: {other:?}"),
        }
    }
}
