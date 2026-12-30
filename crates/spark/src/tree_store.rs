//! Pure-Rust, `NBS2` XChaCha20-Poly1305 encrypted [`spark_wallet::TreeStore`]
//! implementation backed by [`SparkBlobStore`].
//!
//! Persists Spark leaf ownership, missing-operator flags, spent tombstones,
//! swap completion watermark, and complete ancestor exit chains (`LeafPedigree`)
//! to a dedicated encrypted blob `{storage_key}_tree_store` (sharing the
//! `spark_wallet_{pk}_` prefix so account deletion automatically purges it).
//!
//! Design invariants:
//! - **Ephemeral locks + durable union**: Active reservation locks and
//!   `Semaphore(30)` permits live strictly in memory while the persisted blob
//!   stores the flattened union `leaves ∪ reserved_leaves` alongside `ancestors`
//!   and `spent_leaf_ids`. Crashes mid-payment never freeze spendable balance
//!   for 5 minutes and never lose exit chains.
//! - **Zero-write no-op elision**: Read-only queries, ephemeral `try_reserve_*`,
//!   unchanged `cancel_reservation`, and idle periodic `set_leaves` refreshes
//!   elide blob writes completely.
//! - **Atomic rollback on flush failure**: Mutating calls stage against a cloned
//!   snapshot under `write_lock`, seal + persist via `backend.save_blob`, and
//!   commit in-memory state + release semaphore permits ONLY after persistence
//!   succeeds.
//! - **Cross-platform clock & timeout hygiene**: Wall-clock timestamps bridge
//!   `universal_time` into `platform_utils::time::UNIX_EPOCH + elapsed` and
//!   semaphore waits use `platform_utils::tokio::time::timeout` so `wasm32`
//!   never panics.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use bitcoin::secp256k1::PublicKey;
use bitcoin::Transaction;
use platform_utils::time::{SystemTime as PlatformSystemTime, UNIX_EPOCH as PLATFORM_UNIX_EPOCH};
use platform_utils::tokio::sync::{
    watch, Mutex as AsyncMutex, OwnedSemaphorePermit, Semaphore,
};
use serde::{Deserialize, Serialize};
use spark_wallet::{
    assemble_exit_chains, select_leaves_by_minimum_amount, select_leaves_by_target_amounts,
    LeafPedigree, LeafSelection, Leaves, LeavesReservation, LeavesReservationId,
    ReservationPurpose, ReserveResult, SigningKeyshare, TargetAmounts, TreeNode, TreeNodeId,
    TreeNodeStatus, TreeServiceError, TreeStore, VerifiedLeafKeys,
    DEFAULT_MAX_CONCURRENT_RESERVATIONS, DEFAULT_RESERVATION_TIMEOUT,
};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::crypto_envelope::{open_json, seal_json};
use crate::error::{SparkError, SparkResult};
use crate::storage::SparkBlobStore;

const TREE_STORE_SCHEMA_VERSION: u32 = 1;
const TREE_STORE_DOMAIN_TAG: &str = "spark_tree_store_v1";
const STALE_RESERVATION_MS: u64 = 5 * 60 * 1_000;

/// Canonical encrypted blob key for the persisted Spark `TreeStore`.
/// Shares the `spark_wallet_{pk}_` prefix so account deletion automatically purges it.
pub fn tree_store_blob_key(storage_key: &str) -> String {
    format!("{storage_key}_tree_store")
}

/// Wall-clock `now` returning `platform_utils::time::SystemTime` bridged from
/// `universal_time` so native and `wasm32-unknown-unknown` share one clock without
/// calling disallowed host wall-clock APIs directly.
fn store_now() -> PlatformSystemTime {
    let elapsed = universal_time::SystemTime::now()
        .duration_since(universal_time::UNIX_EPOCH)
        .unwrap_or_default();
    PLATFORM_UNIX_EPOCH + elapsed
}

fn now_ms() -> u64 {
    universal_time::SystemTime::now()
        .duration_since(universal_time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u64::MAX as u128) as u64
}

fn system_time_to_ms(ts: PlatformSystemTime) -> u64 {
    ts.duration_since(PLATFORM_UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u64::MAX as u128) as u64
}

/// Mirrors `spark::tree::chain_backs_exit`: a root leaf (`parent_node_id == None`)
/// needs no ancestors; any non-root leaf needs its immediate parent present in its
/// stored ancestor chain (`store_ancestors` enforces full parent-to-root chains).
fn chain_backs_exit(leaf: &TreeNode, ancestors: &[TreeNode]) -> bool {
    let Some(parent_id) = leaf.parent_node_id.as_ref() else {
        return true;
    };
    ancestors.iter().any(|ancestor| &ancestor.id == parent_id)
}

mod tx_hex {
    use bitcoin::{consensus::encode, Transaction};
    use serde::{de::Error, Deserialize, Deserializer, Serialize, Serializer};

    pub(super) fn serialize<S: Serializer>(
        tx: &Transaction,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        encode::serialize_hex(tx).serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Transaction, D::Error> {
        let hex = String::deserialize(deserializer)?;
        encode::deserialize_hex(&hex).map_err(D::Error::custom)
    }
}

mod optional_tx_hex {
    use bitcoin::{consensus::encode, Transaction};
    use serde::{de::Error, Deserialize, Deserializer, Serialize, Serializer};

