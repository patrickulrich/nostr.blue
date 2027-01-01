//! OpenMLS [`openmls_traits::storage::StorageProvider<CURRENT_VERSION>`] backed by
//! [`super::MarmotEngineStorage`]'s partitioned state, plus isolated read-only overlay
//! support for MDK speculative copy-on-write replay probes.

use super::InnerState;
use cgka_traits::storage::{StorageError, StorageResult, StoredKeyPackageBundle};
use openmls::prelude::KeyPackageRef;
use openmls_traits::storage::{
    CURRENT_VERSION, Entity, StorageProvider as OpenMlsStorageProvider, traits,
};
use serde::Serialize;
use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};

pub const KEY_PACKAGE_LABEL: &[u8] = b"KeyPackage";
pub const PSK_LABEL: &[u8] = b"Psk";
pub const ENCRYPTION_KEY_PAIR_LABEL: &[u8] = b"EncryptionKeyPair";
pub const SIGNATURE_KEY_PAIR_LABEL: &[u8] = b"SignatureKeyPair";
pub const EPOCH_KEY_PAIRS_LABEL: &[u8] = b"EpochKeyPairs";
pub const TREE_LABEL: &[u8] = b"Tree";
pub const GROUP_CONTEXT_LABEL: &[u8] = b"GroupContext";
pub const APPLICATION_EXPORT_TREE_LABEL: &[u8] = b"ApplicationExportTree";
pub const INTERIM_TRANSCRIPT_HASH_LABEL: &[u8] = b"InterimTranscriptHash";
pub const CONFIRMATION_TAG_LABEL: &[u8] = b"ConfirmationTag";
pub const JOIN_CONFIG_LABEL: &[u8] = b"MlsGroupJoinConfig";
pub const OWN_LEAF_NODES_LABEL: &[u8] = b"OwnLeafNodes";
pub const GROUP_STATE_LABEL: &[u8] = b"GroupState";
pub const QUEUED_PROPOSAL_LABEL: &[u8] = b"QueuedProposal";
pub const PROPOSAL_QUEUE_REFS_LABEL: &[u8] = b"ProposalQueueRefs";
pub const OWN_LEAF_NODE_INDEX_LABEL: &[u8] = b"OwnLeafNodeIndex";
pub const EPOCH_SECRETS_LABEL: &[u8] = b"EpochSecrets";
pub const RESUMPTION_PSK_STORE_LABEL: &[u8] = b"ResumptionPsk";
pub const MESSAGE_SECRETS_LABEL: &[u8] = b"MessageSecrets";

const VALUE_STORAGE_KEY_V1: &[u8] = b"nb.openmls.key.v1";

#[derive(Debug)]
pub enum PartitionedOpenMlsError {
    Storage(StorageError),
    Serialization(String),
}

impl fmt::Display for PartitionedOpenMlsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Storage(e) => write!(f, "storage failure: {e}"),
            Self::Serialization(e) => write!(f, "serialization failure: {e}"),
        }
    }
}

impl std::error::Error for PartitionedOpenMlsError {}

impl From<StorageError> for PartitionedOpenMlsError {
    fn from(value: StorageError) -> Self {
        Self::Storage(value)
    }
}

impl From<serde_json::Error> for PartitionedOpenMlsError {
    fn from(value: serde_json::Error) -> Self {
        Self::Serialization(value.to_string())
    }
}

impl PartitionedOpenMlsError {
    pub fn storage_failure(&self) -> Option<StorageError> {
        match self {
            Self::Storage(err) => Some(err.clone()),
            Self::Serialization(_) => None,
        }
    }
}

pub fn build_storage_key(label: &[u8], key: &[u8]) -> Vec<u8> {
    let mut out =
        Vec::with_capacity(VALUE_STORAGE_KEY_V1.len() + 8 + label.len() + 8 + key.len() + 2);
    out.extend_from_slice(VALUE_STORAGE_KEY_V1);
    out.extend_from_slice(&(label.len() as u64).to_be_bytes());
    out.extend_from_slice(label);
    out.extend_from_slice(&(key.len() as u64).to_be_bytes());
    out.extend_from_slice(key);
    out.extend_from_slice(&CURRENT_VERSION.to_be_bytes());
    out
}

pub fn split_storage_key(storage_key: &[u8]) -> Option<(&[u8], &[u8])> {
    let rest = storage_key.strip_prefix(VALUE_STORAGE_KEY_V1)?;
    let (label_len_bytes, rest) = rest.split_first_chunk::<8>()?;
    let label_len = usize::try_from(u64::from_be_bytes(*label_len_bytes)).ok()?;
    let (label, rest) = rest.split_at_checked(label_len)?;
    let (key_len_bytes, rest) = rest.split_first_chunk::<8>()?;
    let key_len = usize::try_from(u64::from_be_bytes(*key_len_bytes)).ok()?;
    let (key, rest) = rest.split_at_checked(key_len)?;
    if rest != CURRENT_VERSION.to_be_bytes() {
        return None;
    }
    Some((label, key))
}

fn extract_raw_hash_ref_from_json(json_bytes: &[u8]) -> Option<Vec<u8>> {
    serde_json::from_slice::<KeyPackageRef>(json_bytes)
        .ok()
        .map(|hash_ref| hash_ref.as_slice().to_vec())
}

fn canonical_raw_hash_ref_from_json(json_bytes: &[u8]) -> Option<Vec<u8>> {
    let hash_ref = serde_json::from_slice::<KeyPackageRef>(json_bytes).ok()?;
    let canonical = serde_json::to_vec(&hash_ref).ok()?;
    (canonical.as_slice() == json_bytes).then(|| hash_ref.as_slice().to_vec())
}

/// Resolve an OpenMLS `GroupId` trait value to canonical raw Marmot `GroupId` bytes.
fn canonical_group_id_bytes<GroupId: Serialize>(
    group_id: &GroupId,
) -> Result<(Vec<u8>, Vec<u8>), PartitionedOpenMlsError> {
    let json_bytes = serde_json::to_vec(group_id)?;
    let raw_id = serde_json::from_slice::<openmls::group::GroupId>(&json_bytes)
        .map(|gid| gid.as_slice().to_vec())
        .unwrap_or_else(|_| json_bytes.clone());
    Ok((raw_id, json_bytes))
}

