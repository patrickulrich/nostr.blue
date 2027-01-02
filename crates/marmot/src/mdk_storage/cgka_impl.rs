//! Implementations of all 20 required + 4 optional `cgka_traits::storage`
//! traits and `WelcomeWrapKeySource` for [`super::MarmotEngineStorage`].

use super::partitions::{
    ForgottenGroupRecord, INGRESS_DEDUP_MARKER_CAPACITY, StoredCapabilityRequirement,
    StoredCommittedRoster, StoredGroupCheckpoint, StoredGroupSnapshot, StoredHistoryKey,
    StoredInvitationAdmission, StoredPendingAppEvent, StoredRatchetTreeBlob, StoredRosterTagKey,
    StoredSiblingAdd, StoredTransportRoute, StoredWelcomeWrapKey,
};
use super::{InnerState, MarmotEngineStorage};
use cgka_traits::WallClock;
use cgka_traits::app_event::PendingAppMessageAuthority;
use cgka_traits::capabilities::{CapabilityRequirement, Feature};
use cgka_traits::convergence_pass::DurableConvergencePass;
use cgka_traits::engine::GroupEvent;
use cgka_traits::error::PeelerError;
use cgka_traits::group::{DisbandTombstone, Group, GroupReInitLineageEdge, InvitationAdmission};
use cgka_traits::maintenance::{
    DurableGroupEvolution, DurableTransportFanout, GroupMaintenanceState, KeyPackageLifecycleState,
    MaintenanceObligation, PeriodicMaintenancePolicy,
};
use cgka_traits::message::{MessageRecord, MessageState};
use cgka_traits::peeler::{LocalWelcomeWrapKey, WelcomeWrapKeySource};
use cgka_traits::ratchet_tree_reference::{
    OutboundRatchetTreeBlob, OutboundRatchetTreeBlobMetadata, OutboundRatchetTreeBlobState,
    RatchetTreeInviteCustodyRecord, RatchetTreeInviteCustodyState, RatchetTreeLocator,
};
use cgka_traits::storage::{
    AccountDeviceHistoryKey, AccountDeviceHistoryKeyStorage, AccountDeviceSignerBinding,
    AccountDeviceSignerStorage, CapabilityStorage, ChangeNotDelivered, CommittedMembers,
    CommittedRoster, CommittedRosterStorage, CommittedRosterWrite, ConvergencePassStorage,
    ConvergencePolicyStorage, DeferredPeelGeneration, DeferredPeelGenerationStorage,
    DeviceGroupWelcomeExpectation, DeviceGroupWelcomeStorage, DisbandCandidate,
    DisbandCandidateStorage, DisbandRequest, DisbandRequestStorage, DisbandTombstoneStorage,
    GroupStateCheckpointRef, GroupStorage, IssuedPrivateKeyPackage, KeyPackageBundleStorage,
    LeaveRequest, LeaveRequestStorage, MaintenanceStorage, MemberValidationCacheStorage,
    MessageStorage, OutboundFanoutStorage, OutboundIntentStorage, OwnCommitIntent,
    PrivateKeyPackageStorage, QueuedOutboundIntent, RatchetTreeCustodyStorage, RosterRevision,
    RosterTagKey, RosterTagKeyStorage, SIBLING_ADD_RETENTION_SECS, SiblingAdd, SiblingAddStorage,
    StorageError, StorageResult, StoredKeyPackageBundle, TransportGroupRoute, WelcomeStorage,
};
use cgka_traits::transport::Timestamp;
use cgka_traits::transport_adapter::OutboundFanout;
use cgka_traits::types::{EpochId, GroupId, MemberId, MessageId};
use cgka_traits::welcome::PendingWelcome;
use openmls_traits::storage::{CURRENT_VERSION, traits as openmls_storage_traits};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashSet};

fn merge_unique_locators(
    primary: &[RatchetTreeLocator],
    secondary: &[RatchetTreeLocator],
) -> Vec<RatchetTreeLocator> {
    let mut merged = Vec::with_capacity(primary.len() + secondary.len());
    for loc in primary.iter().chain(secondary.iter()) {
        if !merged.contains(loc) {
            merged.push(loc.clone());
        }
    }
    merged
}

fn snapshot_fingerprint(
    group: &Group,
    convergence_policy: &Option<Vec<u8>>,
    validated_tree_marker: &Option<Vec<u8>>,
    openmls_values: &BTreeMap<Vec<u8>, Vec<u8>>,
    messages: &Option<Vec<MessageRecord>>,
    message_insert_orders: &Option<Vec<(Vec<u8>, u64)>>,
    queued_outbound_intents: &Option<Vec<QueuedOutboundIntent>>,
) -> StorageResult<[u8; 32]> {
    let encoded = rmp_serde::to_vec_named(&(
        group,
        convergence_policy,
        validated_tree_marker,
        openmls_values,
        messages,
        message_insert_orders,
        queued_outbound_intents,
    ))
    .map_err(|e| StorageError::Serialization(format!("snapshot fingerprint encode failed: {e}")))?;
    let mut hasher = Sha256::new();
    hasher.update(b"nostrblue-mdk-snapshot-fp-v3");
    hasher.update((encoded.len() as u64).to_be_bytes());
    hasher.update(&encoded);
    Ok(hasher.finalize().into())
}

fn write_committed_roster_inner(
    state: &mut InnerState,
    group_id: &GroupId,
    members: &CommittedMembers,
) -> StorageResult<CommittedRosterWrite> {
    let gid = group_id.as_slice();
    let Some(partition) = state.groups.get(gid) else {
        return Err(StorageError::NotFound);
    };
    if partition.group.is_none() {
        return Err(StorageError::NotFound);
    }
    let wanted: Vec<MemberId> = members.ids().to_vec();
    if let Some(existing) = partition.committed_roster.as_ref()
        && existing.members == wanted
    {
        return Ok(CommittedRosterWrite::Unchanged(RosterRevision(
            existing.revision,
        )));
    }
    let had_previous = partition.committed_roster.is_some();
    state.save_account_for_tx();
    state.save_group_for_tx(gid);
    state.account.committed_roster_revision_counter = state
        .account
        .committed_roster_revision_counter
        .checked_add(1)
        .ok_or_else(|| StorageError::Backend("committed roster revision overflow".into()))?;
    let rev = state.account.committed_roster_revision_counter;
    let partition = state
        .groups
        .get_mut(gid)
        .ok_or(StorageError::NotFound)?;
    partition.committed_roster = Some(StoredCommittedRoster {
        revision: rev,
        members: wanted,
    });
    state.mark_account_dirty();
    state.mark_group_dirty(gid);
    state.bump_group_write(gid, true);
    Ok(if had_previous {
        CommittedRosterWrite::Replaced(RosterRevision(rev))
    } else {
        CommittedRosterWrite::Recorded(RosterRevision(rev))
    })
}

fn condemn_group_blobs_inner(state: &mut InnerState, group_id: &GroupId, reason: &str, now: u64) {
    let mut changed = false;
    for blob in state.account.outbound_ratchet_tree_blobs.values_mut() {
        if &blob.group_id == group_id
            && matches!(
                blob.state,
                OutboundRatchetTreeBlobState::PendingUpload
                    | OutboundRatchetTreeBlobState::Uploaded
            )
        {
            let merged = merge_unique_locators(&blob.locators, &blob.attempted_locators);
            blob.state = OutboundRatchetTreeBlobState::Condemned;
            blob.ciphertext.clear();
            blob.locators = merged;
            blob.attempted_locators.clear();
            if blob.condemn_reason.is_none() {
                blob.condemn_reason = Some(reason.to_string());
            }
            blob.next_retry_at = Some(now);
            changed = true;
        }
    }
    let before = state.account.ratchet_tree_invite_custody.len();
    state
        .account
        .ratchet_tree_invite_custody
        .retain(|_, rec| &rec.group_id != group_id);
    if state.account.ratchet_tree_invite_custody.len() != before || changed {
        state.mark_account_dirty();
    }
}

fn delete_group_inner(state: &mut InnerState, id: &GroupId) -> StorageResult<bool> {
    let gid = id.as_slice();
    state.save_account_for_tx();
    state.save_group_for_tx(gid);
    state.save_group_anchors_for_tx(gid);

    let now_secs = cgka_engine::engine::SystemWallClock.now().0;
    condemn_group_blobs_inner(state, id, "group_wiped", now_secs);

    let mut account_dirty = false;

    let before_routes = state.account.transport_routes.len();
    state
        .account
        .transport_routes
        .retain(|_, route| &route.group_id != id);
    account_dirty |= state.account.transport_routes.len() != before_routes;

    // Mirror SQLite `ON DELETE CASCADE` for every group-scoped table stored in
    // `AccountPartition`.
    let before_outbound_fanouts = state.account.outbound_fanouts.len();
    state
        .account
        .outbound_fanouts
        .retain(|f| f.group_id() != Some(id));
    account_dirty |= state.account.outbound_fanouts.len() != before_outbound_fanouts;

    let before_maintenance_obligations = state.account.maintenance_obligations.len();
    state
        .account
        .maintenance_obligations
        .retain(|r| &r.group_id != id);
    account_dirty |= state.account.maintenance_obligations.len() != before_maintenance_obligations;

    let before_group_evolutions = state.account.group_evolutions.len();
    state
        .account
        .group_evolutions
        .retain(|r| &r.group_id != id);
    account_dirty |= state.account.group_evolutions.len() != before_group_evolutions;

    let before_transport_fanouts = state.account.transport_fanouts.len();
    state
        .account
        .transport_fanouts
        .retain(|r| r.group_id.as_ref() != Some(id));
    account_dirty |= state.account.transport_fanouts.len() != before_transport_fanouts;

    let before_sibling_adds = state.account.sibling_adds.len();
    state.account.sibling_adds.retain(|s| &s.group_id != id);
    account_dirty |= state.account.sibling_adds.len() != before_sibling_adds;

    if account_dirty {
        state.mark_account_dirty();
    }

    let existed = state
        .groups
        .remove(gid)
        .is_some_and(|partition| partition.group.is_some());
    state.group_anchors.remove(gid);
    state.mark_group_deleted(gid);
    state.mark_group_anchors_deleted(gid);
    state.bump_mls_group_write(gid, true);
    Ok(existed)
}

fn is_pending_authority_upgrade(existing: &GroupEvent, incoming: &GroupEvent) -> bool {
    match (existing, incoming) {
        (
            GroupEvent::MessageReceived {
                group_id: g1,
                message_id: m1,
                sender: s1,
                epoch: e1,
                payload: p1,
                authority: None,
                ..
            },
            GroupEvent::MessageReceived {
                group_id: g2,
                message_id: m2,
                sender: s2,
                epoch: e2,
                payload: p2,
                authority: Some(_),
                ..
            },
        ) => g1 == g2 && m1 == m2 && s1 == s2 && e1 == e2 && p1 == p2,
        _ => false,
    }
}

// ── 1. GroupStorage ─────────────────────────────────────────────────────────

impl GroupStorage for MarmotEngineStorage {
    fn invitation_admission(&self, id: &GroupId) -> StorageResult<Option<InvitationAdmission>> {
        let state = self.lock()?;
        Ok(state
            .groups
            .get(id.as_slice())
            .and_then(|p| p.invitation_admission.clone())
            .map(Into::into))
    }

    fn put_invitation_admission(
        &self,
        id: &GroupId,
        admission: Option<&InvitationAdmission>,
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid = id.as_slice();
        state.save_group_for_tx(gid);
        let partition = state.groups.entry(gid.to_vec()).or_default();
        partition.invitation_admission = admission.map(StoredInvitationAdmission::from);
        state.mark_group_dirty(gid);
        Ok(())
    }

    fn put_group_with_roster(
        &self,
        group: &Group,
        committed: &CommittedMembers,
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid = group.id.as_slice();
        state.save_group_for_tx(gid);
        let partition = state.groups.entry(gid.to_vec()).or_default();
        partition.group = Some(group.clone());
        state.mark_group_dirty(gid);
        state.bump_group_write(gid, true);
        write_committed_roster_inner(&mut state, &group.id, committed)?;
        Ok(())
    }

