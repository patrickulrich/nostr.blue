//! Unified pure-Rust [`cgka_traits::StorageProvider`] with dirty-partition
//! incremental persistence, reentrant transactions, atomic per-group savepoints,
//! deferred `after_commit` observers, read-only snapshots, and isolated
//! copy-on-write replay overlays.

mod cgka_impl;
pub mod openmls_impl;
pub mod partitions;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use cgka_traits::storage::{
    GroupCheckpointImage, GroupStateImage, GroupWriteGeneration, MaintenanceStorage,
    MlsStorageError, PrivateKeyPackageStorage, RosterTagKeyStorage, SiblingAddStorage,
    StorageError, StorageProvider, StorageResult,
};
use cgka_traits::types::{Backend, GroupId};
use nostrblue_protocol::marmot_types::{LoadedMarmotPartitions, StoragePartitionOp};
use openmls_impl::PartitionedOpenMlsStorage;
use partitions::{
    AccountPartition, GroupAnchorsPartition, GroupPartition, StoredPendingRatchetTreeWelcome,
    StoredSiblingKeyPackage, StoredStashedSiblingWelcome, decode_partition, encode_partition,
};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::{Arc, Mutex, MutexGuard};

/// Maximum future clock skew permitted when reading or writing persisted
/// per-`(group, relay)` sync cursors (matching MDK's 5-minute skew ceiling).
pub const MAX_SYNC_CURSOR_FUTURE_SKEW_SECS: u64 = 300;

/// Clamp a sync cursor timestamp to `now_secs + MAX_SYNC_CURSOR_FUTURE_SKEW_SECS`.
/// When `now_secs == 0` (unspecified clock), returns `ts` unchanged.
pub fn clamp_sync_cursor_timestamp(ts: u64, now_secs: u64) -> u64 {
    if now_secs == 0 {
        ts
    } else {
        ts.min(now_secs.saturating_add(MAX_SYNC_CURSOR_FUTURE_SKEW_SECS))
    }
}

struct TxFrame {
    saved_account: Option<AccountPartition>,
    saved_groups: BTreeMap<Vec<u8>, Option<GroupPartition>>,
    saved_group_anchors: BTreeMap<Vec<u8>, Option<GroupAnchorsPartition>>,
    saved_dirty_account: bool,
    saved_dirty_groups: BTreeSet<Vec<u8>>,
    saved_deleted_groups: BTreeSet<Vec<u8>>,
    saved_dirty_group_anchors: BTreeSet<Vec<u8>>,
    saved_deleted_group_anchors: BTreeSet<Vec<u8>>,
    after_commit: Vec<Box<dyn FnOnce() + Send + 'static>>,
}

pub(crate) struct InnerState {
    pub(crate) account: AccountPartition,
    pub(crate) groups: BTreeMap<Vec<u8>, GroupPartition>,
    pub(crate) group_anchors: BTreeMap<Vec<u8>, GroupAnchorsPartition>,
    dirty_account: bool,
    dirty_groups: BTreeSet<Vec<u8>>,
    deleted_groups: BTreeSet<Vec<u8>>,
    dirty_group_anchors: BTreeSet<Vec<u8>>,
    deleted_group_anchors: BTreeSet<Vec<u8>>,
    tx_stack: Vec<TxFrame>,
    read_only_depth: usize,
    mls_write_gen: u64,
    /// Bumped only on account-wide OpenMLS mutations/rollbacks that may move
    /// every group's view, never on unrelated single-group writes.
    global_mls_reset_gen: u64,
    mls_group_write_gens: BTreeMap<Vec<u8>, u64>,
    group_write_gens: BTreeMap<Vec<u8>, GroupWriteGeneration>,
    past_peel_gen: u64,
    /// Cached immutable `Arc` of `account.openmls_account_values` for O(1)
    /// read-only anchor/checkpoint overlays; invalidated on account OpenMLS writes.
    cached_account_openmls: Option<Arc<BTreeMap<Vec<u8>, Vec<u8>>>>,
    /// Monotonic sequence stamped onto drained `StoragePartitionOp` batches so
    /// concurrent async host commits can never overwrite newer partition images
    /// with stale ones.
    export_seq: u64,
}

impl Default for InnerState {
    fn default() -> Self {
        Self {
            account: AccountPartition::default(),
            groups: BTreeMap::new(),
            group_anchors: BTreeMap::new(),
            dirty_account: false,
            dirty_groups: BTreeSet::new(),
            deleted_groups: BTreeSet::new(),
            dirty_group_anchors: BTreeSet::new(),
            deleted_group_anchors: BTreeSet::new(),
            tx_stack: Vec::new(),
            read_only_depth: 0,
            mls_write_gen: 1,
            global_mls_reset_gen: 1,
            mls_group_write_gens: BTreeMap::new(),
            group_write_gens: BTreeMap::new(),
            past_peel_gen: 1,
            cached_account_openmls: None,
            export_seq: 0,
        }
    }
}