fn epoch_key_pairs_id<
    GroupId: traits::GroupId<CURRENT_VERSION>,
    EpochKey: traits::EpochKey<CURRENT_VERSION>,
>(
    group_id: &GroupId,
    epoch: &EpochKey,
    leaf_index: u32,
) -> Result<Vec<u8>, PartitionedOpenMlsError> {
    Ok(serde_json::to_vec(&(group_id, epoch, leaf_index))?)
}

fn is_ratchet_label(label: &[u8]) -> bool {
    label == MESSAGE_SECRETS_LABEL || label == APPLICATION_EXPORT_TREE_LABEL
}

#[derive(Clone)]
struct IsolatedOverlayState {
    /// Immutable shared snapshot of `AccountPartition::openmls_account_values`
    /// cloned in O(1) via `Arc::clone` on every read-only anchor/checkpoint load.
    base_account_values: Arc<BTreeMap<Vec<u8>, Vec<u8>>>,
    /// Copy-on-write per-overlay overrides (`Some(v)` = inserted, `None` = deleted).
    overlay_account_values: BTreeMap<Vec<u8>, Option<Vec<u8>>>,
    group_id: Vec<u8>,
    group_values: BTreeMap<Vec<u8>, Vec<u8>>,
}

impl IsolatedOverlayState {
    fn get_account(&self, key: &[u8]) -> Option<Vec<u8>> {
        if let Some(overridden) = self.overlay_account_values.get(key) {
            return overridden.clone();
        }
        self.base_account_values.get(key).cloned()
    }

    fn insert_account(&mut self, key: Vec<u8>, value: Vec<u8>) {
        self.overlay_account_values.insert(key, Some(value));
    }

    fn remove_account(&mut self, key: &[u8]) {
        self.overlay_account_values.insert(key.to_vec(), None);
    }

    fn key_package_rows(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        let mut merged: BTreeMap<&[u8], &[u8]> = BTreeMap::new();
        for (k, v) in self.base_account_values.iter() {
            if split_storage_key(k).is_some_and(|(lbl, _)| lbl == KEY_PACKAGE_LABEL) {
                merged.insert(k.as_slice(), v.as_slice());
            }
        }
        for (k, v) in self.overlay_account_values.iter() {
            if split_storage_key(k).is_some_and(|(lbl, _)| lbl == KEY_PACKAGE_LABEL) {
                match v {
                    Some(val) => {
                        merged.insert(k.as_slice(), val.as_slice());
                    }
                    None => {
                        merged.remove(k.as_slice());
                    }
                }
            }
        }
        merged
            .into_iter()
            .map(|(k, v)| (k.to_vec(), v.to_vec()))
            .collect()
    }

    fn has_key_packages(&self) -> bool {
        if self.overlay_account_values.iter().any(|(k, v)| {
            v.is_some() && split_storage_key(k).is_some_and(|(lbl, _)| lbl == KEY_PACKAGE_LABEL)
        }) {
            return true;
        }
        self.base_account_values.keys().any(|k| {
            split_storage_key(k).is_some_and(|(lbl, _)| lbl == KEY_PACKAGE_LABEL)
                && !matches!(self.overlay_account_values.get(k), Some(None))
        })
    }
}

#[derive(Clone)]
enum StorageBacking {
    Shared {
        inner: Arc<Mutex<InnerState>>,
        unusable: Arc<Mutex<Option<String>>>,
    },
    Isolated(Arc<Mutex<IsolatedOverlayState>>),
}

/// Partitioned OpenMLS storage provider shared with [`super::MarmotEngineStorage`],
/// or instantiated in isolated copy-on-write overlay mode for speculative replay probes.
#[derive(Clone)]
pub struct PartitionedOpenMlsStorage {
    backing: StorageBacking,
}

impl PartitionedOpenMlsStorage {
    pub(super) fn new_shared(
        inner: Arc<Mutex<InnerState>>,
        unusable: Arc<Mutex<Option<String>>>,
    ) -> Self {
        Self {
            backing: StorageBacking::Shared { inner, unusable },
        }
    }