    fn put_group_keeping_roster(&self, group: &Group) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid = group.id.as_slice();
        state.save_group_for_tx(gid);
        let partition = state.groups.entry(gid.to_vec()).or_default();
        partition.group = Some(group.clone());
        state.mark_group_dirty(gid);
        state.bump_group_write(gid, true);
        Ok(())
    }

    fn get_group(&self, id: &GroupId) -> StorageResult<Group> {
        let state = self.lock()?;
        state
            .groups
            .get(id.as_slice())
            .and_then(|p| p.group.clone())
            .ok_or(StorageError::NotFound)
    }

    fn delete_group(&self, id: &GroupId) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        if !delete_group_inner(&mut state, id)? {
            return Err(StorageError::NotFound);
        }
        Ok(())
    }

    fn forget_group_local(&self, id: &GroupId, at: Timestamp) -> StorageResult<bool> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid = id.as_slice();
        let existed = delete_group_inner(&mut state, id)?;
        state.save_account_for_tx();
        let entry = state
            .account
            .forgotten_groups
            .entry(gid.to_vec())
            .or_insert(ForgottenGroupRecord {
                forgotten_at: at.0,
                awaiting_welcome: true,
            });
        if !entry.awaiting_welcome {
            entry.forgotten_at = entry.forgotten_at.max(at.0);
            entry.awaiting_welcome = true;
        }
        state.mark_account_dirty();
        Ok(existed)
    }

    fn is_group_forgotten(&self, id: &GroupId) -> StorageResult<bool> {
        let state = self.lock()?;
        Ok(state
            .account
            .forgotten_groups
            .get(id.as_slice())
            .is_some_and(|r| r.awaiting_welcome))
    }

    fn group_local_reset_cutoff(&self, id: &GroupId) -> StorageResult<Option<Timestamp>> {
        let state = self.lock()?;
        Ok(state
            .account
            .forgotten_groups
            .get(id.as_slice())
            .map(|r| Timestamp(r.forgotten_at)))
    }

    fn max_group_local_reset_cutoff(&self) -> StorageResult<Option<Timestamp>> {
        let state = self.lock()?;
        Ok(state
            .account
            .forgotten_groups
            .values()
            .map(|r| r.forgotten_at)
            .max()
            .map(Timestamp))
    }

    fn complete_group_local_reset(&self, id: &GroupId) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        if let Some(rec) = state.account.forgotten_groups.get(id.as_slice())
            && rec.awaiting_welcome
        {
            state.save_account_for_tx();
            if let Some(rec) = state.account.forgotten_groups.get_mut(id.as_slice()) {
                rec.awaiting_welcome = false;
                state.mark_account_dirty();
            }
        }
        Ok(())
    }

    fn list_groups(&self) -> StorageResult<Vec<GroupId>> {
        let state = self.lock()?;
        Ok(state
            .groups
            .iter()
            .filter_map(|(gid, p)| p.group.as_ref().map(|_| GroupId::new(gid.clone())))
            .collect())
    }

    fn list_group_records(&self) -> StorageResult<Vec<Group>> {
        let state = self.lock()?;
        Ok(state
            .groups
            .values()
            .filter_map(|p| p.group.clone())
            .collect())
    }

    fn put_transport_group_route(
        &self,
        transport_group_id: &[u8],
        group_id: &GroupId,
        source_epoch: EpochId,
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        state.save_account_for_tx();
        state.account.transport_routes.insert(
            transport_group_id.to_vec(),
            StoredTransportRoute {
                group_id: group_id.clone(),
                source_epoch,
            },
        );
        state.mark_account_dirty();
        Ok(())
    }

    fn list_transport_group_routes(&self) -> StorageResult<Vec<TransportGroupRoute>> {
        let state = self.lock()?;
        Ok(state
            .account
            .transport_routes
            .iter()
            .map(|(k, v)| v.to_route(k.clone()))
            .collect())
    }

    fn delete_transport_group_route(&self, transport_group_id: &[u8]) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        if state
            .account
            .transport_routes
            .contains_key(transport_group_id)
        {
            state.save_account_for_tx();
            state.account.transport_routes.remove(transport_group_id);
            state.mark_account_dirty();
        }
        Ok(())
    }

    fn delete_transport_group_routes_below_epoch(
        &self,
        group_id: &GroupId,
        cutoff: EpochId,
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let any = state
            .account
            .transport_routes
            .values()
            .any(|r| &r.group_id == group_id && r.source_epoch < cutoff);
        if any {
            state.save_account_for_tx();
            state
                .account
                .transport_routes
                .retain(|_, r| !(&r.group_id == group_id && r.source_epoch < cutoff));
            state.mark_account_dirty();
        }
        Ok(())
    }

    fn delete_transport_group_routes_for_group(&self, group_id: &GroupId) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let any = state
            .account
            .transport_routes
            .values()
            .any(|r| &r.group_id == group_id);
        if any {
            state.save_account_for_tx();
            state
                .account
                .transport_routes
                .retain(|_, r| &r.group_id != group_id);
            state.mark_account_dirty();
        }
        Ok(())
    }

    fn record_group_reinit_lineage(&self, edge: &GroupReInitLineageEdge) -> StorageResult<()> {
        if edge.predecessor_group_id.as_slice().is_empty()
            || edge.successor_group_id.as_slice().is_empty()
        {
            return Err(StorageError::Backend(
                "reinit lineage group ids must be non-empty".into(),
            ));
        }
        if edge.predecessor_group_id == edge.successor_group_id {
            return Err(StorageError::Backend(
                "reinit lineage self-edge rejected".into(),
            ));
        }
        let mut state = self.lock()?;
        state.ensure_writable()?;
        if let Some(existing) = state
            .account
            .reinit_lineage
            .iter()
            .find(|e| e.predecessor_group_id == edge.predecessor_group_id)
        {
            if existing.successor_group_id == edge.successor_group_id
                && existing.old_group_epoch == edge.old_group_epoch
                && existing.new_ciphersuite == edge.new_ciphersuite
            {
                return Ok(());
            }
            return Err(StorageError::AlreadyExists);
        }
        if state
            .account
            .reinit_lineage
            .iter()
            .any(|e| e.successor_group_id == edge.successor_group_id)
        {
            return Err(StorageError::AlreadyExists);
        }
        let mut visited = HashSet::new();
        let mut cursor = edge.successor_group_id.clone();
        visited.insert(cursor.clone());
        while let Some(next_edge) = state
            .account
            .reinit_lineage
            .iter()
            .find(|e| e.predecessor_group_id == cursor)
        {
            if next_edge.successor_group_id == edge.predecessor_group_id {
                return Err(StorageError::Backend(
                    "reinit lineage cycle rejected".into(),
                ));
            }
            if !visited.insert(next_edge.successor_group_id.clone()) {
                return Err(StorageError::Corruption(
                    "existing cycle detected in reinit lineage".into(),
                ));
            }
            cursor = next_edge.successor_group_id.clone();
        }
        state.save_account_for_tx();
        state.account.reinit_lineage.push(edge.clone());
        state.account.reinit_lineage.sort_by(|a, b| {
            a.authenticated_at
                .0
                .cmp(&b.authenticated_at.0)
                .then_with(|| {
                    a.predecessor_group_id
                        .as_slice()
                        .cmp(b.predecessor_group_id.as_slice())
                })
        });
        state.mark_account_dirty();
        Ok(())
    }

    fn reinit_successor(
        &self,
        group_id: &GroupId,
    ) -> StorageResult<Option<GroupReInitLineageEdge>> {
        let state = self.lock()?;
        Ok(state
            .account
            .reinit_lineage
            .iter()
            .find(|e| &e.predecessor_group_id == group_id)
            .cloned())
    }

    fn list_group_reinit_lineage(&self) -> StorageResult<Vec<GroupReInitLineageEdge>> {
        let state = self.lock()?;
        Ok(state.account.reinit_lineage.clone())
    }
}

// ── 2. CommittedRosterStorage ───────────────────────────────────────────────

impl CommittedRosterStorage for MarmotEngineStorage {
    fn committed_roster(&self, group_id: &GroupId) -> StorageResult<Option<CommittedRoster>> {
        let state = self.lock()?;
        Ok(state
            .groups
            .get(group_id.as_slice())
            .and_then(|p| p.committed_roster.as_ref())
            .map(StoredCommittedRoster::to_committed_roster))
    }

    fn committed_roster_revision(
        &self,
        group_id: &GroupId,
    ) -> StorageResult<Option<RosterRevision>> {
        let state = self.lock()?;
        Ok(state
            .groups
            .get(group_id.as_slice())
            .and_then(|p| p.committed_roster.as_ref())
            .map(|r| RosterRevision(r.revision)))
    }

    fn put_committed_roster(
        &self,
        group_id: &GroupId,
        members: &CommittedMembers,
    ) -> StorageResult<CommittedRosterWrite> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        write_committed_roster_inner(&mut state, group_id, members)
    }
}

// ── 3. MessageStorage ───────────────────────────────────────────────────────