impl InnerState {
    pub(crate) fn ensure_writable(&self) -> StorageResult<()> {
        if self.read_only_depth > 0 {
            return Err(StorageError::Backend(
                "cannot mutate storage inside read-only snapshot".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn openmls_account_values_arc(&mut self) -> Arc<BTreeMap<Vec<u8>, Vec<u8>>> {
        if let Some(ref cached) = self.cached_account_openmls {
            return cached.clone();
        }
        let arc = Arc::new(self.account.openmls_account_values.clone());
        self.cached_account_openmls = Some(arc.clone());
        arc
    }

    pub(crate) fn save_account_for_tx(&mut self) {
        if let Some(frame) = self.tx_stack.last_mut()
            && frame.saved_account.is_none()
        {
            frame.saved_account = Some(self.account.clone());
        }
    }

    pub(crate) fn save_group_for_tx(&mut self, gid: &[u8]) {
        if let Some(frame) = self.tx_stack.last_mut()
            && !frame.saved_groups.contains_key(gid)
        {
            frame
                .saved_groups
                .insert(gid.to_vec(), self.groups.get(gid).cloned());
        }
    }

    pub(crate) fn save_group_anchors_for_tx(&mut self, gid: &[u8]) {
        if let Some(frame) = self.tx_stack.last_mut()
            && !frame.saved_group_anchors.contains_key(gid)
        {
            frame
                .saved_group_anchors
                .insert(gid.to_vec(), self.group_anchors.get(gid).cloned());
        }
    }

    pub(crate) fn mark_account_dirty(&mut self) {
        self.dirty_account = true;
    }

    pub(crate) fn mark_group_dirty(&mut self, gid: &[u8]) {
        self.deleted_groups.remove(gid);
        self.dirty_groups.insert(gid.to_vec());
    }

    pub(crate) fn mark_group_deleted(&mut self, gid: &[u8]) {
        self.dirty_groups.remove(gid);
        self.deleted_groups.insert(gid.to_vec());
    }

    pub(crate) fn mark_group_anchors_dirty(&mut self, gid: &[u8]) {
        self.deleted_group_anchors.remove(gid);
        self.dirty_group_anchors.insert(gid.to_vec());
    }

    pub(crate) fn mark_group_anchors_deleted(&mut self, gid: &[u8]) {
        self.dirty_group_anchors.remove(gid);
        self.deleted_group_anchors.insert(gid.to_vec());
    }

    pub(crate) fn bump_mls_account_write(&mut self) {
        self.mls_write_gen = self.mls_write_gen.wrapping_add(1).max(1);
        self.global_mls_reset_gen = self.global_mls_reset_gen.wrapping_add(1).max(1);
        self.past_peel_gen = self.past_peel_gen.wrapping_add(1).max(1);
        self.cached_account_openmls = None;
    }

    pub(crate) fn bump_mls_group_write(&mut self, gid: &[u8], committed: bool) {
        self.mls_write_gen = self.mls_write_gen.wrapping_add(1).max(1);
        self.past_peel_gen = self.past_peel_gen.wrapping_add(1).max(1);
        let entry = self
            .mls_group_write_gens
            .entry(gid.to_vec())
            .or_insert(1);
        *entry = entry.wrapping_add(1).max(1);
        if committed {
            self.bump_group_write(gid, true);
        }
    }

    pub(crate) fn bump_group_write(&mut self, gid: &[u8], committed: bool) {
        let entry = self.group_write_gens.entry(gid.to_vec()).or_default();
        entry.state = entry.state.wrapping_add(1).max(1);
        if committed {
            entry.committed = entry.committed.wrapping_add(1).max(1);
        }
    }

    pub(crate) fn bump_past_peel_gen(&mut self) {
        self.past_peel_gen = self.past_peel_gen.wrapping_add(1).max(1);
    }

    fn push_tx_frame(&mut self) {
        self.tx_stack.push(TxFrame {
            saved_account: None,
            saved_groups: BTreeMap::new(),
            saved_group_anchors: BTreeMap::new(),
            saved_dirty_account: self.dirty_account,
            saved_dirty_groups: self.dirty_groups.clone(),
            saved_deleted_groups: self.deleted_groups.clone(),
            saved_dirty_group_anchors: self.dirty_group_anchors.clone(),
            saved_deleted_group_anchors: self.deleted_group_anchors.clone(),
            after_commit: Vec::new(),
        });
    }

    fn commit_tx_frame(&mut self) -> Vec<Box<dyn FnOnce() + Send + 'static>> {
        let Some(frame) = self.tx_stack.pop() else {
            return Vec::new();
        };
        if let Some(parent) = self.tx_stack.last_mut() {
            if parent.saved_account.is_none() {
                parent.saved_account = frame.saved_account;
            }
            for (gid, prev) in frame.saved_groups {
                parent.saved_groups.entry(gid).or_insert(prev);
            }
            for (gid, prev) in frame.saved_group_anchors {
                parent.saved_group_anchors.entry(gid).or_insert(prev);
            }
            parent.after_commit.extend(frame.after_commit);
            Vec::new()
        } else {
            frame.after_commit
        }
    }

    fn rollback_tx_frame(&mut self) {
        let Some(frame) = self.tx_stack.pop() else {
            return;
        };
        // Unconditionally invalidate cached MLS write & peel generations on every
        // rollback so callers never observe a stale generation across a failed tx.
        self.mls_write_gen = self.mls_write_gen.wrapping_add(1).max(1);
        self.past_peel_gen = self.past_peel_gen.wrapping_add(1).max(1);
        let mut invalidated_groups = Vec::new();
        if let Some(account) = frame.saved_account {
            self.account = account;
            self.global_mls_reset_gen = self.global_mls_reset_gen.wrapping_add(1).max(1);
            self.cached_account_openmls = None;
        }
        for (gid, prev) in frame.saved_groups {
            invalidated_groups.push(gid.clone());
            match prev {
                Some(partition) => {
                    self.groups.insert(gid, partition);
                }
                None => {
                    self.groups.remove(&gid);
                }
            }
        }
        for (gid, prev) in frame.saved_group_anchors {
            match prev {
                Some(anchors) => {
                    self.group_anchors.insert(gid, anchors);
                }
                None => {
                    self.group_anchors.remove(&gid);
                }
            }
        }
        self.dirty_account = frame.saved_dirty_account;
        self.dirty_groups = frame.saved_dirty_groups;
        self.deleted_groups = frame.saved_deleted_groups;
        self.dirty_group_anchors = frame.saved_dirty_group_anchors;
        self.deleted_group_anchors = frame.saved_deleted_group_anchors;
        for gid in invalidated_groups {
            self.bump_mls_group_write(&gid, true);
        }
    }
}

/// Pure-Rust partitioned storage provider implementing MDK's `StorageProvider`.
///
/// Cloning shares the exact same underlying `Arc<Mutex<InnerState>>`, so
/// both `Engine<MarmotEngineStorage>` and the host session share one consistent
/// transaction and dirty-partition boundary.
#[derive(Clone)]
pub struct MarmotEngineStorage {
    inner: Arc<Mutex<InnerState>>,
    unusable: Arc<Mutex<Option<String>>>,
    pub(crate) mls: PartitionedOpenMlsStorage,
}

impl Default for MarmotEngineStorage {
    fn default() -> Self {
        Self::new_empty()
    }
}

impl MarmotEngineStorage {
    pub fn new_empty() -> Self {
        let inner = Arc::new(Mutex::new(InnerState::default()));
        let unusable = Arc::new(Mutex::new(None));
        let mls = PartitionedOpenMlsStorage::new_shared(inner.clone(), unusable.clone());
        Self {
            inner,
            unusable,
            mls,
        }
    }

    /// Return the current monotonic `export_seq` counter for this storage handle.
    pub fn current_export_seq(&self) -> u64 {
        self.lock().map(|s| s.export_seq).unwrap_or(0)
    }

    /// Returns `true` if a failed/poisoned rollback permanently latched this
    /// storage instance unusable.
    pub fn is_unusable(&self) -> bool {
        self.unusable
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    fn check_usable(&self) -> StorageResult<()> {
        if let Some(reason) = self
            .unusable
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            return Err(StorageError::Backend(format!(
                "marmot storage marked unusable: {reason}"
            )));
        }
        Ok(())
    }

    fn latch_unusable(&self, reason: String) {
        let mut slot = self.unusable.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_none() {
            *slot = Some(reason);
        }
    }

    pub fn from_loaded_partitions(loaded: &LoadedMarmotPartitions) -> StorageResult<Self> {
        Self::from_loaded_partitions_with_seq(loaded, 0)
    }

    /// Restore partitions while preserving a monotonic floor `min_export_seq`
    /// across cross-tab `ReloadPartitions` so newly drained ops can never carry
    /// a sequence <= already-committed sequences.
    pub fn from_loaded_partitions_with_seq(
        loaded: &LoadedMarmotPartitions,
        min_export_seq: u64,
    ) -> StorageResult<Self> {
        let mut state = InnerState {
            export_seq: min_export_seq,
            ..InnerState::default()
        };
        if let Some(acct_b64) = loaded.account_b64.as_deref()
            && !acct_b64.is_empty()
        {
            let bytes = BASE64_STANDARD.decode(acct_b64.as_bytes()).map_err(|e| {
                StorageError::Serialization(format!("invalid base64 account partition: {e}"))
            })?;
            state.account = decode_partition::<AccountPartition>(&bytes)?;
        }
        for (gid_hex, anchors_b64) in &loaded.group_anchors {
            if anchors_b64.is_empty() {
                continue;
            }
            let gid = hex::decode(gid_hex).map_err(|e| {
                StorageError::Serialization(format!(
                    "invalid group anchors partition id `{gid_hex}`: {e}"
                ))
            })?;
            let bytes = BASE64_STANDARD
                .decode(anchors_b64.as_bytes())
                .map_err(|e| {
                    StorageError::Serialization(format!(
                        "invalid base64 group anchors partition `{gid_hex}`: {e}"
                    ))
                })?;
            let anchors = decode_partition::<GroupAnchorsPartition>(&bytes)?;
            state.group_anchors.insert(gid, anchors);
        }
        for (gid_hex, grp_b64) in &loaded.groups {
            if grp_b64.is_empty() {
                continue;
            }
            let gid = hex::decode(gid_hex).map_err(|e| {
                StorageError::Serialization(format!("invalid group partition id `{gid_hex}`: {e}"))
            })?;
            let bytes = BASE64_STANDARD.decode(grp_b64.as_bytes()).map_err(|e| {
                StorageError::Serialization(format!(
                    "invalid base64 group partition `{gid_hex}`: {e}"
                ))
            })?;
            let mut partition = decode_partition::<GroupPartition>(&bytes)?;
            // Migrate any legacy inline snapshots/checkpoints into the split
            // `group_anchors` partition without overwriting existing anchor
            // entries, and mark both partitions dirty so migration persists.
            if !partition.snapshots.is_empty() || !partition.checkpoints.is_empty() {
                let anchors = state.group_anchors.entry(gid.clone()).or_default();
                for (name, snap) in std::mem::take(&mut partition.snapshots) {
                    anchors.snapshots.entry(name).or_insert(snap);
                }
                for (cp_id, cp) in std::mem::take(&mut partition.checkpoints) {
                    anchors.checkpoints.entry(cp_id).or_insert(cp);
                }
                state.mark_group_anchors_dirty(&gid);
                state.mark_group_dirty(&gid);
            }
            state.groups.insert(gid, partition);
        }
        // Ensure the account-wide monotonic message insert-order counter is
        // strictly above every existing group message order (upgrading legacy
        // per-group counters seamlessly without order reuse).
        let mut min_next_order = state.account.next_message_insert_order.max(1);
        for partition in state.groups.values() {
            min_next_order = min_next_order.max(partition.next_message_insert_order);
            if let Some(&max_seen) = partition.message_insert_orders.values().max() {
                min_next_order = min_next_order.max(max_seen.saturating_add(1));
            }
            if let Some(max_pending) = partition
                .pending_application_events
                .iter()
                .map(|ev| ev.message_insert_order)
                .max()
            {
                min_next_order = min_next_order.max(max_pending.saturating_add(1));
            }
        }
        state.account.next_message_insert_order = min_next_order;
        let inner = Arc::new(Mutex::new(state));
        let unusable = Arc::new(Mutex::new(None));
        let mls = PartitionedOpenMlsStorage::new_shared(inner.clone(), unusable.clone());
        Ok(Self {
            inner,
            unusable,
            mls,
        })
    }

    pub(crate) fn lock(&self) -> StorageResult<MutexGuard<'_, InnerState>> {
        self.check_usable()?;
        self.inner
            .lock()
            .map_err(|_| StorageError::Backend("marmot storage mutex poisoned".into()))
    }

    /// Return the persisted ML-DSA-44 `0x8011` seed, generating and saving a fresh
    /// 32-byte seed atomically on first use.
    pub fn get_or_create_ml_dsa_seed(&self) -> StorageResult<[u8; 32]> {
        let mut state = self.lock()?;
        if let Some(seed) = state.account.ml_dsa_seed {
            return Ok(seed);
        }
        state.ensure_writable()?;
        let mut seed = [0u8; 32];
        getrandom::getrandom(&mut seed)
            .map_err(|e| StorageError::Backend(format!("OS entropy unavailable: {e}")))?;
        state.save_account_for_tx();
        state.account.ml_dsa_seed = Some(seed);
        state.mark_account_dirty();
        Ok(seed)
    }

    /// Return this device's stable 32-byte KeyPackage `d`-slot ID, creating one on first use.
    pub fn get_or_create_primary_kp_slot(&self) -> StorageResult<[u8; 32]> {
        let mut state = self.lock()?;
        if let Some(slot) = state.account.primary_kp_slot {
            return Ok(slot);
        }
        state.ensure_writable()?;
        let mut slot = [0u8; 32];
        getrandom::getrandom(&mut slot)
            .map_err(|e| StorageError::Backend(format!("OS entropy unavailable: {e}")))?;
        state.save_account_for_tx();
        state.account.primary_kp_slot = Some(slot);
        state.mark_account_dirty();
        Ok(slot)
    }

    pub fn handled_welcome_ids(&self) -> StorageResult<Vec<String>> {
        let state = self.lock()?;
        Ok(state.account.handled_welcome_ids.clone())
    }

    pub fn mark_welcome_handled(&self, welcome_id_hex: String) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        if state
            .account
            .handled_welcome_ids
            .iter()
            .any(|id| id.eq_ignore_ascii_case(&welcome_id_hex))
        {
            return Ok(());
        }
        state.save_account_for_tx();
        state.account.handled_welcome_ids.push(welcome_id_hex);
        if state.account.handled_welcome_ids.len() > 2_048 {
            let drain = state.account.handled_welcome_ids.len() - 2_048;
            state.account.handled_welcome_ids.drain(0..drain);
        }
        state.mark_account_dirty();
        Ok(())
    }

    pub fn list_pending_ratchet_tree_welcomes(
        &self,
    ) -> StorageResult<Vec<StoredPendingRatchetTreeWelcome>> {
        let state = self.lock()?;
        Ok(state
            .account
            .pending_ratchet_tree_welcomes
            .values()
            .cloned()
            .collect())
    }

    pub fn get_pending_ratchet_tree_welcome(
        &self,
        welcome_id_hex: &str,
    ) -> StorageResult<Option<StoredPendingRatchetTreeWelcome>> {
        let state = self.lock()?;
        Ok(state
            .account
            .pending_ratchet_tree_welcomes
            .get(&welcome_id_hex.trim().to_ascii_lowercase())
            .cloned())
    }

    pub fn put_pending_ratchet_tree_welcome(
        &self,
        entry: StoredPendingRatchetTreeWelcome,
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        state.save_account_for_tx();
        let key = entry.welcome_id_hex.trim().to_ascii_lowercase();
        state.account.pending_ratchet_tree_welcomes.insert(key, entry);
        state.mark_account_dirty();
        Ok(())
    }

    pub fn remove_pending_ratchet_tree_welcome(
        &self,
        welcome_id_hex: &str,
    ) -> StorageResult<Option<StoredPendingRatchetTreeWelcome>> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let key = welcome_id_hex.trim().to_ascii_lowercase();
        if !state.account.pending_ratchet_tree_welcomes.contains_key(&key) {
            return Ok(None);
        }
        state.save_account_for_tx();
        let removed = state.account.pending_ratchet_tree_welcomes.remove(&key);
        state.mark_account_dirty();
        Ok(removed)
    }