    fn lock_shared<'a>(
        inner: &'a Arc<Mutex<InnerState>>,
        unusable: &Arc<Mutex<Option<String>>>,
    ) -> StorageResult<MutexGuard<'a, InnerState>> {
        if let Some(reason) = unusable.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            return Err(StorageError::Backend(format!(
                "marmot storage marked unusable: {reason}"
            )));
        }
        inner
            .lock()
            .map_err(|_| StorageError::Backend("marmot storage mutex poisoned".into()))
    }

    pub(super) fn new_isolated(
        base_account_values: Arc<BTreeMap<Vec<u8>, Vec<u8>>>,
        group_id: Vec<u8>,
        group_values: BTreeMap<Vec<u8>, Vec<u8>>,
    ) -> Self {
        Self {
            backing: StorageBacking::Isolated(Arc::new(Mutex::new(IsolatedOverlayState {
                base_account_values,
                overlay_account_values: BTreeMap::new(),
                group_id,
                group_values,
            }))),
        }
    }

    fn is_read_only(&self) -> bool {
        match &self.backing {
            StorageBacking::Shared { inner, unusable } => Self::lock_shared(inner, unusable)
                .map(|state| state.read_only_depth > 0)
                .unwrap_or(true),
            StorageBacking::Isolated(_) => false,
        }
    }

    fn recover_corrupt_proposal_queue(
        &self,
        raw_gid: &[u8],
    ) -> Result<(), PartitionedOpenMlsError> {
        if self.is_read_only() {
            return Ok(());
        }
        self.delete_group_labels(raw_gid, &[QUEUED_PROPOSAL_LABEL, PROPOSAL_QUEUE_REFS_LABEL])
    }

    fn write_account_raw(
        &self,
        label: &[u8],
        key: Vec<u8>,
        value: Vec<u8>,
    ) -> Result<(), PartitionedOpenMlsError> {
        let storage_key = build_storage_key(label, &key);
        match &self.backing {
            StorageBacking::Shared { inner, unusable } => {
                let mut state = Self::lock_shared(inner, unusable)?;
                state.ensure_writable()?;
                state.save_account_for_tx();
                state
                    .account
                    .openmls_account_values
                    .insert(storage_key, value);
                state.mark_account_dirty();
                state.bump_mls_account_write();
                Ok(())
            }
            StorageBacking::Isolated(overlay) => {
                let mut state = overlay.lock().map_err(|_| {
                    PartitionedOpenMlsError::Storage(StorageError::Backend(
                        "marmot overlay mutex poisoned".into(),
                    ))
                })?;
                state.insert_account(storage_key, value);
                Ok(())
            }
        }
    }

    fn read_account_raw(
        &self,
        label: &[u8],
        key: Vec<u8>,
    ) -> Result<Option<Vec<u8>>, PartitionedOpenMlsError> {
        let storage_key = build_storage_key(label, &key);
        match &self.backing {
            StorageBacking::Shared { inner, unusable } => {
                let state = Self::lock_shared(inner, unusable)?;
                Ok(state
                    .account
                    .openmls_account_values
                    .get(&storage_key)
                    .cloned())
            }
            StorageBacking::Isolated(overlay) => {
                let state = overlay.lock().map_err(|_| {
                    PartitionedOpenMlsError::Storage(StorageError::Backend(
                        "marmot overlay mutex poisoned".into(),
                    ))
                })?;
                Ok(state.get_account(&storage_key))
            }
        }
    }

    fn delete_account_raw(
        &self,
        label: &[u8],
        key: Vec<u8>,
    ) -> Result<(), PartitionedOpenMlsError> {
        let storage_key = build_storage_key(label, &key);
        match &self.backing {
            StorageBacking::Shared { inner, unusable } => {
                let mut state = Self::lock_shared(inner, unusable)?;
                state.ensure_writable()?;
                state.save_account_for_tx();
                let removed = state
                    .account
                    .openmls_account_values
                    .remove(&storage_key)
                    .is_some();
                if removed {
                    state.mark_account_dirty();
                    state.bump_mls_account_write();
                }
                Ok(())
            }
            StorageBacking::Isolated(overlay) => {
                let mut state = overlay.lock().map_err(|_| {
                    PartitionedOpenMlsError::Storage(StorageError::Backend(
                        "marmot overlay mutex poisoned".into(),
                    ))
                })?;
                state.remove_account(&storage_key);
                Ok(())
            }
        }
    }

    fn write_group_raw(
        &self,
        raw_group_id: &[u8],
        label: &[u8],
        key: Vec<u8>,
        value: Vec<u8>,
    ) -> Result<(), PartitionedOpenMlsError> {
        let storage_key = build_storage_key(label, &key);
        match &self.backing {
            StorageBacking::Shared { inner, unusable } => {
                let mut state = Self::lock_shared(inner, unusable)?;
                state.ensure_writable()?;
                state.save_group_for_tx(raw_group_id);
                let partition = state.groups.entry(raw_group_id.to_vec()).or_default();
                partition.openmls_group_values.insert(storage_key, value);
                state.mark_group_dirty(raw_group_id);
                state.bump_mls_group_write(raw_group_id, !is_ratchet_label(label));
                Ok(())
            }
            StorageBacking::Isolated(overlay) => {
                let mut state = overlay.lock().map_err(|_| {
                    PartitionedOpenMlsError::Storage(StorageError::Backend(
                        "marmot overlay mutex poisoned".into(),
                    ))
                })?;
                if state.group_id.as_slice() == raw_group_id {
                    state.group_values.insert(storage_key, value);
                }
                Ok(())
            }
        }
    }

    fn read_group_raw(
        &self,
        raw_group_id: &[u8],
        label: &[u8],
        key: Vec<u8>,
    ) -> Result<Option<Vec<u8>>, PartitionedOpenMlsError> {
        let storage_key = build_storage_key(label, &key);
        match &self.backing {
            StorageBacking::Shared { inner, unusable } => {
                let state = Self::lock_shared(inner, unusable)?;
                Ok(state
                    .groups
                    .get(raw_group_id)
                    .and_then(|p| p.openmls_group_values.get(&storage_key))
                    .cloned())
            }
            StorageBacking::Isolated(overlay) => {
                let state = overlay.lock().map_err(|_| {
                    PartitionedOpenMlsError::Storage(StorageError::Backend(
                        "marmot overlay mutex poisoned".into(),
                    ))
                })?;
                if state.group_id.as_slice() == raw_group_id {
                    Ok(state.group_values.get(&storage_key).cloned())
                } else {
                    Ok(None)
                }
            }
        }
    }

    fn delete_group_raw(
        &self,
        raw_group_id: &[u8],
        label: &[u8],
        key: Vec<u8>,
    ) -> Result<(), PartitionedOpenMlsError> {
        let storage_key = build_storage_key(label, &key);
        match &self.backing {
            StorageBacking::Shared { inner, unusable } => {
                let mut state = Self::lock_shared(inner, unusable)?;
                state.ensure_writable()?;
                state.save_group_for_tx(raw_group_id);
                let removed = state
                    .groups
                    .get_mut(raw_group_id)
                    .and_then(|p| p.openmls_group_values.remove(&storage_key))
                    .is_some();
                if removed {
                    state.mark_group_dirty(raw_group_id);
                    state.bump_mls_group_write(raw_group_id, !is_ratchet_label(label));
                }
                Ok(())
            }
            StorageBacking::Isolated(overlay) => {
                let mut state = overlay.lock().map_err(|_| {
                    PartitionedOpenMlsError::Storage(StorageError::Backend(
                        "marmot overlay mutex poisoned".into(),
                    ))
                })?;
                if state.group_id.as_slice() == raw_group_id {
                    state.group_values.remove(&storage_key);
                }
                Ok(())
            }
        }
    }

    fn delete_group_labels(
        &self,
        raw_group_id: &[u8],
        labels: &[&[u8]],
    ) -> Result<(), PartitionedOpenMlsError> {
        match &self.backing {
            StorageBacking::Shared { inner, unusable } => {
                let mut state = Self::lock_shared(inner, unusable)?;
                state.ensure_writable()?;
                state.save_group_for_tx(raw_group_id);
                let mut removed_any = false;
                if let Some(partition) = state.groups.get_mut(raw_group_id) {
                    let before = partition.openmls_group_values.len();
                    partition.openmls_group_values.retain(|k, _| {
                        split_storage_key(k)
                            .is_none_or(|(lbl, _)| !labels.contains(&lbl))
                    });
                    removed_any = partition.openmls_group_values.len() != before;
                }
                if removed_any {
                    state.mark_group_dirty(raw_group_id);
                    state.bump_mls_group_write(raw_group_id, true);
                }
                Ok(())
            }
            StorageBacking::Isolated(overlay) => {
                let mut state = overlay.lock().map_err(|_| {
                    PartitionedOpenMlsError::Storage(StorageError::Backend(
                        "marmot overlay mutex poisoned".into(),
                    ))
                })?;
                if state.group_id.as_slice() == raw_group_id {
                    state.group_values.retain(|k, _| {
                        split_storage_key(k)
                            .is_none_or(|(lbl, _)| !labels.contains(&lbl))
                    });
                }
                Ok(())
            }
        }
    }

    fn write_group_entity<GroupId: traits::GroupId<CURRENT_VERSION>, V: Entity<CURRENT_VERSION>>(
        &self,
        label: &[u8],
        group_id: &GroupId,
        value: &V,
    ) -> Result<(), PartitionedOpenMlsError> {
        let (raw_gid, key_json) = canonical_group_id_bytes(group_id)?;
        let encoded = serde_json::to_vec(value)?;
        self.write_group_raw(&raw_gid, label, key_json, encoded)
    }

    fn read_group_entity<GroupId: traits::GroupId<CURRENT_VERSION>, V: Entity<CURRENT_VERSION>>(
        &self,
        label: &[u8],
        group_id: &GroupId,
    ) -> Result<Option<V>, PartitionedOpenMlsError> {
        let (raw_gid, key_json) = canonical_group_id_bytes(group_id)?;
        let Some(raw) = self.read_group_raw(&raw_gid, label, key_json)? else {
            return Ok(None);
        };
        Ok(Some(serde_json::from_slice(&raw)?))
    }

    fn delete_group_entity<GroupId: traits::GroupId<CURRENT_VERSION>>(
        &self,
        label: &[u8],
        group_id: &GroupId,
    ) -> Result<(), PartitionedOpenMlsError> {
        let (raw_gid, key_json) = canonical_group_id_bytes(group_id)?;
        self.delete_group_raw(&raw_gid, label, key_json)
    }

    fn append_group_list<GroupId: traits::GroupId<CURRENT_VERSION>, V: Entity<CURRENT_VERSION>>(
        &self,
        label: &[u8],
        group_id: &GroupId,
        item: &V,
    ) -> Result<(), PartitionedOpenMlsError> {
        let (raw_gid, key_json) = canonical_group_id_bytes(group_id)?;
        let mut items: Vec<Vec<u8>> = match self.read_group_raw(&raw_gid, label, key_json.clone())?
        {
            Some(raw) => serde_json::from_slice(&raw)?,
            None => Vec::new(),
        };
        items.push(serde_json::to_vec(item)?);
        let encoded = serde_json::to_vec(&items)?;
        self.write_group_raw(&raw_gid, label, key_json, encoded)
    }

    fn read_group_list<GroupId: traits::GroupId<CURRENT_VERSION>, V: Entity<CURRENT_VERSION>>(
        &self,
        label: &[u8],
        group_id: &GroupId,
    ) -> Result<Vec<V>, PartitionedOpenMlsError> {
        let (raw_gid, key_json) = canonical_group_id_bytes(group_id)?;
        let Some(raw) = self.read_group_raw(&raw_gid, label, key_json)? else {
            return Ok(Vec::new());
        };
        let items: Vec<Vec<u8>> = serde_json::from_slice(&raw)?;
        items
            .into_iter()
            .map(|entry| serde_json::from_slice::<V>(&entry).map_err(Into::into))
            .collect()
    }

    pub(super) fn stored_key_package_bundles<B: traits::KeyPackage<CURRENT_VERSION>>(
        &self,
    ) -> StorageResult<Vec<StoredKeyPackageBundle<B>>> {
        let rows: Vec<(Vec<u8>, Vec<u8>)> = match &self.backing {
            StorageBacking::Shared { inner, unusable } => {
                let state = Self::lock_shared(inner, unusable)?;
                state
                    .account
                    .openmls_account_values
                    .iter()
                    .filter(|(k, _)| {
                        split_storage_key(k).is_some_and(|(lbl, _)| lbl == KEY_PACKAGE_LABEL)
                    })
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            }
            StorageBacking::Isolated(overlay) => {
                let state = overlay
                    .lock()
                    .map_err(|_| StorageError::Backend("marmot overlay mutex poisoned".into()))?;
                state.key_package_rows()
            }
        };

        let mut out = Vec::with_capacity(rows.len());
        for (storage_key, raw_value) in rows {
            let lookup_key_package_ref = split_storage_key(&storage_key)
                .and_then(|(_, key_json)| canonical_raw_hash_ref_from_json(key_json));
            let bundle = serde_json::from_slice::<B>(&raw_value).ok();
            out.push(StoredKeyPackageBundle {
                storage_key,
                bundle,
                lookup_key_package_ref,
            });
        }
        Ok(out)
    }

    pub(super) fn has_stored_key_package_bundles(&self) -> StorageResult<bool> {
        match &self.backing {
            StorageBacking::Shared { inner, unusable } => {
                let state = Self::lock_shared(inner, unusable)?;
                Ok(state.account.openmls_account_values.keys().any(|k| {
                    split_storage_key(k).is_some_and(|(lbl, _)| lbl == KEY_PACKAGE_LABEL)
                }))
            }
            StorageBacking::Isolated(overlay) => {
                let state = overlay
                    .lock()
                    .map_err(|_| StorageError::Backend("marmot overlay mutex poisoned".into()))?;
                Ok(state.has_key_packages())
            }
        }
    }

    pub(super) fn delete_stored_key_package_bundle(&self, storage_key: &[u8]) -> StorageResult<()> {
        let raw_ref = split_storage_key(storage_key)
            .filter(|(lbl, _)| *lbl == KEY_PACKAGE_LABEL)
            .and_then(|(_, key_json)| extract_raw_hash_ref_from_json(key_json));
        match &self.backing {
            StorageBacking::Shared { inner, unusable } => {
                let mut state = Self::lock_shared(inner, unusable)?;
                state.ensure_writable()?;
                state.save_account_for_tx();
                let removed_kp = state
                    .account
                    .openmls_account_values
                    .remove(storage_key)
                    .is_some();
                let removed_wrap = raw_ref
                    .as_deref()
                    .and_then(|r| state.account.welcome_wrap_keys.remove(r))
                    .is_some();
                if removed_kp || removed_wrap {
                    state.mark_account_dirty();
                    state.bump_mls_account_write();
                }
                Ok(())
            }
            StorageBacking::Isolated(overlay) => {
                let mut state = overlay
                    .lock()
                    .map_err(|_| StorageError::Backend("marmot overlay mutex poisoned".into()))?;
                state.remove_account(storage_key);
                Ok(())
            }
        }
    }
}