impl MessageStorage for MarmotEngineStorage {
    fn put_message(&self, record: &MessageRecord) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid = record.group_id.as_slice();
        state.save_group_for_tx(gid);
        let is_new = !state
            .groups
            .get(gid)
            .is_some_and(|p| p.messages.iter().any(|m| m.id == record.id));
        let allocated_order = if is_new {
            state.save_account_for_tx();
            let order = state.account.next_message_insert_order.max(1);
            state.account.next_message_insert_order = order.saturating_add(1);
            state.mark_account_dirty();
            Some(order)
        } else {
            None
        };
        let partition = state.groups.entry(gid.to_vec()).or_default();
        if let Some(existing) = partition.messages.iter_mut().find(|m| m.id == record.id) {
            *existing = record.clone();
        } else {
            let order = allocated_order.unwrap_or_else(|| partition.next_message_insert_order.max(1));
            partition.next_message_insert_order =
                partition.next_message_insert_order.max(order.saturating_add(1));
            partition
                .message_insert_orders
                .insert(record.id.as_slice().to_vec(), order);
            partition.messages.push(record.clone());
        }
        state.mark_group_dirty(gid);
        state.bump_group_write(gid, false);
        Ok(())
    }

    fn get_message(&self, id: &MessageId) -> StorageResult<MessageRecord> {
        let state = self.lock()?;
        for partition in state.groups.values() {
            if let Some(msg) = partition.messages.iter().find(|m| &m.id == id) {
                return Ok(msg.clone());
            }
        }
        Err(StorageError::NotFound)
    }

    fn delete_message(&self, id: &MessageId) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let target_gid = state.groups.iter().find_map(|(gid, p)| {
            p.messages
                .iter()
                .any(|m| &m.id == id)
                .then(|| gid.clone())
        });
        let Some(gid) = target_gid else {
            return Ok(());
        };
        state.save_group_for_tx(&gid);
        if let Some(partition) = state.groups.get_mut(&gid) {
            partition.messages.retain(|m| &m.id != id);
            partition.message_insert_orders.remove(id.as_slice());
            partition
                .pending_application_events
                .retain(|e| &e.message_id != id);
            partition.pending_application_authority.remove(id.as_slice());
        }
        state.mark_group_dirty(&gid);
        state.bump_group_write(&gid, false);
        Ok(())
    }

    fn update_message_state(&self, id: &MessageId, new_state: MessageState) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let target_gid = state.groups.iter().find_map(|(gid, p)| {
            p.messages
                .iter()
                .any(|m| &m.id == id)
                .then(|| gid.clone())
        });
        let Some(gid) = target_gid else {
            return Err(StorageError::NotFound);
        };
        state.save_group_for_tx(&gid);
        if let Some(partition) = state.groups.get_mut(&gid)
            && let Some(msg) = partition.messages.iter_mut().find(|m| &m.id == id)
        {
            msg.state = new_state;
        }
        state.mark_group_dirty(&gid);
        state.bump_group_write(&gid, false);
        Ok(())
    }

    fn list_messages(
        &self,
        group_id: &GroupId,
        at_or_after_epoch: EpochId,
    ) -> StorageResult<Vec<MessageRecord>> {
        let state = self.lock()?;
        let Some(partition) = state.groups.get(group_id.as_slice()) else {
            return Ok(Vec::new());
        };
        Ok(partition
            .messages
            .iter()
            .filter(|m| m.epoch >= at_or_after_epoch)
            .cloned()
            .collect())
    }

    fn put_pending_application_event(&self, event: &GroupEvent) -> StorageResult<()> {
        let (group_id, message_id) = match event {
            GroupEvent::MessageReceived {
                group_id,
                message_id,
                ..
            } => (group_id, message_id),
            GroupEvent::GroupJoined {
                group_id,
                via_welcome,
                ..
            } => (group_id, via_welcome),
            _ => {
                return Err(StorageError::Backend(
                    "pending application outbox accepts only MessageReceived and GroupJoined"
                        .to_owned(),
                ));
            }
        };
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid = group_id.as_slice();
        let Some(partition) = state.groups.get(gid) else {
            return Err(StorageError::NotFound);
        };
        let insert_order = partition
            .message_insert_orders
            .get(message_id.as_slice())
            .copied()
            .or_else(|| {
                partition
                    .messages
                    .iter()
                    .position(|m| &m.id == message_id)
                    .map(|idx| idx as u64 + 1)
            });

        state.save_group_for_tx(gid);
        let partition = state.groups.get_mut(gid).ok_or(StorageError::NotFound)?;

        if let GroupEvent::MessageReceived {
            group_id,
            message_id,
            epoch,
            sender,
            payload,
            authority,
            retention,
            ..
        } = event
        {
            if authority.is_none()
                && cgka_traits::MarmotAppEvent::decode(payload).is_ok_and(|app| {
                    cgka_traits::reporting::requires_source_authority(app.kind)
                })
            {
                partition
                    .pending_application_authority
                    .entry(message_id.as_slice().to_vec())
                    .or_insert_with(|| PendingAppMessageAuthority {
                        group_id: group_id.clone(),
                        message_id: message_id.clone(),
                        epoch: *epoch,
                        sender: sender.clone(),
                        payload_digest: Sha256::digest(payload).into(),
                        retention: *retention,
                    });
            } else {
                partition
                    .pending_application_authority
                    .remove(message_id.as_slice());
            }
        }

        if let Some(existing) = partition
            .pending_application_events
            .iter_mut()
            .find(|e| &e.message_id == message_id)
        {
            if &existing.event == event {
                state.mark_group_dirty(gid);
                return Ok(());
            }
            if is_pending_authority_upgrade(&existing.event, event) {
                existing.event = event.clone();
                state.mark_group_dirty(gid);
                return Ok(());
            }
            return Err(StorageError::Backend(
                "pending application event id reused with different content".into(),
            ));
        }

        let Some(message_insert_order) = insert_order else {
            return Err(StorageError::NotFound);
        };
        partition
            .pending_application_events
            .push(StoredPendingAppEvent {
                message_id: message_id.clone(),
                message_insert_order,
                event: event.clone(),
            });
        state.mark_group_dirty(gid);
        Ok(())
    }

    fn list_pending_application_events(&self) -> StorageResult<Vec<GroupEvent>> {
        let state = self.lock()?;
        let mut all: Vec<&StoredPendingAppEvent> = state
            .groups
            .values()
            .flat_map(|p| p.pending_application_events.iter())
            .collect();
        all.sort_by(|a, b| {
            a.message_insert_order
                .cmp(&b.message_insert_order)
                .then_with(|| a.message_id.as_slice().cmp(b.message_id.as_slice()))
        });
        Ok(all.into_iter().map(|e| e.event.clone()).collect())
    }

    fn pending_application_authority_batch(
        &self,
        after: Option<&MessageId>,
        limit: usize,
    ) -> StorageResult<Vec<PendingAppMessageAuthority>> {
        let state = self.lock()?;
        let limit = limit.min(100);
        let mut all: Vec<(&[u8], &PendingAppMessageAuthority)> = state
            .groups
            .values()
            .flat_map(|p| {
                p.pending_application_authority
                    .iter()
                    .map(|(k, v)| (k.as_slice(), v))
            })
            .filter(|(k, _)| after.is_none_or(|cursor| *k > cursor.as_slice()))
            .collect();
        all.sort_by_key(|(a, _)| *a);
        Ok(all
            .into_iter()
            .take(limit)
            .map(|(_, v)| v.clone())
            .collect())
    }

    fn delete_pending_application_events(&self, ids: &[MessageId]) -> StorageResult<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let id_set: HashSet<&[u8]> = ids.iter().map(MessageId::as_slice).collect();
        let affected_gids: Vec<Vec<u8>> = state
            .groups
            .iter()
            .filter(|(_, p)| {
                p.pending_application_events
                    .iter()
                    .any(|e| id_set.contains(e.message_id.as_slice()))
            })
            .map(|(gid, _)| gid.clone())
            .collect();
        for gid in affected_gids {
            state.save_group_for_tx(&gid);
            if let Some(partition) = state.groups.get_mut(&gid) {
                partition
                    .pending_application_events
                    .retain(|e| !id_set.contains(e.message_id.as_slice()));
            }
            state.mark_group_dirty(&gid);
        }
        Ok(())
    }

    fn put_ingress_dedup_marker(&self, id: &MessageId) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let raw = id.as_slice().to_vec();
        if state.account.ingress_dedup_markers.contains(&raw) {
            return Ok(());
        }
        state.save_account_for_tx();
        while state.account.ingress_dedup_markers.len() >= INGRESS_DEDUP_MARKER_CAPACITY {
            state.account.ingress_dedup_markers.pop_front();
        }
        state.account.ingress_dedup_markers.push_back(raw);
        state.mark_account_dirty();
        Ok(())
    }

    fn has_ingress_dedup_marker(&self, id: &MessageId) -> StorageResult<bool> {
        let state = self.lock()?;
        let raw = id.as_slice();
        Ok(state
            .account
            .ingress_dedup_markers
            .iter()
            .any(|m| m.as_slice() == raw))
    }

    fn put_processed_transport_id(
        &self,
        group_id: &GroupId,
        transport_id: &MessageId,
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid = group_id.as_slice();
        if state
            .groups
            .get(gid)
            .is_some_and(|p| p.processed_transport_ids.contains(transport_id.as_slice()))
        {
            return Ok(());
        }
        state.save_group_for_tx(gid);
        let partition = state.groups.entry(gid.to_vec()).or_default();
        partition
            .processed_transport_ids
            .insert(transport_id.as_slice().to_vec());
        state.mark_group_dirty(gid);
        Ok(())
    }

    fn has_processed_transport_id(&self, transport_id: &MessageId) -> StorageResult<bool> {
        let state = self.lock()?;
        let raw = transport_id.as_slice();
        Ok(state
            .groups
            .values()
            .any(|p| p.processed_transport_ids.contains(raw)))
    }

    fn create_group_snapshot(&self, group_id: &GroupId, name: &str) -> StorageResult<()> {
        self.capture_group_snapshot_inner(group_id, name, true)
    }

    fn create_group_state_snapshot(&self, group_id: &GroupId, name: &str) -> StorageResult<()> {
        self.capture_group_snapshot_inner(group_id, name, false)
    }

    fn list_group_snapshots(&self, group_id: &GroupId) -> StorageResult<Vec<String>> {
        let state = self.lock()?;
        Ok(state
            .group_anchors
            .get(group_id.as_slice())
            .map(|a| a.snapshots.keys().cloned().collect())
            .unwrap_or_default())
    }

    fn group_snapshot_fingerprint(
        &self,
        group_id: &GroupId,
        name: &str,
    ) -> StorageResult<Option<[u8; 32]>> {
        let state = self.lock()?;
        Ok(state
            .group_anchors
            .get(group_id.as_slice())
            .and_then(|a| a.snapshots.get(name))
            .map(|snap| snap.fingerprint))
    }

    fn rollback_group_to_snapshot(&self, group_id: &GroupId, name: &str) -> StorageResult<()> {
        self.restore_group_snapshot_inner(group_id, name, true)
    }

    fn rollback_group_state_to_snapshot(
        &self,
        group_id: &GroupId,
        name: &str,
    ) -> StorageResult<()> {
        self.restore_group_snapshot_inner(group_id, name, false)
    }

    fn release_group_snapshot(&self, group_id: &GroupId, name: &str) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid = group_id.as_slice();
        if !state
            .group_anchors
            .get(gid)
            .is_some_and(|a| a.snapshots.contains_key(name))
        {
            return Err(StorageError::SnapshotMissing(name.to_owned()));
        }
        state.save_group_anchors_for_tx(gid);
        if let Some(anchors) = state.group_anchors.get_mut(gid) {
            anchors.snapshots.remove(name);
        }
        state.mark_group_anchors_dirty(gid);
        state.bump_past_peel_gen();
        Ok(())
    }

    fn create_group_state_checkpoint(
        &self,
        group_id: &GroupId,
        checkpoint: &GroupStateCheckpointRef,
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid = group_id.as_slice();
        let Some(partition) = state.groups.get(gid) else {
            return Err(StorageError::NotFound);
        };
        let Some(group) = partition.group.clone() else {
            return Err(StorageError::NotFound);
        };
        let candidate = StoredGroupCheckpoint {
            meta: checkpoint.clone(),
            group,
            validated_tree_marker: partition.validated_tree_marker.clone(),
            openmls_group_values: partition.openmls_group_values.clone(),
        };
        if let Some(existing) = state
            .group_anchors
            .get(gid)
            .and_then(|a| a.checkpoints.get(&checkpoint.id))
        {
            if existing == &candidate {
                return Ok(());
            }
            return Err(StorageError::AlreadyExists);
        }
        state.save_group_anchors_for_tx(gid);
        state
            .group_anchors
            .entry(gid.to_vec())
            .or_default()
            .checkpoints
            .insert(checkpoint.id.clone(), candidate);
        state.mark_group_anchors_dirty(gid);
        state.bump_past_peel_gen();
        Ok(())
    }

    fn restore_group_state_checkpoint(
        &self,
        group_id: &GroupId,
        checkpoint_id: &str,
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid = group_id.as_slice();
        let checkpoint = state
            .group_anchors
            .get(gid)
            .and_then(|a| a.checkpoints.get(checkpoint_id))
            .cloned()
            .ok_or_else(|| StorageError::SnapshotMissing(checkpoint_id.to_owned()))?;
        state.save_group_for_tx(gid);
        let partition = state.groups.get_mut(gid).ok_or(StorageError::NotFound)?;
        partition.group = Some(checkpoint.group);
        partition.validated_tree_marker = checkpoint.validated_tree_marker;
        partition.openmls_group_values = checkpoint.openmls_group_values;
        state.mark_group_dirty(gid);
        state.bump_mls_group_write(gid, true);
        Ok(())
    }

    fn list_group_state_checkpoints(
        &self,
        group_id: &GroupId,
    ) -> StorageResult<Vec<GroupStateCheckpointRef>> {
        let state = self.lock()?;
        let mut list: Vec<GroupStateCheckpointRef> = state
            .group_anchors
            .get(group_id.as_slice())
            .map(|a| a.checkpoints.values().map(|c| c.meta.clone()).collect())
            .unwrap_or_default();
        list.sort_by(|a, b| {
            a.resulting_epoch
                .cmp(&b.resulting_epoch)
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(list)
    }

    fn release_group_state_checkpoint(
        &self,
        group_id: &GroupId,
        checkpoint_id: &str,
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid = group_id.as_slice();
        if !state
            .group_anchors
            .get(gid)
            .is_some_and(|a| a.checkpoints.contains_key(checkpoint_id))
        {
            return Err(StorageError::SnapshotMissing(checkpoint_id.to_owned()));
        }
        state.save_group_anchors_for_tx(gid);
        if let Some(anchors) = state.group_anchors.get_mut(gid) {
            anchors.checkpoints.remove(checkpoint_id);
        }
        state.mark_group_anchors_dirty(gid);
        state.bump_past_peel_gen();
        Ok(())
    }
}

impl MarmotEngineStorage {
    fn capture_group_snapshot_inner(
        &self,
        group_id: &GroupId,
        name: &str,
        full: bool,
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid = group_id.as_slice();
        let Some(partition) = state.groups.get(gid) else {
            return Err(StorageError::NotFound);
        };
        let Some(group) = partition.group.clone() else {
            return Err(StorageError::NotFound);
        };
        let messages = full.then(|| partition.messages.clone());
        let message_insert_orders = full.then(|| {
            partition
                .messages
                .iter()
                .enumerate()
                .map(|(idx, msg)| {
                    let order = partition
                        .message_insert_orders
                        .get(msg.id.as_slice())
                        .copied()
                        .unwrap_or(idx as u64 + 1);
                    (msg.id.as_slice().to_vec(), order)
                })
                .collect::<Vec<_>>()
        });
        let queued_outbound_intents = full.then(|| partition.queued_outbound_intents.clone());
        let fp = snapshot_fingerprint(
            &group,
            &partition.convergence_policy,
            &partition.validated_tree_marker,
            &partition.openmls_group_values,
            &messages,
            &message_insert_orders,
            &queued_outbound_intents,
        )?;
        // Match `storage-sqlite`: skip rewrite & dirtying when identical bytes
        // are already stored under `name`.
        if state
            .group_anchors
            .get(gid)
            .and_then(|a| a.snapshots.get(name))
            .is_some_and(|existing| existing.fingerprint == fp)
        {
            return Ok(());
        }
        let snap = StoredGroupSnapshot {
            group,
            convergence_policy: partition.convergence_policy.clone(),
            validated_tree_marker: partition.validated_tree_marker.clone(),
            openmls_group_values: partition.openmls_group_values.clone(),
            messages,
            message_insert_orders,
            queued_outbound_intents,
            pending_application_events: None,
            fingerprint: fp,
        };
        state.save_group_anchors_for_tx(gid);
        state
            .group_anchors
            .entry(gid.to_vec())
            .or_default()
            .snapshots
            .insert(name.to_owned(), snap);
        state.mark_group_anchors_dirty(gid);
        state.bump_past_peel_gen();
        Ok(())
    }

    fn restore_group_snapshot_inner(
        &self,
        group_id: &GroupId,
        name: &str,
        include_work_rows: bool,
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid = group_id.as_slice();
        let snap = state
            .group_anchors
            .get(gid)
            .and_then(|a| a.snapshots.get(name))
            .cloned()
            .ok_or_else(|| StorageError::SnapshotMissing(name.to_owned()))?;
        state.save_group_for_tx(gid);
        let mut max_restored_order = 0u64;
        let mut allocated_legacy_orders: Vec<(Vec<u8>, u64)> = Vec::new();
        if include_work_rows
            && let Some(ref messages) = snap.messages
            && snap.message_insert_orders.is_none()
            && !messages.is_empty()
        {
            state.save_account_for_tx();
            for msg in messages {
                let order = state.account.next_message_insert_order.max(1);
                state.account.next_message_insert_order = order.saturating_add(1);
                allocated_legacy_orders.push((msg.id.as_slice().to_vec(), order));
            }
            state.mark_account_dirty();
        }
        let partition = state.groups.get_mut(gid).ok_or(StorageError::NotFound)?;
        partition.group = Some(snap.group);
        partition.convergence_policy = snap.convergence_policy;
        partition.validated_tree_marker = snap.validated_tree_marker;
        partition.openmls_group_values = snap.openmls_group_values;
        if include_work_rows {
            if let Some(messages) = snap.messages {
                partition.message_insert_orders.clear();
                if let Some(saved_orders) = snap.message_insert_orders {
                    for (id_bytes, order) in saved_orders {
                        max_restored_order = max_restored_order.max(order);
                        partition.message_insert_orders.insert(id_bytes, order);
                    }
                } else {
                    for (id_bytes, order) in allocated_legacy_orders {
                        max_restored_order = max_restored_order.max(order);
                        partition.message_insert_orders.insert(id_bytes, order);
                    }
                }
                partition.next_message_insert_order = partition
                    .next_message_insert_order
                    .max(max_restored_order.saturating_add(1));
                partition.messages = messages;
                // MDK full-snapshot restore contract: never resurrect already-
                // acknowledged outbox deliveries. Preserve surviving live outbox
                // rows whose source message was restored, and prune rows whose
                // source message was discarded by the rollback.
                let restored_ids: BTreeSet<&[u8]> = partition
                    .messages
                    .iter()
                    .map(|m| m.id.as_slice())
                    .collect();
                partition
                    .pending_application_events
                    .retain(|ev| restored_ids.contains(ev.message_id.as_slice()));
                partition
                    .pending_application_authority
                    .retain(|msg_id, _| restored_ids.contains(msg_id.as_slice()));
            }
            if let Some(queued) = snap.queued_outbound_intents {
                partition.queued_outbound_intents = queued;
            }
        }
        if max_restored_order > 0
            && state.account.next_message_insert_order <= max_restored_order
        {
            state.save_account_for_tx();
            state.account.next_message_insert_order = max_restored_order.saturating_add(1);
            state.mark_account_dirty();
        }
        state.mark_group_dirty(gid);
        state.bump_mls_group_write(gid, true);
        Ok(())
    }
}

// ── 4. OutboundIntentStorage ────────────────────────────────────────────────

impl OutboundIntentStorage for MarmotEngineStorage {
    fn put_queued_outbound_intent(&self, record: &QueuedOutboundIntent) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid = record.group_id.as_slice();
        state.save_group_for_tx(gid);
        let partition = state.groups.entry(gid.to_vec()).or_default();
        if let Some(existing) = partition
            .queued_outbound_intents
            .iter_mut()
            .find(|i| i.id == record.id)
        {
            *existing = record.clone();
        } else {
            partition.queued_outbound_intents.push(record.clone());
        }
        state.mark_group_dirty(gid);
        Ok(())
    }

    fn list_queued_outbound_intents(
        &self,
        group_id: &GroupId,
    ) -> StorageResult<Vec<QueuedOutboundIntent>> {
        let state = self.lock()?;
        Ok(state
            .groups
            .get(group_id.as_slice())
            .map(|p| p.queued_outbound_intents.clone())
            .unwrap_or_default())
    }

    fn delete_queued_outbound_intent(&self, id: &MessageId) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let target_gid = state.groups.iter().find_map(|(gid, p)| {
            p.queued_outbound_intents
                .iter()
                .any(|i| &i.id == id)
                .then(|| gid.clone())
        });
        let Some(gid) = target_gid else {
            return Err(StorageError::NotFound);
        };
        state.save_group_for_tx(&gid);
        if let Some(partition) = state.groups.get_mut(&gid) {
            partition.queued_outbound_intents.retain(|i| &i.id != id);
        }
        state.mark_group_dirty(&gid);
        Ok(())
    }

    fn put_own_commit_intent(&self, record: &OwnCommitIntent) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid = record.group_id.as_slice();
        state.save_group_for_tx(gid);
        let partition = state.groups.entry(gid.to_vec()).or_default();
        if let Some(existing) = partition
            .own_commit_intents
            .iter_mut()
            .find(|i| i.commit_id == record.commit_id)
        {
            *existing = record.clone();
        } else {
            partition.own_commit_intents.push(record.clone());
        }
        state.mark_group_dirty(gid);
        Ok(())
    }

    fn own_commit_intent(&self, commit_id: &MessageId) -> StorageResult<Option<OwnCommitIntent>> {
        let state = self.lock()?;
        for partition in state.groups.values() {
            if let Some(rec) = partition
                .own_commit_intents
                .iter()
                .find(|i| &i.commit_id == commit_id)
            {
                return Ok(Some(rec.clone()));
            }
        }
        Ok(None)
    }

    fn list_own_commit_intents(
        &self,
        group_id: Option<&GroupId>,
    ) -> StorageResult<Vec<OwnCommitIntent>> {
        let state = self.lock()?;
        if let Some(gid) = group_id {
            Ok(state
                .groups
                .get(gid.as_slice())
                .map(|p| p.own_commit_intents.clone())
                .unwrap_or_default())
        } else {
            Ok(state
                .groups
                .values()
                .flat_map(|p| p.own_commit_intents.iter().cloned())
                .collect())
        }
    }

    fn delete_own_commit_intent(&self, commit_id: &MessageId) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let target_gid = state.groups.iter().find_map(|(gid, p)| {
            p.own_commit_intents
                .iter()
                .any(|i| &i.commit_id == commit_id)
                .then(|| gid.clone())
        });
        let Some(gid) = target_gid else {
            return Ok(());
        };
        state.save_group_for_tx(&gid);
        if let Some(partition) = state.groups.get_mut(&gid) {
            partition
                .own_commit_intents
                .retain(|i| &i.commit_id != commit_id);
        }
        state.mark_group_dirty(&gid);
        Ok(())
    }

    fn put_change_not_delivered(&self, record: &ChangeNotDelivered) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid = record.group_id.as_slice();
        if state
            .groups
            .get(gid)
            .is_some_and(|p| {
                p.changes_not_delivered
                    .iter()
                    .any(|c| c.commit_id == record.commit_id)
            })
        {
            return Ok(());
        }
        state.save_group_for_tx(gid);
        let partition = state.groups.entry(gid.to_vec()).or_default();
        partition.changes_not_delivered.push(record.clone());
        state.mark_group_dirty(gid);
        Ok(())
    }

    fn changes_not_delivered(&self, group_id: &GroupId) -> StorageResult<Vec<ChangeNotDelivered>> {
        let state = self.lock()?;
        Ok(state
            .groups
            .get(group_id.as_slice())
            .map(|p| p.changes_not_delivered.clone())
            .unwrap_or_default())
    }

    fn delete_change_not_delivered(
        &self,
        group_id: &GroupId,
        commit_id: &MessageId,
    ) -> StorageResult<bool> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid = group_id.as_slice();
        let has = state.groups.get(gid).is_some_and(|p| {
            p.changes_not_delivered
                .iter()
                .any(|c| &c.commit_id == commit_id)
        });
        if !has {
            return Ok(false);
        }
        state.save_group_for_tx(gid);
        if let Some(partition) = state.groups.get_mut(gid) {
            partition
                .changes_not_delivered
                .retain(|c| &c.commit_id != commit_id);
        }
        state.mark_group_dirty(gid);
        Ok(true)
    }
}

