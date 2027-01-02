//! Platform-dispatched Marmot MDK engine client & encrypted partition storage:
//! - Native (`not(target_arch = "wasm32")`): invokes `nostrblue_marmot::worker_dispatch::dispatch_worker_request`
//!   inside `tokio::task::spawn_blocking` backed by [`nostrblue_marmot::native_store::NativeMarmotStore`]
//!   (workspace `rusqlite` WAL + per-row `ChaCha20-Poly1305` keyed by a 32-byte
//!   DEK in `secure_storage`) so MLS/PQ crypto and SQLite I/O never stall async
//!   executors or Android sync locks.
//! - Web WASM (`target_arch = "wasm32"`): lazily spawns `/marmot-worker.js`
//!   loading `/marmot-sdk/nostrblue_marmot_wasm_bg.wasm` on demand, persisting
//!   dirty partitions atomically into IndexedDB `STORE_BLOBS` via
//!   `secure_storage::set_blobs_batch` and coordinating cross-tab reloads via
//!   `BroadcastChannel("nostrblue-marmot-v1")`.

use nostrblue_protocol::marmot_types::{
    DecryptedMarmotMessage, LoadedMarmotPartitions, MarmotWorkerRequest, MarmotWorkerResponse,
    StoragePartitionOp,
};
use std::collections::HashMap;

/// Coalesce duplicate `partition_key` ops within a single commit batch,
/// retaining only the op with the highest `export_seq` (later op wins on equal
/// `export_seq`, including `0`) so an older sequence can never overwrite a newer
/// one and a batch can never execute both PUT and DELETE for the same key.
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) fn coalesce_partition_ops_for_commit(
    ops: &[StoragePartitionOp],
) -> Vec<&StoragePartitionOp> {
    let mut best: HashMap<String, (u64, usize, &StoragePartitionOp)> =
        HashMap::with_capacity(ops.len());
    for (idx, op) in ops.iter().enumerate() {
        let pkey = op.partition_key();
        let seq = op.export_seq();
        match best.get_mut(&pkey) {
            Some(entry) => {
                if seq >= entry.0 {
                    *entry = (seq, idx, op);
                }
            }
            None => {
                best.insert(pkey, (seq, idx, op));
            }
        }
    }
    let mut winners: Vec<(usize, &StoragePartitionOp)> = best
        .into_values()
        .map(|(_, idx, op)| (idx, op))
        .collect();
    winners.sort_by_key(|(idx, _)| *idx);
    winners.into_iter().map(|(_, op)| op).collect()
}

/// Fail-closed decoder for existing Web IndexedDB hot chat-history blobs:
/// distinguishes `NotFound` / empty (fresh history) from transient storage read
/// errors or corrupt JSON (which MUST fail closed rather than wiping history).
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) fn decode_hot_messages_fail_closed(
    lookup: Result<Option<&str>, &str>,
    gid: &str,
) -> Result<Vec<DecryptedMarmotMessage>, String> {
    match lookup {
        Ok(Some(json)) if !json.is_empty() => serde_json::from_str(json).map_err(|e| {
            format!(
                "Refusing to overwrite hot Marmot message history for {gid}: corrupt existing blob: {e}"
            )
        }),
        Ok(_) => Ok(Vec::new()),
        Err(err) => Err(format!(
            "Refusing to overwrite hot Marmot message history for {gid}: IndexedDB read failed: {err}"
        )),
    }
}

/// Extract any `StoragePartitionOp`s carried in a [`MarmotWorkerResponse`] so
/// both Native (`imp::call` under `HOLDER`) and Web (`imp::call` under the
/// engine + Web Lock) commit dirty partitions atomically before returning.
pub(crate) fn extract_response_partition_ops(
    resp: &MarmotWorkerResponse,
) -> &[StoragePartitionOp] {
    match resp {
        MarmotWorkerResponse::Init(r) => &r.partition_ops,
        MarmotWorkerResponse::Mutation(r) => &r.partition_ops,
        MarmotWorkerResponse::KeyPackages { partition_ops, .. }
        | MarmotWorkerResponse::PreparedCreateGroupExternalTree { partition_ops, .. }
        | MarmotWorkerResponse::FinalizedExternalInvite { partition_ops, .. }
        | MarmotWorkerResponse::RejoinOfferCreated { partition_ops, .. }
        | MarmotWorkerResponse::StagedAddMember { partition_ops, .. }
        | MarmotWorkerResponse::ConvergenceDelay { partition_ops, .. }
        | MarmotWorkerResponse::PairingStep { partition_ops, .. }
        | MarmotWorkerResponse::OutstandingSentWelcomes { partition_ops, .. }
        | MarmotWorkerResponse::PreparedReinitPhase2ExternalTree { partition_ops, .. }
        | MarmotWorkerResponse::ReinitPhase2CommitOutcome { partition_ops, .. }
        | MarmotWorkerResponse::PendingOutboundFanouts { partition_ops, .. }
        | MarmotWorkerResponse::RejoinStatus { partition_ops, .. }
        | MarmotWorkerResponse::SignInAlerts { partition_ops, .. }
        | MarmotWorkerResponse::SignInActionResult { partition_ops, .. } => partition_ops,
        MarmotWorkerResponse::FanoutAttemptResult(r) => &r.partition_ops,
        MarmotWorkerResponse::OptionalStagedCommit(Some(r)) => &r.partition_ops,
        MarmotWorkerResponse::OptionalStagedCommit(None) => &[],
        MarmotWorkerResponse::GroupMutation(r) => &r.partition_ops,
        MarmotWorkerResponse::DeclinePendingInvite(r) => match r.as_ref() {
            nostrblue_protocol::marmot_types::MarmotDeclinePendingResult::StagedLeave {
                staged,
                ..
            } => &staged.partition_ops,
            _ => &[],
        },
        MarmotWorkerResponse::EncryptedApp(r) => &r.partition_ops,
        MarmotWorkerResponse::StagedCommit(r) => &r.partition_ops,
        MarmotWorkerResponse::ProcessedEvent(r) => &r.partition_ops,
        MarmotWorkerResponse::InboxIngest(r) => &r.partition_ops,
        MarmotWorkerResponse::Convergence(r) => &r.partition_ops,
        MarmotWorkerResponse::MaintenancePlan(r) => &r.partition_ops,
        MarmotWorkerResponse::DeviceLink(r) => &r.partition_ops,
        MarmotWorkerResponse::ReinitPhase2(r) => &r.partition_ops,
        MarmotWorkerResponse::Ok
        | MarmotWorkerResponse::Bool { .. }
        | MarmotWorkerResponse::KeyPackageHealth(_)
        | MarmotWorkerResponse::InspectedPeerKeyPackages(_)
        | MarmotWorkerResponse::RewrappedWelcome { .. }
        | MarmotWorkerResponse::EpochPin(_)
        | MarmotWorkerResponse::CandidateMediaSecrets { .. }
        | MarmotWorkerResponse::StoredRejoinWelcome { .. }
        | MarmotWorkerResponse::OwnedKeyPackageSlots { .. }
        | MarmotWorkerResponse::GroupSyncCursors { .. }
        | MarmotWorkerResponse::PreparedGroupAvatar(_)
        | MarmotWorkerResponse::DecryptedGroupAvatar { .. }
        | MarmotWorkerResponse::Diagnostics(_)
        | MarmotWorkerResponse::ReinitReadiness(_)
        | MarmotWorkerResponse::RejoinRatchetTreeFetch { .. }
        | MarmotWorkerResponse::PeerPqKeyAlerts { .. }
        | MarmotWorkerResponse::LinkedDevices { .. }
        | MarmotWorkerResponse::ReinitPhase2ExternalTreeMeasure { .. }
        | MarmotWorkerResponse::WelcomeTrustedBlossomEndpoints { .. }
        | MarmotWorkerResponse::Mip05ServerConfigValidated { .. }
        | MarmotWorkerResponse::PushV2GroupPolicy { .. }
        | MarmotWorkerResponse::PushV2EncryptedToken { .. }
        | MarmotWorkerResponse::PushV2TriggerGiftWraps { .. }
        | MarmotWorkerResponse::PushV2GroupTriggerBatches { .. }
        | MarmotWorkerResponse::DeviceSecuritySummary(_) => &[],
    }
}

/// Whether `req` is stateless or part of initial session bootstrap (does not
/// require an already-hydrated `MdkAccountSession` in the worker).
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) fn is_stateless_or_bootstrap_request(req: &MarmotWorkerRequest) -> bool {
    matches!(
        req,
        MarmotWorkerRequest::Init { .. }
            | MarmotWorkerRequest::SupplySignedProofs { .. }
            | MarmotWorkerRequest::InspectPeerKeyPackages { .. }
            | MarmotWorkerRequest::PrepareGroupAvatar { .. }
            | MarmotWorkerRequest::AcknowledgePendingApplicationEvents { .. }
            | MarmotWorkerRequest::ValidateMip05ServerConfig { .. }
            | MarmotWorkerRequest::PushV2EncryptToken { .. }
            | MarmotWorkerRequest::PushV2BuildTriggerGiftWraps { .. }
    )
}

/// Whether cross-tab `ReloadPartitions` is safe to execute right before `req`.
/// Excludes multi-step staged flows (including PQ ReInit Phase 2 external-tree
/// `Prepare`/`Commit`/`Abort`, founding external-tree create, commit publish
/// settlement, pairing, and stateless calls).
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) fn allows_cross_tab_reload(req: &MarmotWorkerRequest) -> bool {
    !matches!(
        req,
        MarmotWorkerRequest::Init { .. }
            | MarmotWorkerRequest::SupplySignedProofs { .. }
            | MarmotWorkerRequest::ReloadPartitions { .. }
            | MarmotWorkerRequest::PrepareCreateGroupExternalTree { .. }
            | MarmotWorkerRequest::CommitCreateGroupExternalTree { .. }
            | MarmotWorkerRequest::AbortCreateGroupExternalTree { .. }
            | MarmotWorkerRequest::PrepareReinitPhase2ExternalTree { .. }
            | MarmotWorkerRequest::CommitReinitPhase2ExternalTree { .. }
            | MarmotWorkerRequest::AbortReinitPhase2ExternalTree { .. }
            | MarmotWorkerRequest::AttachRatchetTreeLocatorsAndFinalizeInvite { .. }
            | MarmotWorkerRequest::ConfirmPublished { .. }
            | MarmotWorkerRequest::PublishFailed { .. }
            | MarmotWorkerRequest::RecordCommitUnknown { .. }
            | MarmotWorkerRequest::RecordOutboundFanoutAttempt { .. }
            | MarmotWorkerRequest::PairingStartNewDevice { .. }
            | MarmotWorkerRequest::PairingHandleMessage { .. }
            | MarmotWorkerRequest::PairingAnswerExistingDevice { .. }
            | MarmotWorkerRequest::PairingConfirmSas { .. }
            | MarmotWorkerRequest::PairingCancel
            | MarmotWorkerRequest::PairingLinkDeviceCommit { .. }
            | MarmotWorkerRequest::PairingReportSasMismatch { .. }
            | MarmotWorkerRequest::ApplyPqSeedProofs { .. }
            | MarmotWorkerRequest::ResetDeviceGroupForRepair { .. }
            | MarmotWorkerRequest::RestoreDirtyPartitionOps { .. }
            | MarmotWorkerRequest::AcknowledgePendingApplicationEvents { .. }
            | MarmotWorkerRequest::MarkSiblingWelcomeDelivered { .. }
            | MarmotWorkerRequest::MarkSiblingWelcomeSendFailed { .. }
            | MarmotWorkerRequest::BindSealedWelcome { .. }
            | MarmotWorkerRequest::MarkOutboundWelcomeDelivered { .. }
            | MarmotWorkerRequest::ValidateMip05ServerConfig { .. }
            | MarmotWorkerRequest::PushV2EncryptToken { .. }
            | MarmotWorkerRequest::PushV2BuildTriggerGiftWraps { .. }
    )
}