    pub fn get_group_sync_cursors(&self) -> StorageResult<Vec<(String, String, u64)>> {
        self.get_group_sync_cursors_clamped(0)
    }

    /// Return persisted per-`(mls_group_id_hex, relay_url)` sync cursors,
    /// clamping each value to `now_secs + MAX_SYNC_CURSOR_FUTURE_SKEW_SECS`
    /// when `now_secs > 0` so future-skewed cursors can never skip real events.
    pub fn get_group_sync_cursors_clamped(
        &self,
        now_secs: u64,
    ) -> StorageResult<Vec<(String, String, u64)>> {
        let state = self.lock()?;
        Ok(state
            .account
            .group_sync_cursors
            .iter()
            .map(|((gid, relay), ts)| {
                (
                    gid.clone(),
                    relay.clone(),
                    clamp_sync_cursor_timestamp(*ts, now_secs),
                )
            })
            .collect())
    }

    /// Monotonically advance per-`(mls_group_id_hex, relay_url)` high-water cursors.
    pub fn update_group_sync_cursors(
        &self,
        updates: &[(String, String, u64)],
    ) -> StorageResult<bool> {
        self.update_group_sync_cursors_clamped(updates, 0)
    }

    /// Advance per-`(mls_group_id_hex, relay_url)` sync cursors clamped to
    /// `now_secs + MAX_SYNC_CURSOR_FUTURE_SKEW_SECS` (when `now_secs > 0`),
    /// healing any pre-existing persisted cursor above that ceiling back down.
    pub fn update_group_sync_cursors_clamped(
        &self,
        updates: &[(String, String, u64)],
        now_secs: u64,
    ) -> StorageResult<bool> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let ceiling = if now_secs > 0 {
            now_secs.saturating_add(MAX_SYNC_CURSOR_FUTURE_SKEW_SECS)
        } else {
            u64::MAX
        };
        let mut changed = false;

        // First heal any pre-existing future-skewed persisted cursors.
        if now_secs > 0 {
            let poisoned_keys: Vec<(String, String)> = state
                .account
                .group_sync_cursors
                .iter()
                .filter(|&(_, &v)| v > ceiling)
                .map(|(k, _)| k.clone())
                .collect();
            for key in poisoned_keys {
                if !changed {
                    state.save_account_for_tx();
                    changed = true;
                }
                state.account.group_sync_cursors.insert(key, ceiling);
            }
        }