// ── 5. OutboundFanoutStorage ────────────────────────────────────────────────

impl OutboundFanoutStorage for MarmotEngineStorage {
    fn put_outbound_fanout(&self, fanout: &OutboundFanout) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        if let Some(prev) = state
            .account
            .outbound_fanouts
            .iter()
            .find(|f| f.message_id() == fanout.message_id())
        {
            fanout.validate_successor_of(prev).map_err(|_| {
                StorageError::Backend(
                    "outbound fanout update would alter or regress durable state".into(),
                )
            })?;
        }
        state.save_account_for_tx();
        if let Some(pending) = fanout.pending_ref() {
            state.account.pending_ref_high_water =
                state.account.pending_ref_high_water.max(pending.as_u64());
        }
        if let Some(existing) = state
            .account
            .outbound_fanouts
            .iter_mut()
            .find(|f| f.message_id() == fanout.message_id())
        {
            *existing = fanout.clone();
        } else {
            state.account.outbound_fanouts.push(fanout.clone());
        }
        if let Some(gid) = fanout.group_id() {
            state.bump_group_write(gid.as_slice(), false);
        }
        state.mark_account_dirty();
        Ok(())
    }

    fn outbound_fanout(&self, message_id: &MessageId) -> StorageResult<Option<OutboundFanout>> {
        let state = self.lock()?;
        Ok(state
            .account
            .outbound_fanouts
            .iter()
            .find(|f| f.message_id() == message_id)
            .cloned())
    }

    fn list_outbound_fanouts(&self) -> StorageResult<Vec<OutboundFanout>> {
        let state = self.lock()?;
        Ok(state.account.outbound_fanouts.clone())
    }

    fn list_outbound_fanouts_for_group(
        &self,
        group_id: &GroupId,
    ) -> StorageResult<Vec<OutboundFanout>> {
        let state = self.lock()?;
        Ok(state
            .account
            .outbound_fanouts
            .iter()
            .filter(|f| f.group_id() == Some(group_id))
            .cloned()
            .collect())
    }

    fn delete_outbound_fanout(&self, message_id: &MessageId) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let affected_gid = state
            .account
            .outbound_fanouts
            .iter()
            .find(|f| f.message_id() == message_id)
            .and_then(|f| f.group_id().cloned());
        if state
            .account
            .outbound_fanouts
            .iter()
            .any(|f| f.message_id() == message_id)
        {
            state.save_account_for_tx();
            state
                .account
                .outbound_fanouts
                .retain(|f| f.message_id() != message_id);
            state.mark_account_dirty();
            if let Some(gid) = affected_gid {
                state.bump_group_write(gid.as_slice(), false);
            }
        }
        Ok(())
    }
}