/// Merge an incoming decrypted message into a persisted list while refusing to
/// overwrite an already-scrubbed expired tombstone (`W2-P1-14`).
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) fn merge_incoming_message_preserving_tombstone(
    list: &mut Vec<DecryptedMarmotMessage>,
    msg: DecryptedMarmotMessage,
) {
    if let Some(existing) = list.iter_mut().find(|m| m.event_id == msg.event_id) {
        if existing.is_content_scrubbed() && !msg.is_content_scrubbed() {
            return;
        }
        *existing = msg;
    } else {
        list.push(msg);
    }
}

/// Scrub expired messages (`expires_at <= now_secs`) in-place into durable
/// `content_scrubbed` tombstones and cascade-scrub edit (`1009`) / reaction
/// (`7`) modifier edges referencing those expired IDs (`W2-P1-14`).
/// Returns `true` if any entry mutated.
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) fn scrub_message_list_in_place(
    list: &mut [DecryptedMarmotMessage],
    now_secs: u64,
) -> bool {
    use nostrblue_protocol::marmot_types::{KIND_INNER_EDIT, KIND_INNER_REACTION};
    use std::collections::HashSet;

    let mut changed = false;
    let mut expired_ids: HashSet<String> = HashSet::new();
    for msg in list.iter_mut() {
        if msg.expires_at.is_some_and(|exp| exp <= now_secs) {
            expired_ids.insert(msg.event_id.to_ascii_lowercase());
            if !msg.is_content_scrubbed() {
                msg.scrub_expired_in_place();
                changed = true;
            }
        } else if msg.is_content_scrubbed() {
            expired_ids.insert(msg.event_id.to_ascii_lowercase());
        }
    }
    if !expired_ids.is_empty() {
        for msg in list.iter_mut() {
            if msg.is_content_scrubbed() {
                continue;
            }
            if matches!(msg.kind, KIND_INNER_EDIT | KIND_INNER_REACTION)
                && msg.tags.iter().any(|t| {
                    t.first().map(String::as_str) == Some("e")
                        && t.get(1)
                            .is_some_and(|id| expired_ids.contains(&id.to_ascii_lowercase()))
                })
            {
                msg.scrub_expired_in_place();
                changed = true;
            }
        }
    }
    changed
}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    #[cfg(feature = "native")]
    use crate::platform::storage;
    use crate::platform::secure_storage;
    use nostrblue_marmot::mdk_facade::MdkAccountSession;
    use nostrblue_marmot::native_store::NativeMarmotStore;
    use nostrblue_marmot::worker_dispatch::dispatch_worker_request;
    use nostrblue_protocol::marmot_types::{
        DecryptedMarmotMessage, LoadedMarmotPartitions, MarmotWorkerRequest, MarmotWorkerResponse,
        StoragePartitionOp,
    };
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Mutex, OnceLock};
    use zeroize::Zeroizing;

    struct NativeHolder {
        session: Option<MdkAccountSession>,
        store: Option<(String, NativeMarmotStore)>,
    }

    static HOLDER: OnceLock<Mutex<NativeHolder>> = OnceLock::new();
    /// Serializes async partition commit calls in FIFO order so concurrent callers
    /// cannot interleave SQLite writes out of export-sequence order.
    static COMMIT_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    /// Monotonic generation bumped inside `holder_lock()` whenever the active
    /// native session/store is reset or purged so in-flight `spawn_blocking`
    /// loads/commits cannot install stale account handles after logout.
    static STORE_GEN: AtomicU64 = AtomicU64::new(0);

    fn commit_lock() -> &'static tokio::sync::Mutex<()> {
        COMMIT_LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
    }

    fn holder_lock() -> &'static Mutex<NativeHolder> {
        HOLDER.get_or_init(|| {
            Mutex::new(NativeHolder {
                session: None,
                store: None,
            })
        })
    }

    fn db_key_secret_name(pubkey_hex: &str) -> String {
        format!("marmot_mdk_db_key_v1_{}", pubkey_hex.to_ascii_lowercase())
    }

    fn db_file_path(pubkey_hex: &str) -> PathBuf {
        let pk = pubkey_hex.to_ascii_lowercase();
        let prefix = &pk[..pk.len().min(16)];
        #[cfg(feature = "native")]
        let base = storage::data_dir();
        #[cfg(not(feature = "native"))]
        let base = std::env::temp_dir().join("nostrblue-marmot-host-test");
        base.join(format!("marmot_mdk_v1_{prefix}.sqlite"))
    }

    fn load_or_create_db_dek(pubkey_hex: &str) -> Result<Zeroizing<[u8; 32]>, String> {
        let secret_name = db_key_secret_name(pubkey_hex);
        match secure_storage::lookup_secret(&secret_name) {
            secure_storage::SecretLookup::Found(hex_str) => {
                let bytes = hex::decode(hex_str.trim())
                    .map_err(|e| format!("Corrupt Marmot DB key in secure storage: {e}"))?;
                if bytes.len() != 32 {
                    return Err("Corrupt Marmot DB key length in secure storage".to_string());
                }
                let mut key = Zeroizing::new([0u8; 32]);
                key.copy_from_slice(&bytes);
                Ok(key)
            }
            secure_storage::SecretLookup::NotFound => {
                let path = db_file_path(pubkey_hex);
                if path.exists() {
                    return Err(
                        "Marmot encrypted database exists on disk but its decryption key is missing from secure storage (refusing to overwrite)"
                            .to_string(),
                    );
                }
                let mut key = Zeroizing::new([0u8; 32]);
                getrandom::getrandom(key.as_mut())
                    .map_err(|e| format!("OS entropy unavailable for Marmot DB key: {e}"))?;
                let hex_str = Zeroizing::new(hex::encode(&key[..]));
                secure_storage::set_secret(&secret_name, &hex_str)?;
                Ok(key)
            }
            secure_storage::SecretLookup::Error(e) => Err(format!(
                "Unable to access secure storage for Marmot DB key (refusing to overwrite): {e}"
            )),
        }
    }

    pub fn has_local_vault_sync(pubkey_hex: &str) -> bool {
        if is_loaded_for(pubkey_hex) {
            return true;
        }
        let pk = pubkey_hex.trim().to_ascii_lowercase();
        if pk.is_empty() {
            return false;
        }
        db_file_path(&pk).exists()
    }

    pub fn is_loaded_for(pubkey_hex: &str) -> bool {
        holder_lock()
            .lock()
            .ok()
            .and_then(|g| {
                g.session.as_ref().map(|s| {
                    s.identity_pubkey_hex().eq_ignore_ascii_case(pubkey_hex) && s.is_ready()
                })
            })
            .unwrap_or(false)
    }

    pub fn snapshot_owned_kp_slots_sync(pubkey_hex: &str) -> Vec<String> {
        holder_lock()
            .lock()
            .ok()
            .and_then(|g| {
                g.session.as_ref().and_then(|s| {
                    s.identity_pubkey_hex()
                        .eq_ignore_ascii_case(pubkey_hex)
                        .then(|| s.list_owned_key_package_slots())
                })
            })
            .unwrap_or_default()
    }

    pub fn reset_sync() {
        if let Ok(mut guard) = holder_lock().lock() {
            STORE_GEN.fetch_add(1, Ordering::SeqCst);
            guard.session = None;
            guard.store = None;
        } else {
            STORE_GEN.fetch_add(1, Ordering::SeqCst);
        }
    }

    pub async fn load_partitions_and_messages(
        pubkey_hex: &str,
        per_group_limit: usize,
    ) -> Result<
        (
            LoadedMarmotPartitions,
            HashMap<String, Vec<DecryptedMarmotMessage>>,
            HashMap<String, bool>,
        ),
        String,
    > {
        let pk = pubkey_hex.to_ascii_lowercase();
        let start_store_gen = STORE_GEN.load(Ordering::SeqCst);
        let start_session_gen = crate::stores::auth_store::session_generation();
        tokio::task::spawn_blocking(move || {
            // Serialize DEK creation, DB open, and handle install under
            // `holder_lock()` so concurrent `purge_account_storage` can never
            // race with DEK lookup/re-creation or SQLite file removal (`P1-34`).
            let mut guard = holder_lock()
                .lock()
                .map_err(|_| "Marmot native holder lock poisoned".to_string())?;
            if STORE_GEN.load(Ordering::SeqCst) != start_store_gen
                || !crate::stores::auth_store::session_current(start_session_gen)
            {
                return Err(
                    "Marmot account session changed before loading encrypted database; discarding stale load"
                        .to_string(),
                );
            }
            let dek = load_or_create_db_dek(&pk)?;
            let path = db_file_path(&pk);
            let store = NativeMarmotStore::open(&path, &pk, *dek)?;
            let partitions = store.load_all_partitions()?;
            let recent = store.load_recent_chat_messages(per_group_limit)?;
            let mut by_group: HashMap<String, Vec<DecryptedMarmotMessage>> =
                HashMap::with_capacity(recent.len());
            let mut has_older: HashMap<String, bool> = HashMap::with_capacity(recent.len());
            for (gid, (msgs, older)) in recent {
                by_group.insert(gid.clone(), msgs);
                if older {
                    has_older.insert(gid, true);
                }
            }
            guard.store = Some((pk, store));
            Ok((partitions, by_group, has_older))
        })
        .await
        .map_err(|e| format!("Marmot native load task panicked: {e}"))?
    }

    pub async fn load_older_group_messages(
        pubkey_hex: &str,
        group_id_hex: &str,
        before_created_at: u64,
        before_event_id: &str,
        limit: usize,
    ) -> Result<(Vec<DecryptedMarmotMessage>, bool), String> {
        let pk = pubkey_hex.to_ascii_lowercase();
        let gid = group_id_hex.to_string();
        let eid = before_event_id.to_string();
        let start_store_gen = STORE_GEN.load(Ordering::SeqCst);
        let start_session_gen = crate::stores::auth_store::session_generation();
        tokio::task::spawn_blocking(move || {
            let mut guard = holder_lock()
                .lock()
                .map_err(|_| "Marmot native holder lock poisoned".to_string())?;
            if STORE_GEN.load(Ordering::SeqCst) != start_store_gen
                || !crate::stores::auth_store::session_current(start_session_gen)
            {
                return Err("Marmot account session changed while loading older history".to_string());
            }
            let needs_open = guard
                .store
                .as_ref()
                .is_none_or(|(stored_pk, _)| !stored_pk.eq_ignore_ascii_case(&pk));
            if needs_open {
                let dek = load_or_create_db_dek(&pk)?;
                let path = db_file_path(&pk);
                let store = NativeMarmotStore::open(&path, &pk, *dek)?;
                guard.store = Some((pk.clone(), store));
            }
            let Some((_, store)) = guard.store.as_ref() else {
                return Err("Marmot native store unavailable".to_string());
            };
            store.load_group_chat_messages_before(&gid, before_created_at, &eid, limit)
        })
        .await
        .map_err(|e| format!("Marmot native history page load panicked: {e}"))?
    }

    /// Persist dirty partitions while `holder_lock()` is already held by
    /// `imp::call`, eliminating any crash or out-of-order commit window between
    /// in-memory MLS mutation and encrypted SQLite durability (`P1-6`).
    fn commit_partition_ops_under_holder(
        guard: &mut NativeHolder,
        pk: &str,
        ops: &[StoragePartitionOp],
        start_store_gen: u64,
        start_session_gen: u64,
    ) -> Result<(), String> {
        if ops.is_empty() {
            return Ok(());
        }
        let restore_dirty = |holder: &NativeHolder| {
            if let Some(session) = holder.session.as_ref()
                && session.identity_pubkey_hex().eq_ignore_ascii_case(pk)
                && let Err(err) = session.storage().restore_dirty_from_ops(ops)
            {
                log::warn!("Failed to restore Marmot dirty flags: {err}");
            }
        };
        if STORE_GEN.load(Ordering::SeqCst) != start_store_gen
            || !crate::stores::auth_store::session_current(start_session_gen)
        {
            restore_dirty(guard);
            return Err(
                "Marmot account session changed before committing encrypted partitions".to_string(),
            );
        }
        let needs_open = guard
            .store
            .as_ref()
            .is_none_or(|(stored_pk, _)| !stored_pk.eq_ignore_ascii_case(pk));
        if needs_open {
            let open_res = (|| -> Result<NativeMarmotStore, String> {
                let dek = load_or_create_db_dek(pk)?;
                let path = db_file_path(pk);
                NativeMarmotStore::open(&path, pk, *dek)
            })();
            match open_res {
                Ok(store) => {
                    guard.store = Some((pk.to_string(), store));
                }
                Err(err) => {
                    restore_dirty(guard);
                    return Err(err);
                }
            }
        }
        if let Some((_, store)) = guard.store.as_mut() {
            if let Err(err) = store.apply_partition_ops(ops, crate::platform::timestamp::now_secs())
            {
                restore_dirty(guard);
                return Err(err);
            }
        } else {
            restore_dirty(guard);
            return Err("Marmot native store unavailable while committing partitions".to_string());
        }
        Ok(())
    }

    /// Already committed atomically inside [`call`] before releasing `HOLDER`.
    pub async fn commit_partition_ops(
        _pubkey_hex: &str,
        _ops: &[StoragePartitionOp],
    ) -> Result<(), String> {
        Ok(())
    }

    pub async fn persist_chat_messages_delta(
        pubkey_hex: &str,
        upserts: Vec<DecryptedMarmotMessage>,
        delete_message: Option<(String, String)>,
        delete_group: Option<String>,
        prune_before_secs: Option<u64>,
    ) -> Result<(), String> {
        if upserts.is_empty()
            && delete_message.is_none()
            && delete_group.is_none()
            && prune_before_secs.is_none()
        {
            return Ok(());
        }
        let pk = pubkey_hex.to_ascii_lowercase();
        let start_store_gen = STORE_GEN.load(Ordering::SeqCst);
        let start_session_gen = crate::stores::auth_store::session_generation();
        tokio::task::spawn_blocking(move || {
            let mut guard = holder_lock()
                .lock()
                .map_err(|_| "Marmot native holder lock poisoned".to_string())?;
            if STORE_GEN.load(Ordering::SeqCst) != start_store_gen
                || !crate::stores::auth_store::session_current(start_session_gen)
            {
                return Err(
                    "Marmot account session changed before persisting decrypted chat messages"
                        .to_string(),
                );
            }
            let needs_open = guard
                .store
                .as_ref()
                .is_none_or(|(stored_pk, _)| !stored_pk.eq_ignore_ascii_case(&pk));
            if needs_open {
                let dek = load_or_create_db_dek(&pk)?;
                let path = db_file_path(&pk);
                let store = NativeMarmotStore::open(&path, &pk, *dek)?;
                guard.store = Some((pk.clone(), store));
            }
            let Some((_, store)) = guard.store.as_mut() else {
                return Err(format!(
                    "Marmot native message store is not initialized for account {}",
                    &pk[..pk.len().min(12)]
                ));
            };
            if !upserts.is_empty() {
                store.upsert_chat_messages(&upserts)?;
            }
            if let Some((gid, eid)) = delete_message {
                store.delete_chat_message(&gid, &eid)?;
            }
            if let Some(gid) = delete_group {
                store.delete_group_chat_messages(&gid)?;
            }
            if let Some(now) = prune_before_secs {
                let _ = store.prune_expired_chat_messages(now)?;
            }
            Ok(())
        })
        .await
        .map_err(|e| format!("Marmot native chat message persist panicked: {e}"))?
    }

    pub async fn purge_account_storage(pubkey_hex: &str) -> Result<(), String> {
        let _commit_guard = commit_lock().lock().await;
        let pk_for_blocking = pubkey_hex.to_ascii_lowercase();
        tokio::task::spawn_blocking(move || {
            // Keep `holder_lock()` held across SQLite close, file deletion, and
            // DEK deletion so no concurrent native load/commit can re-create the
            // database or DEK mid-purge (`P1-34`).
            let mut guard = holder_lock()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            STORE_GEN.fetch_add(1, Ordering::SeqCst);
            if guard
                .session
                .as_ref()
                .is_some_and(|s| s.identity_pubkey_hex().eq_ignore_ascii_case(&pk_for_blocking))
            {
                guard.session = None;
            }
            if guard
                .store
                .as_ref()
                .is_some_and(|(stored_pk, _)| stored_pk.eq_ignore_ascii_case(&pk_for_blocking))
            {
                guard.store = None;
            }
            let db_path = db_file_path(&pk_for_blocking);
            let mut wal_os = db_path.as_os_str().to_os_string();
            wal_os.push("-wal");
            let mut shm_os = db_path.as_os_str().to_os_string();
            shm_os.push("-shm");
            for path in [
                db_path,
                std::path::PathBuf::from(wal_os),
                std::path::PathBuf::from(shm_os),
            ] {
                if path.exists() {
                    let _ = std::fs::remove_file(&path);
                }
            }
            let _ = secure_storage::delete_secret(&db_key_secret_name(&pk_for_blocking));
            let _ = secure_storage::delete_secret(&format!("marmot_kp_ref_{pk_for_blocking}"));
            let _ =
                secure_storage::delete_secret(&format!("marmot_inbox_watermark_{pk_for_blocking}"));
            // P2-40: Also delete outbound Welcome retry queues, archived legacy v2
            // state, and legacy pre-MDK blobs atomically inside `spawn_blocking`.
            for extra_blob in [
                format!("marmot_outbound_welcomes_{pk_for_blocking}"),
                format!("marmot_legacy_v2_state_{pk_for_blocking}"),
                format!("marmot_mls_state_{pk_for_blocking}"),
                format!("marmot_mls_state_v2_{pk_for_blocking}"),
                format!("marmot_mls_messages_{pk_for_blocking}"),
            ] {
                let _ = secure_storage::delete_secret(&extra_blob);
            }
            drop(guard);
            Ok::<(), String>(())
        })
        .await
        .map_err(|e| format!("Marmot native purge task panicked: {e}"))??;
        Ok(())
    }

    pub async fn call(req: MarmotWorkerRequest) -> Result<MarmotWorkerResponse, String> {
        let _commit_guard = commit_lock().lock().await;
        let start_store_gen = STORE_GEN.load(Ordering::SeqCst);
        let start_session_gen = crate::stores::auth_store::session_generation();
        let init_pubkey = match &req {
            MarmotWorkerRequest::Init { pubkey_hex, .. } => Some(pubkey_hex.to_ascii_lowercase()),
            _ => None,
        };
        tokio::task::spawn_blocking(move || {
            let mut guard = holder_lock()
                .lock()
                .map_err(|_| "Marmot native session lock poisoned".to_string())?;
            let resp = dispatch_worker_request(&mut guard.session, req)?;
            let ops = super::extract_response_partition_ops(&resp);
            if !ops.is_empty()
                && let Some(pk) = guard
                    .session
                    .as_ref()
                    .map(|s| s.identity_pubkey_hex().to_ascii_lowercase())
                    .or(init_pubkey)
            {
                commit_partition_ops_under_holder(
                    &mut guard,
                    &pk,
                    ops,
                    start_store_gen,
                    start_session_gen,
                )?;
            }
            Ok(resp)
        })
        .await
        .map_err(|e| format!("Marmot native engine task panicked: {e}"))?
    }
}

