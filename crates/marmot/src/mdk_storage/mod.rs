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
use partitions::{AccountPartition, GroupPartition, decode_partition, encode_partition};
use std::collections::{BTreeMap, BTreeSet};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::{Arc, Mutex, MutexGuard};

struct TxFrame {
    saved_account: Option<AccountPartition>,
    saved_groups: BTreeMap<Vec<u8>, Option<GroupPartition>>,
    saved_dirty_account: bool,
    saved_dirty_groups: BTreeSet<Vec<u8>>,
    saved_deleted_groups: BTreeSet<Vec<u8>>,
    after_commit: Vec<Box<dyn FnOnce() + Send + 'static>>,
}

pub(crate) struct InnerState {
    pub(crate) account: AccountPartition,
    pub(crate) groups: BTreeMap<Vec<u8>, GroupPartition>,
    dirty_account: bool,
    dirty_groups: BTreeSet<Vec<u8>>,
    deleted_groups: BTreeSet<Vec<u8>>,
    tx_stack: Vec<TxFrame>,
    read_only_depth: usize,
    mls_write_gen: u64,
    mls_group_write_gens: BTreeMap<Vec<u8>, u64>,
    group_write_gens: BTreeMap<Vec<u8>, GroupWriteGeneration>,
    past_peel_gen: u64,
    snapshot_nonce: u64,
}