// ── 6. LeaveRequestStorage ──────────────────────────────────────────────────

impl LeaveRequestStorage for MarmotEngineStorage {
    fn put_leave_request(&self, request: &LeaveRequest) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid = request.group_id.as_slice();
        state.save_group_for_tx(gid);
        let partition = state.groups.entry(gid.to_vec()).or_default();
        partition.leave_request = Some(request.clone());
        state.mark_group_dirty(gid);
        state.bump_group_write(gid, false);
        Ok(())
    }

    fn leave_request(&self, group_id: &GroupId) -> StorageResult<Option<LeaveRequest>> {
        let state = self.lock()?;
        Ok(state
            .groups
            .get(group_id.as_slice())
            .and_then(|p| p.leave_request.clone()))
    }

    fn clear_leave_request(&self, group_id: &GroupId) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid = group_id.as_slice();
        if state
            .groups
            .get(gid)
            .is_some_and(|p| p.leave_request.is_some())
        {
            state.save_group_for_tx(gid);
            if let Some(partition) = state.groups.get_mut(gid) {
                partition.leave_request = None;
            }
            state.mark_group_dirty(gid);
            state.bump_group_write(gid, false);
        }
        Ok(())
    }
}

// ── 7–9. DisbandRequest / DisbandCandidate / DisbandTombstoneStorage ────────

impl DisbandRequestStorage for MarmotEngineStorage {
    fn put_disband_request(&self, request: &DisbandRequest) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid = request.group_id.as_slice();
        state.save_group_for_tx(gid);
        let partition = state.groups.entry(gid.to_vec()).or_default();
        partition.disband_request = Some(request.clone());
        state.mark_group_dirty(gid);
        state.bump_group_write(gid, false);
        Ok(())
    }

    fn disband_request(&self, group_id: &GroupId) -> StorageResult<Option<DisbandRequest>> {
        let state = self.lock()?;
        Ok(state
            .groups
            .get(group_id.as_slice())
            .and_then(|p| p.disband_request.clone()))
    }

    fn clear_disband_request(&self, group_id: &GroupId) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid = group_id.as_slice();
        if state
            .groups
            .get(gid)
            .is_some_and(|p| p.disband_request.is_some())
        {
            state.save_group_for_tx(gid);
            if let Some(partition) = state.groups.get_mut(gid) {
                partition.disband_request = None;
            }
            state.mark_group_dirty(gid);
            state.bump_group_write(gid, false);
        }
        Ok(())
    }
}

impl DisbandCandidateStorage for MarmotEngineStorage {
    fn put_disband_candidate(&self, candidate: &DisbandCandidate) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid = candidate.group_id.as_slice();
        state.save_group_for_tx(gid);
        let partition = state.groups.entry(gid.to_vec()).or_default();
        if let Some(existing) = partition
            .disband_candidates
            .iter_mut()
            .find(|c| c.commit_id == candidate.commit_id)
        {
            *existing = candidate.clone();
        } else {
            partition.disband_candidates.push(candidate.clone());
        }
        state.mark_group_dirty(gid);
        state.bump_group_write(gid, false);
        Ok(())
    }

    fn disband_candidate(
        &self,
        group_id: &GroupId,
        commit_id: &MessageId,
    ) -> StorageResult<Option<DisbandCandidate>> {
        let state = self.lock()?;
        Ok(state
            .groups
            .get(group_id.as_slice())
            .and_then(|p| {
                p.disband_candidates
                    .iter()
                    .find(|c| &c.commit_id == commit_id)
                    .cloned()
            }))
    }

    fn list_disband_candidates(&self, group_id: &GroupId) -> StorageResult<Vec<DisbandCandidate>> {
        let state = self.lock()?;
        Ok(state
            .groups
            .get(group_id.as_slice())
            .map(|p| p.disband_candidates.clone())
            .unwrap_or_default())
    }

    fn clear_disband_candidates(&self, group_id: &GroupId) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid = group_id.as_slice();
        if state
            .groups
            .get(gid)
            .is_some_and(|p| !p.disband_candidates.is_empty())
        {
            state.save_group_for_tx(gid);
            if let Some(partition) = state.groups.get_mut(gid) {
                partition.disband_candidates.clear();
            }
            state.mark_group_dirty(gid);
            state.bump_group_write(gid, false);
        }
        Ok(())
    }
}

impl DisbandTombstoneStorage for MarmotEngineStorage {
    fn put_disband_tombstone(
        &self,
        group_id: &GroupId,
        tombstone: &DisbandTombstone,
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        state.save_account_for_tx();
        let previously_announced = state
            .account
            .disband_tombstones
            .get(group_id.as_slice())
            .is_some_and(|existing| existing.announced);
        let mut stored = tombstone.clone();
        if previously_announced {
            stored.announced = true;
        }
        state
            .account
            .disband_tombstones
            .insert(group_id.as_slice().to_vec(), stored);
        state.mark_account_dirty();
        state.bump_group_write(group_id.as_slice(), false);
        Ok(())
    }

    fn disband_tombstone(&self, group_id: &GroupId) -> StorageResult<Option<DisbandTombstone>> {
        let state = self.lock()?;
        Ok(state
            .account
            .disband_tombstones
            .get(group_id.as_slice())
            .cloned())
    }

    fn list_disband_tombstones(&self) -> StorageResult<Vec<(GroupId, DisbandTombstone)>> {
        let state = self.lock()?;
        Ok(state
            .account
            .disband_tombstones
            .iter()
            .map(|(gid, t)| (GroupId::new(gid.clone()), t.clone()))
            .collect())
    }

    fn mark_disband_tombstone_announced(&self, group_id: &GroupId) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        if let Some(existing) = state.account.disband_tombstones.get(group_id.as_slice())
            && !existing.announced
        {
            state.save_account_for_tx();
            if let Some(t) = state
                .account
                .disband_tombstones
                .get_mut(group_id.as_slice())
            {
                t.announced = true;
                state.mark_account_dirty();
            }
        }
        Ok(())
    }
}

// ── 10. WelcomeStorage ──────────────────────────────────────────────────────

impl WelcomeStorage for MarmotEngineStorage {
    fn put_welcome(&self, welcome: &PendingWelcome) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        state.save_account_for_tx();
        state
            .account
            .welcomes
            .insert(welcome.message_id.as_slice().to_vec(), welcome.clone());
        state.mark_account_dirty();
        Ok(())
    }

    fn take_welcome(&self, id: &MessageId) -> StorageResult<PendingWelcome> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        if !state.account.welcomes.contains_key(id.as_slice()) {
            return Err(StorageError::NotFound);
        }
        state.save_account_for_tx();
        let removed = state
            .account
            .welcomes
            .remove(id.as_slice())
            .ok_or(StorageError::NotFound)?;
        state.mark_account_dirty();
        Ok(removed)
    }

    fn list_welcomes(&self) -> StorageResult<Vec<PendingWelcome>> {
        let state = self.lock()?;
        Ok(state.account.welcomes.values().cloned().collect())
    }
}

// ── 11. CapabilityStorage ───────────────────────────────────────────────────

impl CapabilityStorage for MarmotEngineStorage {
    fn register_feature(&self, feature: Feature, req: CapabilityRequirement) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        state.save_account_for_tx();
        state
            .account
            .features
            .insert(feature.0.to_owned(), StoredCapabilityRequirement::from(&req));
        state.mark_account_dirty();
        Ok(())
    }

    fn feature_requirement(&self, feature: &Feature) -> StorageResult<Option<CapabilityRequirement>> {
        let state = self.lock()?;
        Ok(state
            .account
            .features
            .get(feature.0)
            .cloned()
            .map(Into::into))
    }
}

// ── 12–15. Convergence / DeferredPeel / MemberValidationCache ───────────────

impl ConvergencePolicyStorage for MarmotEngineStorage {
    fn put_convergence_policy(&self, group_id: &GroupId, policy: &[u8]) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid = group_id.as_slice();
        state.save_group_for_tx(gid);
        let partition = state.groups.entry(gid.to_vec()).or_default();
        partition.convergence_policy = Some(policy.to_vec());
        state.mark_group_dirty(gid);
        Ok(())
    }

    fn convergence_policy(&self, group_id: &GroupId) -> StorageResult<Option<Vec<u8>>> {
        let state = self.lock()?;
        Ok(state
            .groups
            .get(group_id.as_slice())
            .and_then(|p| p.convergence_policy.clone()))
    }
}

impl ConvergencePassStorage for MarmotEngineStorage {
    fn convergence_pass(&self, group_id: &GroupId) -> StorageResult<Option<DurableConvergencePass>> {
        let state = self.lock()?;
        Ok(state
            .groups
            .get(group_id.as_slice())
            .and_then(|p| p.convergence_pass.clone()))
    }

    fn put_convergence_pass(&self, pass: &DurableConvergencePass) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid = pass.group_id.as_slice();
        state.save_group_for_tx(gid);
        let partition = state.groups.entry(gid.to_vec()).or_default();
        partition.convergence_pass = Some(pass.clone());
        state.mark_group_dirty(gid);
        state.bump_group_write(gid, false);
        Ok(())
    }

    fn list_convergence_passes(&self) -> StorageResult<Vec<DurableConvergencePass>> {
        let state = self.lock()?;
        Ok(state
            .groups
            .values()
            .filter_map(|p| p.convergence_pass.clone())
            .collect())
    }

    fn delete_convergence_pass(&self, group_id: &GroupId) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid = group_id.as_slice();
        if state
            .groups
            .get(gid)
            .is_some_and(|p| p.convergence_pass.is_some())
        {
            state.save_group_for_tx(gid);
            if let Some(partition) = state.groups.get_mut(gid) {
                partition.convergence_pass = None;
            }
            state.mark_group_dirty(gid);
            state.bump_group_write(gid, false);
        }
        Ok(())
    }
}

impl DeferredPeelGenerationStorage for MarmotEngineStorage {
    fn deferred_peel_generation(
        &self,
        group_id: &GroupId,
    ) -> StorageResult<Option<DeferredPeelGeneration>> {
        let state = self.lock()?;
        Ok(state
            .groups
            .get(group_id.as_slice())
            .and_then(|p| p.deferred_peel_generation.clone()))
    }

    fn put_deferred_peel_generation(
        &self,
        generation: &DeferredPeelGeneration,
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid = generation.group_id.as_slice();
        state.save_group_for_tx(gid);
        let partition = state.groups.entry(gid.to_vec()).or_default();
        partition.deferred_peel_generation = Some(generation.clone());
        state.mark_group_dirty(gid);
        Ok(())
    }

