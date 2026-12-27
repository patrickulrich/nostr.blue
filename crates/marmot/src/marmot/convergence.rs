//! MDK-aligned live MLS commit rollback & deterministic branch convergence.
//!
//! Retains up to [`MAX_REWIND_COMMITS`] (`5`) pre-commit per-group storage
//! anchors plus `OwnCommit` post-merge checkpoints and resolves competing MLS
//! commits using MDK's exact 6-rule protocol-evidence selector:
//!
//! 1. `effective_commit_depth` (higher wins: `valid_commit_depth + witness_depth_boost`)
//! 2. `witness_quorum_met` (`true > false`)
//! 3. `app_witness_score` (higher wins)
//! 4. `tip_priority` (`Privileged > Ordinary`)
//! 5. `tip_committer` (lexicographically SMALLEST 32-byte authenticated pubkey wins)
//! 6. `tip_digest` (lexicographically SMALLEST `SHA-256(peeled MLS commit bytes)` wins)
//!
//! **NEVER** uses untrusted Nostr `created_at` or outer `event.id`.
//! Whenever a branch switch restores or reorgs across an `OwnCommit`, sets
//! `require_replay_rotation = true` so the local client MUST perform a
//! `SelfUpdate` before sending further application messages (preventing sender
//! ratchet reuse).

use super::MarmotGroupData;
use openmls::group::StagedCommit;
use openmls::prelude::{GroupId, Proposal};
use openmls_rust_crypto::OpenMlsRustCrypto;
use openmls_traits::OpenMlsProvider;
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use zeroize::Zeroize;

/// Adopted MDK convergence-policy v1 rollback horizon.
pub const MAX_REWIND_COMMITS: u64 = 5;
/// Distinct authenticated app-message senders required in an epoch for witness quorum.
pub const WITNESS_QUORUM_SENDERS_PER_EPOCH: usize = 2;
/// Number of branch epochs that must meet witness quorum.
pub const WITNESS_QUORUM_EPOCHS: usize = 1;
/// Maximum depth boost granted by witness quorum (capped at 1 <= MAX_REWIND_COMMITS).
pub const MAX_WITNESS_OVERRIDE_DEPTH: u64 = 1;
/// Maximum alternate competing branch tips retained per group within the rewind horizon.
const MAX_COMPETING_BRANCHES: usize = 4;

/// Labels in `openmls_memory_storage::MemoryStorage` whose keys are scoped to a
/// single `GroupId` (either `label || serde_json(group_id) || ver` or
/// `b"QueuedProposal" || serde_json((group_id, proposal_ref)) || ver`).
const GROUP_STORAGE_LABELS: &[&[u8]] = &[
    b"Tree",
    b"GroupContext",
    b"ApplicationExportTree",
    b"InterimTranscriptHash",
    b"ConfirmationTag",
    b"MlsGroupJoinConfig",
    b"OwnLeafNodes",
    b"GroupState",
    b"QueuedProposal",
    b"ProposalQueueRefs",
    b"OwnLeafNodeIndex",
    b"EpochSecrets",
    b"ResumptionPsk",
    b"MessageSecrets",
    b"EpochKeyPairs",
];

const KEYPAIR_STORAGE_LABELS: &[&[u8]] = &[b"EncryptionKeyPair", b"SignatureKeyPair"];

/// Branch-selection commit ordering priority matching MDK `CommitOrderingPriority`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitOrderingPriority {
    /// Non-admin-eligible commits (`SelfUpdate`, `SelfRemove`-only, peer `Update`-only).
    Ordinary,
    /// Admin-required commits (`Add`, `Remove`, `AppDataUpdate`, `GroupContextExtensions`, `Disband`).
    Privileged,
}

impl CommitOrderingPriority {
    fn rank(self) -> u8 {
        match self {
            Self::Ordinary => 0,
            Self::Privileged => 1,
        }
    }
}