impl Default for InnerState {
    fn default() -> Self {
        Self {
            account: AccountPartition::default(),
            groups: BTreeMap::new(),
            dirty_account: false,
            dirty_groups: BTreeSet::new(),
            deleted_groups: BTreeSet::new(),
            tx_stack: Vec::new(),
            read_only_depth: 0,
            mls_write_gen: 1,
            mls_group_write_gens: BTreeMap::new(),
            group_write_gens: BTreeMap::new(),
            past_peel_gen: 1,
            snapshot_nonce: 1,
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

    pub(crate) fn bump_mls_account_write(&mut self) {
        self.mls_write_gen = self.mls_write_gen.wrapping_add(1).max(1);
        self.past_peel_gen = self.past_peel_gen.wrapping_add(1).max(1);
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

    pub(crate) fn next_snapshot_nonce(&mut self) -> u64 {
        let n = self.snapshot_nonce;
        self.snapshot_nonce = self.snapshot_nonce.wrapping_add(1).max(1);
        n
    }

    fn push_tx_frame(&mut self) {
        self.tx_stack.push(TxFrame {
            saved_account: None,
            saved_groups: BTreeMap::new(),
            saved_dirty_account: self.dirty_account,
            saved_dirty_groups: self.dirty_groups.clone(),
            saved_deleted_groups: self.deleted_groups.clone(),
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
        let mut invalidated_groups = Vec::new();
        if let Some(account) = frame.saved_account {
            self.account = account;
            self.mls_write_gen = self.mls_write_gen.wrapping_add(1).max(1);
            self.past_peel_gen = self.past_peel_gen.wrapping_add(1).max(1);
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
        self.dirty_account = frame.saved_dirty_account;
        self.dirty_groups = frame.saved_dirty_groups;
        self.deleted_groups = frame.saved_deleted_groups;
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
        let mls = PartitionedOpenMlsStorage::new_shared(inner.clone());
        Self { inner, mls }
    }

    pub fn from_loaded_partitions(loaded: &LoadedMarmotPartitions) -> StorageResult<Self> {
        let mut state = InnerState::default();
        if let Some(acct_b64) = loaded.account_b64.as_deref()
            && !acct_b64.is_empty()
        {
            let bytes = BASE64_STANDARD.decode(acct_b64.as_bytes()).map_err(|e| {
                StorageError::Serialization(format!("invalid base64 account partition: {e}"))
            })?;
            state.account = decode_partition::<AccountPartition>(&bytes)?;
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
            let partition = decode_partition::<GroupPartition>(&bytes)?;
            state.groups.insert(gid, partition);
        }
        let inner = Arc::new(Mutex::new(state));
        let mls = PartitionedOpenMlsStorage::new_shared(inner.clone());
        Ok(Self { inner, mls })
    }

    pub(crate) fn lock(&self) -> StorageResult<MutexGuard<'_, InnerState>> {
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

    /// Drain dirty partition ops ready for encrypted commit to SQLite (Native)
    /// or IndexedDB `STORE_BLOBS` (Web WASM).
    pub fn take_dirty_partition_ops(&self) -> StorageResult<Vec<StoragePartitionOp>> {
        let mut state = self.lock()?;
        if !state.tx_stack.is_empty() {
            return Ok(Vec::new());
        }
        let mut ops = Vec::new();
        if state.dirty_account {
            let bytes = encode_partition(&state.account)?;
            ops.push(StoragePartitionOp::PutAccount {
                bytes_b64: BASE64_STANDARD.encode(&bytes),
            });
            state.dirty_account = false;
        }
        let dirty_gids: Vec<Vec<u8>> = std::mem::take(&mut state.dirty_groups)
            .into_iter()
            .collect();
        for gid in dirty_gids {
            if let Some(partition) = state.groups.get(&gid) {
                let bytes = encode_partition(partition)?;
                ops.push(StoragePartitionOp::PutGroup {
                    group_id_hex: hex::encode(&gid),
                    bytes_b64: BASE64_STANDARD.encode(&bytes),
                });
            }
        }
        let deleted_gids: Vec<Vec<u8>> = std::mem::take(&mut state.deleted_groups)
            .into_iter()
            .collect();
        for gid in deleted_gids {
            if !state.groups.contains_key(&gid) {
                ops.push(StoragePartitionOp::DeleteGroup {
                    group_id_hex: hex::encode(&gid),
                });
            }
        }
        Ok(ops)
    }

    /// Export all currently stored partitions (used when bootstrapping persistence).
    pub fn export_all_partition_ops(&self) -> StorageResult<Vec<StoragePartitionOp>> {
        let state = self.lock()?;
        let mut ops = Vec::with_capacity(1 + state.groups.len());
        let acct_bytes = encode_partition(&state.account)?;
        ops.push(StoragePartitionOp::PutAccount {
            bytes_b64: BASE64_STANDARD.encode(&acct_bytes),
        });
        for (gid, partition) in &state.groups {
            let grp_bytes = encode_partition(partition)?;
            ops.push(StoragePartitionOp::PutGroup {
                group_id_hex: hex::encode(gid),
                bytes_b64: BASE64_STANDARD.encode(&grp_bytes),
            });
        }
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
            Ok(Err(err)) => {
                if let Ok(mut state) = self.lock() {
                    state.rollback_tx_frame();
                }
                Err(err)
            }
            Err(panic_payload) => {
                if let Ok(mut state) = self.lock() {
                    state.rollback_tx_frame();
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
        Some((state.mls_write_gen << 32) ^ per_group)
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
        let state = self.lock()?;
        let snap = state
            .groups
            .get(group_id.as_slice())
            .and_then(|p| p.snapshots.get(name))
            .ok_or_else(|| StorageError::SnapshotMissing(name.to_owned()))?;
        let openmls = PartitionedOpenMlsStorage::new_isolated(
            state.account.openmls_account_values.clone(),
            group_id.as_slice().to_vec(),
            snap.openmls_group_values.clone(),
        );
        Ok(Some(GroupStateImage {
            group: snap.group.clone(),
            convergence_policy: snap.convergence_policy.clone(),
            validated_tree_marker: snap.validated_tree_marker.clone(),
            openmls,
        }))
    }

    fn load_group_state_checkpoint_readonly(
        &self,
        group_id: &GroupId,
        checkpoint_id: &str,
    ) -> StorageResult<Option<GroupCheckpointImage<Self::Mls>>> {
        let state = self.lock()?;
        let cp = state
            .groups
            .get(group_id.as_slice())
            .and_then(|p| p.checkpoints.get(checkpoint_id))
            .ok_or_else(|| StorageError::SnapshotMissing(checkpoint_id.to_owned()))?;
        let openmls = PartitionedOpenMlsStorage::new_isolated(
            state.account.openmls_account_values.clone(),
            group_id.as_slice().to_vec(),
            cp.openmls_group_values.clone(),
        );
        Ok(Some(GroupCheckpointImage {
            group: cp.group.clone(),
            validated_tree_marker: cp.validated_tree_marker.clone(),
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
        let mut out = Vec::new();
        for (gid, partition) in &state.groups {
            for name in partition.snapshots.keys() {
                if prefixes.iter().any(|prefix| name.starts_with(prefix)) {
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