    fn delete_deferred_peel_generation(&self, group_id: &GroupId) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid = group_id.as_slice();
        if state
            .groups
            .get(gid)
            .is_some_and(|p| p.deferred_peel_generation.is_some())
        {
            state.save_group_for_tx(gid);
            if let Some(partition) = state.groups.get_mut(gid) {
                partition.deferred_peel_generation = None;
            }
            state.mark_group_dirty(gid);
        }
        Ok(())
    }
}

impl MemberValidationCacheStorage for MarmotEngineStorage {
    fn put_validated_tree_marker(&self, group_id: &GroupId, marker: &[u8]) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid = group_id.as_slice();
        state.save_group_for_tx(gid);
        let partition = state.groups.entry(gid.to_vec()).or_default();
        partition.validated_tree_marker = Some(marker.to_vec());
        state.mark_group_dirty(gid);
        Ok(())
    }

    fn validated_tree_marker(&self, group_id: &GroupId) -> StorageResult<Option<Vec<u8>>> {
        let state = self.lock()?;
        Ok(state
            .groups
            .get(group_id.as_slice())
            .and_then(|p| p.validated_tree_marker.clone()))
    }
}

// ── 16–19. Signer / HistoryKey / DeviceGroupWelcome / KeyPackageBundle ──────

impl AccountDeviceSignerStorage for MarmotEngineStorage {
    fn put_account_device_signer(&self, binding: &AccountDeviceSignerBinding) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        state.save_account_for_tx();
        state
            .account
            .account_device_signers
            .insert(binding.marmot_identity.as_slice().to_vec(), binding.clone());
        state.mark_account_dirty();
        Ok(())
    }

    fn account_device_signer(
        &self,
        marmot_identity: &MemberId,
    ) -> StorageResult<Option<AccountDeviceSignerBinding>> {
        let state = self.lock()?;
        Ok(state
            .account
            .account_device_signers
            .get(marmot_identity.as_slice())
            .cloned())
    }
}

impl AccountDeviceHistoryKeyStorage for MarmotEngineStorage {
    fn put_account_device_history_key_if_absent(
        &self,
        key: &AccountDeviceHistoryKey,
    ) -> StorageResult<AccountDeviceHistoryKey> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let map_key = (key.marmot_identity.as_slice().to_vec(), key.ciphersuite);
        if let Some(existing) = state.account.account_device_history_keys.get(&map_key) {
            return Ok(existing.to_history_key());
        }
        state.save_account_for_tx();
        state
            .account
            .account_device_history_keys
            .insert(map_key, StoredHistoryKey::from(key));
        state.mark_account_dirty();
        Ok(key.clone())
    }

    fn account_device_history_key(
        &self,
        marmot_identity: &MemberId,
        ciphersuite: u16,
    ) -> StorageResult<Option<AccountDeviceHistoryKey>> {
        let state = self.lock()?;
        let map_key = (marmot_identity.as_slice().to_vec(), ciphersuite);
        Ok(state
            .account
            .account_device_history_keys
            .get(&map_key)
            .map(StoredHistoryKey::to_history_key))
    }
}

impl DeviceGroupWelcomeStorage for MarmotEngineStorage {
    fn put_device_group_welcome_expectation(
        &self,
        expectation: &DeviceGroupWelcomeExpectation,
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        state.save_account_for_tx();
        state
            .account
            .device_group_welcome_expectations
            .insert(expectation.group_id.as_slice().to_vec(), expectation.clone());
        state.mark_account_dirty();
        Ok(())
    }

    fn device_group_welcome_expectation(
        &self,
        group_id: &GroupId,
    ) -> StorageResult<Option<DeviceGroupWelcomeExpectation>> {
        let state = self.lock()?;
        Ok(state
            .account
            .device_group_welcome_expectations
            .get(group_id.as_slice())
            .cloned())
    }

    fn device_group_welcome_expectations(&self) -> StorageResult<Vec<DeviceGroupWelcomeExpectation>> {
        let state = self.lock()?;
        Ok(state
            .account
            .device_group_welcome_expectations
            .values()
            .cloned()
            .collect())
    }

    fn delete_device_group_welcome_expectation(&self, group_id: &GroupId) -> StorageResult<bool> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        if !state
            .account
            .device_group_welcome_expectations
            .contains_key(group_id.as_slice())
        {
            return Ok(false);
        }
        state.save_account_for_tx();
        state
            .account
            .device_group_welcome_expectations
            .remove(group_id.as_slice());
        state.mark_account_dirty();
        Ok(true)
    }
}

impl KeyPackageBundleStorage for MarmotEngineStorage {
    fn stored_key_package_bundles<B: openmls_storage_traits::KeyPackage<CURRENT_VERSION>>(
        &self,
    ) -> StorageResult<Vec<StoredKeyPackageBundle<B>>> {
        self.mls.stored_key_package_bundles()
    }

    fn has_stored_key_package_bundles(&self) -> StorageResult<bool> {
        self.mls.has_stored_key_package_bundles()
    }

    fn delete_stored_key_package_bundle(&self, storage_key: &[u8]) -> StorageResult<()> {
        self.mls.delete_stored_key_package_bundle(storage_key)
    }

    fn put_welcome_wrap_key(&self, key: &LocalWelcomeWrapKey) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        state.save_account_for_tx();
        state
            .account
            .welcome_wrap_keys
            .insert(key.key_package_ref.clone(), StoredWelcomeWrapKey::from(key));
        state.mark_account_dirty();
        Ok(())
    }

    fn welcome_wrap_key(&self, key_package_ref: &[u8]) -> StorageResult<Option<LocalWelcomeWrapKey>> {
        let state = self.lock()?;
        Ok(state
            .account
            .welcome_wrap_keys
            .get(key_package_ref)
            .map(StoredWelcomeWrapKey::to_local))
    }

    fn list_welcome_wrap_keys(&self) -> StorageResult<Vec<LocalWelcomeWrapKey>> {
        let state = self.lock()?;
        Ok(state
            .account
            .welcome_wrap_keys
            .values()
            .map(StoredWelcomeWrapKey::to_local)
            .collect())
    }

    fn delete_welcome_wrap_key(&self, key_package_ref: &[u8]) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        if state
            .account
            .welcome_wrap_keys
            .contains_key(key_package_ref)
        {
            state.save_account_for_tx();
            state.account.welcome_wrap_keys.remove(key_package_ref);
            state.mark_account_dirty();
        }
        Ok(())
    }
}

impl WelcomeWrapKeySource for MarmotEngineStorage {
    fn local_welcome_wrap_keys(&self) -> Result<Vec<LocalWelcomeWrapKey>, PeelerError> {
        self.list_welcome_wrap_keys().map_err(PeelerError::Storage)
    }
}

// ── 20. RatchetTreeCustodyStorage ───────────────────────────────────────────