/// Classify a staged commit's branch ordering priority.
pub fn classify_commit_priority(staged: &StagedCommit) -> CommitOrderingPriority {
    let mut saw_any = false;
    for qp in staged.queued_proposals() {
        saw_any = true;
        match qp.proposal() {
            Proposal::SelfRemove | Proposal::Update(_) => {}
            _ => return CommitOrderingPriority::Privileged,
        }
    }
    let _ = saw_any;
    CommitOrderingPriority::Ordinary
}

/// Deterministic 6-rule branch score matching MDK `cgka-engine/src/convergence.rs`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchScore {
    pub valid_commit_depth: u64,
    pub effective_commit_depth: u64,
    pub witness_quorum_met: bool,
    pub app_witness_score: usize,
    pub tip_priority: CommitOrderingPriority,
    pub tip_committer: [u8; 32],
    pub tip_digest: [u8; 32],
}

/// Compute a branch's deterministic 6-rule score from its fork epoch, tip epoch,
/// per-epoch distinct authenticated app senders (`epoch > fork_epoch`), and tip commit metadata.
pub fn compute_branch_score(
    fork_epoch: u64,
    tip_epoch: u64,
    app_witnesses: &BTreeMap<u64, BTreeSet<[u8; 32]>>,
    tip_priority: CommitOrderingPriority,
    tip_committer: [u8; 32],
    tip_digest: [u8; 32],
) -> BranchScore {
    let mut quorum_epochs = 0usize;
    let mut witness_score = 0usize;
    for (&epoch, senders) in app_witnesses {
        if epoch <= fork_epoch || epoch > tip_epoch {
            continue;
        }
        if senders.len() >= WITNESS_QUORUM_SENDERS_PER_EPOCH {
            quorum_epochs += 1;
        }
        witness_score = witness_score.saturating_add(
            senders.len().min(WITNESS_QUORUM_SENDERS_PER_EPOCH),
        );
    }
    let witness_quorum_met = quorum_epochs >= WITNESS_QUORUM_EPOCHS;
    let valid_commit_depth = tip_epoch.saturating_sub(fork_epoch);
    let boost = if witness_quorum_met {
        MAX_WITNESS_OVERRIDE_DEPTH
    } else {
        0
    };
    BranchScore {
        valid_commit_depth,
        effective_commit_depth: valid_commit_depth.saturating_add(boost),
        witness_quorum_met,
        app_witness_score: witness_score,
        tip_priority,
        tip_committer,
        tip_digest,
    }
}

/// Compare two branch scores under MDK's exact 6-rule protocol-evidence selector.
/// Returns `Ordering::Greater` when `a` beats `b`.
pub fn compare_branch_scores(a: &BranchScore, b: &BranchScore) -> Ordering {
    a.effective_commit_depth
        .cmp(&b.effective_commit_depth)
        .then_with(|| a.witness_quorum_met.cmp(&b.witness_quorum_met))
        .then_with(|| a.app_witness_score.cmp(&b.app_witness_score))
        .then_with(|| a.tip_priority.rank().cmp(&b.tip_priority.rank()))
        .then_with(|| b.tip_committer.cmp(&a.tip_committer))
        .then_with(|| b.tip_digest.cmp(&a.tip_digest))
}

/// Compute `SHA-256(peeled_mls_commit_bytes)`.
pub fn commit_wire_digest(peeled_mls_bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(peeled_mls_bytes).into()
}

fn key_belongs_to_group(key: &[u8], gid_json: &[u8]) -> bool {
    for label in GROUP_STORAGE_LABELS {
        if let Some(rest) = key.strip_prefix(*label) {
            if rest.starts_with(gid_json) {
                return true;
            }
            // `QueuedProposal` uses `serde_json::to_vec(&(group_id, proposal_ref))`
            // which begins with `[<gid_json>,...`.
            if *label == b"QueuedProposal"
                && let Some(after_bracket) = rest.strip_prefix(b"[")
                && after_bracket.starts_with(gid_json)
            {
                return true;
            }
        }
    }
    false
}

fn key_is_keypair(key: &[u8]) -> bool {
    KEYPAIR_STORAGE_LABELS
        .iter()
        .any(|label| key.starts_with(label))
}