        for (gid, relay, ts) in updates {
            let key = (
                gid.trim().to_ascii_lowercase(),
                relay.trim().trim_end_matches('/').to_ascii_lowercase(),
            );
            if key.0.is_empty() || key.1.is_empty() || *ts == 0 {
                continue;
            }
            let clamped_incoming = (*ts).min(ceiling);
            let current = state.account.group_sync_cursors.get(&key).copied().unwrap_or(0);
            let clamped_current = current.min(ceiling);
            let next = clamped_current.max(clamped_incoming);
            if next != current {
                if !changed {
                    state.save_account_for_tx();
                    changed = true;
                }
                state.account.group_sync_cursors.insert(key, next);
            }
        }
        if changed {
            state.mark_account_dirty();
        }
        Ok(changed)
    }

    pub fn trusted_device_group_id(&self) -> StorageResult<Option<GroupId>> {
        let state = self.lock()?;
        Ok(state
            .account
            .trusted_device_group_id_hex
            .as_deref()
            .and_then(|h| hex::decode(h).ok())
            .filter(|b| !b.is_empty())
            .map(GroupId::new))
    }

    pub fn set_trusted_device_group_id(&self, group_id: Option<&GroupId>) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let next = group_id.map(|g| hex::encode(g.as_slice()));
        if state.account.trusted_device_group_id_hex != next {
            state.save_account_for_tx();
            state.account.trusted_device_group_id_hex = next;
            state.mark_account_dirty();
        }
        Ok(())
    }

    pub fn get_group_last_activity_secs(&self, gid: &GroupId) -> u64 {
        let Ok(state) = self.lock() else {
            return 0;
        };
        state
            .groups
            .get(gid.as_slice())
            .map(|gp| gp.last_group_activity_secs)
            .unwrap_or(0)
    }

    pub fn record_group_activity_secs(&self, gid: &GroupId, now_secs: u64) -> StorageResult<()> {
        if now_secs == 0 {
            return Ok(());
        }
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let key = gid.as_slice().to_vec();
        if let Some(gp) = state.groups.get(&key)
            && gp.last_group_activity_secs >= now_secs
        {
            return Ok(());
        }
        state.save_group_for_tx(&key);
        let gp = state.groups.entry(key.clone()).or_default();
        if now_secs > gp.last_group_activity_secs {
            gp.last_group_activity_secs = now_secs;
            state.mark_group_dirty(&key);
        }
        Ok(())
    }

    pub fn set_pending_fanout_welcomes(
        &self,
        message_id_hex: &str,
        welcomes: Vec<nostrblue_protocol::marmot_types::MarmotOutboundWelcome>,
    ) -> StorageResult<()> {
        let key = message_id_hex.trim().to_ascii_lowercase();
        if key.is_empty() {
            return Ok(());
        }
        let mut state = self.lock()?;
        state.ensure_writable()?;
        state.save_account_for_tx();
        if welcomes.is_empty() {
            state.account.pending_fanout_welcomes.remove(&key);
        } else {
            state.account.pending_fanout_welcomes.insert(key, welcomes);
        }
        state.mark_account_dirty();
        Ok(())
    }

    pub fn peek_pending_fanout_welcomes(
        &self,
        message_id_hex: &str,
    ) -> Vec<nostrblue_protocol::marmot_types::MarmotOutboundWelcome> {
        let key = message_id_hex.trim().to_ascii_lowercase();
        let Ok(state) = self.lock() else {
            return Vec::new();
        };
        state
            .account
            .pending_fanout_welcomes
            .get(&key)
            .cloned()
            .unwrap_or_default()
    }

    pub fn take_pending_fanout_welcomes(
        &self,
        message_id_hex: &str,
    ) -> StorageResult<Vec<nostrblue_protocol::marmot_types::MarmotOutboundWelcome>> {
        let key = message_id_hex.trim().to_ascii_lowercase();
        let mut state = self.lock()?;
        state.ensure_writable()?;
        if let Some(welcomes) = state.account.pending_fanout_welcomes.remove(&key) {
            state.save_account_for_tx();
            state.mark_account_dirty();
            Ok(welcomes)
        } else {
            Ok(Vec::new())
        }
    }

    pub fn get_or_set_secondary_advertised_since(
        &self,
        dg_hex: &str,
        ciphersuite: u16,
        now_secs: u64,
    ) -> StorageResult<u64> {
        let key = (dg_hex.trim().to_ascii_lowercase(), ciphersuite);
        let mut state = self.lock()?;
        if let Some(&since) = state.account.secondary_advertised_since.get(&key) {
            return Ok(since);
        }
        state.ensure_writable()?;
        state.save_account_for_tx();
        state.account.secondary_advertised_since.insert(key, now_secs);
        state.mark_account_dirty();
        Ok(now_secs)
    }

    pub fn clear_secondary_advertised_since(
        &self,
        dg_hex: &str,
        ciphersuite: u16,
    ) -> StorageResult<()> {
        let key = (dg_hex.trim().to_ascii_lowercase(), ciphersuite);
        let mut state = self.lock()?;
        if state.account.secondary_advertised_since.contains_key(&key) {
            state.ensure_writable()?;
            state.save_account_for_tx();
            state.account.secondary_advertised_since.remove(&key);
            state.mark_account_dirty();
        }
        Ok(())
    }

    pub fn get_kp_published_relays(&self, ciphersuite: u16) -> Vec<String> {
        let Ok(state) = self.lock() else {
            return Vec::new();
        };
        state
            .account
            .kp_published_relays
            .get(&ciphersuite)
            .cloned()
            .unwrap_or_default()
    }

    pub fn set_kp_published_relays(
        &self,
        ciphersuite: u16,
        relays: Vec<String>,
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        if state.account.kp_published_relays.get(&ciphersuite) != Some(&relays) {
            state.save_account_for_tx();
            if relays.is_empty() {
                state.account.kp_published_relays.remove(&ciphersuite);
            } else {
                state.account.kp_published_relays.insert(ciphersuite, relays);
            }
            state.mark_account_dirty();
        }
        Ok(())
    }

    pub fn list_group_recoveries(
        &self,
    ) -> StorageResult<Vec<partitions::StoredGroupRecoveryRecord>> {
        let state = self.lock()?;
        Ok(state.account.group_recoveries.clone())
    }

    pub fn upsert_group_recovery(
        &self,
        record: &partitions::StoredGroupRecoveryRecord,
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        state.save_account_for_tx();
        if let Some(existing) = state.account.group_recoveries.iter_mut().find(|r| {
            r.group_id_hex == record.group_id_hex
                && r.role == record.role
                && r.request_id == record.request_id
        }) {
            *existing = record.clone();
        } else {
            state.account.group_recoveries.push(record.clone());
        }
        state.mark_account_dirty();
        Ok(())
    }

    pub fn delete_group_recovery(
        &self,
        group_id_hex: &str,
        role: partitions::StoredGroupRecoveryRole,
        request_id: &[u8; 32],
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let before = state.account.group_recoveries.len();
        state.account.group_recoveries.retain(|r| {
            !(r.group_id_hex == group_id_hex && r.role == role && &r.request_id == request_id)
        });
        if state.account.group_recoveries.len() != before {
            state.save_account_for_tx();
            state.mark_account_dirty();
        }
        Ok(())
    }

    pub fn delete_group_recoveries_for_group_role(
        &self,
        group_id_hex: &str,
        role: partitions::StoredGroupRecoveryRole,
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let before = state.account.group_recoveries.len();
        state
            .account
            .group_recoveries
            .retain(|r| !(r.group_id_hex == group_id_hex && r.role == role));
        if state.account.group_recoveries.len() != before {
            state.save_account_for_tx();
            state.mark_account_dirty();
        }
        Ok(())
    }

    /// Read durable `marmot-app` pending-confirmation projection state for `gid`.
    pub fn get_group_confirmation(&self, gid: &GroupId) -> partitions::StoredGroupConfirmation {
        let Ok(state) = self.lock() else {
            return partitions::StoredGroupConfirmation::default();
        };
        state
            .groups
            .get(gid.as_slice())
            .map(|gp| gp.confirmation.clone())
            .unwrap_or_default()
    }

    /// Apply a [`partitions::GroupConfirmationProjection`] transition onto `gid`'s
    /// partition. Returns `true` iff the host should clear local archive standing
    /// (consented rejoin).
    pub fn apply_group_confirmation(
        &self,
        gid: &GroupId,
        projection: partitions::GroupConfirmationProjection,
    ) -> StorageResult<bool> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let key = gid.as_slice().to_vec();
        state.save_group_for_tx(&key);
        let gp = state.groups.entry(key.clone()).or_default();
        let before = gp.confirmation.clone();
        let should_unarchive = gp.confirmation.apply_confirmation_state(projection);
        if gp.confirmation != before {
            state.mark_group_dirty(&key);
        }
        Ok(should_unarchive)
    }

    /// Persist a local invitation acceptance (`true`) or decline (`false`)
    /// decision keyed by `InvitationAdmission::generation`.
    pub fn set_invitation_generation_decision(
        &self,
        generation: [u8; 32],
        accepted: bool,
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        if state
            .account
            .confirmed_invitation_generations
            .get(&generation)
            != Some(&accepted)
        {
            state.save_account_for_tx();
            state
                .account
                .confirmed_invitation_generations
                .insert(generation, accepted);
            state.mark_account_dirty();
        }
        Ok(())
    }

    /// Look up a previously recorded local invitation decision for `generation`.
    pub fn get_invitation_generation_decision(&self, generation: &[u8; 32]) -> Option<bool> {
        let state = self.lock().ok()?;
        state
            .account
            .confirmed_invitation_generations
            .get(generation)
            .copied()
    }

    /// Returns `true` iff `successor_gid` has a recorded `ReInit` lineage edge
    /// whose predecessor group exists locally and is already accepted
    /// (`!pending_confirmation`).
    pub fn is_predecessor_accepted_for_reinit(&self, successor_gid: &GroupId) -> bool {
        let Ok(state) = self.lock() else {
            return false;
        };
        let Some(edge) = state
            .account
            .reinit_lineage
            .iter()
            .find(|edge| &edge.successor_group_id == successor_gid)
        else {
            return false;
        };
        state
            .groups
            .get(edge.predecessor_group_id.as_slice())
            .is_some_and(|pred| pred.group.is_some() && !pred.confirmation.is_unaccepted())
    }

    pub fn store_received_sibling_key_packages(
        &self,
        from_slot_hex: &str,
        items: Vec<StoredSiblingKeyPackage>,
        now_secs: u64,
    ) -> StorageResult<usize> {
        let slot_key = from_slot_hex.trim().to_ascii_lowercase();
        if slot_key.is_empty() || items.is_empty() {
            return Ok(0);
        }
        let mut state = self.lock()?;
        state.ensure_writable()?;
        state.save_account_for_tx();
        let entry = state
            .account
            .received_sibling_key_packages
            .entry(slot_key)
            .or_default();
        entry.retain(|kp| kp.not_after > now_secs);
        let mut added = 0usize;
        for item in items {
            if item.not_after <= now_secs {
                continue;
            }
            if !entry.iter().any(|e| e.kp_ref_hex == item.kp_ref_hex) {
                entry.push(item);
                added += 1;
            }
        }
        if entry.len() > 100 {
            let excess = entry.len() - 100;
            entry.drain(0..excess);
        }
        if added > 0 {
            state.mark_account_dirty();
        }
        Ok(added)
    }

    /// Pop at most one unexpired received private KeyPackage per sibling slot
    /// matching `ciphersuite` so `AddOwnAccountDevices` can add linked siblings.
    pub fn take_received_sibling_key_packages_for_ciphersuite(
        &self,
        ciphersuite: u16,
        now_secs: u64,
    ) -> StorageResult<Vec<(String, StoredSiblingKeyPackage)>> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let mut out = Vec::new();
        let mut mutated = false;
        let slots: Vec<String> = state
            .account
            .received_sibling_key_packages
            .keys()
            .cloned()
            .collect();
        let needs_mutation = state
            .account
            .received_sibling_key_packages
            .values()
            .any(|list| {
                list.iter()
                    .any(|kp| kp.not_after <= now_secs || kp.ciphersuite == ciphersuite)
            });
        if !needs_mutation {
            return Ok(out);
        }
        state.save_account_for_tx();
        for slot in slots {
            if let Some(list) = state.account.received_sibling_key_packages.get_mut(&slot) {
                let before_len = list.len();
                list.retain(|kp| kp.not_after > now_secs);
                if list.len() != before_len {
                    mutated = true;
                }
                if let Some(pos) = list.iter().position(|kp| kp.ciphersuite == ciphersuite) {
                    mutated = true;
                    let chosen = list.remove(pos);
                    out.push((slot, chosen));
                }
            }
        }
        if mutated {
            state
                .account
                .received_sibling_key_packages
                .retain(|_, list| !list.is_empty());
            state.mark_account_dirty();
        }
        Ok(out)
    }

    /// Put unconsumed sibling KeyPackages back if staging `AddOwnAccountDevices`
    /// fails or skips them.
    pub fn restore_received_sibling_key_packages(
        &self,
        items: Vec<(String, StoredSiblingKeyPackage)>,
        now_secs: u64,
    ) -> StorageResult<()> {
        for (slot, item) in items {
            let _ = self.store_received_sibling_key_packages(&slot, vec![item], now_secs)?;
        }
        Ok(())
    }

    pub fn list_stashed_sibling_welcomes(&self) -> StorageResult<Vec<StoredStashedSiblingWelcome>> {
        let state = self.lock()?;
        let mut out: Vec<StoredStashedSiblingWelcome> = state
            .account
            .stashed_sibling_welcomes
            .values()
            .cloned()
            .collect();
        out.sort_by(|a, b| {
            (a.received_at, a.created_at, &a.message_id_hex).cmp(&(
                b.received_at,
                b.created_at,
                &b.message_id_hex,
            ))
        });
        Ok(out)
    }

    pub fn get_stashed_sibling_welcome(
        &self,
        message_id_hex: &str,
    ) -> StorageResult<Option<StoredStashedSiblingWelcome>> {
        let state = self.lock()?;
        Ok(state
            .account
            .stashed_sibling_welcomes
            .get(&message_id_hex.trim().to_ascii_lowercase())
            .cloned())
    }

    pub fn put_stashed_sibling_welcome(
        &self,
        entry: StoredStashedSiblingWelcome,
    ) -> StorageResult<bool> {
        const MAX_STASHED_SIBLING_WELCOMES: usize = 64;
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let key = entry.message_id_hex.trim().to_ascii_lowercase();
        if !state.account.stashed_sibling_welcomes.contains_key(&key)
            && state.account.stashed_sibling_welcomes.len() >= MAX_STASHED_SIBLING_WELCOMES
        {
            let oldest_held = state
                .account
                .stashed_sibling_welcomes
                .values()
                .filter(|v| v.held_group_id_hex.is_some())
                .min_by(|a, b| {
                    (a.received_at, a.created_at, &a.message_id_hex).cmp(&(
                        b.received_at,
                        b.created_at,
                        &b.message_id_hex,
                    ))
                })
                .map(|v| v.message_id_hex.clone());
            let Some(evict_key) = oldest_held else {
                return Ok(false);
            };
            state.save_account_for_tx();
            state.account.stashed_sibling_welcomes.remove(&evict_key);
        } else {
            state.save_account_for_tx();
        }
        let mut normalized = entry;
        normalized.message_id_hex = key.clone();
        state
            .account
            .stashed_sibling_welcomes
            .insert(key, normalized);
        state.mark_account_dirty();
        Ok(true)
    }

    pub fn remove_stashed_sibling_welcome(&self, message_id_hex: &str) -> StorageResult<bool> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let key = message_id_hex.trim().to_ascii_lowercase();
        if !state.account.stashed_sibling_welcomes.contains_key(&key) {
            return Ok(false);
        }
        state.save_account_for_tx();
        state.account.stashed_sibling_welcomes.remove(&key);
        state.mark_account_dirty();
        Ok(true)
    }

    // -----------------------------------------------------------------------
    // Durable staged external ratchet-tree (`0xF2E1`) invite welcomes
    // -----------------------------------------------------------------------

    pub fn put_staged_external_invite_welcomes(
        &self,
        pending_ref: u64,
        welcomes: Vec<cgka_traits::engine::OutboundWelcome>,
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        state.save_account_for_tx();
        state
            .account
            .staged_external_invite_welcomes
            .insert(pending_ref, welcomes);
        state.mark_account_dirty();
        Ok(())
    }

    pub fn take_staged_external_invite_welcomes(
        &self,
        pending_ref: u64,
    ) -> StorageResult<Option<Vec<cgka_traits::engine::OutboundWelcome>>> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        if !state
            .account
            .staged_external_invite_welcomes
            .contains_key(&pending_ref)
        {
            return Ok(None);
        }
        state.save_account_for_tx();
        let welcomes = state
            .account
            .staged_external_invite_welcomes
            .remove(&pending_ref);
        state.mark_account_dirty();
        Ok(welcomes)
    }

    pub fn remove_staged_external_invite_welcomes(&self, pending_ref: u64) -> StorageResult<()> {
        let _ = self.take_staged_external_invite_welcomes(pending_ref)?;
        Ok(())
    }

    pub fn has_staged_external_invite_welcomes(&self) -> bool {
        self.lock()
            .map(|s| !s.account.staged_external_invite_welcomes.is_empty())
            .unwrap_or(false)
    }

    // -----------------------------------------------------------------------
    // Pre-compromise `0x8011` peer post-quantum identity key pinning & alerts
    // -----------------------------------------------------------------------

    /// Record a scan of `group_id_hex`'s non-self leaves, pinning first-contact
    /// peers and updating conflict/downgrade alerts. Returns `true` when the
    /// user-visible (non-dismissed) alert set changed.
    pub fn record_group_pq_keys(
        &self,
        group_id_hex: &str,
        leaves: &[partitions::StoredGroupLeafPqKey],
        is_join: bool,
        now_secs: u64,
    ) -> StorageResult<bool> {
        use nostrblue_protocol::marmot_types::PeerPqKeyAlertSource;
        const PEER_PQ_KEY_ALERT_CAP: usize = 1024;

        let group = group_id_hex.trim().to_ascii_lowercase();
        let mut state = self.lock()?;
        state.ensure_writable()?;
        state.save_account_for_tx();

        let was_scanned = state.account.group_pq_key_scanned.contains(&group);
        let first_scan = !is_join && !was_scanned;
        state.account.group_pq_key_scanned.insert(group.clone());

        let old_baselines: HashMap<u32, partitions::StoredGroupLeafPqKey> = state
            .account
            .group_leaf_pq_keys
            .get(&group)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(|l| (l.leaf_index, l))
            .collect();

        // Pin first contact across all leaves in this scan before checking conflicts
        // so leaf ordering never causes a false mismatch on multi-device peers.
        let mut newly_seen_accounts: BTreeMap<String, BTreeSet<[u8; 32]>> = BTreeMap::new();
        for leaf in leaves {
            let acc = leaf.account_id_hex.trim().to_ascii_lowercase();
            let entry = newly_seen_accounts.entry(acc).or_default();
            if let Some(h) = leaf.pq_key_hash {
                entry.insert(h);
            }
        }
        for (acc, hashes) in &newly_seen_accounts {
            if !hashes.is_empty()
                && state
                    .account
                    .peer_pq_key_pins
                    .get(acc)
                    .is_none_or(|pins| pins.is_empty())
            {
                let pin_list = state.account.peer_pq_key_pins.entry(acc.clone()).or_default();
                for h in hashes {
                    pin_list.push(partitions::StoredPeerPqPin {
                        pq_key_hash: *h,
                        pinned_at: now_secs,
                        superseded: false,
                    });
                }
            }
        }

        let source = if is_join {
            PeerPqKeyAlertSource::Welcome
        } else {
            PeerPqKeyAlertSource::Commit
        };

        let mut next_baselines: BTreeMap<u32, partitions::StoredGroupLeafPqKey> = old_baselines
            .iter()
            .map(|(idx, b)| {
                let mut unheld = b.clone();
                unheld.held = false;
                (*idx, unheld)
            })
            .collect();
        let mut conflicts: BTreeMap<(String, Option<[u8; 32]>), u32> = BTreeMap::new();
        let mut superseded_moves: Vec<(String, [u8; 32], [u8; 32])> = Vec::new();

        for leaf in leaves {
            let acc = leaf.account_id_hex.trim().to_ascii_lowercase();
            let pins: BTreeSet<[u8; 32]> = state
                .account
                .peer_pq_key_pins
                .get(&acc)
                .map(|v| v.iter().map(|p| p.pq_key_hash).collect())
                .unwrap_or_default();
            let baseline = old_baselines.get(&leaf.leaf_index);
            let continues = baseline.is_some_and(|was| {
                was.account_id_hex == acc
                    && if was.held {
                        was.incarnation_epoch == leaf.incarnation_epoch
                    } else {
                        was.incarnation_epoch == leaf.incarnation_epoch
                            && was.signature_key_hash == leaf.signature_key_hash
                    }
            });
            let downgraded = match leaf.pq_key_hash {
                None if !first_scan && !pins.is_empty() => {
                    if !is_join && continues {
                        baseline.is_some_and(|was| was.pq_key_hash.is_some() || was.downgraded)
                    } else {
                        true
                    }
                }
                _ => false,
            };
            let mismatch = leaf
                .pq_key_hash
                .is_some_and(|seen| !pins.is_empty() && !pins.contains(&seen));

            if continues
                && let (Some(was), Some(seen)) =
                    (baseline.and_then(|b| b.pq_key_hash), leaf.pq_key_hash)
                && was != seen
                && pins.contains(&seen)
                && pins.contains(&was)
            {
                superseded_moves.push((acc.clone(), was, seen));
            }
            if mismatch || downgraded {
                conflicts
                    .entry((acc.clone(), leaf.pq_key_hash))
                    .or_insert(leaf.leaf_index);
            }
            if downgraded && baseline.is_some() && !continues {
                continue;
            }
            next_baselines.insert(
                leaf.leaf_index,
                partitions::StoredGroupLeafPqKey {
                    leaf_index: leaf.leaf_index,
                    account_id_hex: acc,
                    pq_key_hash: leaf.pq_key_hash,
                    downgraded,
                    incarnation_epoch: leaf.incarnation_epoch,
                    held: true,
                    signature_key_hash: leaf.signature_key_hash,
                },
            );
        }

        state
            .account
            .group_leaf_pq_keys
            .insert(group.clone(), next_baselines.into_values().collect());

        for (acc, was, seen) in superseded_moves {
            if let Some(pins) = state.account.peer_pq_key_pins.get_mut(&acc) {
                for p in pins.iter_mut() {
                    if p.pq_key_hash == was {
                        p.superseded = true;
                    } else if p.pq_key_hash == seen {
                        p.superseded = false;
                    }
                }
            }
        }
        Self::retire_superseded_pq_pins(&mut state.account);

        let mut visible_changed = false;
        let existing_keys: HashMap<(String, Option<[u8; 32]>), bool> = state
            .account
            .peer_pq_key_alerts
            .iter()
            .filter(|a| a.group_id_hex.as_deref() == Some(group.as_str()))
            .map(|a| ((a.account_id_hex.clone(), a.observed_pq_key_hash), a.dismissed))
            .collect();

        state.account.peer_pq_key_alerts.retain(|a| {
            if a.group_id_hex.as_deref() != Some(group.as_str()) {
                return true;
            }
            let keep = conflicts.contains_key(&(a.account_id_hex.clone(), a.observed_pq_key_hash));
            if !keep && !a.dismissed {
                visible_changed = true;
            }
            keep
        });

        for ((acc, observed), leaf_index) in conflicts {
            if existing_keys.contains_key(&(acc.clone(), observed)) {
                continue;
            }
            let pinned_latest = state
                .account
                .peer_pq_key_pins
                .get(&acc)
                .and_then(|v| v.last())
                .map(|p| p.pq_key_hash);
            state.account.peer_pq_key_alerts.push(partitions::StoredPeerPqKeyAlert {
                account_id_hex: acc,
                observed_pq_key_hash: observed,
                pinned_pq_key_hash: pinned_latest,
                group_id_hex: Some(group.clone()),
                leaf_index: Some(leaf_index),
                source,
                first_seen_at: now_secs,
                dismissed: false,
            });
            visible_changed = true;
        }

        if state.account.peer_pq_key_alerts.len() > PEER_PQ_KEY_ALERT_CAP {
            // Trim dismissed alerts first, then oldest.
            state.account.peer_pq_key_alerts.sort_by_key(|a| (!a.dismissed, a.first_seen_at));
            let excess = state.account.peer_pq_key_alerts.len() - PEER_PQ_KEY_ALERT_CAP;
            state.account.peer_pq_key_alerts.drain(0..excess);
        }

        state.mark_account_dirty();
        Ok(visible_changed)
    }

    fn retire_superseded_pq_pins(account: &mut partitions::AccountPartition) {
        let mut live_hashes_by_acc: HashMap<String, BTreeSet<[u8; 32]>> = HashMap::new();
        for leaves in account.group_leaf_pq_keys.values() {
            for leaf in leaves {
                if leaf.held
                    && let Some(h) = leaf.pq_key_hash
                {
                    live_hashes_by_acc
                        .entry(leaf.account_id_hex.clone())
                        .or_default()
                        .insert(h);
                }
            }
        }
        for (acc, pins) in account.peer_pq_key_pins.iter_mut() {
            let live = live_hashes_by_acc.get(acc);
            pins.retain(|p| {
                !p.superseded || live.is_some_and(|set| set.contains(&p.pq_key_hash))
            });
        }
        account.peer_pq_key_pins.retain(|_, pins| !pins.is_empty());
    }

    /// Check selected outbound peer KeyPackages against `0x8011` pins (mirroring
    /// MDK `storage-sqlite::check_key_package_pq_keys`):
    /// - First-contact peers carrying `0x8011` are pinned across all their keys
    ///   in this selection before evaluating conflicts.
    /// - A KeyPackage whose key is outside its account's pinned set, or that
    ///   lacks `0x8011` while pinned, is refused (`accepted[i] == false`).
    /// - Refused keys raise `PeerPqKeyAlertSource::KeyPackage` alerts; a missing
    ///   `0x8011` raises an alert only when the account has no accepted package.
    /// - Returns `(accepted_per_package, visible_alerts_changed)`.
    pub fn check_key_package_pq_keys(
        &self,
        packages: &[(String, Option<[u8; 32]>)],
        now_secs: u64,
    ) -> StorageResult<(Vec<bool>, bool)> {
        use nostrblue_protocol::marmot_types::PeerPqKeyAlertSource;
        const PEER_PQ_KEY_ALERT_CAP: usize = 1024;

        if packages.is_empty() {
            return Ok((Vec::new(), false));
        }

        let mut state = self.lock()?;
        state.ensure_writable()?;
        state.save_account_for_tx();

        // Pin first contact across all packages in this batch before checking.
        let mut newly_seen_accounts: BTreeMap<String, BTreeSet<[u8; 32]>> = BTreeMap::new();
        for (account, hash) in packages {
            let acc = account.trim().to_ascii_lowercase();
            let entry = newly_seen_accounts.entry(acc).or_default();
            if let Some(h) = hash {
                entry.insert(*h);
            }
        }
        let mut account_dirty = false;
        for (acc, hashes) in &newly_seen_accounts {
            if !hashes.is_empty()
                && state
                    .account
                    .peer_pq_key_pins
                    .get(acc)
                    .is_none_or(|pins| pins.is_empty())
            {
                let pin_list = state.account.peer_pq_key_pins.entry(acc.clone()).or_default();
                for h in hashes {
                    pin_list.push(partitions::StoredPeerPqPin {
                        pq_key_hash: *h,
                        pinned_at: now_secs,
                        superseded: false,
                    });
                }
                account_dirty = true;
            }
        }

        let accepted: Vec<bool> = packages
            .iter()
            .map(|(account, hash)| {
                let acc = account.trim().to_ascii_lowercase();
                let Some(pins) = state.account.peer_pq_key_pins.get(&acc) else {
                    return true;
                };
                if pins.is_empty() {
                    return true;
                }
                match hash {
                    Some(h) => pins.iter().any(|p| p.pq_key_hash == *h),
                    None => false,
                }
            })
            .collect();

        let usable: BTreeSet<String> = packages
            .iter()
            .zip(&accepted)
            .filter(|(_, ok)| **ok)
            .map(|((account, _), _)| account.trim().to_ascii_lowercase())
            .collect();

        let mut alerted: BTreeSet<String> = BTreeSet::new();
        let mut visible_changed = false;

        for ((account, hash), ok) in packages.iter().zip(&accepted) {
            let acc = account.trim().to_ascii_lowercase();
            if !*ok && (hash.is_some() || !usable.contains(&acc)) {
                alerted.insert(acc.clone());
                let exists = state.account.peer_pq_key_alerts.iter().any(|a| {
                    a.account_id_hex == acc
                        && a.group_id_hex.is_none()
                        && a.observed_pq_key_hash == *hash
                });
                if !exists {
                    let pinned_latest = state
                        .account
                        .peer_pq_key_pins
                        .get(&acc)
                        .and_then(|v| v.last())
                        .map(|p| p.pq_key_hash);
                    state.account.peer_pq_key_alerts.push(
                        partitions::StoredPeerPqKeyAlert {
                            account_id_hex: acc,
                            observed_pq_key_hash: *hash,
                            pinned_pq_key_hash: pinned_latest,
                            group_id_hex: None,
                            leaf_index: None,
                            source: PeerPqKeyAlertSource::KeyPackage,
                            first_seen_at: now_secs,
                            dismissed: false,
                        },
                    );
                    visible_changed = true;
                    account_dirty = true;
                }
            }
        }

        for acc in newly_seen_accounts.keys() {
            let clear_all = !alerted.contains(acc);
            if !clear_all && !usable.contains(acc) {
                continue;
            }
            let before_len = state.account.peer_pq_key_alerts.len();
            state.account.peer_pq_key_alerts.retain(|a| {
                let matches = a.account_id_hex == *acc
                    && a.group_id_hex.is_none()
                    && (clear_all || a.observed_pq_key_hash.is_none());
                if matches && !a.dismissed {
                    visible_changed = true;
                }
                !matches
            });
            if state.account.peer_pq_key_alerts.len() != before_len {
                account_dirty = true;
            }
        }

        if state.account.peer_pq_key_alerts.len() > PEER_PQ_KEY_ALERT_CAP {
            state
                .account
                .peer_pq_key_alerts
                .sort_by_key(|a| (!a.dismissed, a.first_seen_at));
            let excess = state.account.peer_pq_key_alerts.len() - PEER_PQ_KEY_ALERT_CAP;
            state.account.peer_pq_key_alerts.drain(0..excess);
            account_dirty = true;
        }

        if account_dirty {
            state.mark_account_dirty();
        }
        Ok((accepted, visible_changed))
    }

    /// Read-only conflict check against pinned peer `0x8011` keys, used to
    /// refuse accepting a pending invitation while any peer leaf conflicts.
    #[allow(clippy::type_complexity)]
    pub fn pq_key_conflicts_for_leaves(
        &self,
        leaves: &[partitions::StoredGroupLeafPqKey],
    ) -> StorageResult<Vec<(String, Option<[u8; 32]>, u32)>> {
        let state = self.lock()?;
        let mut out = Vec::new();
        for leaf in leaves {
            let acc = leaf.account_id_hex.trim().to_ascii_lowercase();
            let Some(pins) = state.account.peer_pq_key_pins.get(&acc) else {
                continue;
            };
            if pins.is_empty() {
                continue;
            }
            let conflict = match leaf.pq_key_hash {
                Some(h) => !pins.iter().any(|p| p.pq_key_hash == h),
                None => true,
            };
            if conflict {
                out.push((acc, leaf.pq_key_hash, leaf.leaf_index));
            }
        }
        Ok(out)
    }

    /// Drop scanned leaves and alerts for a group that became terminal
    /// (left, removed, disbanded, or replaced by ReInit).
    pub fn forget_group_pq_keys(&self, group_id_hex: &str) -> StorageResult<bool> {
        let group = group_id_hex.trim().to_ascii_lowercase();
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let had_leaves = state.account.group_leaf_pq_keys.contains_key(&group);
        let had_scan = state.account.group_pq_key_scanned.contains(&group);
        let had_alerts = state
            .account
            .peer_pq_key_alerts
            .iter()
            .any(|a| a.group_id_hex.as_deref() == Some(group.as_str()));
        if !had_leaves && !had_scan && !had_alerts {
            return Ok(false);
        }
        state.save_account_for_tx();
        state.account.group_leaf_pq_keys.remove(&group);
        state.account.group_pq_key_scanned.remove(&group);
        let mut visible_changed = false;
        state.account.peer_pq_key_alerts.retain(|a| {
            let matches = a.group_id_hex.as_deref() == Some(group.as_str());
            if matches && !a.dismissed {
                visible_changed = true;
            }
            !matches
        });
        Self::retire_superseded_pq_pins(&mut state.account);
        state.mark_account_dirty();
        Ok(visible_changed)
    }

    /// Return all non-dismissed peer `0x8011` PQ key alerts ordered oldest-first.
    pub fn list_peer_pq_key_alerts(
        &self,
    ) -> StorageResult<Vec<nostrblue_protocol::marmot_types::MarmotPeerPqKeyAlert>> {
        let state = self.lock()?;
        let mut out: Vec<nostrblue_protocol::marmot_types::MarmotPeerPqKeyAlert> = state
            .account
            .peer_pq_key_alerts
            .iter()
            .filter(|a| !a.dismissed)
            .map(|a| {
                let latest_pin = state
                    .account
                    .peer_pq_key_pins
                    .get(&a.account_id_hex)
                    .and_then(|v| v.last())
                    .map(|p| hex::encode(p.pq_key_hash))
                    .or_else(|| a.pinned_pq_key_hash.map(hex::encode));
                nostrblue_protocol::marmot_types::MarmotPeerPqKeyAlert {
                    account_id_hex: a.account_id_hex.clone(),
                    observed_pq_key_hash_hex: a.observed_pq_key_hash.map(hex::encode),
                    pinned_pq_key_hash_hex: latest_pin,
                    group_id_hex: a.group_id_hex.clone(),
                    leaf_index: a.leaf_index,
                    source: a.source,
                    first_seen_at: a.first_seen_at,
                }
            })
            .collect();
        out.sort_by_key(|a| a.first_seen_at);
        Ok(out)
    }

    /// Confirm an observed peer `0x8011` key hash (adding it to the account's
    /// pinned set, or clearing pins when `observed_hash` is `None`) and clear
    /// matching alerts.
    pub fn confirm_peer_pq_key(
        &self,
        account_id_hex: &str,
        observed_hash: Option<[u8; 32]>,
        now_secs: u64,
    ) -> StorageResult<bool> {
        let acc = account_id_hex.trim().to_ascii_lowercase();
        let mut state = self.lock()?;
        state.ensure_writable()?;
        state.save_account_for_tx();
        match observed_hash {
            Some(hash) => {
                let pins = state.account.peer_pq_key_pins.entry(acc.clone()).or_default();
                for existing in pins.iter_mut() {
                    if existing.pq_key_hash != hash {
                        existing.superseded = true;
                    }
                }
                if let Some(existing) = pins.iter_mut().find(|p| p.pq_key_hash == hash) {
                    existing.superseded = false;
                } else {
                    pins.push(partitions::StoredPeerPqPin {
                        pq_key_hash: hash,
                        pinned_at: now_secs,
                        superseded: false,
                    });
                }
                Self::retire_superseded_pq_pins(&mut state.account);
            }
            None => {
                state.account.peer_pq_key_pins.remove(&acc);
            }
        }
        let before = state.account.peer_pq_key_alerts.len();
        state.account.peer_pq_key_alerts.retain(|a| {
            !(a.account_id_hex == acc
                && (observed_hash.is_none() || a.observed_pq_key_hash == observed_hash))
        });
        state.mark_account_dirty();
        Ok(state.account.peer_pq_key_alerts.len() != before || observed_hash.is_some())
    }

    /// Hide alerts for `observed_hash` on `account_id_hex` while keeping pins intact.
    pub fn dismiss_peer_pq_key_alert(
        &self,
        account_id_hex: &str,
        observed_hash: Option<[u8; 32]>,
    ) -> StorageResult<bool> {
        let acc = account_id_hex.trim().to_ascii_lowercase();
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let mut changed = false;
        for alert in &mut state.account.peer_pq_key_alerts {
            if alert.account_id_hex == acc
                && alert.observed_pq_key_hash == observed_hash
                && !alert.dismissed
            {
                changed = true;
            }
        }
        if !changed {
            return Ok(false);
        }
        state.save_account_for_tx();
        for alert in &mut state.account.peer_pq_key_alerts {
            if alert.account_id_hex == acc && alert.observed_pq_key_hash == observed_hash {
                alert.dismissed = true;
            }
        }
        state.mark_account_dirty();
        Ok(true)
    }

    /// Return pinned `0x8011` key hashes for `account_id_hex` (useful in tests/UI).
    pub fn peer_pq_key_pins(&self, account_id_hex: &str) -> StorageResult<Vec<[u8; 32]>> {
        let acc = account_id_hex.trim().to_ascii_lowercase();
        let state = self.lock()?;
        Ok(state
            .account
            .peer_pq_key_pins
            .get(&acc)
            .map(|pins| pins.iter().map(|p| p.pq_key_hash).collect())
            .unwrap_or_default())
    }

    /// Drain dirty partition ops ready for encrypted commit to SQLite (Native)
    /// or IndexedDB `STORE_BLOBS` (Web WASM).
    ///
    /// Dirty flags are cleared only after every partition encodes cleanly; if
    /// external persistence later fails, callers MUST invoke
    /// [`Self::restore_dirty_from_ops`] so unpersisted state is re-exported on
    /// the next commit.
    pub fn take_dirty_partition_ops(&self) -> StorageResult<Vec<StoragePartitionOp>> {
        let mut state = self.lock()?;
        if !state.tx_stack.is_empty() {
            return Ok(Vec::new());
        }
        if !state.dirty_account
            && state.dirty_groups.is_empty()
            && state.deleted_groups.is_empty()
            && state.dirty_group_anchors.is_empty()
            && state.deleted_group_anchors.is_empty()
        {
            return Ok(Vec::new());
        }
        let next_seq = state.export_seq.wrapping_add(1).max(1);
        let mut ops = Vec::new();
        if state.dirty_account {
            let bytes = encode_partition(&state.account)?;
            ops.push(StoragePartitionOp::PutAccount {
                bytes_b64: BASE64_STANDARD.encode(&bytes),
                export_seq: next_seq,
            });
        }
        for gid in &state.dirty_groups {
            if let Some(partition) = state.groups.get(gid) {
                let bytes = encode_partition(partition)?;
                ops.push(StoragePartitionOp::PutGroup {
                    group_id_hex: hex::encode(gid),
                    bytes_b64: BASE64_STANDARD.encode(&bytes),
                    export_seq: next_seq,
                });
            }
        }
        for gid in &state.deleted_groups {
            if !state.groups.contains_key(gid) {
                ops.push(StoragePartitionOp::DeleteGroup {
                    group_id_hex: hex::encode(gid),
                    export_seq: next_seq,
                });
            }
        }
        for gid in &state.dirty_group_anchors {
            if let Some(anchors) = state.group_anchors.get(gid) {
                let bytes = encode_partition(anchors)?;
                ops.push(StoragePartitionOp::PutGroupAnchors {
                    group_id_hex: hex::encode(gid),
                    bytes_b64: BASE64_STANDARD.encode(&bytes),
                    export_seq: next_seq,
                });
            }
        }
        for gid in &state.deleted_group_anchors {
            if !state.group_anchors.contains_key(gid) {
                ops.push(StoragePartitionOp::DeleteGroupAnchors {
                    group_id_hex: hex::encode(gid),
                    export_seq: next_seq,
                });
            }
        }
        if !ops.is_empty() {
            state.export_seq = next_seq;
        }
        state.dirty_account = false;
        state.dirty_groups.clear();
        state.deleted_groups.clear();
        state.dirty_group_anchors.clear();
        state.deleted_group_anchors.clear();
        Ok(ops)
    }

    /// Persist a newly adopted `0x8011` account ML-DSA-44 seed (`kind 478`).
    pub fn set_ml_dsa_seed(&self, seed: [u8; 32]) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        state.save_account_for_tx();
        state.account.ml_dsa_seed = Some(seed);
        state.mark_account_dirty();
        Ok(())
    }

    pub fn pq_seed_state(&self) -> StorageResult<partitions::StoredPqSeedState> {
        let state = self.lock()?;
        Ok(state.account.pq_seed_state.clone())
    }

    pub fn update_pq_seed_state<F, R>(&self, f: F) -> StorageResult<R>
    where
        F: FnOnce(&mut partitions::StoredPqSeedState) -> R,
    {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        state.save_account_for_tx();
        let res = f(&mut state.account.pq_seed_state);
        state.mark_account_dirty();
        Ok(res)
    }

    pub fn with_small_state_mut<F, R>(&self, f: F) -> StorageResult<R>
    where
        F: FnOnce(
            &mut BTreeMap<(String, String), partitions::StoredSmallStateItem>,
            &mut BTreeMap<(String, String), partitions::StoredSmallStateInviteDecision>,
            &mut partitions::StoredSmallStateSchedule,
        ) -> R,
    {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        state.save_account_for_tx();
        let acct = &mut state.account;
        let res = f(
            &mut acct.small_state_items,
            &mut acct.small_state_invites,
            &mut acct.small_state_schedule,
        );
        state.mark_account_dirty();
        Ok(res)
    }

    pub fn with_sign_in_state_mut<F, R>(&self, f: F) -> StorageResult<R>
    where
        F: FnOnce(
            &mut bool,
            &mut BTreeMap<String, partitions::StoredUnrecognizedSignIn>,
            &mut Vec<partitions::StoredCompromiseWarning>,
        ) -> R,
    {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        state.save_account_for_tx();
        let acct = &mut state.account;
        let res = f(
            &mut acct.sign_in_baseline_taken,
            &mut acct.unrecognized_sign_ins,
            &mut acct.compromise_warnings,
        );
        state.mark_account_dirty();
        Ok(res)
    }

    pub fn sign_in_alerts_raw(
        &self,
    ) -> StorageResult<(
        Vec<partitions::StoredUnrecognizedSignIn>,
        Vec<partitions::StoredCompromiseWarning>,
    )> {
        let state = self.lock()?;
        Ok((
            state.account.unrecognized_sign_ins.values().cloned().collect(),
            state.account.compromise_warnings.clone(),
        ))
    }

    pub fn local_push_v2_config(&self) -> StorageResult<Option<partitions::StoredLocalPushConfigV2>> {
        let state = self.lock()?;
        Ok(state.account.local_push_v2_config.clone())
    }

    pub fn set_local_push_v2_config(
        &self,
        cfg: Option<partitions::StoredLocalPushConfigV2>,
    ) -> StorageResult<()> {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        state.save_account_for_tx();
        state.account.local_push_v2_config = cfg;
        state.mark_account_dirty();
        Ok(())
    }

    #[allow(clippy::type_complexity)]
    pub fn with_group_push_v2_mut<F, R>(&self, group_id: &GroupId, f: F) -> StorageResult<R>
    where
        F: FnOnce(
            &mut BTreeMap<(String, u32, String, String), partitions::StoredPushTokenRecordV2>,
            &mut BTreeMap<(String, u32, String, String), partitions::StoredPushTokenTombstoneV2>,
            &mut Option<(String, String)>,
        ) -> R,
    {
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let gid_bytes = group_id.as_slice().to_vec();
        state.save_group_for_tx(&gid_bytes);
        let partition = state.groups.entry(gid_bytes.clone()).or_default();
        let res = f(
            &mut partition.push_v2_tokens,
            &mut partition.push_v2_tombstones,
            &mut partition.push_v2_own_announced_binding,
        );
        state.mark_group_dirty(&gid_bytes);
        Ok(res)
    }

    #[allow(clippy::type_complexity)]
    pub fn list_group_push_v2_tokens(
        &self,
        group_id: &GroupId,
    ) -> StorageResult<(
        Vec<partitions::StoredPushTokenRecordV2>,
        Vec<partitions::StoredPushTokenTombstoneV2>,
        Option<(String, String)>,
    )> {
        let state = self.lock()?;
        let Some(p) = state.groups.get(group_id.as_slice()) else {
            return Ok((Vec::new(), Vec::new(), None));
        };
        Ok((
            p.push_v2_tokens.values().cloned().collect(),
            p.push_v2_tombstones.values().cloned().collect(),
            p.push_v2_own_announced_binding.clone(),
        ))
    }

    /// Re-mark partitions dirty after an external `commit_partition_ops` write
    /// failure so unpersisted mutations are never lost on subsequent commits.
    pub fn restore_dirty_from_ops(&self, ops: &[StoragePartitionOp]) -> StorageResult<()> {
        if ops.is_empty() {
            return Ok(());
        }
        let mut state = self.lock()?;
        for op in ops {
            match op {
                StoragePartitionOp::PutAccount { .. } => {
                    state.mark_account_dirty();
                }
                StoragePartitionOp::PutGroup { group_id_hex, .. } => {
                    if let Ok(gid) = hex::decode(group_id_hex)
                        && state.groups.contains_key(&gid)
                    {
                        state.mark_group_dirty(&gid);
                    }
                }
                StoragePartitionOp::DeleteGroup { group_id_hex, .. } => {
                    if let Ok(gid) = hex::decode(group_id_hex)
                        && !state.groups.contains_key(&gid)
                    {
                        state.mark_group_deleted(&gid);
                    }
                }
                StoragePartitionOp::PutGroupAnchors { group_id_hex, .. } => {
                    if let Ok(gid) = hex::decode(group_id_hex)
                        && state.group_anchors.contains_key(&gid)
                    {
                        state.mark_group_anchors_dirty(&gid);
                    }
                }
                StoragePartitionOp::DeleteGroupAnchors { group_id_hex, .. } => {
                    if let Ok(gid) = hex::decode(group_id_hex)
                        && !state.group_anchors.contains_key(&gid)
                    {
                        state.mark_group_anchors_deleted(&gid);
                    }
                }
            }
        }
        Ok(())
    }

    /// Export all currently stored partitions (used when bootstrapping persistence).
    pub fn export_all_partition_ops(&self) -> StorageResult<Vec<StoragePartitionOp>> {
        let mut state = self.lock()?;
        let next_seq = state.export_seq.wrapping_add(1).max(1);
        let mut ops = Vec::with_capacity(1 + state.groups.len() + state.group_anchors.len());
        let acct_bytes = encode_partition(&state.account)?;
        ops.push(StoragePartitionOp::PutAccount {
            bytes_b64: BASE64_STANDARD.encode(&acct_bytes),
            export_seq: next_seq,
        });
        for (gid, partition) in &state.groups {
            let grp_bytes = encode_partition(partition)?;
            ops.push(StoragePartitionOp::PutGroup {
                group_id_hex: hex::encode(gid),
                bytes_b64: BASE64_STANDARD.encode(&grp_bytes),
                export_seq: next_seq,
            });
        }
        for (gid, anchors) in &state.group_anchors {
            if !anchors.snapshots.is_empty() || !anchors.checkpoints.is_empty() {
                let bytes = encode_partition(anchors)?;
                ops.push(StoragePartitionOp::PutGroupAnchors {
                    group_id_hex: hex::encode(gid),
                    bytes_b64: BASE64_STANDARD.encode(&bytes),
                    export_seq: next_seq,
                });
            }
        }
        state.export_seq = next_seq;
        Ok(ops)
    }

    fn run_atomic<T, E, F>(&self, f: F) -> Result<T, E>
    where
        E: From<StorageError>,
        F: FnOnce(&Self) -> Result<T, E>,
    {
        {
            let mut state = self.lock()?;
            state.push_tx_frame();
        }
        let result = catch_unwind(AssertUnwindSafe(|| f(self)));
        match result {
            Ok(Ok(value)) => {
                let callbacks = {
                    let mut state = self.lock()?;
                    state.commit_tx_frame()
                };
                for cb in callbacks {
                    cb();
                }
                Ok(value)
            }
            Ok(Err(err)) => match self.inner.lock() {
                Ok(mut state) => {
                    state.rollback_tx_frame();
                    Err(err)
                }
                Err(_) => {
                    self.latch_unusable(
                        "transaction rollback failed after callback error: storage mutex poisoned"
                            .to_string(),
                    );
                    Err(E::from(StorageError::Backend(
                        "marmot storage marked unusable: rollback failed on poisoned mutex".into(),
                    )))
                }
            },
            Err(panic_payload) => {
                match self.inner.lock() {
                    Ok(mut state) => state.rollback_tx_frame(),
                    Err(_) => {
                        self.latch_unusable(
                            "transaction rollback failed after panic: storage mutex poisoned"
                                .to_string(),
                        );
                    }
                }
                resume_unwind(panic_payload);
            }
        }
    }
}

