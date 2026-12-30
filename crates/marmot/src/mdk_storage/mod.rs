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
use std::collections::{BTreeMap, BTreeSet};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::{Arc, Mutex, MutexGuard};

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
        let mut invalidated_groups = Vec::new();
        if let Some(account) = frame.saved_account {
            self.account = account;
            self.mls_write_gen = self.mls_write_gen.wrapping_add(1).max(1);
            self.global_mls_reset_gen = self.global_mls_reset_gen.wrapping_add(1).max(1);
            self.past_peel_gen = self.past_peel_gen.wrapping_add(1).max(1);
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
            self.past_peel_gen = self.past_peel_gen.wrapping_add(1).max(1);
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
        let state = self.lock()?;
        Ok(state
            .account
            .group_sync_cursors
            .iter()
            .map(|((gid, relay), ts)| (gid.clone(), relay.clone(), *ts))
            .collect())
    }

    /// Monotonically advance per-`(mls_group_id_hex, relay_url)` high-water cursors.
    pub fn update_group_sync_cursors(
        &self,
        updates: &[(String, String, u64)],
    ) -> StorageResult<bool> {
        if updates.is_empty() {
            return Ok(false);
        }
        let mut state = self.lock()?;
        state.ensure_writable()?;
        let mut changed = false;
        for (gid, relay, ts) in updates {
            let key = (
                gid.trim().to_ascii_lowercase(),
                relay.trim().trim_end_matches('/').to_ascii_lowercase(),
            );
            if key.0.is_empty() || key.1.is_empty() || *ts == 0 {
                continue;
            }
            let current = state.account.group_sync_cursors.get(&key).copied().unwrap_or(0);
            if *ts > current {
                if !changed {
                    state.save_account_for_tx();
                    changed = true;
                }
                state.account.group_sync_cursors.insert(key, *ts);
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
        let mut ops = Vec::new();
        if state.dirty_account {
            let bytes = encode_partition(&state.account)?;
            ops.push(StoragePartitionOp::PutAccount {
                bytes_b64: BASE64_STANDARD.encode(&bytes),
            });
        }
        for gid in &state.dirty_groups {
            if let Some(partition) = state.groups.get(gid) {
                let bytes = encode_partition(partition)?;
                ops.push(StoragePartitionOp::PutGroup {
                    group_id_hex: hex::encode(gid),
                    bytes_b64: BASE64_STANDARD.encode(&bytes),
                });
            }
        }
        for gid in &state.deleted_groups {
            if !state.groups.contains_key(gid) {
                ops.push(StoragePartitionOp::DeleteGroup {
                    group_id_hex: hex::encode(gid),
                });
            }
        }
        for gid in &state.dirty_group_anchors {
            if let Some(anchors) = state.group_anchors.get(gid) {
                let bytes = encode_partition(anchors)?;
                ops.push(StoragePartitionOp::PutGroupAnchors {
                    group_id_hex: hex::encode(gid),
                    bytes_b64: BASE64_STANDARD.encode(&bytes),
                });
            }
        }
        for gid in &state.deleted_group_anchors {
            if !state.group_anchors.contains_key(gid) {
                ops.push(StoragePartitionOp::DeleteGroupAnchors {
                    group_id_hex: hex::encode(gid),
                });
            }
        }
        state.dirty_account = false;
        state.dirty_groups.clear();
        state.deleted_groups.clear();
        state.dirty_group_anchors.clear();
        state.deleted_group_anchors.clear();
        Ok(ops)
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
                StoragePartitionOp::DeleteGroup { group_id_hex } => {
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
                StoragePartitionOp::DeleteGroupAnchors { group_id_hex } => {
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
        let state = self.lock()?;
        let mut ops = Vec::with_capacity(1 + state.groups.len() + state.group_anchors.len());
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
        for (gid, anchors) in &state.group_anchors {
            if !anchors.snapshots.is_empty() || !anchors.checkpoints.is_empty() {
                let bytes = encode_partition(anchors)?;
                ops.push(StoragePartitionOp::PutGroupAnchors {
                    group_id_hex: hex::encode(gid),
                    bytes_b64: BASE64_STANDARD.encode(&bytes),
                });
            }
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