#[cfg(target_arch = "wasm32")]
mod imp {
    use crate::platform::secure_storage;
    use futures::FutureExt;
    use futures::channel::oneshot;
    use js_sys::{Array, Function, Object, Reflect};
    use nostrblue_protocol::marmot_types::{
        DecryptedMarmotMessage, LoadedMarmotPartitions, MarmotWorkerRequest, MarmotWorkerResponse,
        StoragePartitionOp,
    };
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;
    use std::time::Duration;
    use wasm_bindgen::closure::Closure;
    use wasm_bindgen::{JsCast, JsValue};
    use web_sys::{ErrorEvent, MessageEvent, Worker, WorkerOptions, WorkerType};

    const MARMOT_WORKER_SCRIPT_PATH: &str = "/marmot-worker.js";
    const MARMOT_WORKER_TIMEOUT_SECS: u64 = 60;
    const BROADCAST_CHANNEL_NAME: &str = "nostrblue-marmot-v1";
    const FATAL_WASM_TRAP_PREFIX: &str = "MARMOT_WASM_FATAL_TRAP:";
    /// Maximum newest messages kept in the hot per-group IndexedDB blob before
    /// rolling older history into immutable archive chunks (`marmot_mls_msgarch_*`).
    const WEB_HOT_TAIL_CAP: usize = 500;
    const WEB_ARCHIVE_CHUNK_SIZE: usize = 250;

    static WEB_COMMIT_LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> =
        std::sync::OnceLock::new();
    static WEB_MSG_LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();