impl StorageProvider for MarmotEngineStorage {
    type Mls = PartitionedOpenMlsStorage;

    fn mls_storage(&self) -> &Self::Mls {
        &self.mls
    }

    fn mls_storage_failure(&self, error: &MlsStorageError<Self>) -> Option<StorageError> {
        error.storage_failure()
    }

    fn pending_ref_high_water(&self) -> StorageResult<u64> {
        let state = self.lock()?;
        Ok(state.account.pending_ref_high_water)
    }

    fn mls_write_generation(&self) -> Option<u64> {
        self.lock().ok().map(|s| s.mls_write_gen)
    }

    fn mls_group_write_generation(&self, group_id: &GroupId) -> Option<u64> {
        let state = self.lock().ok()?;
        let per_group = state
            .mls_group_write_gens
            .get(group_id.as_slice())
            .copied()
            .unwrap_or(1);
        // Pack account-wide reset epoch in the high 32 bits and this group's
        // own OpenMLS write counter in the low 32 bits so unrelated group writes
        // never bust this group's cached `MlsGroup` and cannot XOR-collide.
        Some(((state.global_mls_reset_gen & 0xffff_ffff) << 32) | (per_group & 0xffff_ffff))
    }

    fn group_write_generation(&self, group_id: &GroupId) -> Option<GroupWriteGeneration> {
        let state = self.lock().ok()?;
        Some(
            state
                .group_write_gens
                .get(group_id.as_slice())
                .copied()
                .unwrap_or_default(),
        )
    }