macro_rules! impl_group_entity {
    ($entity:ident, $label:ident, $write:ident, $read:ident, $delete:ident) => {
        fn $write<
            GroupId: traits::GroupId<CURRENT_VERSION>,
            $entity: traits::$entity<CURRENT_VERSION>,
        >(
            &self,
            group_id: &GroupId,
            value: &$entity,
        ) -> Result<(), Self::Error> {
            self.write_group_entity($label, group_id, value)
        }

        fn $read<
            GroupId: traits::GroupId<CURRENT_VERSION>,
            $entity: traits::$entity<CURRENT_VERSION>,
        >(
            &self,
            group_id: &GroupId,
        ) -> Result<Option<$entity>, Self::Error> {
            self.read_group_entity($label, group_id)
        }

        fn $delete<GroupId: traits::GroupId<CURRENT_VERSION>>(
            &self,
            group_id: &GroupId,
        ) -> Result<(), Self::Error> {
            self.delete_group_entity($label, group_id)
        }
    };
}

impl OpenMlsStorageProvider<CURRENT_VERSION> for PartitionedOpenMlsStorage {
    type Error = PartitionedOpenMlsError;

    impl_group_entity!(
        MlsGroupJoinConfig,
        JOIN_CONFIG_LABEL,
        write_mls_join_config,
        mls_group_join_config,
        delete_group_config
    );
    impl_group_entity!(TreeSync, TREE_LABEL, write_tree, tree, delete_tree);
    impl_group_entity!(
        InterimTranscriptHash,
        INTERIM_TRANSCRIPT_HASH_LABEL,
        write_interim_transcript_hash,
        interim_transcript_hash,
        delete_interim_transcript_hash
    );
    impl_group_entity!(
        GroupContext,
        GROUP_CONTEXT_LABEL,
        write_context,
        group_context,
        delete_context
    );
    impl_group_entity!(
        ConfirmationTag,
        CONFIRMATION_TAG_LABEL,
        write_confirmation_tag,
        confirmation_tag,
        delete_confirmation_tag
    );
    impl_group_entity!(
        MessageSecrets,
        MESSAGE_SECRETS_LABEL,
        write_message_secrets,
        message_secrets,
        delete_message_secrets
    );
    impl_group_entity!(
        ResumptionPskStore,
        RESUMPTION_PSK_STORE_LABEL,
        write_resumption_psk_store,
        resumption_psk_store,
        delete_all_resumption_psk_secrets
    );
    impl_group_entity!(
        LeafNodeIndex,
        OWN_LEAF_NODE_INDEX_LABEL,
        write_own_leaf_index,
        own_leaf_index,
        delete_own_leaf_index
    );
    impl_group_entity!(
        GroupEpochSecrets,
        EPOCH_SECRETS_LABEL,
        write_group_epoch_secrets,
        group_epoch_secrets,
        delete_group_epoch_secrets
    );