/// Per-group OpenMLS storage snapshot at a single epoch (zeroized on Drop).
#[derive(Clone)]
pub(super) struct GroupStorageAnchor {
    pub epoch: u64,
    pub group_data: MarmotGroupData,
    pub group_entries: Vec<(Vec<u8>, Vec<u8>)>,
    pub keypair_entries: Vec<(Vec<u8>, Vec<u8>)>,
}

impl Drop for GroupStorageAnchor {
    fn drop(&mut self) {
        for (k, v) in &mut self.group_entries {
            k.zeroize();
            v.zeroize();
        }
        for (k, v) in &mut self.keypair_entries {
            k.zeroize();
            v.zeroize();
        }
    }
}

/// Capture all OpenMLS `MemoryStorage` rows belonging to `group_id_bytes` plus
/// encryption/signature keypairs needed to decrypt commits from `epoch`.
pub(super) fn capture_group_anchor(
    provider: &OpenMlsRustCrypto,
    group_id_bytes: &[u8],
    epoch: u64,
    group_data: MarmotGroupData,
) -> Result<GroupStorageAnchor, String> {
    let gid = GroupId::from_slice(group_id_bytes);
    let gid_json =
        serde_json::to_vec(&gid).map_err(|e| format!("serialize GroupId for anchor: {e}"))?;
    let values = provider
        .storage()
        .values
        .read()
        .map_err(|_| "MLS storage lock poisoned".to_string())?;
    let mut group_entries = Vec::new();
    let mut keypair_entries = Vec::new();
    for (k, v) in values.iter() {
        if key_belongs_to_group(k, &gid_json) {
            group_entries.push((k.clone(), v.clone()));
        } else if key_is_keypair(k) {
            keypair_entries.push((k.clone(), v.clone()));
        }
    }
    Ok(GroupStorageAnchor {
        epoch,
        group_data,
        group_entries,
        keypair_entries,
    })
}

/// Seed an isolated probe `OpenMlsRustCrypto` from a captured per-group anchor.
pub(super) fn seed_probe_provider(anchor: &GroupStorageAnchor) -> Result<OpenMlsRustCrypto, String> {
    let probe = OpenMlsRustCrypto::default();
    let mut values = probe
        .storage()
        .values
        .write()
        .map_err(|_| "probe MLS storage lock poisoned".to_string())?;
    for (k, v) in &anchor.keypair_entries {
        values.insert(k.clone(), v.clone());
    }
    for (k, v) in &anchor.group_entries {
        values.insert(k.clone(), v.clone());
    }
    drop(values);
    Ok(probe)
}