    #[allow(clippy::ref_option)]
    pub(super) fn serialize<S: Serializer>(
        tx: &Option<Transaction>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        tx.as_ref().map(encode::serialize_hex).serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Transaction>, D::Error> {
        Option::<String>::deserialize(deserializer)?
            .map(|hex| encode::deserialize_hex(&hex).map_err(D::Error::custom))
            .transpose()
    }
}

/// Compact consensus-hex remote serde representation for `spark_wallet::TreeNode`
/// (3–4x smaller than rust-bitcoin's default JSON struct tree).
#[derive(Serialize, Deserialize)]
#[serde(remote = "TreeNode")]
struct HexTreeNode {
    id: TreeNodeId,
    tree_id: String,
    value: u64,
    parent_node_id: Option<TreeNodeId>,
    #[serde(with = "tx_hex")]
    node_tx: Transaction,
    #[serde(with = "optional_tx_hex")]
    refund_tx: Option<Transaction>,
    #[serde(with = "optional_tx_hex")]
    direct_tx: Option<Transaction>,
    #[serde(with = "optional_tx_hex")]
    direct_refund_tx: Option<Transaction>,
    #[serde(with = "optional_tx_hex")]
    direct_from_cpfp_refund_tx: Option<Transaction>,
    vout: u32,
    verifying_public_key: PublicKey,
    owner_identity_public_key: Option<PublicKey>,
    signing_keyshare: SigningKeyshare,
    status: TreeNodeStatus,
}

#[derive(Serialize, Deserialize)]
struct HexNode(#[serde(with = "HexTreeNode")] TreeNode);

#[derive(Serialize, Deserialize)]
struct PersistedLeaf {
    node: HexNode,
    added_at_ms: u64,
    missing_from_operators: bool,
}

#[derive(Serialize, Deserialize)]
struct PersistedTreeStore {
    version: u32,
    /// Flattened union of unreserved leaves AND currently-reserved leaves
    /// (sorted deterministically by `node.id`).
    leaves: Vec<PersistedLeaf>,
    /// Stored ancestor chains keyed by leaf ID (sorted deterministically by leaf ID).
    ancestors: Vec<(TreeNodeId, Vec<HexNode>)>,
    /// Recently spent leaf IDs with spent timestamp in ms since UNIX_EPOCH.
    spent_leaf_ids: Vec<(TreeNodeId, u64)>,
    /// Timestamp (ms) of most recent swap finalization.
    last_swap_completed_at_ms: Option<u64>,
}

impl PersistedTreeStore {
    fn from_data(data: &TreeStoreData) -> Self {
        let mut leaves: Vec<PersistedLeaf> = data
            .leaves
            .values()
            .chain(
                data.reservations
                    .values()
                    .flat_map(|entry| entry.leaves.iter()),
            )
            .map(|stored| PersistedLeaf {
                node: HexNode(stored.node.clone()),
                added_at_ms: stored.added_at_ms,
                missing_from_operators: stored.missing_from_operators,
            })
            .collect();
        leaves.sort_by(|a, b| a.node.0.id.cmp(&b.node.0.id));

        let mut ancestors: Vec<(TreeNodeId, Vec<HexNode>)> = data
            .ancestors
            .iter()
            .map(|(id, nodes)| {
                (
                    id.clone(),
                    nodes.iter().cloned().map(HexNode).collect::<Vec<_>>(),
                )
            })
            .collect();
        ancestors.sort_by(|a, b| a.0.cmp(&b.0));

        let mut spent_leaf_ids: Vec<(TreeNodeId, u64)> = data
            .spent_leaf_ids
            .iter()
            .map(|(id, ts)| (id.clone(), *ts))
            .collect();
        spent_leaf_ids.sort_by(|a, b| a.0.cmp(&b.0));

        Self {
            version: TREE_STORE_SCHEMA_VERSION,
            leaves,
            ancestors,
            spent_leaf_ids,
            last_swap_completed_at_ms: data.last_swap_completed_at_ms,
        }
    }
}

#[derive(Clone)]
struct StoredLeaf {
    node: TreeNode,
    added_at_ms: u64,
    missing_from_operators: bool,
}

impl StoredLeaf {
    fn new(node: &TreeNode, added_at_ms: u64, missing_from_operators: bool) -> Self {
        Self {
            node: node.clone(),
            added_at_ms,
            missing_from_operators,
        }
    }
}

#[derive(Clone)]
struct ReservationData {
    leaves: Vec<StoredLeaf>,
    purpose: ReservationPurpose,
    pending_change_amount: u64,
    created_at_ms: u64,
}

/// Pure cloneable tree-store state (without `OwnedSemaphorePermit`) so every
/// mutating operation stages cleanly and rolls back atomically on flush failure.
#[derive(Clone, Default)]
struct TreeStoreData {
    leaves: HashMap<TreeNodeId, StoredLeaf>,
    ancestors: HashMap<TreeNodeId, Vec<TreeNode>>,
    reservations: HashMap<LeavesReservationId, ReservationData>,
    spent_leaf_ids: HashMap<TreeNodeId, u64>,
    last_swap_completed_at_ms: Option<u64>,
}

impl TreeStoreData {
    fn selectable_leaves(&self) -> impl Iterator<Item = &StoredLeaf> {
        self.leaves.values().filter(|stored| {
            stored.node.status == TreeNodeStatus::Available && !stored.missing_from_operators
        })
    }

    fn selectable_balance(&self) -> u64 {
        self.selectable_leaves()
            .map(|stored| stored.node.value)
            .fold(0u64, u64::saturating_add)
    }

    fn pending_balance(&self) -> u64 {
        self.reservations
            .values()
            .map(|entry| entry.pending_change_amount)
            .fold(0u64, u64::saturating_add)
    }

    fn all_stored_leaves(&self) -> impl Iterator<Item = &StoredLeaf> {
        self.leaves.values().chain(
            self.reservations
                .values()
                .flat_map(|entry| entry.leaves.iter()),
        )
    }

    fn all_leaf_nodes(&self) -> impl Iterator<Item = &TreeNode> {
        self.all_stored_leaves().map(|stored| &stored.node)
    }

    fn total_leaf_count(&self) -> usize {
        self.leaves.len()
            + self
                .reservations
                .values()
                .map(|entry| entry.leaves.len())
                .sum::<usize>()
    }

    fn find_stored_leaf(&self, id: &TreeNodeId) -> Option<&StoredLeaf> {
        if let Some(stored) = self.leaves.get(id) {
            return Some(stored);
        }
        self.reservations.values().find_map(|entry| {
            entry.leaves.iter().find(|stored| &stored.node.id == id)
        })
    }

    fn contains_leaf(&self, id: &TreeNodeId) -> bool {
        self.find_stored_leaf(id).is_some()
    }
}

/// Returns `true` when the durable on-disk projection of `a` and `b` is
/// semantically identical (ignoring `added_at_ms` bumps and ephemeral
/// unreserved-vs-reserved lock bucket moves).
fn durable_state_eq(a: &TreeStoreData, b: &TreeStoreData) -> bool {
    if a.last_swap_completed_at_ms != b.last_swap_completed_at_ms
        || a.spent_leaf_ids != b.spent_leaf_ids
        || a.ancestors != b.ancestors
        || a.total_leaf_count() != b.total_leaf_count()
    {
        return false;
    }

    for stored_a in a.all_stored_leaves() {
        let Some(stored_b) = b.find_stored_leaf(&stored_a.node.id) else {
            return false;
        };
        if stored_a.missing_from_operators != stored_b.missing_from_operators
            || stored_a.node != stored_b.node
        {
            return false;
        }
    }

    true
}

struct TreeStoreInner {
    data: TreeStoreData,
    permits: HashMap<LeavesReservationId, OwnedSemaphorePermit>,
}

/// Pure-Rust AEAD-encrypted [`spark_wallet::TreeStore`] persisting leaves and
/// complete unilateral exit ancestor chains through [`SparkBlobStore`].
pub struct EncryptedSparkTreeStore<P: SparkBlobStore> {
    master_seed: Zeroizing<[u8; 64]>,
    storage_key: String,
    backend: Arc<P>,
    /// Serializes mutating operations & encrypted blob flushes without blocking readers.
    write_lock: AsyncMutex<()>,
    /// Live committed state; locked only briefly (never held across `.await`).
    state: RwLock<TreeStoreInner>,
    reservation_semaphore: Arc<Semaphore>,
    max_concurrent_reservations: usize,
    reservation_timeout: Duration,
    balance_changed_tx: watch::Sender<()>,
    /// `true` when `open()` hydrated an existing non-empty encrypted tree blob from disk/IDB.
    loaded_from_disk: bool,
}

impl<P: SparkBlobStore> EncryptedSparkTreeStore<P> {
    /// Open an existing encrypted Spark `TreeStore` blob or initialize an empty store.
    ///
    /// Fails closed if a persisted blob fails AEAD authentication (wrong seed or
    /// tampered storage) or carries an unsupported schema version — never silently
    /// wipes leaf or exit-chain state.
    pub async fn open(
        master_seed: Zeroizing<[u8; 64]>,
        storage_key: String,
        backend: Arc<P>,
    ) -> SparkResult<Self> {
        Self::open_with_config(
            master_seed,
            storage_key,
            backend,
            DEFAULT_MAX_CONCURRENT_RESERVATIONS,
            DEFAULT_RESERVATION_TIMEOUT,
        )
        .await
    }

    /// Open with custom concurrency/timeout bounds (primarily for testing).
    pub async fn open_with_config(
        master_seed: Zeroizing<[u8; 64]>,
        storage_key: String,
        backend: Arc<P>,
        max_concurrent_reservations: usize,
        reservation_timeout: Duration,
    ) -> SparkResult<Self> {
        let (data, loaded_from_disk) = match backend.load_blob(&storage_key).await? {
            Some(blob) if !blob.is_empty() => {
                let persisted: PersistedTreeStore =
                    open_json(&master_seed, TREE_STORE_DOMAIN_TAG, &blob)?;
                if persisted.version != TREE_STORE_SCHEMA_VERSION {
                    return Err(SparkError::Storage(format!(
                        "unsupported Spark tree store schema version {}",
                        persisted.version
                    )));
                }

                // Clamp loaded timestamps to `reopen_now_ms - 1` and clear
                // `last_swap_completed_at_ms` so the first post-restart refresh can
                // immediately reconcile leaves consumed while the app was closed
                // (even under backward wall-clock jumps) with zero 5-minute lockout.
                let clamp_ceiling = now_ms().saturating_sub(1);
                let mut data = TreeStoreData::default();
                for persisted_leaf in persisted.leaves {
                    let node = persisted_leaf.node.0;
                    data.leaves.insert(
                        node.id.clone(),
                        StoredLeaf {
                            node,
                            added_at_ms: persisted_leaf.added_at_ms.min(clamp_ceiling),
                            missing_from_operators: persisted_leaf.missing_from_operators,
                        },
                    );
                }
                for (leaf_id, anc_nodes) in persisted.ancestors {
                    data.ancestors
                        .insert(leaf_id, anc_nodes.into_iter().map(|h| h.0).collect());
                }
                for (leaf_id, spent_at_ms) in persisted.spent_leaf_ids {
                    data.spent_leaf_ids
                        .insert(leaf_id, spent_at_ms.min(clamp_ceiling));
                }
                data.last_swap_completed_at_ms = None;
                (data, true)
            }
            _ => (TreeStoreData::default(), false),
        };

        let (balance_changed_tx, _) = watch::channel(());

        Ok(Self {
            master_seed,
            storage_key,
            backend,
            write_lock: AsyncMutex::new(()),
            state: RwLock::new(TreeStoreInner {
                data,
                permits: HashMap::new(),
            }),
            reservation_semaphore: Arc::new(Semaphore::new(max_concurrent_reservations)),
            max_concurrent_reservations,
            reservation_timeout,
            balance_changed_tx,
            loaded_from_disk,
        })
    }

    /// Returns `true` if `open()` loaded an existing encrypted tree blob from storage.
    pub fn was_loaded_from_disk(&self) -> bool {
        self.loaded_from_disk
    }

    /// Stage a state mutation on a cloned `TreeStoreData`, elide disk/IDB writes when
    /// the durable projection is unchanged, persist sealed `NBS2` bytes before commit,
    /// and release semaphore permits + update live state ONLY after persistence succeeds.
    async fn mutate_and_flush<F, R>(&self, force_notify: bool, f: F) -> Result<R, TreeServiceError>
    where
        F: FnOnce(&mut TreeStoreData, &mut Vec<LeavesReservationId>) -> Result<R, TreeServiceError>,
    {
        let _write_guard = self.write_lock.lock().await;
        let (mut staged, balance_before, pending_before) = {
            let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
            (
                guard.data.clone(),
                guard.data.selectable_balance(),
                guard.data.pending_balance(),
            )
        };

        let mut permits_to_drop = Vec::new();
        let result = f(&mut staged, &mut permits_to_drop)?;

        let needs_flush = {
            let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
            !durable_state_eq(&guard.data, &staged)
        };

        if needs_flush {
            let snapshot = PersistedTreeStore::from_data(&staged);
            let sealed = seal_json(&self.master_seed, TREE_STORE_DOMAIN_TAG, &snapshot)
                .map_err(|e| TreeServiceError::Generic(format!("encrypt tree store: {e}")))?;
            self.backend
                .save_blob(&self.storage_key, &sealed)
                .await
                .map_err(|e| TreeServiceError::Generic(format!("persist tree store: {e}")))?;
        }

        let (balance_after, pending_after) = {
            let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
            guard.data = staged;
            for res_id in permits_to_drop {
                guard.permits.remove(&res_id);
            }
            (
                guard.data.selectable_balance(),
                guard.data.pending_balance(),
            )
        };

        if force_notify || balance_after != balance_before || pending_after != pending_before {
            let _ = self.balance_changed_tx.send(());
        }

        Ok(result)
    }

    /// Move `selected` leaves from the unreserved pool into a new ephemeral reservation
    /// and store its semaphore permit (no blob write — leaves remain in the durable union).
    fn reserve_internal(
        inner: &mut TreeStoreInner,
        selected: &[TreeNode],
        purpose: ReservationPurpose,
        permit: OwnedSemaphorePermit,
        pending_change_amount: u64,
    ) -> Result<LeavesReservationId, TreeServiceError> {
        if selected.is_empty() {
            return Err(TreeServiceError::NonReservableLeaves);
        }
        for leaf in selected {
            if !inner.data.leaves.contains_key(&leaf.id) {
                return Err(TreeServiceError::NonReservableLeaves);
            }
        }

        let id = Uuid::new_v4().to_string();
        let stored_leaves: Vec<StoredLeaf> = selected
            .iter()
            .filter_map(|leaf| inner.data.leaves.remove(&leaf.id))
            .collect();
        inner.data.reservations.insert(
            id.clone(),
            ReservationData {
                leaves: stored_leaves,
                purpose,
                pending_change_amount,
                created_at_ms: now_ms(),
            },
        );
        inner.permits.insert(id.clone(), permit);
        Ok(id)
    }

    async fn acquire_reservation_permit(&self) -> Result<OwnedSemaphorePermit, TreeServiceError> {
        platform_utils::tokio::time::timeout(
            self.reservation_timeout,
            self.reservation_semaphore.clone().acquire_owned(),
        )
        .await
        .map_err(|_| TreeServiceError::ResourceBusy {
            max_concurrent: self.max_concurrent_reservations,
            timeout: self.reservation_timeout,
        })?
        .map_err(|_| TreeServiceError::ProcessorShutdown)
    }

    #[cfg(test)]
    pub(crate) fn backdate_reservation_for_test(
        &self,
        id: &LeavesReservationId,
        created_at_ms: u64,
    ) {
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.data.reservations.get_mut(id) {
            entry.created_at_ms = created_at_ms;
        }
    }

    #[cfg(test)]
    pub(crate) fn available_permits_for_test(&self) -> usize {
        self.reservation_semaphore.available_permits()
    }
}

#[cfg_attr(
    not(all(target_family = "wasm", target_os = "unknown")),
    async_trait::async_trait
)]
#[cfg_attr(
    all(target_family = "wasm", target_os = "unknown"),
    async_trait::async_trait(?Send)
)]
impl<P: SparkBlobStore + 'static> TreeStore for EncryptedSparkTreeStore<P> {
    async fn add_leaves(&self, leaves: &[TreeNode]) -> Result<(), TreeServiceError> {
        if leaves.is_empty() {
            return Ok(());
        }
        self.mutate_and_flush(false, |data, _| {
            let now = now_ms();
            for leaf in leaves {
                let mut updated_in_reservation = false;
                for entry in data.reservations.values_mut() {
                    if let Some(stored) = entry.leaves.iter_mut().find(|s| s.node.id == leaf.id) {
                        stored.node = leaf.clone();
                        updated_in_reservation = true;
                        break;
                    }
                }
                if updated_in_reservation {
                    continue;
                }
                data.spent_leaf_ids.remove(&leaf.id);
                data.leaves
                    .insert(leaf.id.clone(), StoredLeaf::new(leaf, now, false));
            }
            Ok(())
        })
        .await
    }

    async fn store_ancestors(&self, pedigrees: &[LeafPedigree]) -> Result<(), TreeServiceError> {
        if pedigrees.is_empty() {
            return Ok(());
        }
        self.mutate_and_flush(false, |data, _| {
            for pedigree in pedigrees {
                if pedigree.ancestors.is_empty() {
                    continue;
                }
                if !data.contains_leaf(&pedigree.leaf.id) {
                    continue;
                }
                data.ancestors
                    .insert(pedigree.leaf.id.clone(), pedigree.ancestors.clone());
            }
            Ok(())
        })
        .await
    }

    async fn leaves_missing_exit_chains(&self) -> Result<Vec<TreeNodeId>, TreeServiceError> {
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        let missing = guard
            .data
            .all_leaf_nodes()
            .filter(|leaf| {
                let stored = guard
                    .data
                    .ancestors
                    .get(&leaf.id)
                    .map_or(&[][..], Vec::as_slice);
                !chain_backs_exit(leaf, stored)
            })
            .map(|leaf| leaf.id.clone())
            .collect();
        Ok(missing)
    }

    async fn get_exit_chains(
        &self,
        leaf_ids: &[TreeNodeId],
    ) -> Result<Vec<LeafPedigree>, TreeServiceError> {
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        let mut pedigrees = Vec::with_capacity(leaf_ids.len());
        for leaf_id in leaf_ids {
            let Some(stored_leaf) = guard.data.find_stored_leaf(leaf_id) else {
                continue;
            };
            // Assemble strictly from this leaf's own ancestor rows so shared ancestor
            // IDs across leaves never cross-contaminate.
            let mut nodes: HashMap<TreeNodeId, TreeNode> = guard
                .data
                .ancestors
                .get(leaf_id)
                .into_iter()
                .flatten()
                .map(|node| (node.id.clone(), node.clone()))
                .collect();
            nodes.insert(stored_leaf.node.id.clone(), stored_leaf.node.clone());
            pedigrees.extend(assemble_exit_chains(&nodes, std::slice::from_ref(leaf_id)));
        }
        Ok(pedigrees)
    }

    async fn get_leaves(&self) -> Result<Leaves, TreeServiceError> {
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        let mut reserved_for_payment = Vec::new();
        let mut reserved_for_swap = Vec::new();
        for entry in guard.data.reservations.values() {
            let nodes = entry.leaves.iter().map(|s| s.node.clone());
            match entry.purpose {
                ReservationPurpose::Payment => reserved_for_payment.extend(nodes),
                ReservationPurpose::Swap => reserved_for_swap.extend(nodes),
            }
        }

        let mut available = Vec::new();
        let mut not_available = Vec::new();
        let mut available_missing_from_operators = Vec::new();
        for stored in guard.data.leaves.values() {
            if stored.node.status != TreeNodeStatus::Available {
                not_available.push(stored.node.clone());
            } else if stored.missing_from_operators {
                available_missing_from_operators.push(stored.node.clone());
            } else {
                available.push(stored.node.clone());
            }
        }

        Ok(Leaves {
            available,
            not_available,
            available_missing_from_operators,
            reserved_for_payment,
            reserved_for_swap,
        })
    }

    async fn get_leaves_with_status(
        &self,
        statuses: &[TreeNodeStatus],
    ) -> Result<Vec<TreeNode>, TreeServiceError> {
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        let matched = guard
            .data
            .all_leaf_nodes()
            .filter(|node| statuses.contains(&node.status))
            .cloned()
            .collect();
        Ok(matched)
    }

    async fn get_available_balance(&self) -> Result<u64, TreeServiceError> {
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        let unreserved_available = guard
            .data
            .leaves
            .values()
            .filter(|stored| stored.node.status == TreeNodeStatus::Available)
            .map(|stored| stored.node.value)
            .fold(0u64, u64::saturating_add);
        let swap_reserved = guard
            .data
            .reservations
            .values()
            .filter(|entry| entry.purpose == ReservationPurpose::Swap)
            .flat_map(|entry| entry.leaves.iter())
            .map(|stored| stored.node.value)
            .fold(0u64, u64::saturating_add);
        Ok(unreserved_available.saturating_add(swap_reserved))
    }

    async fn get_verified_leaf_keys(
        &self,
    ) -> Result<HashMap<TreeNodeId, VerifiedLeafKeys>, TreeServiceError> {
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        let keys = guard
            .data
            .all_leaf_nodes()
            .map(|leaf| {
                (
                    leaf.id.clone(),
                    VerifiedLeafKeys {
                        verifying_public_key: leaf.verifying_public_key,
                        signing_keyshare_public_key: leaf.signing_keyshare.public_key,
                    },
                )
            })
            .collect();
        Ok(keys)
    }

    async fn set_leaves(
        &self,
        leaves: &[TreeNode],
        missing_operators_leaves: &[TreeNode],
        refresh_started_at: PlatformSystemTime,
    ) -> Result<(), TreeServiceError> {
        let refresh_ms = system_time_to_ms(refresh_started_at);
        self.mutate_and_flush(false, |data, permits_to_drop| {
            let now = now_ms();

            // 1. Expire stale in-memory reservations older than 5 minutes, returning
            //    their leaves to the unreserved pool and releasing their permits.
            let expired_ids: Vec<LeavesReservationId> = data
                .reservations
                .iter()
                .filter(|(_, entry)| now.saturating_sub(entry.created_at_ms) >= STALE_RESERVATION_MS)
                .map(|(id, _)| id.clone())
                .collect();
            for res_id in expired_ids {
                if let Some(entry) = data.reservations.remove(&res_id) {
                    permits_to_drop.push(res_id);
                    for stored in entry.leaves {
                        data.leaves.entry(stored.node.id.clone()).or_insert(stored);
                    }
                }
            }

            // 2. Swap guard: skip pool update during an active swap or if a swap
            //    completed after this refresh started.
            let has_active_swap = data
                .reservations
                .values()
                .any(|entry| entry.purpose == ReservationPurpose::Swap);
            let swap_completed_during_refresh = data
                .last_swap_completed_at_ms
                .is_some_and(|completed_ms| completed_ms >= refresh_ms);
            if has_active_swap || swap_completed_during_refresh {
                return Ok(());
            }

            // 3. Prune spent tombstones older than `refresh_started_at`.
            data.spent_leaf_ids
                .retain(|_, spent_at_ms| *spent_at_ms >= refresh_ms);

            // 4. Rebuild unreserved pool from refresh data (excluding recently spent leaves).
            let old_leaves = std::mem::take(&mut data.leaves);
            for leaf in leaves {
                if !data.spent_leaf_ids.contains_key(&leaf.id) {
                    data.leaves
                        .insert(leaf.id.clone(), StoredLeaf::new(leaf, now, false));
                }
            }
            // Applied second so a leaf appearing in both lists ends up flagged missing.
            for leaf in missing_operators_leaves {
                if !data.spent_leaf_ids.contains_key(&leaf.id) {
                    data.leaves
                        .insert(leaf.id.clone(), StoredLeaf::new(leaf, now, true));
                }
            }

            // 5. Preserve unreserved leaves added after `refresh_started_at`.
            for (id, stored) in old_leaves {
                if stored.added_at_ms >= refresh_ms && !data.leaves.contains_key(&id) {
                    data.leaves.insert(id, stored);
                }
            }

            // 6. Refresh reserved leaves in place and keep them out of the unreserved pool.
            for entry in data.reservations.values_mut() {
                for stored in &mut entry.leaves {
                    if let Some(fresh) = data.leaves.remove(&stored.node.id) {
                        *stored = fresh;
                    }
                }
            }

            // 7. Prune ancestor chains whose leaf is no longer held in pool or reservations.
            if !data.ancestors.is_empty() {
                let reserved_ids: HashSet<TreeNodeId> = data
                    .reservations
                    .values()
                    .flat_map(|entry| entry.leaves.iter().map(|s| s.node.id.clone()))
                    .collect();
                data.ancestors
                    .retain(|id, _| data.leaves.contains_key(id) || reserved_ids.contains(id));
            }

            Ok(())
        })
        .await
    }

    async fn cancel_reservation(
        &self,
        id: &LeavesReservationId,
        leaves_to_keep: &[TreeNode],
    ) -> Result<(), TreeServiceError> {
        self.mutate_and_flush(false, |data, permits_to_drop| {
            let removed = data.reservations.remove(id);
            let prior_ids: Vec<TreeNodeId> = match &removed {
                Some(entry) => {
                    permits_to_drop.push(id.clone());
                    entry.leaves.iter().map(|s| s.node.id.clone()).collect()
                }
                None => Vec::new(),
            };

            let keep_ids: HashSet<&TreeNodeId> = leaves_to_keep.iter().map(|l| &l.id).collect();
            for dropped in &prior_ids {
                if !keep_ids.contains(dropped) {
                    data.ancestors.remove(dropped);
                }
            }

            let now = now_ms();
            for leaf in leaves_to_keep {
                data.spent_leaf_ids.remove(&leaf.id);
                data.leaves
                    .insert(leaf.id.clone(), StoredLeaf::new(leaf, now, false));
            }
            Ok(())
        })
        .await
    }

    async fn finalize_reservation(
        &self,
        id: &LeavesReservationId,
        new_leaves: Option<&[TreeNode]>,
    ) -> Result<(), TreeServiceError> {
        self.mutate_and_flush(false, |data, permits_to_drop| {
            let now = now_ms();
            if let Some(entry) = data.reservations.remove(id) {
                permits_to_drop.push(id.clone());
                for stored in &entry.leaves {
                    data.spent_leaf_ids.insert(stored.node.id.clone(), now);
                    data.ancestors.remove(&stored.node.id);
                }
                if entry.purpose == ReservationPurpose::Swap && new_leaves.is_some() {
                    data.last_swap_completed_at_ms = Some(now);
                }
            }
            if let Some(resulting_leaves) = new_leaves {
                for leaf in resulting_leaves {
                    data.spent_leaf_ids.remove(&leaf.id);
                    data.leaves
                        .insert(leaf.id.clone(), StoredLeaf::new(leaf, now, false));
                }
            }
            Ok(())
        })
        .await
    }

    async fn try_reserve_leaves(
        &self,
        target_amounts: Option<&TargetAmounts>,
        exact_only: bool,
        purpose: ReservationPurpose,
    ) -> Result<ReserveResult, TreeServiceError> {
        let permit = self.acquire_reservation_permit().await?;
        let _write_guard = self.write_lock.lock().await;

        let (result, should_notify) = {
            let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
            let balance_before = guard.data.selectable_balance();
            let pending_before = guard.data.pending_balance();
            let target_amount = target_amounts.map_or(0, TargetAmounts::total_sats);

            let leaves: Vec<TreeNode> = guard
                .data
                .selectable_leaves()
                .map(|stored| stored.node.clone())
                .collect();

            let res = match select_leaves_by_target_amounts(&leaves, target_amounts) {
                Ok(target_leaves) => {
                    let selected = [
                        target_leaves.amount_leaves,
                        target_leaves.fee_leaves.unwrap_or_default(),
                    ]
                    .concat();
                    Self::reserve_internal(&mut guard, &selected, purpose, permit, 0)
                        .map(|id| ReserveResult::Success(LeavesReservation::new(selected, id)))
                }
                Err(_) if !exact_only => {
                    if let Ok(Some(selected)) =
                        select_leaves_by_minimum_amount(&leaves, target_amount)
                    {
                        let reserved_amount: u64 = selected.iter().map(|l| l.value).sum();
                        let pending_change_amount = if target_amount > 0 {
                            reserved_amount.saturating_sub(target_amount)
                        } else {
                            0
                        };
                        Self::reserve_internal(
                            &mut guard,
                            &selected,
                            purpose,
                            permit,
                            pending_change_amount,
                        )
                        .map(|id| ReserveResult::Success(LeavesReservation::new(selected, id)))
                    } else if balance_before.saturating_add(pending_before) >= target_amount {
                        Ok(ReserveResult::WaitForPending {
                            needed: target_amount,
                            available: balance_before,
                            pending: pending_before,
                        })
                    } else {
                        Ok(ReserveResult::InsufficientFunds)
                    }
                }
                Err(_) => {
                    if balance_before.saturating_add(pending_before) >= target_amount {
                        Ok(ReserveResult::WaitForPending {
                            needed: target_amount,
                            available: balance_before,
                            pending: pending_before,
                        })
                    } else {
                        Ok(ReserveResult::InsufficientFunds)
                    }
                }
            };

            let balance_after = guard.data.selectable_balance();
            let pending_after = guard.data.pending_balance();
            (
                res,
                balance_after != balance_before || pending_after != pending_before,
            )
        };

        if should_notify {
            let _ = self.balance_changed_tx.send(());
        }
        result
    }

    async fn try_reserve_leaves_by_ids(
        &self,
        leaf_ids: &[TreeNodeId],
        purpose: ReservationPurpose,
    ) -> Result<LeavesReservation, TreeServiceError> {
        let permit = self.acquire_reservation_permit().await?;
        let _write_guard = self.write_lock.lock().await;

        let (result, should_notify) = {
            let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
            let balance_before = guard.data.selectable_balance();
            let pending_before = guard.data.pending_balance();

            let unique_ids: HashSet<&TreeNodeId> = leaf_ids.iter().collect();
            let res = if leaf_ids.is_empty() || unique_ids.len() != leaf_ids.len() {
                Err(TreeServiceError::NonReservableLeaves)
            } else {
                let mut selected = Vec::with_capacity(leaf_ids.len());
                let mut all_reservable = true;
                for id in leaf_ids {
                    match guard.data.leaves.get(id) {
                        Some(stored)
                            if stored.node.status == TreeNodeStatus::Available
                                && !stored.missing_from_operators =>
                        {
                            selected.push(stored.node.clone());
                        }
                        _ => {
                            all_reservable = false;
                            break;
                        }
                    }
                }
                if all_reservable {
                    Self::reserve_internal(&mut guard, &selected, purpose, permit, 0)
                        .map(|id| LeavesReservation::new(selected, id))
                } else {
                    Err(TreeServiceError::NonReservableLeaves)
                }
            };

            let balance_after = guard.data.selectable_balance();
            let pending_after = guard.data.pending_balance();
            (
                res,
                balance_after != balance_before || pending_after != pending_before,
            )
        };

        if should_notify {
            let _ = self.balance_changed_tx.send(());
        }
        result
    }

    async fn try_select_leaves(
        &self,
        target_amounts: Option<&TargetAmounts>,
    ) -> Result<LeafSelection, TreeServiceError> {
        let leaves: Vec<TreeNode> = {
            let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
            guard
                .data
                .selectable_leaves()
                .map(|stored| stored.node.clone())
                .collect()
        };

        if let Ok(target_leaves) = select_leaves_by_target_amounts(&leaves, target_amounts) {
            let selected = [
                target_leaves.amount_leaves,
                target_leaves.fee_leaves.unwrap_or_default(),
            ]
            .concat();
            return Ok(LeafSelection::Exact(selected));
        }
        let target_amount = target_amounts.map_or(0, TargetAmounts::total_sats);
        match select_leaves_by_minimum_amount(&leaves, target_amount) {
            Ok(Some(selected)) => Ok(LeafSelection::SwapNeeded(selected)),
            _ => Err(TreeServiceError::InsufficientFunds),
        }
    }

    async fn now(&self) -> Result<PlatformSystemTime, TreeServiceError> {
        Ok(store_now())
    }

    fn subscribe_balance_changes(&self) -> watch::Receiver<()> {
        self.balance_changed_tx.subscribe()
    }

    async fn update_reservation(
        &self,
        reservation_id: &LeavesReservationId,
        reserved_leaves: &[TreeNode],
        change_leaves: &[TreeNode],
    ) -> Result<LeavesReservation, TreeServiceError> {
        // Always notify after swap update so waiters learn a swap completed even
        // if net selectable balance stayed 0 -> 0.
        self.mutate_and_flush(true, |data, _| {
            let old_entry = data.reservations.remove(reservation_id).ok_or_else(|| {
                TreeServiceError::Generic(format!("Reservation {reservation_id} not found"))
            })?;
            let purpose = old_entry.purpose;
            let now = now_ms();

            let next_ids: HashSet<&TreeNodeId> = reserved_leaves
                .iter()
                .chain(change_leaves.iter())
                .map(|leaf| &leaf.id)
                .collect();
            for stored in &old_entry.leaves {
                data.ancestors.remove(&stored.node.id);
                if !next_ids.contains(&stored.node.id) {
                    data.spent_leaf_ids.insert(stored.node.id.clone(), now);
                }
            }

            for leaf in reserved_leaves {
                data.spent_leaf_ids.remove(&leaf.id);
                data.leaves.remove(&leaf.id);
            }
            for leaf in change_leaves {
                data.spent_leaf_ids.remove(&leaf.id);
                data.leaves
                    .insert(leaf.id.clone(), StoredLeaf::new(leaf, now, false));
            }

            let reserved: Vec<StoredLeaf> = reserved_leaves
                .iter()
                .map(|leaf| StoredLeaf::new(leaf, now, false))
                .collect();
            data.reservations.insert(
                reservation_id.clone(),
                ReservationData {
                    leaves: reserved,
                    purpose,
                    pending_change_amount: 0,
                    created_at_ms: now,
                },
            );

            Ok(LeavesReservation::new(
                reserved_leaves.to_vec(),
                reservation_id.clone(),
            ))
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use breez_sdk_spark::tree_store_tests::{
        self, create_test_node_with_parent, create_test_tree_node,
    };

    use super::*;
    use crate::storage::InMemorySparkBlobStore;

    async fn fresh_tree_store() -> EncryptedSparkTreeStore<InMemorySparkBlobStore> {
        let backend = Arc::new(InMemorySparkBlobStore::new());
        EncryptedSparkTreeStore::open(
            Zeroizing::new([0x42u8; 64]),
            tree_store_blob_key("spark_wallet_test_12345678"),
            backend,
        )
        .await
        .unwrap()
    }

    macro_rules! tree_conformance_test {
        ($name:ident) => {
            #[tokio::test]
            async fn $name() {
                let store = fresh_tree_store().await;
                tree_store_tests::$name(&store).await;
            }
        };
    }

    // All 85 official upstream `breez_sdk_spark::tree_store_tests` conformance checks.
    tree_conformance_test!(test_upsert_and_get_leaf);
    tree_conformance_test!(test_get_exit_chain_missing_ancestor);
    tree_conformance_test!(test_get_exit_chains);
    tree_conformance_test!(test_incomplete_pedigree_still_spendable);
    tree_conformance_test!(test_exit_chain_after_swap_update);
    tree_conformance_test!(test_exit_chain_after_cancel_reparent);
    tree_conformance_test!(test_node_update_in_place);
    tree_conformance_test!(test_leaf_reparented_by_renewal);
    tree_conformance_test!(test_ancestor_not_returned_as_leaf);
    tree_conformance_test!(test_store_ancestors_backfills_chain);
    tree_conformance_test!(test_stored_chain_survives_refresh_and_dies_with_its_leaf);
    tree_conformance_test!(test_store_ancestors_does_not_revive_spent_leaf);
    tree_conformance_test!(test_store_ancestors_for_absent_leaf);
    tree_conformance_test!(test_unshared_ancestor_deleted_with_leaf);
    tree_conformance_test!(test_shared_ancestor_survives_leaf_deletion);
    tree_conformance_test!(test_empty_pedigree_keeps_stored_chain);
    tree_conformance_test!(test_stored_chain_replaces_previous);
    tree_conformance_test!(test_leaves_missing_exit_chains);
    tree_conformance_test!(test_stored_chain_survives_refresh);
    tree_conformance_test!(test_reparented_leaf_needs_its_chain_again);
    tree_conformance_test!(test_new);
    tree_conformance_test!(test_get_verified_leaf_keys);
    tree_conformance_test!(test_get_leaves_with_status);
    tree_conformance_test!(test_add_leaves);
    tree_conformance_test!(test_add_leaves_duplicate_ids);
    tree_conformance_test!(test_set_leaves);
    tree_conformance_test!(test_set_leaves_across_chunk_boundary);
    tree_conformance_test!(test_set_leaves_with_reservations);
    tree_conformance_test!(test_set_leaves_preserves_reservations_for_in_flight_swaps);
    tree_conformance_test!(test_reserve_leaves);
    tree_conformance_test!(test_reserve_leaves_by_ids);
    tree_conformance_test!(test_reserve_leaves_by_ids_not_available);
    tree_conformance_test!(test_reserve_leaves_by_ids_preserves_order);
    tree_conformance_test!(test_try_select_leaves);
    tree_conformance_test!(test_cancel_reservation);
    tree_conformance_test!(test_cancel_reservation_drops_unkept_leaves);
    tree_conformance_test!(test_cancel_reservation_drops_all_when_keep_empty);
    tree_conformance_test!(test_cancel_reservation_nonexistent);
    tree_conformance_test!(test_cancel_reservation_nonexistent_keeps_leaves);
    tree_conformance_test!(test_finalize_reservation);
    tree_conformance_test!(test_finalize_reservation_nonexistent);
    tree_conformance_test!(test_multiple_reservations);
    tree_conformance_test!(test_reservation_ids_are_unique);
    tree_conformance_test!(test_non_reservable_leaves);
    tree_conformance_test!(test_reserve_leaves_empty);
    tree_conformance_test!(test_swap_reservation_included_in_balance);
    tree_conformance_test!(test_payment_reservation_excluded_from_balance);
    tree_conformance_test!(test_try_reserve_success);
    tree_conformance_test!(test_try_reserve_insufficient_funds);
    tree_conformance_test!(test_try_reserve_wait_for_pending);
    tree_conformance_test!(test_try_reserve_min_amount_with_leaves_above_individual_target);
    tree_conformance_test!(test_try_reserve_min_amount_exact_denominations_above_individual);
    tree_conformance_test!(test_try_reserve_fail_immediately_when_insufficient);
    tree_conformance_test!(test_balance_change_notification);
    tree_conformance_test!(test_pending_cleared_on_cancel);
    tree_conformance_test!(test_pending_cleared_on_finalize);
    tree_conformance_test!(test_notification_after_swap_with_exact_amount);
    tree_conformance_test!(test_notification_on_pending_balance_change);
    tree_conformance_test!(test_spent_leaves_not_restored_by_set_leaves);
    tree_conformance_test!(test_set_leaves_skips_chains_of_spent_leaves);
    tree_conformance_test!(test_spent_ids_cleaned_up_when_no_longer_in_refresh);
    tree_conformance_test!(test_add_leaves_not_deleted_by_set_leaves);
    tree_conformance_test!(test_old_leaves_deleted_by_set_leaves);
    tree_conformance_test!(test_change_leaves_from_swap_protected);
    tree_conformance_test!(test_finalize_with_new_leaves_protected);
    tree_conformance_test!(test_add_leaves_clears_spent_status);
    tree_conformance_test!(test_set_leaves_skipped_during_active_swap);
    tree_conformance_test!(test_set_leaves_skipped_after_swap_completes_during_refresh);
    tree_conformance_test!(test_set_leaves_proceeds_after_swap_when_refresh_starts_later);
    tree_conformance_test!(test_payment_reservation_does_not_block_set_leaves);
    tree_conformance_test!(test_update_reservation_basic);
    tree_conformance_test!(test_update_reservation_nonexistent);
    tree_conformance_test!(test_update_reservation_clears_pending);
    tree_conformance_test!(test_update_reservation_preserves_purpose);
    tree_conformance_test!(test_get_leaves_not_available);
    tree_conformance_test!(test_get_leaves_missing_operators_filters_spent);
    tree_conformance_test!(test_missing_operators_replaced_on_set_leaves);
    tree_conformance_test!(test_add_leaves_clears_missing_from_operators);
    tree_conformance_test!(test_missing_from_operators_leaves_are_not_selectable);
    tree_conformance_test!(test_missing_from_operators_leaf_not_available);
    tree_conformance_test!(test_reserve_with_none_target_reserves_all);
    tree_conformance_test!(test_reserve_skips_non_available_leaves);
    tree_conformance_test!(test_add_leaves_empty_slice);
    tree_conformance_test!(test_full_payment_cycle);
    tree_conformance_test!(test_set_leaves_replaces_fully);

    // ── Custom Persistence, Encryption, Crash-Safety & Rollback Tests ──

    struct InstrumentedBlobStore {
        inner: InMemorySparkBlobStore,
        fail_saves: AtomicBool,
        save_count: AtomicUsize,
    }

    impl InstrumentedBlobStore {
        fn new() -> Self {
            Self {
                inner: InMemorySparkBlobStore::new(),
                fail_saves: AtomicBool::new(false),
                save_count: AtomicUsize::new(0),
            }
        }

        fn set_fail_saves(&self, fail: bool) {
            self.fail_saves.store(fail, Ordering::SeqCst);
        }

        fn saves(&self) -> usize {
            self.save_count.load(Ordering::SeqCst)
        }
    }

    #[cfg_attr(
        not(all(target_family = "wasm", target_os = "unknown")),
        async_trait::async_trait
    )]
    #[cfg_attr(
        all(target_family = "wasm", target_os = "unknown"),
        async_trait::async_trait(?Send)
    )]
    impl SparkBlobStore for InstrumentedBlobStore {
        async fn load_blob(&self, key: &str) -> SparkResult<Option<Vec<u8>>> {
            self.inner.load_blob(key).await
        }

        async fn save_blob(&self, key: &str, data: &[u8]) -> SparkResult<()> {
            self.save_count.fetch_add(1, Ordering::SeqCst);
            if self.fail_saves.load(Ordering::SeqCst) {
                return Err(SparkError::Storage(
                    "simulated disk full / IDB quota failure".into(),
                ));
            }
            self.inner.save_blob(key, data).await
        }

        async fn delete_blob(&self, key: &str) -> SparkResult<()> {
            self.inner.delete_blob(key).await
        }
    }

    #[tokio::test]
    async fn reopen_preserves_leaves_ancestors_and_exit_chains() {
        let backend = Arc::new(InMemorySparkBlobStore::new());
        let seed = Zeroizing::new([0x33u8; 64]);
        let key = tree_store_blob_key("spark_wallet_pk_deadbeef");
        assert_eq!(key, "spark_wallet_pk_deadbeef_tree_store");

        let root = create_test_node_with_parent("root", None, TreeNodeStatus::Splitted);
        let mid = create_test_node_with_parent("mid", Some("root"), TreeNodeStatus::Splitted);
        let mut leaf =
            create_test_node_with_parent("leaf", Some("mid"), TreeNodeStatus::Available);
        leaf.value = 21_000;
        leaf.refund_tx = Some(leaf.node_tx.clone());

        {
            let store = EncryptedSparkTreeStore::open(seed.clone(), key.clone(), backend.clone())
                .await
                .unwrap();
            assert!(!store.was_loaded_from_disk());
            store
                .add_leaves(std::slice::from_ref(&leaf))
                .await
                .unwrap();
            store
                .store_ancestors(&[LeafPedigree {
                    leaf: leaf.clone(),
                    ancestors: vec![mid.clone(), root.clone()],
                }])
                .await
                .unwrap();
        }

        let raw = backend.raw_blob(&key).expect("tree store blob written");
        assert_eq!(&raw[..4], b"NBS2");
        assert!(!String::from_utf8_lossy(&raw).contains("leaf"));

        let reopened = EncryptedSparkTreeStore::open(seed, key, backend)
            .await
            .unwrap();
        assert!(reopened.was_loaded_from_disk());
        assert!(reopened.leaves_missing_exit_chains().await.unwrap().is_empty());
        assert_eq!(reopened.get_available_balance().await.unwrap(), 21_000);

        let chains = reopened
            .get_exit_chains(std::slice::from_ref(&leaf.id))
            .await
            .unwrap();
        assert_eq!(chains.len(), 1);
        assert_eq!(chains[0].leaf, leaf);
        assert_eq!(chains[0].ancestors, vec![mid, root]);
    }

    #[tokio::test]
    async fn reopen_wrong_seed_and_tampered_blob_fail_closed() {
        let backend = Arc::new(InMemorySparkBlobStore::new());
        let seed_a = Zeroizing::new([0x11u8; 64]);
        let seed_b = Zeroizing::new([0x22u8; 64]);
        let key = tree_store_blob_key("spark_wallet_pk_aabbccdd");

        {
            let store = EncryptedSparkTreeStore::open(seed_a.clone(), key.clone(), backend.clone())
                .await
                .unwrap();
            let leaf = create_test_tree_node("node1", 5_000);
            store.add_leaves(&[leaf]).await.unwrap();
        }

        let original_blob = backend.raw_blob(&key).unwrap();
        assert!(
            EncryptedSparkTreeStore::open(seed_b, key.clone(), backend.clone())
                .await
                .is_err(),
            "wrong seed must fail closed"
        );
        assert_eq!(
            backend.raw_blob(&key).as_deref(),
            Some(original_blob.as_slice()),
            "failed open must never overwrite persisted blob"
        );

        let mut tampered = original_blob;
        let last = tampered.len() - 1;
        tampered[last] ^= 0x40;
        backend.save_blob(&key, &tampered).await.unwrap();
        assert!(
            EncryptedSparkTreeStore::open(seed_a, key, backend)
                .await
                .is_err(),
            "tampered ciphertext must fail closed"
        );
    }

    #[tokio::test]
    async fn reopen_unsupported_schema_version_fails_closed() {
        let backend = Arc::new(InMemorySparkBlobStore::new());
        let seed = Zeroizing::new([0x44u8; 64]);
        let key = tree_store_blob_key("spark_wallet_pk_ver");

        let future_blob = PersistedTreeStore {
            version: TREE_STORE_SCHEMA_VERSION + 99,
            leaves: Vec::new(),
            ancestors: Vec::new(),
            spent_leaf_ids: Vec::new(),
            last_swap_completed_at_ms: None,
        };
        let sealed = seal_json(&seed, TREE_STORE_DOMAIN_TAG, &future_blob).unwrap();
        backend.save_blob(&key, &sealed).await.unwrap();

        assert!(
            EncryptedSparkTreeStore::open(seed, key, backend)
                .await
                .is_err(),
            "unknown schema version must fail closed"
        );
    }

    #[tokio::test]
    async fn reopen_after_crash_while_reserved_restores_spendable_leaves_and_chains() {
        let backend = Arc::new(InMemorySparkBlobStore::new());
        let seed = Zeroizing::new([0x55u8; 64]);
        let key = tree_store_blob_key("spark_wallet_pk_crash");

        let root = create_test_node_with_parent("root", None, TreeNodeStatus::Splitted);
        let mut leaf_pay =
            create_test_node_with_parent("pay_leaf", Some("root"), TreeNodeStatus::Available);
        leaf_pay.value = 1_000;
        let mut leaf_swap =
            create_test_node_with_parent("swap_leaf", Some("root"), TreeNodeStatus::Available);
        leaf_swap.value = 2_000;

        {
            let store = EncryptedSparkTreeStore::open(seed.clone(), key.clone(), backend.clone())
                .await
                .unwrap();
            store
                .add_leaves(&[leaf_pay.clone(), leaf_swap.clone()])
                .await
                .unwrap();
            store
                .store_ancestors(&[
                    LeafPedigree {
                        leaf: leaf_pay.clone(),
                        ancestors: vec![root.clone()],
                    },
                    LeafPedigree {
                        leaf: leaf_swap.clone(),
                        ancestors: vec![root.clone()],
                    },
                ])
                .await
                .unwrap();

            // Reserve both leaves (one Payment, one Swap), then drop store without cancel/finalize
            // to simulate an abrupt mobile/tab crash mid-payment.
            store
                .try_reserve_leaves_by_ids(
                    std::slice::from_ref(&leaf_pay.id),
                    ReservationPurpose::Payment,
                )
                .await
                .unwrap();
            store
                .try_reserve_leaves_by_ids(
                    std::slice::from_ref(&leaf_swap.id),
                    ReservationPurpose::Swap,
                )
                .await
                .unwrap();
        }

        // Reopen: zero 5-minute lockout — both leaves are immediately available with full exit chains.
        let reopened = EncryptedSparkTreeStore::open(seed, key, backend)
            .await
            .unwrap();
        let all = reopened.get_leaves().await.unwrap();
        assert_eq!(all.available.len(), 2);
        assert!(all.reserved_for_payment.is_empty());
        assert!(all.reserved_for_swap.is_empty());
        assert_eq!(reopened.get_available_balance().await.unwrap(), 3_000);
        assert!(reopened.leaves_missing_exit_chains().await.unwrap().is_empty());

        // An immediate `set_leaves` at `store.now()` reconciles stale leaves consumed while offline
        // (validating the reopen `added_at_ms` clamp and cleared `last_swap_completed_at_ms`).
        let refresh_now = reopened.now().await.unwrap();
        reopened
            .set_leaves(std::slice::from_ref(&leaf_swap), &[], refresh_now)
            .await
            .unwrap();
        let after = reopened.get_leaves().await.unwrap();
        assert_eq!(after.available.len(), 1);
        assert_eq!(after.available[0].id, leaf_swap.id);
        assert!(reopened.leaves_missing_exit_chains().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn flush_failure_rolls_back_state_and_permits() {
        let backend = Arc::new(InstrumentedBlobStore::new());
        let seed = Zeroizing::new([0x66u8; 64]);
        let key = tree_store_blob_key("spark_wallet_pk_rollback");
        let store = EncryptedSparkTreeStore::open(seed.clone(), key.clone(), backend.clone())
            .await
            .unwrap();

        let root = create_test_node_with_parent("root", None, TreeNodeStatus::Splitted);
        let mut leaf1 =
            create_test_node_with_parent("leaf1", Some("root"), TreeNodeStatus::Available);
        leaf1.value = 1_000;
        let mut leaf2 =
            create_test_node_with_parent("leaf2", Some("root"), TreeNodeStatus::Available);
        leaf2.value = 2_000;

        store
            .add_leaves(&[leaf1.clone(), leaf2.clone()])
            .await
            .unwrap();
        let res = store
            .try_reserve_leaves_by_ids(
                std::slice::from_ref(&leaf1.id),
                ReservationPurpose::Payment,
            )
            .await
            .unwrap();
        let permits_while_reserved = store.available_permits_for_test();
        assert_eq!(
            permits_while_reserved,
            DEFAULT_MAX_CONCURRENT_RESERVATIONS - 1
        );

        // Simulate persistence failure: every flushing mutation must fail and roll back cleanly.
        backend.set_fail_saves(true);

        let leaf3 = create_test_tree_node("leaf3", 3_000);
        assert!(store.add_leaves(&[leaf3.clone()]).await.is_err());
        assert_eq!(store.get_leaves().await.unwrap().available.len(), 1);

        assert!(
            store
                .store_ancestors(&[LeafPedigree {
                    leaf: leaf2.clone(),
                    ancestors: vec![root],
                }])
                .await
                .is_err()
        );
        assert_eq!(store.leaves_missing_exit_chains().await.unwrap().len(), 2);

        assert!(store.finalize_reservation(&res.id, None).await.is_err());
        // Reservation AND its semaphore permit must remain intact after failed finalize.
        assert_eq!(store.available_permits_for_test(), permits_while_reserved);
        assert_eq!(
            store.get_leaves().await.unwrap().reserved_for_payment.len(),
            1
        );

        let swap_out = create_test_tree_node("swap_out", 500);
        let change = create_test_tree_node("change", 500);
        assert!(
            store
                .update_reservation(&res.id, &[swap_out], &[change])
                .await
                .is_err()
        );
        assert_eq!(
            store.get_leaves().await.unwrap().reserved_for_payment[0].id,
            leaf1.id
        );

        let future = store.now().await.unwrap() + Duration::from_secs(10);
        assert!(store.set_leaves(&[leaf3], &[], future).await.is_err());
        assert_eq!(store.get_leaves().await.unwrap().available[0].id, leaf2.id);

        // Re-opening matches rolled-back in-memory state.
        let reopened = EncryptedSparkTreeStore::open(seed, key, backend)
            .await
            .unwrap();
        assert_eq!(reopened.get_leaves().await.unwrap().available.len(), 2);
    }

    #[tokio::test]
    async fn noop_set_leaves_and_try_reserve_elide_blob_writes() {
        let backend = Arc::new(InstrumentedBlobStore::new());
        let seed = Zeroizing::new([0x77u8; 64]);
        let key = tree_store_blob_key("spark_wallet_pk_elide");
        let store = EncryptedSparkTreeStore::open(seed, key, backend.clone())
            .await
            .unwrap();

        let leaf1 = create_test_tree_node("node1", 1_000);
        let leaf2 = create_test_tree_node("node2", 2_000);
        store
            .add_leaves(&[leaf1.clone(), leaf2.clone()])
            .await
            .unwrap();
        assert_eq!(backend.saves(), 1);

        // Ephemeral reservation acquisition performs ZERO blob writes.
        let r1 = match store
            .try_reserve_leaves(
                Some(&TargetAmounts::new_amount_and_fee(1_000, None)),
                true,
                ReservationPurpose::Payment,
            )
            .await
            .unwrap()
        {
            ReserveResult::Success(r) => r,
            other => panic!("expected Success, got {other:?}"),
        };
        let r2 = store
            .try_reserve_leaves_by_ids(
                std::slice::from_ref(&leaf2.id),
                ReservationPurpose::Swap,
            )
            .await
            .unwrap();
        assert_eq!(backend.saves(), 1, "try_reserve_* must elide blob writes");

        // Cancelling with unchanged leaves performs ZERO blob writes.
        store.cancel_reservation(&r1.id, &r1.leaves).await.unwrap();
        store.cancel_reservation(&r2.id, &r2.leaves).await.unwrap();
        assert_eq!(
            backend.saves(),
            1,
            "unchanged cancel_reservation must elide blob writes"
        );

        // Idle periodic `set_leaves` with identical leaves performs ZERO blob writes.
        let refresh_start = store.now().await.unwrap() + Duration::from_secs(10);
        store
            .set_leaves(&[leaf1.clone(), leaf2.clone()], &[], refresh_start)
            .await
            .unwrap();
        assert_eq!(
            backend.saves(),
            1,
            "idle unchanged set_leaves must elide blob writes"
        );

        // A real change (dropping leaf2) DOES flush immediately.
        let refresh_start2 = store.now().await.unwrap() + Duration::from_secs(20);
        store
            .set_leaves(&[leaf1], &[], refresh_start2)
            .await
            .unwrap();
        assert_eq!(backend.saves(), 2);
    }

    #[tokio::test]
    async fn stale_in_memory_reservation_expires_on_set_leaves() {
        let store = fresh_tree_store().await;
        let leaf = create_test_tree_node("hung_leaf", 5_000);
        store.add_leaves(std::slice::from_ref(&leaf)).await.unwrap();

        let res = store
            .try_reserve_leaves_by_ids(
                std::slice::from_ref(&leaf.id),
                ReservationPurpose::Payment,
            )
            .await
            .unwrap();
        assert_eq!(
            store.available_permits_for_test(),
            DEFAULT_MAX_CONCURRENT_RESERVATIONS - 1
        );

        // Backdate reservation past STALE_RESERVATION_MS (5 minutes).
        store.backdate_reservation_for_test(&res.id, 0);

        let refresh_start = store.now().await.unwrap() + Duration::from_secs(10);
        store
            .set_leaves(std::slice::from_ref(&leaf), &[], refresh_start)
            .await
            .unwrap();

        let all = store.get_leaves().await.unwrap();
        assert!(all.reserved_for_payment.is_empty());
        assert_eq!(all.available.len(), 1);
        assert_eq!(all.available[0].id, leaf.id);
        assert_eq!(
            store.available_permits_for_test(),
            DEFAULT_MAX_CONCURRENT_RESERVATIONS,
            "expired reservation permit must be released"
        );
    }
}