    fn web_commit_lock() -> &'static tokio::sync::Mutex<()> {
        WEB_COMMIT_LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
    }

    fn web_msg_lock() -> &'static tokio::sync::Mutex<()> {
        WEB_MSG_LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
    }

    /// RAII cross-tab Web Lock guard (`navigator.locks.request`) that resolves
    /// its holding Promise on drop so early `?` returns or cancelled futures
    /// never leak a browser lock (`W2-P1-09`).
    struct WebLockGuard {
        release: Option<Function>,
    }

    impl Drop for WebLockGuard {
        fn drop(&mut self) {
            if let Some(resolve) = self.release.take() {
                let _ = resolve.call0(&JsValue::UNDEFINED);
            }
        }
    }

    async fn acquire_web_lock(pubkey_hex: &str) -> Option<WebLockGuard> {
        let global = js_sys::global();
        let nav = Reflect::get(&global, &JsValue::from_str("navigator")).ok()?;
        let locks = Reflect::get(&nav, &JsValue::from_str("locks")).ok()?;
        if locks.is_null() || locks.is_undefined() {
            return None;
        }
        let req_fn_val = Reflect::get(&locks, &JsValue::from_str("request")).ok()?;
        let req_fn = req_fn_val.dyn_ref::<Function>()?;

        let (acquired_tx, acquired_rx) = oneshot::channel::<Option<Function>>();
        let tx_cell = std::rc::Rc::new(RefCell::new(Some(acquired_tx)));
        let cb_js = Closure::once_into_js(move |_lock: JsValue| -> JsValue {
            let tx_cell = tx_cell.clone();
            let hold_promise = js_sys::Promise::new(&mut |resolve, _reject| {
                let sent = tx_cell
                    .borrow_mut()
                    .take()
                    .and_then(|tx| tx.send(Some(resolve.clone())).ok());
                if sent.is_none() {
                    let _ = resolve.call0(&JsValue::UNDEFINED);
                }
            });
            hold_promise.into()
        });

        let lock_name = format!("nostrblue-marmot-{}", pubkey_hex.to_ascii_lowercase());
        if req_fn
            .call2(&locks, &JsValue::from_str(&lock_name), &cb_js)
            .is_err()
        {
            return None;
        }
        acquired_rx
            .await
            .ok()
            .flatten()
            .map(|resolve| WebLockGuard {
                release: Some(resolve),
            })
    }

    struct WorkerState {
        worker: Worker,
        next_id: u64,
        pending: HashMap<u64, oneshot::Sender<Result<String, String>>>,
        _on_message: Closure<dyn FnMut(MessageEvent)>,
        _on_error: Closure<dyn FnMut(ErrorEvent)>,
    }

    struct BroadcastState {
        channel: JsValue,
        _on_message: Closure<dyn FnMut(MessageEvent)>,
    }

    thread_local! {
        static WORKER: RefCell<Option<WorkerState>> = const { RefCell::new(None) };
        static LOADED_WORKER_PUBKEY: RefCell<Option<String>> = const { RefCell::new(None) };
        static WORKER_READY: RefCell<bool> = const { RefCell::new(false) };
        static TAB_DIRTY_RELOAD: RefCell<bool> = const { RefCell::new(false) };
        static TAB_DIRTY_EPOCH: RefCell<u64> = const { RefCell::new(0) };
        static BROADCAST: RefCell<Option<BroadcastState>> = const { RefCell::new(None) };
        static LAST_COMMITTED_SEQ: RefCell<HashMap<String, u64>> = RefCell::new(HashMap::new());
        static LOCAL_PARTITION_REV: Cell<u64> = const { Cell::new(0) };
        static WEB_PURGE_GEN: Cell<u64> = const { Cell::new(0) };
    }

    fn partition_prefix(pubkey_hex: &str) -> String {
        format!("marmot_mdk_v1_{}_", pubkey_hex.to_ascii_lowercase())
    }

    fn partition_rev_key(pubkey_hex: &str) -> String {
        format!("{}rev", partition_prefix(pubkey_hex))
    }

    async fn read_persisted_partition_rev(pubkey_hex: &str) -> u64 {
        match secure_storage::lookup_blob(&partition_rev_key(pubkey_hex)).await {
            secure_storage::BlobLookup::Found(s) => s.trim().parse::<u64>().unwrap_or(0),
            _ => 0,
        }
    }

    fn account_partition_key(pubkey_hex: &str) -> String {
        format!("{}account", partition_prefix(pubkey_hex))
    }

    fn group_partition_key(pubkey_hex: &str, group_id_hex: &str) -> String {
        format!(
            "{}group_{}",
            partition_prefix(pubkey_hex),
            group_id_hex.to_ascii_lowercase()
        )
    }

    fn group_anchors_partition_key(pubkey_hex: &str, group_id_hex: &str) -> String {
        format!(
            "{}anchors_{}",
            partition_prefix(pubkey_hex),
            group_id_hex.to_ascii_lowercase()
        )
    }

    fn messages_blob_key(pubkey_hex: &str) -> String {
        format!("marmot_mls_messages_{}", pubkey_hex.to_ascii_lowercase())
    }

    fn group_messages_prefix(pubkey_hex: &str) -> String {
        format!("marmot_mls_msg_{}_", pubkey_hex.to_ascii_lowercase())
    }

    fn group_messages_blob_key(pubkey_hex: &str, group_id_hex: &str) -> String {
        format!(
            "{}{}",
            group_messages_prefix(pubkey_hex),
            group_id_hex.to_ascii_lowercase()
        )
    }

    fn group_archive_account_prefix(pubkey_hex: &str) -> String {
        format!("marmot_mls_msgarch_{}_", pubkey_hex.to_ascii_lowercase())
    }

    fn group_archive_prefix(pubkey_hex: &str, group_id_hex: &str) -> String {
        format!(
            "{}{}_",
            group_archive_account_prefix(pubkey_hex),
            group_id_hex.to_ascii_lowercase()
        )
    }

    fn group_archive_chunk_key(pubkey_hex: &str, group_id_hex: &str, chunk_seq: u32) -> String {
        format!("{}{chunk_seq:08}", group_archive_prefix(pubkey_hex, group_id_hex))
    }

    fn ensure_broadcast_channel() {
        BROADCAST.with(|cell| {
            if cell.borrow().is_some() {
                return;
            }
            let global = js_sys::global();
            let Ok(ctor_val) = Reflect::get(&global, &JsValue::from_str("BroadcastChannel")) else {
                return;
            };
            let Some(ctor) = ctor_val.dyn_ref::<Function>() else {
                return;
            };
            let args = Array::of1(&JsValue::from_str(BROADCAST_CHANNEL_NAME));
            let Ok(channel) = Reflect::construct(ctor, &args) else {
                return;
            };
            let on_msg = Closure::wrap(Box::new(move |ev: MessageEvent| {
                let data = ev.data();
                let pk = Reflect::get(&data, &JsValue::from_str("pk"))
                    .ok()
                    .and_then(|v| v.as_string());
                if let Some(pk) = pk {
                    let matches = LOADED_WORKER_PUBKEY.with(|c| {
                        c.borrow()
                            .as_deref()
                            .is_some_and(|cur| cur.eq_ignore_ascii_case(&pk))
                    });
                    if matches {
                        TAB_DIRTY_EPOCH.with(|e| {
                            let mut epoch = e.borrow_mut();
                            *epoch = epoch.wrapping_add(1);
                        });
                        TAB_DIRTY_RELOAD.with(|d| *d.borrow_mut() = true);
                    }
                }
            }) as Box<dyn FnMut(MessageEvent)>);
            let _ = Reflect::set(
                &channel,
                &JsValue::from_str("onmessage"),
                on_msg.as_ref().unchecked_ref(),
            );
            *cell.borrow_mut() = Some(BroadcastState {
                channel,
                _on_message: on_msg,
            });
        });
    }

    fn broadcast_dirty(pubkey_hex: &str) {
        ensure_broadcast_channel();
        BROADCAST.with(|cell| {
            let borrow = cell.borrow();
            let Some(st) = borrow.as_ref() else {
                return;
            };
            let Ok(post_fn_val) = Reflect::get(&st.channel, &JsValue::from_str("postMessage"))
            else {
                return;
            };
            let Some(post_fn) = post_fn_val.dyn_ref::<Function>() else {
                return;
            };
            let payload = Object::new();
            let _ = Reflect::set(
                &payload,
                &JsValue::from_str("type"),
                &JsValue::from_str("dirty"),
            );
            let _ = Reflect::set(
                &payload,
                &JsValue::from_str("pk"),
                &JsValue::from_str(&pubkey_hex.to_ascii_lowercase()),
            );
            let _ = post_fn.call1(&st.channel, &payload);
        });
    }

    fn terminate_and_reset_worker(reason: &str) {
        LOADED_WORKER_PUBKEY.with(|c| *c.borrow_mut() = None);
        WORKER_READY.with(|r| *r.borrow_mut() = false);
        TAB_DIRTY_RELOAD.with(|d| *d.borrow_mut() = false);
        LAST_COMMITTED_SEQ.with(|m| m.borrow_mut().clear());
        LOCAL_PARTITION_REV.with(|r| r.set(0));
        crate::stores::social::marmot_store::mark_engine_unloaded();
        let drained: Vec<oneshot::Sender<Result<String, String>>> = WORKER.with(|c| {
            let mut slot = c.borrow_mut();
            let txs = slot
                .as_mut()
                .map(|st| st.pending.drain().map(|(_, tx)| tx).collect())
                .unwrap_or_default();
            if let Some(st) = slot.take() {
                st.worker.terminate();
            }
            txs
        });
        for tx in drained {
            let _ = tx.send(Err(reason.to_string()));
        }
    }

    fn ensure_worker() -> Result<(), String> {
        ensure_broadcast_channel();
        WORKER.with(|cell| {
            if cell.borrow().is_some() {
                return Ok(());
            }
            let opts = WorkerOptions::new();
            opts.set_type(WorkerType::Module);
            let worker = Worker::new_with_options(MARMOT_WORKER_SCRIPT_PATH, &opts)
                .map_err(|e| format!("Failed to start {MARMOT_WORKER_SCRIPT_PATH}: {e:?}"))?;

            let on_message = Closure::wrap(Box::new(move |ev: MessageEvent| {
                let data = ev.data();
                let id = Reflect::get(&data, &JsValue::from_str("id"))
                    .ok()
                    .and_then(|v| v.as_f64())
                    .map(|n| n as u64);
                let ok = Reflect::get(&data, &JsValue::from_str("ok"))
                    .ok()
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let fatal = Reflect::get(&data, &JsValue::from_str("fatal"))
                    .ok()
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let result_str = Reflect::get(&data, &JsValue::from_str("result"))
                    .ok()
                    .and_then(|v| v.as_string());
                let error_str = Reflect::get(&data, &JsValue::from_str("error"))
                    .ok()
                    .and_then(|v| v.as_string());
                if let Some(req_id) = id {
                    let tx = WORKER.with(|c| {
                        c.borrow_mut()
                            .as_mut()
                            .and_then(|st| st.pending.remove(&req_id))
                    });
                    let err_msg = error_str.unwrap_or_else(|| "Marmot MLS worker error".into());
                    if !ok && fatal {
                        if let Some(tx) = tx {
                            let _ = tx.send(Err(format!("{FATAL_WASM_TRAP_PREFIX}{err_msg}")));
                        }
                        terminate_and_reset_worker(&format!(
                            "Marmot MLS worker hit fatal WASM trap: {err_msg}"
                        ));
                        return;
                    }
                    if let Some(tx) = tx {
                        let res = if ok {
                            Ok(result_str.unwrap_or_default())
                        } else {
                            Err(err_msg)
                        };
                        let _ = tx.send(res);
                    }
                }
            }) as Box<dyn FnMut(MessageEvent)>);

            let on_error = Closure::wrap(Box::new(move |ev: ErrorEvent| {
                let msg = ev.message();
                terminate_and_reset_worker(&format!("Marmot MLS worker crashed: {msg}"));
            }) as Box<dyn FnMut(ErrorEvent)>);

            worker.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
            worker.set_onerror(Some(on_error.as_ref().unchecked_ref()));

            *cell.borrow_mut() = Some(WorkerState {
                worker,
                next_id: 1,
                pending: HashMap::new(),
                _on_message: on_message,
                _on_error: on_error,
            });
            Ok(())
        })
    }

    pub fn has_local_vault_sync(pubkey_hex: &str) -> bool {
        if is_loaded_for(pubkey_hex) {
            return true;
        }
        let pk = pubkey_hex.trim().to_ascii_lowercase();
        if pk.is_empty() {
            return false;
        }
        let has_kp_ref = matches!(
            secure_storage::lookup_secret(&format!("marmot_kp_ref_{pk}")),
            secure_storage::SecretLookup::Found(ref v) if !v.trim().is_empty()
        );
        let has_kp_slots = crate::platform::storage::get::<Vec<String>>(&format!(
            "marmot_kp_slots_{pk}"
        ))
        .is_ok_and(|slots| !slots.is_empty());
        has_kp_ref || has_kp_slots
    }

    pub fn is_loaded_for(pubkey_hex: &str) -> bool {
        WORKER.with(|c| c.borrow().is_some())
            && WORKER_READY.with(|r| *r.borrow())
            && LOADED_WORKER_PUBKEY.with(|c| {
                c.borrow()
                    .as_deref()
                    .is_some_and(|p| p.eq_ignore_ascii_case(pubkey_hex))
            })
    }

    pub fn snapshot_owned_kp_slots_sync(_pubkey_hex: &str) -> Vec<String> {
        // Web Worker is async-only; cached slots are read from `marmot_kp_slots_{pk}`
        // in `marmot_store` before worker teardown.
        Vec::new()
    }

    pub fn reset_sync() {
        terminate_and_reset_worker("Marmot MLS session reset");
    }

    async fn load_partitions_only(pubkey_hex: &str) -> Result<LoadedMarmotPartitions, String> {
        let prefix = partition_prefix(pubkey_hex);
        let acct_key = account_partition_key(pubkey_hex);
        let rev_key = partition_rev_key(pubkey_hex);
        let group_prefix = format!("{prefix}group_");
        let anchors_prefix = format!("{prefix}anchors_");
        let keys = secure_storage::list_blob_keys_with_prefix(&prefix).await?;

        let mut loaded = LoadedMarmotPartitions::default();
        for key in keys {
            if key == rev_key {
                continue;
            }
            match secure_storage::lookup_blob(&key).await {
                secure_storage::BlobLookup::Found(val) if !val.is_empty() => {
                    if key == acct_key {
                        loaded.account_b64 = Some(val);
                    } else if let Some(gid) = key.strip_prefix(&group_prefix) {
                        loaded.groups.push((gid.to_string(), val));
                    } else if let Some(gid) = key.strip_prefix(&anchors_prefix) {
                        loaded.group_anchors.push((gid.to_string(), val));
                    }
                }
                secure_storage::BlobLookup::Found(_) | secure_storage::BlobLookup::NotFound => {}
                secure_storage::BlobLookup::Error(e) => {
                    return Err(format!(
                        "Unable to access encrypted Marmot partition `{key}` (refusing to overwrite): {e}"
                    ));
                }
            }
        }
        Ok(loaded)
    }

    pub async fn load_partitions_and_messages(
        pubkey_hex: &str,
        per_group_limit: usize,
    ) -> Result<
        (
            LoadedMarmotPartitions,
            HashMap<String, Vec<DecryptedMarmotMessage>>,
            HashMap<String, bool>,
        ),
        String,
    > {
        let session_gen = crate::stores::auth_store::session_generation();
        let purge_gen = WEB_PURGE_GEN.with(|g| g.get());
        let _commit_guard = web_commit_lock().lock().await;
        let _msg_guard = web_msg_lock().lock().await;
        if !crate::stores::auth_store::session_current(session_gen)
            || WEB_PURGE_GEN.with(|g| g.get()) != purge_gen
        {
            return Err(
                "Marmot account session changed or purged before loading encrypted storage"
                    .to_string(),
            );
        }
        LAST_COMMITTED_SEQ.with(|m| m.borrow_mut().clear());
        let rev = read_persisted_partition_rev(pubkey_hex).await;
        LOCAL_PARTITION_REV.with(|r| r.set(rev));
        let loaded = load_partitions_only(pubkey_hex).await?;
        let msg_prefix = group_messages_prefix(pubkey_hex);
        let per_group_keys = secure_storage::list_blob_keys_with_prefix(&msg_prefix)
            .await
            .unwrap_or_default();
        let arch_prefix = group_archive_account_prefix(pubkey_hex);
        let archive_keys = secure_storage::list_blob_keys_with_prefix(&arch_prefix)
            .await
            .unwrap_or_default();
        let mut has_older: HashMap<String, bool> = HashMap::new();
        for key in archive_keys {
            if let Some(rest) = key.strip_prefix(&arch_prefix)
                && let Some((gid, _chunk_seq)) = rest.rsplit_once('_')
                && !gid.is_empty()
            {
                has_older.insert(gid.to_string(), true);
            }
        }
        let mut msgs: HashMap<String, Vec<DecryptedMarmotMessage>> = HashMap::new();
        if !per_group_keys.is_empty() {
            for key in per_group_keys {
                let Some(gid) = key.strip_prefix(&msg_prefix) else {
                    continue;
                };
                match secure_storage::lookup_blob(&key).await {
                    secure_storage::BlobLookup::Found(json) if !json.is_empty() => {
                        let mut list: Vec<DecryptedMarmotMessage> =
                            serde_json::from_str(&json).map_err(|e| {
                                format!(
                                    "Corrupt persisted Marmot message log for `{gid}` (refusing to overwrite): {e}"
                                )
                            })?;
                        if list.len() > per_group_limit {
                            let excess = list.len() - per_group_limit;
                            list.drain(0..excess);
                            has_older.insert(gid.to_string(), true);
                        }
                        msgs.insert(gid.to_string(), list);
                    }
                    secure_storage::BlobLookup::Found(_) | secure_storage::BlobLookup::NotFound => {
                    }
                    secure_storage::BlobLookup::Error(e) => {
                        return Err(format!(
                            "Unable to access encrypted Marmot message log `{key}` (refusing to overwrite): {e}"
                        ));
                    }
                }
            }
        } else {
            // Backward-compatible fallback for accounts whose decrypted history
            // was saved in the legacy monolithic `marmot_mls_messages_<pk>` blob.
            let msgs_key = messages_blob_key(pubkey_hex);
            match secure_storage::lookup_blob(&msgs_key).await {
                secure_storage::BlobLookup::Found(json) if !json.is_empty() => {
                    msgs = serde_json::from_str(&json).map_err(|e| {
                        format!(
                            "Corrupt persisted Marmot message history (refusing to overwrite): {e}"
                        )
                    })?;
                    // Lazily migrate legacy monolithic blob into per-group blobs so
                    // future sends only rewrite the active group's key.
                    let mut owned_puts: Vec<(String, String)> = Vec::with_capacity(msgs.len());
                    for (gid, list) in &msgs {
                        if let Ok(group_json) = serde_json::to_string(list) {
                            owned_puts
                                .push((group_messages_blob_key(pubkey_hex, gid), group_json));
                        }
                    }
                    let put_refs: Vec<(&str, &str)> = owned_puts
                        .iter()
                        .map(|(k, v)| (k.as_str(), v.as_str()))
                        .collect();
                    let _ = secure_storage::set_blobs_batch(&put_refs, &[msgs_key.as_str()]).await;
                }
                secure_storage::BlobLookup::Found(_) | secure_storage::BlobLookup::NotFound => {}
                secure_storage::BlobLookup::Error(e) => {
                    return Err(format!(
                        "Unable to access encrypted Marmot message log (refusing to overwrite): {e}"
                    ));
                }
            }
        }
        Ok((loaded, msgs, has_older))
    }

    pub async fn load_older_group_messages(
        pubkey_hex: &str,
        group_id_hex: &str,
        before_created_at: u64,
        before_event_id: &str,
        limit: usize,
    ) -> Result<(Vec<DecryptedMarmotMessage>, bool), String> {
        let _guard = web_msg_lock().lock().await;
        let limit = limit.max(1);
        let mut candidates: Vec<DecryptedMarmotMessage> = Vec::new();
        let mut any_more = false;

        // First scan the hot tail blob in case startup truncated a >500 legacy blob.
        let hot_key = group_messages_blob_key(pubkey_hex, group_id_hex);
        if let secure_storage::BlobLookup::Found(json) = secure_storage::lookup_blob(&hot_key).await
            && !json.is_empty()
            && let Ok(list) = serde_json::from_str::<Vec<DecryptedMarmotMessage>>(&json)
        {
            for msg in list {
                if msg.created_at < before_created_at
                    || (msg.created_at == before_created_at
                        && msg.event_id.as_str() < before_event_id)
                {
                    candidates.push(msg);
                }
            }
        }

        // Then walk archive chunks newest-first until we have enough messages.
        let arch_prefix = group_archive_prefix(pubkey_hex, group_id_hex);
        let mut chunk_keys = secure_storage::list_blob_keys_with_prefix(&arch_prefix)
            .await
            .unwrap_or_default();
        chunk_keys.sort();
        chunk_keys.reverse();
        for (idx, chunk_key) in chunk_keys.iter().enumerate() {
            if candidates.len() > limit {
                any_more = true;
                break;
            }
            if let secure_storage::BlobLookup::Found(json) =
                secure_storage::lookup_blob(chunk_key).await
                && !json.is_empty()
                && let Ok(list) = serde_json::from_str::<Vec<DecryptedMarmotMessage>>(&json)
            {
                for msg in list {
                    if msg.created_at < before_created_at
                        || (msg.created_at == before_created_at
                            && msg.event_id.as_str() < before_event_id)
                    {
                        candidates.push(msg);
                    }
                }
                if candidates.len() > limit && idx + 1 < chunk_keys.len() {
                    any_more = true;
                    break;
                }
            }
        }

        candidates.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.event_id.cmp(&b.event_id))
        });
        candidates.dedup_by(|a, b| a.event_id == b.event_id);
        if candidates.len() > limit {
            any_more = true;
            let drop_count = candidates.len() - limit;
            candidates.drain(0..drop_count);
        }
        Ok((candidates, any_more))
    }

    async fn commit_partition_ops_locked(
        pubkey_hex: &str,
        ops: &[StoragePartitionOp],
        session_gen: u64,
        purge_gen: u64,
    ) -> Result<(), String> {
        if ops.is_empty() {
            return Ok(());
        }
        if !crate::stores::auth_store::session_current(session_gen)
            || WEB_PURGE_GEN.with(|g| g.get()) != purge_gen
        {
            return Err(
                "Marmot account session changed or purged before committing encrypted partitions"
                    .to_string(),
            );
        }
        let coalesced = super::coalesce_partition_ops_for_commit(ops);
        let mut owned_puts: Vec<(String, String)> = Vec::new();
        let mut owned_deletes: Vec<String> = Vec::new();
        let mut seq_advances: Vec<(String, u64)> = Vec::new();
        for op in coalesced {
            let pkey = op.partition_key();
            let seq = op.export_seq();
            let stale = seq > 0
                && LAST_COMMITTED_SEQ.with(|m| {
                    m.borrow()
                        .get(&pkey)
                        .is_some_and(|&prev| seq <= prev)
                });
            if stale {
                continue;
            }
            match op {
                StoragePartitionOp::PutAccount { bytes_b64, .. } => {
                    owned_puts.push((account_partition_key(pubkey_hex), bytes_b64.clone()));
                }
                StoragePartitionOp::PutGroup {
                    group_id_hex,
                    bytes_b64,
                    ..
                } => {
                    owned_puts.push((
                        group_partition_key(pubkey_hex, group_id_hex),
                        bytes_b64.clone(),
                    ));
                }
                StoragePartitionOp::DeleteGroup { group_id_hex, .. } => {
                    owned_deletes.push(group_partition_key(pubkey_hex, group_id_hex));
                }
                StoragePartitionOp::PutGroupAnchors {
                    group_id_hex,
                    bytes_b64,
                    ..
                } => {
                    owned_puts.push((
                        group_anchors_partition_key(pubkey_hex, group_id_hex),
                        bytes_b64.clone(),
                    ));
                }
                StoragePartitionOp::DeleteGroupAnchors { group_id_hex, .. } => {
                    owned_deletes.push(group_anchors_partition_key(pubkey_hex, group_id_hex));
                }
            }
            if seq > 0 {
                seq_advances.push((pkey, seq));
            }
        }
        if owned_puts.is_empty() && owned_deletes.is_empty() {
            return Ok(());
        }
        let persisted_rev = read_persisted_partition_rev(pubkey_hex).await;
        let next_rev = LOCAL_PARTITION_REV
            .with(|r| r.get())
            .max(persisted_rev)
            .saturating_add(1);
        owned_puts.push((partition_rev_key(pubkey_hex), next_rev.to_string()));
        let put_refs: Vec<(&str, &str)> = owned_puts
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let del_refs: Vec<&str> = owned_deletes.iter().map(String::as_str).collect();
        if let Err(err) = secure_storage::set_blobs_batch(&put_refs, &del_refs).await {
            if crate::stores::auth_store::session_current(session_gen)
                && WEB_PURGE_GEN.with(|g| g.get()) == purge_gen
                && LOADED_WORKER_PUBKEY.with(|c| {
                    c.borrow()
                        .as_deref()
                        .is_some_and(|p| p.eq_ignore_ascii_case(pubkey_hex))
                })
            {
                let _ = call_raw(MarmotWorkerRequest::RestoreDirtyPartitionOps {
                    ops: ops.to_vec(),
                })
                .await;
            }
            return Err(err);
        }
        if crate::stores::auth_store::session_current(session_gen)
            && WEB_PURGE_GEN.with(|g| g.get()) == purge_gen
        {
            LOCAL_PARTITION_REV.with(|r| r.set(next_rev));
            LAST_COMMITTED_SEQ.with(|m| {
                let mut map = m.borrow_mut();
                for (pkey, seq) in seq_advances {
                    let entry = map.entry(pkey).or_insert(0);
                    if seq > *entry {
                        *entry = seq;
                    }
                }
            });
            broadcast_dirty(pubkey_hex);
        }
        Ok(())
    }

    /// Already committed atomically inside [`call`] under the engine + Web Lock
    /// before returning (eliminates redundant IndexedDB double-commits, `P1-6`).
    pub async fn commit_partition_ops(
        _pubkey_hex: &str,
        _ops: &[StoragePartitionOp],
    ) -> Result<(), String> {
        Ok(())
    }

    /// Lossless delta-based Web IndexedDB message persistence: merges upserts into
    /// each group's hot tail blob and rolls overflow off into immutable archive
    /// chunks (`marmot_mls_msgarch_<pk>_<gid>_<seq>`) so history past 500 messages
    /// is never truncated or overwritten.
    pub async fn persist_chat_messages_delta(
        pubkey_hex: &str,
        upserts: Vec<DecryptedMarmotMessage>,
        delete_message: Option<(String, String)>,
        delete_group: Option<String>,
        prune_before_secs: Option<u64>,
    ) -> Result<(), String> {
        if upserts.is_empty()
            && delete_message.is_none()
            && delete_group.is_none()
            && prune_before_secs.is_none()
        {
            return Ok(());
        }
        let session_gen = crate::stores::auth_store::session_generation();
        let purge_gen = WEB_PURGE_GEN.with(|g| g.get());
        let _guard = web_msg_lock().lock().await;
        if !crate::stores::auth_store::session_current(session_gen)
            || WEB_PURGE_GEN.with(|g| g.get()) != purge_gen
        {
            return Err(
                "Marmot account session changed or purged before persisting chat messages"
                    .to_string(),
            );
        }
        let mut owned_puts: Vec<(String, String)> = Vec::new();
        let mut owned_deletes: Vec<String> = Vec::new();

        if let Some(ref gid) = delete_group {
            owned_deletes.push(group_messages_blob_key(pubkey_hex, gid));
            let arch_prefix = group_archive_prefix(pubkey_hex, gid);
            let keys = secure_storage::list_blob_keys_with_prefix(&arch_prefix).await?;
            owned_deletes.extend(keys);
        }

        // Group upserts by group_id (skipping any group being deleted).
        let mut by_group: HashMap<String, Vec<DecryptedMarmotMessage>> = HashMap::new();
        for msg in upserts {
            if delete_group
                .as_deref()
                .is_some_and(|dg| dg.eq_ignore_ascii_case(&msg.mls_group_id_hex))
            {
                continue;
            }
            by_group
                .entry(msg.mls_group_id_hex.clone())
                .or_default()
                .push(msg);
        }

        for (gid, incoming) in by_group {
            let hot_key = group_messages_blob_key(pubkey_hex, &gid);
            let lookup = secure_storage::lookup_blob(&hot_key).await;
            let mut list: Vec<DecryptedMarmotMessage> = match &lookup {
                secure_storage::BlobLookup::Found(json) => {
                    super::decode_hot_messages_fail_closed(Ok(Some(json.as_str())), &gid)?
                }
                secure_storage::BlobLookup::NotFound => {
                    super::decode_hot_messages_fail_closed(Ok(None), &gid)?
                }
                secure_storage::BlobLookup::Error(err) => {
                    super::decode_hot_messages_fail_closed(Err(err.as_str()), &gid)?
                }
            };
            for msg in incoming {
                super::merge_incoming_message_preserving_tombstone(&mut list, msg);
            }
            list.sort_by(|a, b| {
                a.created_at
                    .cmp(&b.created_at)
                    .then_with(|| a.event_id.cmp(&b.event_id))
            });
            if list.len() > WEB_HOT_TAIL_CAP + WEB_ARCHIVE_CHUNK_SIZE {
                let arch_prefix = group_archive_prefix(pubkey_hex, &gid);
                let mut existing_chunks =
                    secure_storage::list_blob_keys_with_prefix(&arch_prefix).await?;
                existing_chunks.sort();
                let mut next_seq: u32 = existing_chunks
                    .last()
                    .and_then(|k| k.strip_prefix(&arch_prefix))
                    .and_then(|s| s.parse::<u32>().ok())
                    .map(|n| n.saturating_add(1))
                    .unwrap_or(1);
                while list.len() > WEB_HOT_TAIL_CAP + WEB_ARCHIVE_CHUNK_SIZE {
                    let chunk: Vec<DecryptedMarmotMessage> =
                        list.drain(0..WEB_ARCHIVE_CHUNK_SIZE).collect();
                    let chunk_json = serde_json::to_string(&chunk)
                        .map_err(|e| format!("Failed encoding Marmot archive chunk: {e}"))?;
                    owned_puts.push((
                        group_archive_chunk_key(pubkey_hex, &gid, next_seq),
                        chunk_json,
                    ));
                    next_seq = next_seq.saturating_add(1);
                }
            }
            let hot_json = serde_json::to_string(&list)
                .map_err(|e| format!("Failed encoding Marmot hot message history: {e}"))?;
            owned_puts.push((hot_key, hot_json));
        }

        if let Some((gid, eid)) = delete_message
            && delete_group
                .as_deref()
                .is_none_or(|dg| !dg.eq_ignore_ascii_case(&gid))
        {
            let hot_key = group_messages_blob_key(pubkey_hex, &gid);
            let mut found_in_hot = false;
            match secure_storage::lookup_blob(&hot_key).await {
                secure_storage::BlobLookup::Found(json) if !json.is_empty() => {
                    let mut list =
                        super::decode_hot_messages_fail_closed(Ok(Some(json.as_str())), &gid)?;
                    let before = list.len();
                    list.retain(|m| m.event_id != eid);
                    if list.len() != before {
                        found_in_hot = true;
                        if list.is_empty() {
                            owned_deletes.push(hot_key);
                        } else {
                            let updated = serde_json::to_string(&list)
                                .map_err(|e| format!("Failed encoding updated hot messages: {e}"))?;
                            owned_puts.push((hot_key, updated));
                        }
                    }
                }
                secure_storage::BlobLookup::Found(_) | secure_storage::BlobLookup::NotFound => {}
                secure_storage::BlobLookup::Error(err) => {
                    return Err(format!(
                        "Refusing to mutate hot message history for {gid}: IndexedDB read failed: {err}"
                    ));
                }
            }
            if !found_in_hot {
                let arch_prefix = group_archive_prefix(pubkey_hex, &gid);
                let keys = secure_storage::list_blob_keys_with_prefix(&arch_prefix).await?;
                for chunk_key in keys {
                    match secure_storage::lookup_blob(&chunk_key).await {
                        secure_storage::BlobLookup::Found(json) if !json.is_empty() => {
                            let mut list = super::decode_hot_messages_fail_closed(
                                Ok(Some(json.as_str())),
                                &gid,
                            )?;
                            let before = list.len();
                            list.retain(|m| m.event_id != eid);
                            if list.len() != before {
                                if list.is_empty() {
                                    owned_deletes.push(chunk_key);
                                } else {
                                    let updated = serde_json::to_string(&list).map_err(|e| {
                                        format!("Failed encoding updated archive chunk: {e}")
                                    })?;
                                    owned_puts.push((chunk_key, updated));
                                }
                                break;
                            }
                        }
                        secure_storage::BlobLookup::Found(_)
                        | secure_storage::BlobLookup::NotFound => {}
                        secure_storage::BlobLookup::Error(err) => {
                            return Err(format!(
                                "Refusing to mutate archive chunk {chunk_key}: IndexedDB read failed: {err}"
                            ));
                        }
                    }
                }
            }
        }

        if let Some(now) = prune_before_secs {
            let mut scan_keys = secure_storage::list_blob_keys_with_prefix(&group_messages_prefix(
                pubkey_hex,
            ))
            .await?;
            let arch_keys = secure_storage::list_blob_keys_with_prefix(
                &group_archive_account_prefix(pubkey_hex),
            )
            .await?;
            scan_keys.extend(arch_keys);
            for key in scan_keys {
                if owned_deletes.contains(&key) {
                    continue;
                }
                match secure_storage::lookup_blob(&key).await {
                    secure_storage::BlobLookup::Found(json) if !json.is_empty() => {
                        let mut list =
                            super::decode_hot_messages_fail_closed(Ok(Some(json.as_str())), &key)?;
                        if super::scrub_message_list_in_place(&mut list, now) {
                            let updated = serde_json::to_string(&list).map_err(|e| {
                                format!("Failed encoding scrubbed Marmot message history: {e}")
                            })?;
                            owned_puts.push((key, updated));
                        }
                    }
                    secure_storage::BlobLookup::Found(_)
                    | secure_storage::BlobLookup::NotFound => {}
                    secure_storage::BlobLookup::Error(err) => {
                        return Err(format!(
                            "Refusing to prune message blob {key}: IndexedDB read failed: {err}"
                        ));
                    }
                }
            }
        }

        if owned_puts.is_empty() && owned_deletes.is_empty() {
            return Ok(());
        }
        if !crate::stores::auth_store::session_current(session_gen)
            || WEB_PURGE_GEN.with(|g| g.get()) != purge_gen
        {
            return Err(
                "Marmot account session changed or purged before writing chat messages".to_string(),
            );
        }
        let put_refs: Vec<(&str, &str)> = owned_puts
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let del_refs: Vec<&str> = owned_deletes.iter().map(String::as_str).collect();
        secure_storage::set_blobs_batch(&put_refs, &del_refs).await
    }

    pub async fn purge_account_storage(pubkey_hex: &str) -> Result<(), String> {
        // Acquire both locks in fixed order (`web_commit_lock` -> `web_msg_lock`)
        // and bump `WEB_PURGE_GEN` so no in-flight partition commit or message
        // persistence can race with or resurrect purged blobs (`P1-34`).
        let _commit_guard = web_commit_lock().lock().await;
        let _msg_guard = web_msg_lock().lock().await;
        WEB_PURGE_GEN.with(|g| g.set(g.get().wrapping_add(1)));
        let pk = pubkey_hex.to_ascii_lowercase();
        let active_matches = LOADED_WORKER_PUBKEY.with(|c| {
            c.borrow()
                .as_deref()
                .is_some_and(|p| p.eq_ignore_ascii_case(&pk))
        });
        if active_matches {
            reset_sync();
        }
        let prefix = partition_prefix(&pk);
        let msg_prefix = group_messages_prefix(&pk);
        let arch_prefix = group_archive_account_prefix(&pk);
        let mut keys_to_delete = secure_storage::list_blob_keys_with_prefix(&prefix)
            .await
            .unwrap_or_default();
        for extra_prefix in [&msg_prefix, &arch_prefix] {
            if let Ok(extra_keys) =
                secure_storage::list_blob_keys_with_prefix(extra_prefix).await
            {
                for k in extra_keys {
                    if !keys_to_delete.contains(&k) {
                        keys_to_delete.push(k);
                    }
                }
            }
        }
        for extra in [
            messages_blob_key(&pk),
            partition_rev_key(&pk),
            format!("marmot_mls_state_{pk}"),
            format!("marmot_mls_state_v2_{pk}"),
            format!("marmot_legacy_v2_state_{pk}"),
            format!("marmot_outbound_welcomes_{pk}"),
        ] {
            if !keys_to_delete.contains(&extra) {
                keys_to_delete.push(extra);
            }
        }
        let del_refs: Vec<&str> = keys_to_delete.iter().map(String::as_str).collect();
        if !del_refs.is_empty() {
            let _ = secure_storage::set_blobs_batch(&[], &del_refs).await;
        }
        let _ = secure_storage::delete_secret_async(&format!("marmot_kp_ref_{pk}")).await;
        let _ = secure_storage::delete_secret_async(&format!("marmot_inbox_watermark_{pk}")).await;
        Ok(())
    }

    async fn call_raw(req: MarmotWorkerRequest) -> Result<MarmotWorkerResponse, String> {
        ensure_worker()?;
        let payload_json = serde_json::to_string(&req)
            .map_err(|e| format!("Failed serializing Marmot worker request: {e}"))?;

        let (tx, rx) = oneshot::channel();
        let req_id = WORKER.with(|cell| -> Result<u64, String> {
            let mut slot = cell.borrow_mut();
            let st = slot
                .as_mut()
                .ok_or_else(|| "Marmot MLS worker unavailable".to_string())?;
            let id = st.next_id;
            st.next_id = st.next_id.wrapping_add(1).max(1);
            st.pending.insert(id, tx);

            let msg = Object::new();
            let _ = Reflect::set(&msg, &JsValue::from_str("id"), &JsValue::from_f64(id as f64));
            let _ = Reflect::set(
                &msg,
                &JsValue::from_str("payloadJson"),
                &JsValue::from_str(&payload_json),
            );
            if let Err(e) = st.worker.post_message(&msg) {
                st.pending.remove(&id);
                return Err(format!("Failed posting message to Marmot MLS worker: {e:?}"));
            }
            Ok(id)
        })?;

        let timeout =
            crate::platform::timer::sleep(Duration::from_secs(MARMOT_WORKER_TIMEOUT_SECS));
        let raw_json = futures::select! {
            res = rx.fuse() => {
                res.map_err(|_| "Marmot MLS worker channel closed unexpectedly".to_string())??
            }
            _ = timeout.fuse() => {
                WORKER.with(|c| {
                    if let Some(st) = c.borrow_mut().as_mut() {
                        st.pending.remove(&req_id);
                    }
                });
                terminate_and_reset_worker("Marmot MLS worker timed out");
                return Err(format!("Marmot MLS worker timed out after {MARMOT_WORKER_TIMEOUT_SECS}s"));
            }
        };

        serde_json::from_str(&raw_json)
            .map_err(|e| format!("Failed deserializing Marmot worker response: {e}"))
    }

    pub async fn call(req: MarmotWorkerRequest) -> Result<MarmotWorkerResponse, String> {
        let track_init_pubkey = match &req {
            MarmotWorkerRequest::Init { pubkey_hex, .. } => Some(pubkey_hex.clone()),
            _ => None,
        };
        if matches!(req, MarmotWorkerRequest::Reset) {
            reset_sync();
            return Ok(MarmotWorkerResponse::Ok);
        }

        // Transparently re-hydrate MDK state if the Web Worker crashed or timed
        // out mid-session before dispatching any stateful request.
        let is_stateless_or_bootstrap = super::is_stateless_or_bootstrap_request(&req);
        if !is_stateless_or_bootstrap && !WORKER_READY.with(|r| *r.borrow()) {
            Box::pin(crate::stores::social::marmot_store::ensure_initialized_async()).await?;
        }

        // Pure stateless worker requests (e.g. MIP-05 KEM trial-seal validation
        // from `/settings/notifications`, peer KP inspection, avatar prep) do not
        // touch account partitions and can transparently retry once on WASM trap.
        let is_pure_stateless = matches!(
            req,
            MarmotWorkerRequest::InspectPeerKeyPackages { .. }
                | MarmotWorkerRequest::PrepareGroupAvatar { .. }
                | MarmotWorkerRequest::ValidateMip05ServerConfig { .. }
                | MarmotWorkerRequest::PushV2EncryptToken { .. }
                | MarmotWorkerRequest::PushV2BuildTriggerGiftWraps { .. }
        );
        if is_pure_stateless {
            let retry_req = req.clone();
            match call_raw(req).await {
                Ok(resp) => return Ok(resp),
                Err(err) if err.starts_with(FATAL_WASM_TRAP_PREFIX) => {
                    return call_raw(retry_req).await.map_err(|e| {
                        e.trim_start_matches(FATAL_WASM_TRAP_PREFIX).to_string()
                    });
                }
                Err(err) => return Err(err),
            }
        }

        // W2-P1-09: Serialize `ReloadPartitions` + `call_raw` + partition
        // persistence atomically under BOTH `web_commit_lock()` and cross-tab
        // Web Lock (`navigator.locks.request`) with monotonic revision checking,
        // so stale IndexedDB partitions can NEVER overwrite uncommitted worker
        // MLS ratchet state.
        let allow_reload = super::allows_cross_tab_reload(&req);
        let session_gen = crate::stores::auth_store::session_generation();
        let purge_gen = WEB_PURGE_GEN.with(|g| g.get());
        let active_pk = track_init_pubkey
            .clone()
            .or_else(|| LOADED_WORKER_PUBKEY.with(|c| c.borrow().clone()));

        let mut reloaded_after_lock: Option<(String, nostrblue_protocol::marmot_types::MarmotInitResult)> =
            None;
        let call_outcome: Result<MarmotWorkerResponse, String> = {
            let _commit_guard = web_commit_lock().lock().await;
            let _web_lock = match active_pk.as_deref() {
                Some(pk) => acquire_web_lock(pk).await,
                None => None,
            };

            if allow_reload
                && let Some(pk) = LOADED_WORKER_PUBKEY.with(|c| c.borrow().clone())
            {
                let persisted_rev = read_persisted_partition_rev(&pk).await;
                let local_rev = LOCAL_PARTITION_REV.with(|r| r.get());
                let needs_reload =
                    TAB_DIRTY_RELOAD.with(|d| *d.borrow()) || persisted_rev > local_rev;
                if needs_reload {
                    if !crate::stores::auth_store::session_current(session_gen)
                        || WEB_PURGE_GEN.with(|g| g.get()) != purge_gen
                    {
                        return Err(
                            "Cross-tab Marmot ReloadPartitions aborted: account session changed"
                                .to_string(),
                        );
                    }
                    let dirty_epoch_before = TAB_DIRTY_EPOCH.with(|e| *e.borrow());
                    let loaded = load_partitions_only(&pk)
                        .await
                        .map_err(|e| format!("Cross-tab Marmot partition load failed: {e}"))?;
                    let reload_resp = call_raw(MarmotWorkerRequest::ReloadPartitions {
                        loaded,
                        now_secs: crate::platform::timestamp::now_secs(),
                    })
                    .await
                    .map_err(|e| format!("Cross-tab Marmot ReloadPartitions failed: {e}"))?;
                    match reload_resp {
                        MarmotWorkerResponse::Init(init) => {
                            WORKER_READY.with(|r| *r.borrow_mut() = init.ready);
                            if !init.ready {
                                return Err(
                                    "Cross-tab Marmot ReloadPartitions requires account identity proofs"
                                        .to_string(),
                                );
                            }
                            if TAB_DIRTY_EPOCH.with(|e| *e.borrow()) == dirty_epoch_before {
                                TAB_DIRTY_RELOAD.with(|d| *d.borrow_mut() = false);
                            }
                            LOCAL_PARTITION_REV.with(|r| r.set(persisted_rev));
                            LAST_COMMITTED_SEQ.with(|m| m.borrow_mut().clear());
                            commit_partition_ops_locked(
                                &pk,
                                &init.partition_ops,
                                session_gen,
                                purge_gen,
                            )
                            .await?;
                            reloaded_after_lock = Some((pk, *init));
                        }
                        other => {
                            return Err(format!(
                                "Unexpected Marmot ReloadPartitions response: {other:?}"
                            ));
                        }
                    }
                }
            }

            match call_raw(req).await {
                Ok(resp) => {
                    if let MarmotWorkerResponse::Init(ref init) = resp {
                        if let Some(pk) = track_init_pubkey {
                            LOADED_WORKER_PUBKEY.with(|c| *c.borrow_mut() = Some(pk));
                        }
                        WORKER_READY.with(|r| *r.borrow_mut() = init.ready);
                    }
                    let ops = super::extract_response_partition_ops(&resp);
                    if !ops.is_empty()
                        && let Some(pk) = LOADED_WORKER_PUBKEY.with(|c| c.borrow().clone())
                    {
                        commit_partition_ops_locked(&pk, ops, session_gen, purge_gen).await?;
                    }
                    Ok(resp)
                }
                Err(err) => Err(err),
            }
        };

        if let Some((pk, reloaded_init)) = reloaded_after_lock {
            Box::pin(
                crate::stores::social::marmot_store::apply_reloaded_init_result(&pk, reloaded_init),
            )
            .await;
        }

        // W2-P1-10: On fatal WASM trap, transparently respawn & rehydrate the
        // worker from IndexedDB after releasing locks so subsequent actions work.
        match call_outcome {
            Ok(resp) => Ok(resp),
            Err(err) if err.starts_with(FATAL_WASM_TRAP_PREFIX) => {
                if !is_stateless_or_bootstrap {
                    let _ = Box::pin(
                        crate::stores::social::marmot_store::ensure_initialized_async(),
                    )
                    .await;
                }
                Err(err.trim_start_matches(FATAL_WASM_TRAP_PREFIX).to_string())
            }
            Err(err) => Err(err),
        }
    }
}