/// Atomically replace ONLY `group_id_bytes`'s storage entries in `live` with
/// those from `probe`, and merge any newly created keypairs additively without
/// disturbing other groups or KeyPackages.
pub(super) fn apply_probe_to_live(
    live: &OpenMlsRustCrypto,
    probe: &OpenMlsRustCrypto,
    group_id_bytes: &[u8],
) -> Result<(), String> {
    let gid = GroupId::from_slice(group_id_bytes);
    let gid_json =
        serde_json::to_vec(&gid).map_err(|e| format!("serialize GroupId for reorg: {e}"))?;
    let probe_values = probe
        .storage()
        .values
        .read()
        .map_err(|_| "probe MLS storage lock poisoned".to_string())?;
    let mut live_values = live
        .storage()
        .values
        .write()
        .map_err(|_| "live MLS storage lock poisoned".to_string())?;
    live_values.retain(|k, _| !key_belongs_to_group(k, &gid_json));
    for (k, v) in probe_values.iter() {
        if key_belongs_to_group(k, &gid_json) {
            live_values.insert(k.clone(), v.clone());
        } else if key_is_keypair(k) {
            live_values.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }
    Ok(())
}

/// Metadata for a single committed step along the active branch.
#[derive(Clone)]
pub(super) struct CommitStepRecord {
    pub parent_epoch: u64,
    pub tip_epoch: u64,
    pub priority: CommitOrderingPriority,
    pub committer_pubkey: [u8; 32],
    pub commit_digest: [u8; 32],
    pub is_own_commit: bool,
    /// Post-merge checkpoint retained for our own commits so reorgs back onto
    /// our own branch can restore without `OwnCommitMismatch`.
    pub own_commit_checkpoint: Option<GroupStorageAnchor>,
}

/// Materialized alternate competing branch tip retained within `MAX_REWIND_COMMITS`
/// so subsequent commits or witnesses on the alternate branch can extend and win.
#[derive(Clone)]
pub(super) struct CompetingBranchTip {
    pub fork_epoch: u64,
    pub tip_epoch: u64,
    pub priority: CommitOrderingPriority,
    pub committer_pubkey: [u8; 32],
    pub commit_digest: [u8; 32],
    pub is_own_commit: bool,
    pub group_event_key: zeroize::Zeroizing<[u8; 32]>,
    pub anchor: GroupStorageAnchor,
    pub app_witnesses: BTreeMap<u64, BTreeSet<[u8; 32]>>,
    /// Ordered commit steps along this competing branch after `fork_epoch`
    /// (so intermediate epochs are preserved if this branch later wins).
    pub steps: Vec<CommitStepRecord>,
}

/// Per-group live convergence state held inside `MarmotEngine`.
#[derive(Default)]
pub(super) struct GroupConvergenceState {
    /// Pre-commit anchors keyed/sorted by `epoch` (capped at `MAX_REWIND_COMMITS + 1`).
    pub anchors: Vec<GroupStorageAnchor>,
    /// Active-branch commit history within the rewind horizon.
    pub active_steps: Vec<CommitStepRecord>,
    /// Distinct authenticated application-message senders observed per epoch on the active branch.
    pub app_witnesses: BTreeMap<u64, BTreeSet<[u8; 32]>>,
    /// Competing branch tips that lost at initial arrival but remain within the rewind horizon.
    pub competing_branches: Vec<CompetingBranchTip>,
    /// Set whenever a reorg restores or supersedes an `OwnCommit` checkpoint:
    /// blocks outbound application sends until a fresh `SelfUpdate` rotates the sender ratchet.
    pub require_replay_rotation: bool,
}

impl GroupConvergenceState {
    pub fn record_anchor(&mut self, anchor: GroupStorageAnchor) {
        if let Some(slot) = self.anchors.iter_mut().find(|a| a.epoch == anchor.epoch) {
            *slot = anchor;
        } else {
            self.anchors.push(anchor);
            self.anchors.sort_by_key(|a| a.epoch);
        }
        let max_keep = (MAX_REWIND_COMMITS as usize) + 1;
        if self.anchors.len() > max_keep {
            let excess = self.anchors.len() - max_keep;
            self.anchors.drain(0..excess);
        }
    }

    pub fn record_active_step(&mut self, step: CommitStepRecord) {
        let tip = step.tip_epoch;
        self.active_steps.retain(|s| s.tip_epoch != tip);
        self.active_steps.push(step);
        self.active_steps.sort_by_key(|s| s.tip_epoch);
        self.prune_for_tip(tip);
    }

    pub fn record_app_witness(&mut self, epoch: u64, sender_pubkey: [u8; 32]) {
        self.app_witnesses
            .entry(epoch)
            .or_default()
            .insert(sender_pubkey);
    }

    pub fn record_competing_branch(&mut self, tip: CompetingBranchTip) {
        if self
            .competing_branches
            .iter()
            .any(|b| b.tip_epoch == tip.tip_epoch && b.commit_digest == tip.commit_digest)
        {
            return;
        }
        self.competing_branches.push(tip);
        if self.competing_branches.len() > MAX_COMPETING_BRANCHES {
            self.competing_branches.remove(0);
        }
    }

    pub fn prune_for_tip(&mut self, current_tip: u64) {
        let min_epoch = current_tip.saturating_sub(MAX_REWIND_COMMITS);
        self.anchors.retain(|a| a.epoch >= min_epoch);
        self.active_steps.retain(|s| s.parent_epoch >= min_epoch);
        self.app_witnesses.retain(|&ep, _| ep >= min_epoch);
        self.competing_branches
            .retain(|b| b.fork_epoch >= min_epoch);
    }

    pub fn anchor_for_epoch(&self, epoch: u64) -> Option<&GroupStorageAnchor> {
        self.anchors.iter().find(|a| a.epoch == epoch)
    }

    pub fn active_tip_step(&self, current_tip: u64) -> Option<&CommitStepRecord> {
        self.active_steps
            .iter()
            .rev()
            .find(|s| s.tip_epoch == current_tip)
    }

    /// True if any step along the active branch strictly after `fork_epoch` was an `OwnCommit`.
    pub fn has_own_commit_after(&self, fork_epoch: u64) -> bool {
        self.active_steps
            .iter()
            .any(|s| s.parent_epoch >= fork_epoch && s.is_own_commit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn six_rule_selector_matches_mdk_precedence() {
        let pk_small = [0x11u8; 32];
        let pk_large = [0x22u8; 32];
        let dig_small = [0x01u8; 32];
        let dig_large = [0x02u8; 32];
        let empty = BTreeMap::new();

        // Rule 1: higher effective_commit_depth wins
        let depth2 = compute_branch_score(0, 2, &empty, CommitOrderingPriority::Ordinary, pk_large, dig_large);
        let depth1 = compute_branch_score(0, 1, &empty, CommitOrderingPriority::Privileged, pk_small, dig_small);
        assert_eq!(compare_branch_scores(&depth2, &depth1), Ordering::Greater);

        // Rule 1+2: witness quorum boosts depth by 1 and breaks effective-depth ties
        let mut quorum_w = BTreeMap::new();
        quorum_w.insert(1, [pk_small, pk_large].into_iter().collect());
        let depth1_quorum = compute_branch_score(0, 1, &quorum_w, CommitOrderingPriority::Ordinary, pk_large, dig_large);
        assert_eq!(depth1_quorum.effective_commit_depth, 2);
        assert!(depth1_quorum.witness_quorum_met);
        assert_eq!(compare_branch_scores(&depth1_quorum, &depth2), Ordering::Greater);

        // Rule 3: higher app_witness_score breaks ties when quorum status is equal
        let mut one_sender = BTreeMap::new();
        one_sender.insert(1, [pk_small].into_iter().collect());
        let score1 = compute_branch_score(0, 1, &one_sender, CommitOrderingPriority::Ordinary, pk_large, dig_large);
        let score0 = compute_branch_score(0, 1, &empty, CommitOrderingPriority::Privileged, pk_small, dig_small);
        assert_eq!(compare_branch_scores(&score1, &score0), Ordering::Greater);

        // Rule 4: Privileged > Ordinary
        let priv_s = compute_branch_score(0, 1, &empty, CommitOrderingPriority::Privileged, pk_large, dig_large);
        let ord_s = compute_branch_score(0, 1, &empty, CommitOrderingPriority::Ordinary, pk_small, dig_small);
        assert_eq!(compare_branch_scores(&priv_s, &ord_s), Ordering::Greater);

        // Rule 5: smaller 32-byte authenticated committer pubkey wins
        let small_pk = compute_branch_score(0, 1, &empty, CommitOrderingPriority::Ordinary, pk_small, dig_large);
        let large_pk = compute_branch_score(0, 1, &empty, CommitOrderingPriority::Ordinary, pk_large, dig_small);
        assert_eq!(compare_branch_scores(&small_pk, &large_pk), Ordering::Greater);

        // Rule 6: smaller SHA-256(peeled MLS commit bytes) wins
        let small_dig = compute_branch_score(0, 1, &empty, CommitOrderingPriority::Ordinary, pk_small, dig_small);
        let large_dig = compute_branch_score(0, 1, &empty, CommitOrderingPriority::Ordinary, pk_small, dig_large);
        assert_eq!(compare_branch_scores(&small_dig, &large_dig), Ordering::Greater);
    }
}