impl RatchetTreeCustodyStorage for MarmotEngineStorage {
    fn put_outbound_ratchet_tree_blob(&self, blob: &OutboundRatchetTreeBlob) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        state.save_account_for_tx();
        state
            .account
            .outbound_ratchet_tree_blobs
            .insert(blob.blob_sha256, StoredRatchetTreeBlob::from(blob));
        state.mark_account_dirty();
        Ok(())
    }

    fn get_outbound_ratchet_tree_blob(
        &self,
        blob_sha256: &[u8; 32],
    ) -> StorageResult<Option<OutboundRatchetTreeBlob>> {
        let state = self.lock()?;
        Ok(state
            .account
            .outbound_ratchet_tree_blobs
            .get(blob_sha256)
            .map(StoredRatchetTreeBlob::to_outbound))
    }

    fn find_outbound_ratchet_tree_blob_by_commit(
        &self,
        group_id: &GroupId,
        commit_id: &MessageId,
    ) -> StorageResult<Option<OutboundRatchetTreeBlob>> {
        let state = self.lock()?;
        Ok(state
            .account
            .outbound_ratchet_tree_blobs
            .values()
            .filter(|b| &b.group_id == group_id && b.origin_commit_id.as_ref() == Some(commit_id))
            .max_by_key(|b| b.created_at)
            .map(StoredRatchetTreeBlob::to_outbound))
    }

    fn list_outbound_ratchet_tree_blobs(
        &self,
        group_id: Option<&GroupId>,
        blob_state: Option<OutboundRatchetTreeBlobState>,
    ) -> StorageResult<Vec<OutboundRatchetTreeBlob>> {
        let state = self.lock()?;
        let mut out: Vec<_> = state
            .account
            .outbound_ratchet_tree_blobs
            .values()
            .filter(|b| {
                group_id.is_none_or(|g| &b.group_id == g)
                    && blob_state.is_none_or(|st| b.state == st)
            })
            .cloned()
            .collect();
        out.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.blob_sha256.cmp(&b.blob_sha256))
        });
        Ok(out.iter().map(StoredRatchetTreeBlob::to_outbound).collect())
    }

    fn list_outbound_ratchet_tree_blob_metadata(
        &self,
        group_id: Option<&GroupId>,
        blob_state: Option<OutboundRatchetTreeBlobState>,
    ) -> StorageResult<Vec<OutboundRatchetTreeBlobMetadata>> {
        let state = self.lock()?;
        let mut out: Vec<_> = state
            .account
            .outbound_ratchet_tree_blobs
            .values()
            .filter(|b| {
                group_id.is_none_or(|g| &b.group_id == g)
                    && blob_state.is_none_or(|st| b.state == st)
            })
            .map(StoredRatchetTreeBlob::to_metadata)
            .collect();
        out.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.blob_sha256.cmp(&b.blob_sha256))
        });
        Ok(out)
    }

    fn record_ratchet_tree_blob_attempted_locators(
        &self,
        blob_sha256: &[u8; 32],
        attempted_locators: &[RatchetTreeLocator],
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let Some(existing) = state.account.outbound_ratchet_tree_blobs.get(blob_sha256) else {
            return Err(StorageError::NotFound);
        };
        if existing.state == OutboundRatchetTreeBlobState::Condemned {
            return Err(StorageError::Backend(
                "cannot record attempted locators on condemned ratchet_tree blob".into(),
            ));
        }
        state.save_account_for_tx();
        if let Some(blob) = state
            .account
            .outbound_ratchet_tree_blobs
            .get_mut(blob_sha256)
        {
            blob.attempted_locators =
                merge_unique_locators(&blob.attempted_locators, attempted_locators);
            state.mark_account_dirty();
        }
        Ok(())
    }

    fn attach_ratchet_tree_blob_locators(
        &self,
        blob_sha256: &[u8; 32],
        locators: &[RatchetTreeLocator],
        uploaded_at: u64,
    ) -> StorageResult<()> {
        if locators.is_empty() {
            return Err(StorageError::Backend(
                "cannot mark outbound ratchet_tree blob uploaded with zero locators".into(),
            ));
        }
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let Some(existing) = state.account.outbound_ratchet_tree_blobs.get(blob_sha256) else {
            return Err(StorageError::NotFound);
        };
        if existing.state == OutboundRatchetTreeBlobState::Condemned {
            return Err(StorageError::Backend(
                "cannot attach locators to condemned ratchet_tree blob".into(),
            ));
        }
        state.save_account_for_tx();
        if let Some(blob) = state
            .account
            .outbound_ratchet_tree_blobs
            .get_mut(blob_sha256)
        {
            blob.locators = locators.to_vec();
            if blob.uploaded_at.is_none() {
                blob.uploaded_at = Some(uploaded_at);
            }
            if blob.state == OutboundRatchetTreeBlobState::PendingUpload {
                blob.state = OutboundRatchetTreeBlobState::Uploaded;
            }
            state.mark_account_dirty();
        }
        Ok(())
    }

    fn release_ratchet_tree_blob(
        &self,
        blob_sha256: &[u8; 32],
        released_at: u64,
        available_until: u64,
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let Some(existing) = state.account.outbound_ratchet_tree_blobs.get(blob_sha256) else {
            return Err(StorageError::NotFound);
        };
        if existing.state == OutboundRatchetTreeBlobState::Condemned {
            return Err(StorageError::Backend(
                "cannot release condemned ratchet_tree blob".into(),
            ));
        }
        state.save_account_for_tx();
        if let Some(blob) = state
            .account
            .outbound_ratchet_tree_blobs
            .get_mut(blob_sha256)
        {
            blob.state = OutboundRatchetTreeBlobState::Released;
            blob.available_until = Some(blob.available_until.unwrap_or(0).max(available_until));
        }
        for rec in state.account.ratchet_tree_invite_custody.values_mut() {
            if &rec.blob_sha256 == blob_sha256
                && rec.state == RatchetTreeInviteCustodyState::Unreleased
            {
                rec.state = RatchetTreeInviteCustodyState::Active;
                rec.released_at = released_at;
                rec.available_until = available_until;
                rec.observed_at = released_at;
            }
        }
        state.mark_account_dirty();
        Ok(())
    }

    fn record_ratchet_tree_blob_verification(
        &self,
        blob_sha256: &[u8; 32],
        verified_at: u64,
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        if !state
            .account
            .outbound_ratchet_tree_blobs
            .contains_key(blob_sha256)
        {
            return Err(StorageError::NotFound);
        }
        state.save_account_for_tx();
        if let Some(blob) = state
            .account
            .outbound_ratchet_tree_blobs
            .get_mut(blob_sha256)
        {
            blob.last_verified_at = Some(verified_at);
            blob.repair_attempts = 0;
            blob.next_retry_at = None;
            state.mark_account_dirty();
        }
        Ok(())
    }

    fn schedule_ratchet_tree_blob_retry(
        &self,
        blob_sha256: &[u8; 32],
        repair_attempts: u32,
        next_retry_at: u64,
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        if !state
            .account
            .outbound_ratchet_tree_blobs
            .contains_key(blob_sha256)
        {
            return Err(StorageError::NotFound);
        }
        state.save_account_for_tx();
        if let Some(blob) = state
            .account
            .outbound_ratchet_tree_blobs
            .get_mut(blob_sha256)
        {
            blob.repair_attempts = repair_attempts;
            blob.next_retry_at = Some(next_retry_at);
            state.mark_account_dirty();
        }
        Ok(())
    }

    fn condemn_ratchet_tree_blob(
        &self,
        blob_sha256: &[u8; 32],
        reason: &str,
        cancel_active_custody: bool,
        now: u64,
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        if !state
            .account
            .outbound_ratchet_tree_blobs
            .contains_key(blob_sha256)
        {
            return Err(StorageError::NotFound);
        }
        state.save_account_for_tx();
        if let Some(blob) = state
            .account
            .outbound_ratchet_tree_blobs
            .get_mut(blob_sha256)
        {
            let was_condemned = blob.state == OutboundRatchetTreeBlobState::Condemned;
            let merged = merge_unique_locators(&blob.locators, &blob.attempted_locators);
            blob.state = OutboundRatchetTreeBlobState::Condemned;
            blob.ciphertext.clear();
            blob.locators = merged;
            blob.attempted_locators.clear();
            if blob.condemn_reason.is_none() {
                blob.condemn_reason = Some(reason.to_owned());
            }
            if !was_condemned {
                blob.next_retry_at = None;
            }
        }
        for rec in state.account.ratchet_tree_invite_custody.values_mut() {
            if &rec.blob_sha256 == blob_sha256
                && (rec.state == RatchetTreeInviteCustodyState::Unreleased
                    || (cancel_active_custody
                        && rec.state == RatchetTreeInviteCustodyState::Active))
            {
                rec.state = RatchetTreeInviteCustodyState::RemovedOrReplaced;
                rec.observed_at = now;
            }
        }
        state.mark_account_dirty();
        Ok(())
    }

    fn update_ratchet_tree_blob_delete_progress(
        &self,
        blob_sha256: &[u8; 32],
        remaining_locators: &[RatchetTreeLocator],
        delete_attempts: u32,
        next_retry_at: Option<u64>,
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        if !state
            .account
            .outbound_ratchet_tree_blobs
            .contains_key(blob_sha256)
        {
            return Err(StorageError::NotFound);
        }
        state.save_account_for_tx();
        if let Some(blob) = state
            .account
            .outbound_ratchet_tree_blobs
            .get_mut(blob_sha256)
        {
            blob.locators = remaining_locators.to_vec();
            blob.delete_attempts = delete_attempts;
            blob.next_retry_at = next_retry_at;
            state.mark_account_dirty();
        }
        Ok(())
    }

    fn delete_outbound_ratchet_tree_blob(&self, blob_sha256: &[u8; 32]) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        if state
            .account
            .outbound_ratchet_tree_blobs
            .contains_key(blob_sha256)
        {
            state.save_account_for_tx();
            state
                .account
                .outbound_ratchet_tree_blobs
                .remove(blob_sha256);
            state.mark_account_dirty();
        }
        Ok(())
    }

    fn put_ratchet_tree_invite_custody(
        &self,
        records: &[RatchetTreeInviteCustodyRecord],
    ) -> StorageResult<()> {
        if records.is_empty() {
            return Ok(());
        }
        let mut state = self.lock()?;
        state.ensure_writable()?;
        state.save_account_for_tx();
        for rec in records {
            state
                .account
                .ratchet_tree_invite_custody
                .insert(rec.custody_id.clone(), rec.clone());
        }
        state.mark_account_dirty();
        Ok(())
    }

    fn get_ratchet_tree_invite_custody(
        &self,
        custody_id: &str,
    ) -> StorageResult<Option<RatchetTreeInviteCustodyRecord>> {
        let state = self.lock()?;
        Ok(state
            .account
            .ratchet_tree_invite_custody
            .get(custody_id)
            .cloned())
    }

    fn list_ratchet_tree_invite_custody(
        &self,
        group_id: Option<&GroupId>,
        custody_state: Option<RatchetTreeInviteCustodyState>,
    ) -> StorageResult<Vec<RatchetTreeInviteCustodyRecord>> {
        let state = self.lock()?;
        let mut out: Vec<_> = state
            .account
            .ratchet_tree_invite_custody
            .values()
            .filter(|r| {
                group_id.is_none_or(|g| &r.group_id == g)
                    && custody_state.is_none_or(|st| r.state == st)
            })
            .cloned()
            .collect();
        out.sort_by(|a, b| {
            a.available_until
                .cmp(&b.available_until)
                .then_with(|| a.custody_id.cmp(&b.custody_id))
        });
        Ok(out)
    }

    fn update_ratchet_tree_invite_custody_state(
        &self,
        custody_id: &str,
        new_state: RatchetTreeInviteCustodyState,
        observed_at: u64,
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        if !state
            .account
            .ratchet_tree_invite_custody
            .contains_key(custody_id)
        {
            return Err(StorageError::NotFound);
        }
        state.save_account_for_tx();
        if let Some(rec) = state
            .account
            .ratchet_tree_invite_custody
            .get_mut(custody_id)
        {
            rec.state = new_state;
            rec.observed_at = observed_at;
            state.mark_account_dirty();
        }
        Ok(())
    }

    fn dismiss_expired_ratchet_tree_invite_custody(
        &self,
        custody_id: &str,
        observed_at: u64,
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let Some(existing) = state.account.ratchet_tree_invite_custody.get(custody_id) else {
            return Err(StorageError::NotFound);
        };
        if existing.state != RatchetTreeInviteCustodyState::Expired {
            return Err(StorageError::NotFound);
        }
        state.save_account_for_tx();
        if let Some(rec) = state
            .account
            .ratchet_tree_invite_custody
            .get_mut(custody_id)
        {
            rec.state = RatchetTreeInviteCustodyState::Dismissed;
            rec.observed_at = observed_at;
            state.mark_account_dirty();
        }
        Ok(())
    }

    fn condemn_group_ratchet_tree_blobs(
        &self,
        group_id: &GroupId,
        reason: &str,
        now: u64,
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        state.save_account_for_tx();
        condemn_group_blobs_inner(&mut state, group_id, reason, now);
        Ok(())
    }
}

// ── Optional Trait 1: MaintenanceStorage ────────────────────────────────────

impl MaintenanceStorage for MarmotEngineStorage {
    fn key_package_lifecycle(
        &self,
        ciphersuite: u16,
    ) -> StorageResult<Option<KeyPackageLifecycleState>> {
        let state = self.lock()?;
        Ok(state
            .account
            .key_package_lifecycles
            .get(&ciphersuite)
            .cloned())
    }

    fn list_key_package_lifecycles(&self) -> StorageResult<Vec<(u16, KeyPackageLifecycleState)>> {
        let state = self.lock()?;
        Ok(state
            .account
            .key_package_lifecycles
            .iter()
            .map(|(&cs, st)| (cs, st.clone()))
            .collect())
    }

    fn put_key_package_lifecycle(
        &self,
        ciphersuite: u16,
        lifecycle: &KeyPackageLifecycleState,
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        state.save_account_for_tx();
        state
            .account
            .key_package_lifecycles
            .insert(ciphersuite, lifecycle.clone());
        state.mark_account_dirty();
        Ok(())
    }

    fn group_maintenance(&self, group_id: &GroupId) -> StorageResult<Option<GroupMaintenanceState>> {
        let state = self.lock()?;
        Ok(state
            .groups
            .get(group_id.as_slice())
            .and_then(|p| p.group_maintenance.clone()))
    }