    fn past_peel_context_generation(&self) -> Option<u64> {
        self.lock().ok().map(|s| s.past_peel_gen)
    }

    fn with_read_snapshot<T, E, F>(&self, f: F) -> Result<T, E>
    where
        Self: Sized,
        E: From<StorageError>,
        F: FnOnce(&Self) -> Result<T, E>,
    {
        {
            let mut state = self.lock()?;
            state.read_only_depth += 1;
        }
        let result = catch_unwind(AssertUnwindSafe(|| f(self)));
        if let Ok(mut state) = self.lock() {
            state.read_only_depth = state.read_only_depth.saturating_sub(1);
        }
        match result {
            Ok(res) => res,
            Err(panic_payload) => resume_unwind(panic_payload),
        }
    }

    fn maintenance_storage(&self) -> Option<&dyn MaintenanceStorage> {
        Some(self)
    }

    fn private_key_package_storage(&self) -> Option<&dyn PrivateKeyPackageStorage> {
        Some(self)
    }

    fn roster_tag_key_storage(&self) -> Option<&dyn RosterTagKeyStorage> {
        Some(self)
    }

    fn sibling_add_storage(&self) -> Option<&dyn SiblingAddStorage> {
        Some(self)
    }

    fn group_replay_state_fingerprint(
        &self,
        group_id: &GroupId,
    ) -> StorageResult<Option<[u8; 32]>> {
        let state = self.lock()?;
        let gid = group_id.as_slice();
        let Some(partition) = state.groups.get(gid) else {
            return Err(StorageError::NotFound);
        };
        let Some(group) = partition.group.as_ref() else {
            return Err(StorageError::NotFound);
        };
        let mut hasher = Sha256::new();
        hasher.update(b"nostrblue-mdk-group-replay-state/v1");
        let live_bytes = rmp_serde::to_vec_named(&(
            group,
            &partition.convergence_policy,
            &partition.validated_tree_marker,
            &partition.openmls_group_values,
        ))
        .map_err(|e| StorageError::Serialization(format!("replay fingerprint live encode: {e}")))?;
        hasher.update((live_bytes.len() as u64).to_be_bytes());
        hasher.update(&live_bytes);

        hasher.update(b"snapshots");
        if let Some(anchors) = state.group_anchors.get(gid) {
            for (name, snap) in &anchors.snapshots {
                hasher.update([1]);
                hasher.update((name.len() as u64).to_be_bytes());
                hasher.update(name.as_bytes());
                hasher.update(snap.fingerprint);
            }
        }
        hasher.update([0]);

        hasher.update(b"checkpoints");
        if let Some(anchors) = state.group_anchors.get(gid) {
            for (checkpoint_id, cp) in &anchors.checkpoints {
                hasher.update([1]);
                hasher.update(cp.meta.resulting_epoch.0.to_be_bytes());
                hasher.update((checkpoint_id.len() as u64).to_be_bytes());
                hasher.update(checkpoint_id.as_bytes());
                let cp_bytes = rmp_serde::to_vec_named(cp).map_err(|e| {
                    StorageError::Serialization(format!("replay fingerprint checkpoint encode: {e}"))
                })?;
                hasher.update((cp_bytes.len() as u64).to_be_bytes());
                hasher.update(&cp_bytes);
            }
        }
        hasher.update([0]);
        Ok(Some(hasher.finalize().into()))
    }