    fn append_own_leaf_node<
        GroupId: traits::GroupId<CURRENT_VERSION>,
        LeafNode: traits::LeafNode<CURRENT_VERSION>,
    >(
        &self,
        group_id: &GroupId,
        leaf_node: &LeafNode,
    ) -> Result<(), Self::Error> {
        self.append_group_list(OWN_LEAF_NODES_LABEL, group_id, leaf_node)
    }

    fn queue_proposal<
        GroupId: traits::GroupId<CURRENT_VERSION>,
        ProposalRef: traits::ProposalRef<CURRENT_VERSION>,
        QueuedProposal: traits::QueuedProposal<CURRENT_VERSION>,
    >(
        &self,
        group_id: &GroupId,
        proposal_ref: &ProposalRef,
        proposal: &QueuedProposal,
    ) -> Result<(), Self::Error> {
        let (raw_gid, key_json) = canonical_group_id_bytes(group_id)?;
        let proposal_storage_key = build_storage_key(
            QUEUED_PROPOSAL_LABEL,
            &serde_json::to_vec(&(group_id, proposal_ref))?,
        );
        let refs_storage_key = build_storage_key(PROPOSAL_QUEUE_REFS_LABEL, &key_json);
        let encoded_proposal = serde_json::to_vec(proposal)?;
        let encoded_ref = serde_json::to_vec(proposal_ref)?;

        match &self.backing {
            StorageBacking::Shared { inner, unusable } => {
                let mut state = Self::lock_shared(inner, unusable)?;
                state.ensure_writable()?;
                let mut items: Vec<Vec<u8>> = match state
                    .groups
                    .get(&raw_gid)
                    .and_then(|p| p.openmls_group_values.get(&refs_storage_key))
                {
                    Some(raw) => serde_json::from_slice(raw)?,
                    None => Vec::new(),
                };
                items.push(encoded_ref);
                let encoded_refs = serde_json::to_vec(&items)?;
                state.save_group_for_tx(&raw_gid);
                let partition = state.groups.entry(raw_gid.clone()).or_default();
                partition
                    .openmls_group_values
                    .insert(proposal_storage_key, encoded_proposal);
                partition
                    .openmls_group_values
                    .insert(refs_storage_key, encoded_refs);
                state.mark_group_dirty(&raw_gid);
                state.bump_mls_group_write(&raw_gid, true);
                Ok(())
            }
            StorageBacking::Isolated(overlay) => {
                let mut state = overlay.lock().map_err(|_| {
                    PartitionedOpenMlsError::Storage(StorageError::Backend(
                        "marmot overlay mutex poisoned".into(),
                    ))
                })?;
                if state.group_id.as_slice() == raw_gid.as_slice() {
                    let mut items: Vec<Vec<u8>> = match state.group_values.get(&refs_storage_key) {
                        Some(raw) => serde_json::from_slice(raw)?,
                        None => Vec::new(),
                    };
                    items.push(encoded_ref);
                    let encoded_refs = serde_json::to_vec(&items)?;
                    state
                        .group_values
                        .insert(proposal_storage_key, encoded_proposal);
                    state.group_values.insert(refs_storage_key, encoded_refs);
                }
                Ok(())
            }
        }
    }