    fn put_group_maintenance(&self, gm: &GroupMaintenanceState) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid = gm.group_id.as_slice();
        state.save_group_for_tx(gid);
        let partition = state.groups.entry(gid.to_vec()).or_default();
        partition.group_maintenance = Some(gm.clone());
        state.mark_group_dirty(gid);
        state.bump_group_write(gid, false);
        Ok(())
    }

    fn delete_group_maintenance(&self, group_id: &GroupId) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid = group_id.as_slice();
        if state
            .groups
            .get(gid)
            .is_some_and(|p| p.group_maintenance.is_some())
        {
            state.save_group_for_tx(gid);
            if let Some(partition) = state.groups.get_mut(gid) {
                partition.group_maintenance = None;
            }
            state.mark_group_dirty(gid);
            state.bump_group_write(gid, false);
        }
        Ok(())
    }

    fn put_maintenance_obligation(&self, record: &MaintenanceObligation) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        state.save_account_for_tx();
        if let Some(existing) = state
            .account
            .maintenance_obligations
            .iter_mut()
            .find(|r| r.id == record.id)
        {
            *existing = record.clone();
        } else {
            state.account.maintenance_obligations.push(record.clone());
        }
        state.mark_account_dirty();
        Ok(())
    }

    fn maintenance_obligation(&self, id: &MessageId) -> StorageResult<Option<MaintenanceObligation>> {
        let state = self.lock()?;
        Ok(state
            .account
            .maintenance_obligations
            .iter()
            .find(|r| &r.id == id)
            .cloned())
    }

    fn list_maintenance_obligations(&self) -> StorageResult<Vec<MaintenanceObligation>> {
        let state = self.lock()?;
        Ok(state.account.maintenance_obligations.clone())
    }

    fn list_maintenance_obligations_for_group(
        &self,
        group_id: &GroupId,
    ) -> StorageResult<Vec<MaintenanceObligation>> {
        let state = self.lock()?;
        Ok(state
            .account
            .maintenance_obligations
            .iter()
            .filter(|r| &r.group_id == group_id)
            .cloned()
            .collect())
    }

    fn delete_maintenance_obligation(&self, id: &MessageId) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        if state
            .account
            .maintenance_obligations
            .iter()
            .any(|r| &r.id == id)
        {
            state.save_account_for_tx();
            state.account.maintenance_obligations.retain(|r| &r.id != id);
            state.mark_account_dirty();
        }
        Ok(())
    }

    fn put_group_evolution(&self, record: &DurableGroupEvolution) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        state.save_account_for_tx();
        if let Some(pending) = record.pending_ref {
            state.account.pending_ref_high_water =
                state.account.pending_ref_high_water.max(pending.as_u64());
        }
        if let Some(existing) = state
            .account
            .group_evolutions
            .iter_mut()
            .find(|r| r.id == record.id)
        {
            *existing = record.clone();
        } else {
            state.account.group_evolutions.push(record.clone());
        }
        state.mark_account_dirty();
        Ok(())
    }

    fn group_evolution(&self, id: &MessageId) -> StorageResult<Option<DurableGroupEvolution>> {
        let state = self.lock()?;
        Ok(state
            .account
            .group_evolutions
            .iter()
            .find(|r| &r.id == id)
            .cloned())
    }

    fn list_group_evolutions(&self) -> StorageResult<Vec<DurableGroupEvolution>> {
        let state = self.lock()?;
        Ok(state.account.group_evolutions.clone())
    }

    fn list_group_evolutions_for_group(
        &self,
        group_id: &GroupId,
    ) -> StorageResult<Vec<DurableGroupEvolution>> {
        let state = self.lock()?;
        Ok(state
            .account
            .group_evolutions
            .iter()
            .filter(|r| &r.group_id == group_id)
            .cloned()
            .collect())
    }

    fn delete_group_evolution(&self, id: &MessageId) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        if state.account.group_evolutions.iter().any(|r| &r.id == id) {
            state.save_account_for_tx();
            state.account.group_evolutions.retain(|r| &r.id != id);
            state.mark_account_dirty();
        }
        Ok(())
    }

    fn put_transport_fanout(&self, record: &DurableTransportFanout) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        state.save_account_for_tx();
        if let Some(existing) = state
            .account
            .transport_fanouts
            .iter_mut()
            .find(|r| r.id == record.id)
        {
            *existing = record.clone();
        } else {
            state.account.transport_fanouts.push(record.clone());
        }
        state.mark_account_dirty();
        Ok(())
    }

    fn transport_fanout(&self, id: &MessageId) -> StorageResult<Option<DurableTransportFanout>> {
        let state = self.lock()?;
        Ok(state
            .account
            .transport_fanouts
            .iter()
            .find(|r| &r.id == id)
            .cloned())
    }

    fn list_transport_fanouts(&self) -> StorageResult<Vec<DurableTransportFanout>> {
        let state = self.lock()?;
        Ok(state.account.transport_fanouts.clone())
    }

    fn delete_transport_fanout(&self, id: &MessageId) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        if state.account.transport_fanouts.iter().any(|r| &r.id == id) {
            state.save_account_for_tx();
            state.account.transport_fanouts.retain(|r| &r.id != id);
            state.mark_account_dirty();
        }
        Ok(())
    }

    fn periodic_maintenance_policy(&self) -> StorageResult<PeriodicMaintenancePolicy> {
        let state = self.lock()?;
        Ok(state.account.periodic_maintenance_policy)
    }

    fn put_periodic_maintenance_policy(
        &self,
        policy: PeriodicMaintenancePolicy,
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        state.save_account_for_tx();
        state.account.periodic_maintenance_policy = policy;
        state.mark_account_dirty();
        Ok(())
    }
}

// ── Optional Trait 2: PrivateKeyPackageStorage ──────────────────────────────

impl PrivateKeyPackageStorage for MarmotEngineStorage {
    fn put_issued_private_key_package(
        &self,
        record: &IssuedPrivateKeyPackage,
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        state.save_account_for_tx();
        if let Some(existing) = state
            .account
            .issued_private_key_packages
            .iter_mut()
            .find(|r| r.key_package_ref == record.key_package_ref)
        {
            *existing = record.clone();
        } else {
            state
                .account
                .issued_private_key_packages
                .push(record.clone());
        }
        state.mark_account_dirty();
        Ok(())
    }

    fn issued_private_key_package(
        &self,
        key_package_ref: &[u8],
    ) -> StorageResult<Option<IssuedPrivateKeyPackage>> {
        let state = self.lock()?;
        Ok(state
            .account
            .issued_private_key_packages
            .iter()
            .find(|r| r.key_package_ref.as_slice() == key_package_ref)
            .cloned())
    }

    fn list_issued_private_key_packages(&self) -> StorageResult<Vec<IssuedPrivateKeyPackage>> {
        let state = self.lock()?;
        Ok(state.account.issued_private_key_packages.clone())
    }

    fn delete_issued_private_key_package(&self, key_package_ref: &[u8]) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        if state
            .account
            .issued_private_key_packages
            .iter()
            .any(|r| r.key_package_ref.as_slice() == key_package_ref)
        {
            state.save_account_for_tx();
            state
                .account
                .issued_private_key_packages
                .retain(|r| r.key_package_ref.as_slice() != key_package_ref);
            state.mark_account_dirty();
        }
        Ok(())
    }
}

// ── Optional Trait 3: RosterTagKeyStorage ───────────────────────────────────

impl RosterTagKeyStorage for MarmotEngineStorage {
    fn record_roster_tag_keys(
        &self,
        group_id: &GroupId,
        keys: &[RosterTagKey],
        seen_at: u64,
    ) -> StorageResult<()> {
        if keys.is_empty() {
            return Ok(());
        }
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid = group_id.as_slice();
        state.save_group_for_tx(gid);
        let partition = state.groups.entry(gid.to_vec()).or_default();
        for key in keys {
            partition.roster_tag_key_seq = partition.roster_tag_key_seq.saturating_add(1);
            let seq = partition.roster_tag_key_seq;
            if let Some(existing) = partition
                .roster_tag_keys
                .iter_mut()
                .find(|k| k.slot == key.slot && k.tag_signature_key == key.tag_signature_key)
            {
                existing.last_seen_at = existing.last_seen_at.max(seen_at);
                existing.seen_seq = seq;
                existing.held_as_removed |= key.held_as_removed;
            } else {
                partition.roster_tag_keys.push(StoredRosterTagKey {
                    slot: key.slot,
                    tag_signature_key: key.tag_signature_key.clone(),
                    held_as_removed: key.held_as_removed,
                    last_seen_at: seen_at,
                    seen_seq: seq,
                });
            }
        }
        state.mark_group_dirty(gid);
        Ok(())
    }

    fn prune_roster_tag_keys(&self, before: u64, per_slot: usize) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gids: Vec<Vec<u8>> = state.groups.keys().cloned().collect();
        for gid in gids {
            let needs_work = state
                .groups
                .get(&gid)
                .is_some_and(|p| !p.roster_tag_keys.is_empty());
            if !needs_work {
                continue;
            }
            state.save_group_for_tx(&gid);
            let Some(partition) = state.groups.get_mut(&gid) else {
                continue;
            };
            let prev_len = partition.roster_tag_keys.len();
            partition.roster_tag_keys.retain(|k| k.last_seen_at >= before);

            let mut by_slot: BTreeMap<[u8; 32], Vec<StoredRosterTagKey>> = BTreeMap::new();
            for item in partition.roster_tag_keys.drain(..) {
                by_slot.entry(item.slot).or_default().push(item);
            }
            for (_, mut slot_keys) in by_slot {
                slot_keys.sort_by_key(|a| std::cmp::Reverse(a.seen_seq));
                let newest_held_seq = slot_keys
                    .iter()
                    .find(|k| k.held_as_removed)
                    .map(|k| k.seen_seq);
                let mut kept = Vec::new();
                for (idx, item) in slot_keys.into_iter().enumerate() {
                    if idx < per_slot || Some(item.seen_seq) == newest_held_seq {
                        kept.push(item);
                    }
                }
                partition.roster_tag_keys.extend(kept);
            }
            if partition.roster_tag_keys.len() != prev_len {
                state.mark_group_dirty(&gid);
            }
        }
        Ok(())
    }

    fn renew_roster_tag_keys(
        &self,
        group_id: &GroupId,
        slot: &[u8; 32],
        since: u64,
        seen_at: u64,
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid = group_id.as_slice();
        let any = state.groups.get(gid).is_some_and(|p| {
            p.roster_tag_keys
                .iter()
                .any(|k| &k.slot == slot && k.last_seen_at >= since && k.last_seen_at < seen_at)
        });
        if !any {
            return Ok(());
        }
        state.save_group_for_tx(gid);
        if let Some(partition) = state.groups.get_mut(gid) {
            for k in &mut partition.roster_tag_keys {
                if &k.slot == slot && k.last_seen_at >= since {
                    k.last_seen_at = k.last_seen_at.max(seen_at);
                }
            }
        }
        state.mark_group_dirty(gid);
        Ok(())
    }

    fn hold_roster_tag_keys_as_removed(
        &self,
        group_id: &GroupId,
        slot: &[u8; 32],
        since: u64,
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid = group_id.as_slice();
        let Some(partition) = state.groups.get(gid) else {
            return Ok(());
        };
        let already_held = partition
            .roster_tag_keys
            .iter()
            .any(|k| &k.slot == slot && k.last_seen_at >= since && k.held_as_removed);
        if already_held {
            return Ok(());
        }
        let any_to_mark = partition
            .roster_tag_keys
            .iter()
            .any(|k| &k.slot == slot && k.last_seen_at >= since);
        if !any_to_mark {
            return Ok(());
        }
        state.save_group_for_tx(gid);
        if let Some(partition) = state.groups.get_mut(gid) {
            for k in &mut partition.roster_tag_keys {
                if &k.slot == slot && k.last_seen_at >= since {
                    k.held_as_removed = true;
                }
            }
        }
        state.mark_group_dirty(gid);
        Ok(())
    }

    fn roster_tag_keys(&self, group_id: &GroupId, since: u64) -> StorageResult<Vec<RosterTagKey>> {
        let state = self.lock()?;
        let Some(partition) = state.groups.get(group_id.as_slice()) else {
            return Ok(Vec::new());
        };
        let mut matched: Vec<&StoredRosterTagKey> = partition
            .roster_tag_keys
            .iter()
            .filter(|k| k.last_seen_at >= since)
            .collect();
        matched.sort_by(|a, b| a.slot.cmp(&b.slot).then_with(|| b.seen_seq.cmp(&a.seen_seq)));
        Ok(matched
            .into_iter()
            .map(StoredRosterTagKey::to_roster_tag_key)
            .collect())
    }
}

// ── Optional Trait 4: SiblingAddStorage ─────────────────────────────────────

impl SiblingAddStorage for MarmotEngineStorage {
    fn record_sibling_adds(
        &self,
        group_id: &GroupId,
        slots: &[[u8; 32]],
        added_at: u64,
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        state.save_account_for_tx();
        let cutoff = added_at.saturating_sub(SIBLING_ADD_RETENTION_SECS);
        state.account.sibling_adds.retain(|s| s.added_at >= cutoff);
        let unique_slots: BTreeSet<[u8; 32]> = slots.iter().copied().collect();
        for slot in unique_slots {
            if let Some(existing) = state
                .account
                .sibling_adds
                .iter_mut()
                .find(|s| &s.group_id == group_id && s.slot == slot)
            {
                existing.added_at = existing.added_at.max(added_at);
            } else {
                state.account.sibling_adds.push(StoredSiblingAdd {
                    group_id: group_id.clone(),
                    slot,
                    added_at,
                });
            }
        }
        state.mark_account_dirty();
        Ok(())
    }

    fn sibling_adds(&self) -> StorageResult<Vec<SiblingAdd>> {
        let state = self.lock()?;
        let mut adds: Vec<SiblingAdd> = state
            .account
            .sibling_adds
            .iter()
            .map(StoredSiblingAdd::to_sibling_add)
            .collect();
        adds.sort_by_key(|a| a.added_at);
        Ok(adds)
    }

    fn forget_sibling_add(&self, add: &SiblingAdd) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let before = state.account.sibling_adds.len();
        state.save_account_for_tx();
        state.account.sibling_adds.retain(|s| {
            !(s.group_id == add.group_id && s.slot == add.slot && s.added_at == add.added_at)
        });
        if state.account.sibling_adds.len() != before {
            state.mark_account_dirty();
        }
        Ok(())
    }
}