    fn with_transaction<T, E, F>(&self, f: F) -> Result<T, E>
    where
        Self: Sized,
        E: From<StorageError>,
        F: FnOnce(&Self) -> Result<T, E>,
    {
        self.run_atomic(f)
    }

    fn after_commit(&self, callback: Box<dyn FnOnce() + Send + 'static>) {
        let run_now = {
            match self.lock() {
                Ok(mut state) => {
                    if let Some(frame) = state.tx_stack.last_mut() {
                        frame.after_commit.push(callback);
                        return;
                    }
                    true
                }
                Err(_) => false,
            }
        };
        if run_now {
            callback();
        }
    }

    fn with_group_savepoint<T, E, F>(
        &self,
        _group_id: &GroupId,
        _fallback_snapshot: &str,
        f: F,
    ) -> Result<T, E>
    where
        Self: Sized,
        E: From<StorageError>,
        F: FnOnce(&Self) -> Result<T, E>,
    {
        self.run_atomic(f)
    }

    fn has_atomic_group_savepoints(&self) -> bool {
        true
    }

    fn supports_readonly_overlay(&self) -> bool {
        true
    }

    fn load_group_state_snapshot_readonly(
        &self,
        group_id: &GroupId,
        name: &str,
    ) -> StorageResult<Option<GroupStateImage<Self::Mls>>> {
        let mut state = self.lock()?;
        let snap = state
            .group_anchors
            .get(group_id.as_slice())
            .and_then(|a| a.snapshots.get(name))
            .cloned()
            .ok_or_else(|| StorageError::SnapshotMissing(name.to_owned()))?;
        let account_values = state.openmls_account_values_arc();
        let openmls = PartitionedOpenMlsStorage::new_isolated(
            account_values,
            group_id.as_slice().to_vec(),
            snap.openmls_group_values,
        );
        Ok(Some(GroupStateImage {
            group: snap.group,
            convergence_policy: snap.convergence_policy,
            validated_tree_marker: snap.validated_tree_marker,
            openmls,
        }))
    }