    fn write_group_state<
        GroupState: traits::GroupState<CURRENT_VERSION>,
        GroupId: traits::GroupId<CURRENT_VERSION>,
    >(
        &self,
        group_id: &GroupId,
        group_state: &GroupState,
    ) -> Result<(), Self::Error> {
        self.write_group_entity(GROUP_STATE_LABEL, group_id, group_state)
    }

    fn write_signature_key_pair<
        SignaturePublicKey: traits::SignaturePublicKey<CURRENT_VERSION>,
        SignatureKeyPair: traits::SignatureKeyPair<CURRENT_VERSION>,
    >(
        &self,
        public_key: &SignaturePublicKey,
        signature_key_pair: &SignatureKeyPair,
    ) -> Result<(), Self::Error> {
        self.write_account_raw(
            SIGNATURE_KEY_PAIR_LABEL,
            serde_json::to_vec(public_key)?,
            serde_json::to_vec(signature_key_pair)?,
        )
    }

    fn write_encryption_key_pair<
        EncryptionKey: traits::EncryptionKey<CURRENT_VERSION>,
        HpkeKeyPair: traits::HpkeKeyPair<CURRENT_VERSION>,
    >(
        &self,
        public_key: &EncryptionKey,
        key_pair: &HpkeKeyPair,
    ) -> Result<(), Self::Error> {
        self.write_account_raw(
            ENCRYPTION_KEY_PAIR_LABEL,
            serde_json::to_vec(public_key)?,
            serde_json::to_vec(key_pair)?,
        )
    }

    fn write_encryption_epoch_key_pairs<
        GroupId: traits::GroupId<CURRENT_VERSION>,
        EpochKey: traits::EpochKey<CURRENT_VERSION>,
        HpkeKeyPair: traits::HpkeKeyPair<CURRENT_VERSION>,
    >(
        &self,
        group_id: &GroupId,
        epoch: &EpochKey,
        leaf_index: u32,
        key_pairs: &[HpkeKeyPair],
    ) -> Result<(), Self::Error> {
        let (raw_gid, _) = canonical_group_id_bytes(group_id)?;
        let key = epoch_key_pairs_id(group_id, epoch, leaf_index)?;
        let encoded = serde_json::to_vec(key_pairs)?;
        self.write_group_raw(&raw_gid, EPOCH_KEY_PAIRS_LABEL, key, encoded)
    }

    fn write_key_package<
        HashReference: traits::HashReference<CURRENT_VERSION>,
        KeyPackage: traits::KeyPackage<CURRENT_VERSION>,
    >(
        &self,
        hash_ref: &HashReference,
        key_package: &KeyPackage,
    ) -> Result<(), Self::Error> {
        self.write_account_raw(
            KEY_PACKAGE_LABEL,
            serde_json::to_vec(hash_ref)?,
            serde_json::to_vec(key_package)?,
        )
    }

    fn write_psk<
        PskId: traits::PskId<CURRENT_VERSION>,
        PskBundle: traits::PskBundle<CURRENT_VERSION>,
    >(
        &self,
        psk_id: &PskId,
        psk: &PskBundle,
    ) -> Result<(), Self::Error> {
        self.write_account_raw(
            PSK_LABEL,
            serde_json::to_vec(psk_id)?,
            serde_json::to_vec(psk)?,
        )
    }

    fn own_leaf_nodes<
        GroupId: traits::GroupId<CURRENT_VERSION>,
        LeafNode: traits::LeafNode<CURRENT_VERSION>,
    >(
        &self,
        group_id: &GroupId,
    ) -> Result<Vec<LeafNode>, Self::Error> {
        self.read_group_list(OWN_LEAF_NODES_LABEL, group_id)
    }

    fn queued_proposal_refs<
        GroupId: traits::GroupId<CURRENT_VERSION>,
        ProposalRef: traits::ProposalRef<CURRENT_VERSION>,
    >(
        &self,
        group_id: &GroupId,
    ) -> Result<Vec<ProposalRef>, Self::Error> {
        self.read_group_list(PROPOSAL_QUEUE_REFS_LABEL, group_id)
    }

    fn queued_proposals<
        GroupId: traits::GroupId<CURRENT_VERSION>,
        ProposalRef: traits::ProposalRef<CURRENT_VERSION>,
        QueuedProposal: traits::QueuedProposal<CURRENT_VERSION>,
    >(
        &self,
        group_id: &GroupId,
    ) -> Result<Vec<(ProposalRef, QueuedProposal)>, Self::Error> {
        let (raw_gid, _) = canonical_group_id_bytes(group_id)?;
        let refs: Vec<ProposalRef> = match self.read_group_list(PROPOSAL_QUEUE_REFS_LABEL, group_id)
        {
            Ok(refs) => refs,
            Err(PartitionedOpenMlsError::Serialization(_)) => {
                self.recover_corrupt_proposal_queue(&raw_gid)?;
                return Ok(Vec::new());
            }
            Err(err) => return Err(err),
        };
        let mut proposals = Vec::with_capacity(refs.len());
        for proposal_ref in refs {
            let proposal_key = serde_json::to_vec(&(group_id, &proposal_ref))?;
            match self.read_group_raw(&raw_gid, QUEUED_PROPOSAL_LABEL, proposal_key)? {
                Some(raw) => match serde_json::from_slice::<QueuedProposal>(&raw) {
                    Ok(proposal) => proposals.push((proposal_ref, proposal)),
                    Err(_) => {
                        self.recover_corrupt_proposal_queue(&raw_gid)?;
                        return Ok(Vec::new());
                    }
                },
                None => {
                    self.recover_corrupt_proposal_queue(&raw_gid)?;
                    return Ok(Vec::new());
                }
            }
        }
        Ok(proposals)
    }