pub fn is_engine_loaded_for(pubkey_hex: &str) -> bool {
    imp::is_loaded_for(pubkey_hex)
}

/// Fast, synchronous, zero-signer check for whether this device already holds
/// an initialized local Marmot vault for `pubkey_hex` (without spawning the Web
/// Worker or opening SQLite).
pub fn has_local_vault_sync(pubkey_hex: &str) -> bool {
    imp::has_local_vault_sync(pubkey_hex)
}

pub fn snapshot_owned_kp_slots_sync(pubkey_hex: &str) -> Vec<String> {
    imp::snapshot_owned_kp_slots_sync(pubkey_hex)
}

pub fn reset_engine_sync() {
    imp::reset_sync();
}

pub async fn load_account_partitions_and_messages(
    pubkey_hex: &str,
    per_group_limit: usize,
) -> Result<
    (
        LoadedMarmotPartitions,
        HashMap<String, Vec<DecryptedMarmotMessage>>,
        HashMap<String, bool>,
    ),
    String,
> {
    imp::load_partitions_and_messages(pubkey_hex, per_group_limit).await
}

pub async fn load_older_group_messages(
    pubkey_hex: &str,
    group_id_hex: &str,
    before_created_at: u64,
    before_event_id: &str,
    limit: usize,
) -> Result<(Vec<DecryptedMarmotMessage>, bool), String> {
    imp::load_older_group_messages(
        pubkey_hex,
        group_id_hex,
        before_created_at,
        before_event_id,
        limit,
    )
    .await
}