    fn load_group_state_checkpoint_readonly(
        &self,
        group_id: &GroupId,
        checkpoint_id: &str,
    ) -> StorageResult<Option<GroupCheckpointImage<Self::Mls>>> {
        let mut state = self.lock()?;
        let cp = state
            .group_anchors
            .get(group_id.as_slice())
            .and_then(|a| a.checkpoints.get(checkpoint_id))
            .cloned()
            .ok_or_else(|| StorageError::SnapshotMissing(checkpoint_id.to_owned()))?;
        let account_values = state.openmls_account_values_arc();
        let openmls = PartitionedOpenMlsStorage::new_isolated(
            account_values,
            group_id.as_slice().to_vec(),
            cp.openmls_group_values,
        );
        Ok(Some(GroupCheckpointImage {
            group: cp.group,
            validated_tree_marker: cp.validated_tree_marker,
            openmls,
        }))
    }

    fn rollback_group_state_keeping_live_records(
        &self,
        group_id: &GroupId,
        name: &str,
    ) -> StorageResult<()>
    where
        Self: Sized,
    {
        cgka_traits::storage::MessageStorage::rollback_group_state_to_snapshot(self, group_id, name)
    }

    fn list_snapshots_with_prefixes(
        &self,
        prefixes: &[&str],
    ) -> StorageResult<Vec<(GroupId, String)>> {
        if prefixes.is_empty() {
            return Ok(Vec::new());
        }
        let state = self.lock()?;
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for (gid, anchors) in &state.group_anchors {
            for name in anchors.snapshots.keys() {
                if prefixes.iter().any(|prefix| name.starts_with(prefix))
                    && seen.insert((gid.clone(), name.clone()))
                {
                    out.push((GroupId::new(gid.clone()), name.clone()));
                }
            }
        }
        for (gid, partition) in &state.groups {
            for name in partition.snapshots.keys() {
                if prefixes.iter().any(|prefix| name.starts_with(prefix))
                    && seen.insert((gid.clone(), name.clone()))
                {
                    out.push((GroupId::new(gid.clone()), name.clone()));
                }
            }
        }
        Ok(out)
    }

    fn backend(&self) -> Backend {
        Backend::Sqlite
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn run_atomic_latches_unusable_when_rollback_encounters_poisoned_mutex() {
        let storage = MarmotEngineStorage::new_empty();
        let inner_clone = storage.inner.clone();

        let err = storage.with_transaction(|s| -> StorageResult<()> {
            // Poison `inner` from another thread before returning Err so
            // `run_atomic`'s rollback encounters `Err(PoisonError)`.
            let _ = std::thread::spawn(move || {
                let _guard = inner_clone.lock().unwrap();
                panic!("intentional poison during tx");
            })
            .join();
            let _ = s;
            Err(StorageError::Backend("trigger rollback".into()))
        });

        assert!(err.is_err());
        assert!(
            storage.is_unusable(),
            "storage must latch unusable when transaction rollback fails on poisoned mutex"
        );
        let follow_up = storage.lock();
        assert!(
            matches!(follow_up, Err(StorageError::Backend(ref msg)) if msg.contains("marked unusable")),
            "all subsequent storage operations must fail with unusable latch error"
        );
    }
}