    fn group_state<
        GroupState: traits::GroupState<CURRENT_VERSION>,
        GroupId: traits::GroupId<CURRENT_VERSION>,
    >(
        &self,
        group_id: &GroupId,
    ) -> Result<Option<GroupState>, Self::Error> {
        self.read_group_entity(GROUP_STATE_LABEL, group_id)
    }

    fn signature_key_pair<
        SignaturePublicKey: traits::SignaturePublicKey<CURRENT_VERSION>,
        SignatureKeyPair: traits::SignatureKeyPair<CURRENT_VERSION>,
    >(
        &self,
        public_key: &SignaturePublicKey,
    ) -> Result<Option<SignatureKeyPair>, Self::Error> {
        let Some(raw) =
            self.read_account_raw(SIGNATURE_KEY_PAIR_LABEL, serde_json::to_vec(public_key)?)?
        else {
            return Ok(None);
        };
        Ok(Some(serde_json::from_slice(&raw)?))
    }

    fn encryption_key_pair<
        HpkeKeyPair: traits::HpkeKeyPair<CURRENT_VERSION>,
        EncryptionKey: traits::EncryptionKey<CURRENT_VERSION>,
    >(
        &self,
        public_key: &EncryptionKey,
    ) -> Result<Option<HpkeKeyPair>, Self::Error> {
        let Some(raw) =
            self.read_account_raw(ENCRYPTION_KEY_PAIR_LABEL, serde_json::to_vec(public_key)?)?
        else {
            return Ok(None);
        };
        Ok(Some(serde_json::from_slice(&raw)?))
    }

    fn encryption_epoch_key_pairs<
        GroupId: traits::GroupId<CURRENT_VERSION>,
        EpochKey: traits::EpochKey<CURRENT_VERSION>,
        HpkeKeyPair: traits::HpkeKeyPair<CURRENT_VERSION>,
    >(
        &self,
        group_id: &GroupId,
        epoch: &EpochKey,
        leaf_index: u32,
    ) -> Result<Vec<HpkeKeyPair>, Self::Error> {
        let (raw_gid, _) = canonical_group_id_bytes(group_id)?;
        let key = epoch_key_pairs_id(group_id, epoch, leaf_index)?;
        let Some(raw) = self.read_group_raw(&raw_gid, EPOCH_KEY_PAIRS_LABEL, key)? else {
            return Ok(Vec::new());
        };
        Ok(serde_json::from_slice(&raw)?)
    }

    fn key_package<
        KeyPackageRef: traits::HashReference<CURRENT_VERSION>,
        KeyPackage: traits::KeyPackage<CURRENT_VERSION>,
    >(
        &self,
        hash_ref: &KeyPackageRef,
    ) -> Result<Option<KeyPackage>, Self::Error> {
        let Some(raw) = self.read_account_raw(KEY_PACKAGE_LABEL, serde_json::to_vec(hash_ref)?)?
        else {
            return Ok(None);
        };
        Ok(Some(serde_json::from_slice(&raw)?))
    }

    fn psk<PskBundle: traits::PskBundle<CURRENT_VERSION>, PskId: traits::PskId<CURRENT_VERSION>>(
        &self,
        psk_id: &PskId,
    ) -> Result<Option<PskBundle>, Self::Error> {
        let Some(raw) = self.read_account_raw(PSK_LABEL, serde_json::to_vec(psk_id)?)? else {
            return Ok(None);
        };
        Ok(Some(serde_json::from_slice(&raw)?))
    }

    fn remove_proposal<
        GroupId: traits::GroupId<CURRENT_VERSION>,
        ProposalRef: traits::ProposalRef<CURRENT_VERSION>,
    >(
        &self,
        group_id: &GroupId,
        proposal_ref: &ProposalRef,
    ) -> Result<(), Self::Error> {
        let (raw_gid, key_json) = canonical_group_id_bytes(group_id)?;
        let proposal_storage_key = build_storage_key(
            QUEUED_PROPOSAL_LABEL,
            &serde_json::to_vec(&(group_id, proposal_ref))?,
        );
        let refs_storage_key = build_storage_key(PROPOSAL_QUEUE_REFS_LABEL, &key_json);
        let target_ref = serde_json::to_vec(proposal_ref)?;

        match &self.backing {
            StorageBacking::Shared { inner, unusable } => {
                let mut state = Self::lock_shared(inner, unusable)?;
                state.ensure_writable()?;
                let updated_refs = match state
                    .groups
                    .get(&raw_gid)
                    .and_then(|p| p.openmls_group_values.get(&refs_storage_key))
                {
                    Some(raw) => {
                        let mut items: Vec<Vec<u8>> = serde_json::from_slice(raw)?;
                        if let Some(pos) = items.iter().position(|existing| existing == &target_ref)
                        {
                            items.remove(pos);
                            Some(serde_json::to_vec(&items)?)
                        } else {
                            None
                        }
                    }
                    None => None,
                };
                let has_proposal = state
                    .groups
                    .get(&raw_gid)
                    .is_some_and(|p| p.openmls_group_values.contains_key(&proposal_storage_key));
                if updated_refs.is_none() && !has_proposal {
                    return Ok(());
                }
                state.save_group_for_tx(&raw_gid);
                if let Some(partition) = state.groups.get_mut(&raw_gid) {
                    if let Some(encoded_refs) = updated_refs {
                        partition
                            .openmls_group_values
                            .insert(refs_storage_key, encoded_refs);
                    }
                    partition
                        .openmls_group_values
                        .remove(&proposal_storage_key);
                }
                state.mark_group_dirty(&raw_gid);
                state.bump_mls_group_write(&raw_gid, true);
                Ok(())
            }
            StorageBacking::Isolated(overlay) => {
                let mut state = overlay.lock().map_err(|_| {
                    PartitionedOpenMlsError::Storage(StorageError::Backend(
                        "marmot overlay mutex poisoned".into(),
                    ))
                })?;
                if state.group_id.as_slice() == raw_gid.as_slice() {
                    if let Some(raw) = state.group_values.get(&refs_storage_key) {
                        let mut items: Vec<Vec<u8>> = serde_json::from_slice(raw)?;
                        if let Some(pos) = items.iter().position(|existing| existing == &target_ref)
                        {
                            items.remove(pos);
                            let encoded_refs = serde_json::to_vec(&items)?;
                            state.group_values.insert(refs_storage_key, encoded_refs);
                        }
                    }
                    state.group_values.remove(&proposal_storage_key);
                }
                Ok(())
            }
        }
    }