pub async fn commit_partition_ops(
    pubkey_hex: &str,
    ops: &[StoragePartitionOp],
) -> Result<(), String> {
    imp::commit_partition_ops(pubkey_hex, ops).await
}

pub async fn persist_chat_messages_delta(
    pubkey_hex: &str,
    upserts: Vec<DecryptedMarmotMessage>,
    delete_message: Option<(String, String)>,
    delete_group: Option<String>,
    prune_before_secs: Option<u64>,
) -> Result<(), String> {
    imp::persist_chat_messages_delta(
        pubkey_hex,
        upserts,
        delete_message,
        delete_group,
        prune_before_secs,
    )
    .await
}

pub async fn purge_account_storage(pubkey_hex: &str) -> Result<(), String> {
    imp::purge_account_storage(pubkey_hex).await
}

pub async fn call_marmot_engine(req: MarmotWorkerRequest) -> Result<MarmotWorkerResponse, String> {
    imp::call(req).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesce_partition_ops_keeps_highest_export_seq_and_resolves_put_delete_conflicts() {
        let ops = vec![
            StoragePartitionOp::PutAccount {
                bytes_b64: "acct_v5".to_string(),
                export_seq: 5,
            },
            StoragePartitionOp::PutGroup {
                group_id_hex: "aa".to_string(),
                bytes_b64: "grp_v2".to_string(),
                export_seq: 2,
            },
            StoragePartitionOp::PutAccount {
                bytes_b64: "acct_v3_stale".to_string(),
                export_seq: 3,
            },
            StoragePartitionOp::DeleteGroup {
                group_id_hex: "aa".to_string(),
                export_seq: 4,
            },
            StoragePartitionOp::PutGroup {
                group_id_hex: "bb".to_string(),
                bytes_b64: "bb_first".to_string(),
                export_seq: 0,
            },
            StoragePartitionOp::PutGroup {
                group_id_hex: "bb".to_string(),
                bytes_b64: "bb_second".to_string(),
                export_seq: 0,
            },
        ];
        let coalesced = coalesce_partition_ops_for_commit(&ops);
        assert_eq!(coalesced.len(), 3);
        assert!(matches!(
            &coalesced[0],
            StoragePartitionOp::PutAccount { bytes_b64, export_seq: 5 } if bytes_b64 == "acct_v5"
        ));
        assert!(matches!(
            &coalesced[1],
            StoragePartitionOp::DeleteGroup { group_id_hex, export_seq: 4 } if group_id_hex == "aa"
        ));
        assert!(matches!(
            &coalesced[2],
            StoragePartitionOp::PutGroup { group_id_hex, bytes_b64, export_seq: 0 }
                if group_id_hex == "bb" && bytes_b64 == "bb_second"
        ));
    }

    #[test]
    fn decode_hot_messages_fails_closed_on_read_error_or_corrupt_json() {
        assert!(decode_hot_messages_fail_closed(Ok(None), "g1").unwrap().is_empty());
        assert!(decode_hot_messages_fail_closed(Ok(Some("")), "g1").unwrap().is_empty());
        assert!(
            decode_hot_messages_fail_closed(Err("indexeddb busy"), "g1").is_err(),
            "transient IndexedDB read errors MUST fail closed instead of returning empty vec"
        );
        assert!(
            decode_hot_messages_fail_closed(Ok(Some("{not valid json")), "g1").is_err(),
            "corrupt JSON blob MUST fail closed instead of wiping hot history"
        );
    }

    #[test]
    fn reinit_phase2_external_tree_rpcs_are_excluded_from_cross_tab_reload() {
        assert!(!allows_cross_tab_reload(
            &MarmotWorkerRequest::PrepareReinitPhase2ExternalTree {
                old_group_id_hex: "aa".repeat(32),
                blossom_endpoints: vec![],
                now_secs: 1,
            }
        ));
        assert!(!allows_cross_tab_reload(
            &MarmotWorkerRequest::CommitReinitPhase2ExternalTree {
                blob_sha256_hex: "bb".repeat(32),
                uploaded_locators: vec![],
                now_secs: 1,
            }
        ));
        assert!(!allows_cross_tab_reload(
            &MarmotWorkerRequest::AbortReinitPhase2ExternalTree {
                blob_sha256_hex: "bb".repeat(32),
                reason: "upload_failed".into(),
            }
        ));
        assert!(is_stateless_or_bootstrap_request(
            &MarmotWorkerRequest::ValidateMip05ServerConfig {
                server_pubkey_hex: "11".repeat(32),
                server_kem_pk_hex: "22".repeat(1_216),
                server_key_id_hex: String::new(),
                relay_hint: None,
            }
        ));
    }

    #[test]
    fn scrub_message_list_in_place_creates_tombstone_cascades_modifiers_and_blocks_resurrection() {
        use nostrblue_protocol::marmot_types::{
            KIND_INNER_CHAT_RUMOR, KIND_INNER_EDIT, KIND_INNER_REACTION,
        };
        let make = |id: &str, kind: u16, content: &str, tags: Vec<Vec<String>>, exp: Option<u64>| {
            DecryptedMarmotMessage {
                event_id: id.to_string(),
                outer_event_id: format!("outer-{id}"),
                mls_group_id_hex: "aa".repeat(32),
                nostr_group_id_hex: "bb".repeat(32),
                sender_pubkey_hex: "cc".repeat(32),
                kind,
                tags,
                content: content.to_string(),
                created_at: 1_000,
                epoch: 1,
                expires_at: exp,
                retention_seconds: exp.map(|_| 60).unwrap_or(0),
                moderation_grant: None,
                invalidated: false,
                origin_commit_id: None,
                media_secret_hex: Some("dd".repeat(32)),
            }
        };
        let original = make(
            "ev-exp",
            KIND_INNER_CHAT_RUMOR,
            "secret disappearing text",
            vec![vec!["imeta".into(), "x deadbeef".into()]],
            Some(1_060),
        );
        let edit_edge = make(
            "ev-edit",
            KIND_INNER_EDIT,
            "edited secret",
            vec![vec!["e".into(), "ev-exp".into()]],
            None,
        );
        let rxn_edge = make(
            "ev-rxn",
            KIND_INNER_REACTION,
            ":party:",
            vec![vec!["e".into(), "ev-exp".into()]],
            None,
        );
        let live_msg = make("ev-live", KIND_INNER_CHAT_RUMOR, "still alive", vec![], Some(5_000));
        let mut list = vec![original.clone(), edit_edge, rxn_edge, live_msg];

        assert!(scrub_message_list_in_place(&mut list, 1_060));
        assert!(list[0].is_content_scrubbed());
        assert!(list[0].content.is_empty());
        assert!(list[0].tags.is_empty());
        assert!(list[0].media_secret_hex.is_none());
        assert!(list[1].is_content_scrubbed(), "edit edge must be cascade-scrubbed");
        assert!(list[2].is_content_scrubbed(), "reaction edge must be cascade-scrubbed");
        assert!(!list[3].is_content_scrubbed());
        assert_eq!(list[3].content, "still alive");

        // Replay / relay backfill must NEVER resurrect a scrubbed tombstone.
        merge_incoming_message_preserving_tombstone(&mut list, original);
        assert!(list[0].is_content_scrubbed());
        assert!(list[0].content.is_empty());
    }
}