    fn delete_own_leaf_nodes<GroupId: traits::GroupId<CURRENT_VERSION>>(
        &self,
        group_id: &GroupId,
    ) -> Result<(), Self::Error> {
        self.delete_group_entity(OWN_LEAF_NODES_LABEL, group_id)
    }

    fn delete_group_state<GroupId: traits::GroupId<CURRENT_VERSION>>(
        &self,
        group_id: &GroupId,
    ) -> Result<(), Self::Error> {
        self.delete_group_entity(GROUP_STATE_LABEL, group_id)
    }

    fn clear_proposal_queue<
        GroupId: traits::GroupId<CURRENT_VERSION>,
        ProposalRef: traits::ProposalRef<CURRENT_VERSION>,
    >(
        &self,
        group_id: &GroupId,
    ) -> Result<(), Self::Error> {
        let (raw_gid, _) = canonical_group_id_bytes(group_id)?;
        self.delete_group_labels(&raw_gid, &[QUEUED_PROPOSAL_LABEL, PROPOSAL_QUEUE_REFS_LABEL])
    }

    fn delete_signature_key_pair<
        SignaturePublicKey: traits::SignaturePublicKey<CURRENT_VERSION>,
    >(
        &self,
        public_key: &SignaturePublicKey,
    ) -> Result<(), Self::Error> {
        self.delete_account_raw(SIGNATURE_KEY_PAIR_LABEL, serde_json::to_vec(public_key)?)
    }

    fn delete_encryption_key_pair<EncryptionKey: traits::EncryptionKey<CURRENT_VERSION>>(
        &self,
        public_key: &EncryptionKey,
    ) -> Result<(), Self::Error> {
        self.delete_account_raw(ENCRYPTION_KEY_PAIR_LABEL, serde_json::to_vec(public_key)?)
    }

    fn delete_encryption_epoch_key_pairs<
        GroupId: traits::GroupId<CURRENT_VERSION>,
        EpochKey: traits::EpochKey<CURRENT_VERSION>,
    >(
        &self,
        group_id: &GroupId,
        epoch: &EpochKey,
        leaf_index: u32,
    ) -> Result<(), Self::Error> {
        let (raw_gid, _) = canonical_group_id_bytes(group_id)?;
        let key = epoch_key_pairs_id(group_id, epoch, leaf_index)?;
        self.delete_group_raw(&raw_gid, EPOCH_KEY_PAIRS_LABEL, key)
    }

    fn delete_key_package<KeyPackageRef: traits::HashReference<CURRENT_VERSION>>(
        &self,
        hash_ref: &KeyPackageRef,
    ) -> Result<(), Self::Error> {
        let key_json = serde_json::to_vec(hash_ref)?;
        let raw_ref = extract_raw_hash_ref_from_json(&key_json);
        let storage_key = build_storage_key(KEY_PACKAGE_LABEL, &key_json);
        match &self.backing {
            StorageBacking::Shared { inner, unusable } => {
                let mut state = Self::lock_shared(inner, unusable)?;
                state.ensure_writable()?;
                state.save_account_for_tx();
                let removed_kp = state
                    .account
                    .openmls_account_values
                    .remove(&storage_key)
                    .is_some();
                let removed_wrap = raw_ref
                    .as_deref()
                    .and_then(|r| state.account.welcome_wrap_keys.remove(r))
                    .is_some();
                if removed_kp || removed_wrap {
                    state.mark_account_dirty();
                    state.bump_mls_account_write();
                }
                Ok(())
            }
            StorageBacking::Isolated(overlay) => {
                let mut state = overlay.lock().map_err(|_| {
                    PartitionedOpenMlsError::Storage(StorageError::Backend(
                        "marmot overlay mutex poisoned".into(),
                    ))
                })?;
                state.remove_account(&storage_key);
                Ok(())
            }
        }
    }

    fn delete_psk<PskKey: traits::PskId<CURRENT_VERSION>>(
        &self,
        psk_id: &PskKey,
    ) -> Result<(), Self::Error> {
        self.delete_account_raw(PSK_LABEL, serde_json::to_vec(psk_id)?)
    }

    fn write_application_export_tree<
        GroupId: traits::GroupId<CURRENT_VERSION>,
        ApplicationExportTree: traits::ApplicationExportTree<CURRENT_VERSION>,
    >(
        &self,
        group_id: &GroupId,
        application_export_tree: &ApplicationExportTree,
    ) -> Result<(), Self::Error> {
        self.write_group_entity(
            APPLICATION_EXPORT_TREE_LABEL,
            group_id,
            application_export_tree,
        )
    }

    fn application_export_tree<
        GroupId: traits::GroupId<CURRENT_VERSION>,
        ApplicationExportTree: traits::ApplicationExportTree<CURRENT_VERSION>,
    >(
        &self,
        group_id: &GroupId,
    ) -> Result<Option<ApplicationExportTree>, Self::Error> {
        self.read_group_entity(APPLICATION_EXPORT_TREE_LABEL, group_id)
    }

    fn delete_application_export_tree<
        GroupId: traits::GroupId<CURRENT_VERSION>,
        ApplicationExportTree: traits::ApplicationExportTree<CURRENT_VERSION>,
    >(
        &self,
        group_id: &GroupId,
    ) -> Result<(), Self::Error> {
        self.delete_group_entity(APPLICATION_EXPORT_TREE_LABEL, group_id)
    }
}
