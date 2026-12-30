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
    /// Monotonic generation bumped inside `holder_lock()` whenever the active
    /// native session/store is reset or purged so in-flight `spawn_blocking`
    /// loads/commits cannot install stale account handles after logout.
    static STORE_GEN: AtomicU64 = AtomicU64::new(0);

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
    ) -> Result<(LoadedMarmotPartitions, HashMap<String, Vec<DecryptedMarmotMessage>>), String> {
        let pk = pubkey_hex.to_ascii_lowercase();
        let start_store_gen = STORE_GEN.load(Ordering::SeqCst);
        let start_session_gen = crate::stores::auth_store::session_generation();
        tokio::task::spawn_blocking(move || {
            let dek = load_or_create_db_dek(&pk)?;
            let path = db_file_path(&pk);
            let store = NativeMarmotStore::open(&path, &pk, *dek)?;
            let partitions = store.load_all_partitions()?;
            let msgs = store.load_all_chat_messages()?;
            let mut by_group: HashMap<String, Vec<DecryptedMarmotMessage>> = HashMap::new();
            for m in msgs {
                by_group
                    .entry(m.mls_group_id_hex.clone())
                    .or_default()
                    .push(m);
            }
            let mut guard = holder_lock()
                .lock()
                .map_err(|_| "Marmot native holder lock poisoned".to_string())?;
            if STORE_GEN.load(Ordering::SeqCst) != start_store_gen
                || !crate::stores::auth_store::session_current(start_session_gen)
            {
                drop(store);
                return Err(
                    "Marmot account session changed while loading encrypted database; discarding stale store"
                        .to_string(),
                );
            }
            guard.store = Some((pk, store));
            Ok((partitions, by_group))
        })
        .await
        .map_err(|e| format!("Marmot native load task panicked: {e}"))?
    }

    pub async fn commit_partition_ops(
        pubkey_hex: &str,
        ops: &[StoragePartitionOp],
    ) -> Result<(), String> {
        if ops.is_empty() {
            return Ok(());
        }
        let pk = pubkey_hex.to_ascii_lowercase();
        let ops_owned = ops.to_vec();
        let start_store_gen = STORE_GEN.load(Ordering::SeqCst);
        let start_session_gen = crate::stores::auth_store::session_generation();
        tokio::task::spawn_blocking(move || {
            let mut guard = holder_lock()
                .lock()
                .map_err(|_| "Marmot native holder lock poisoned".to_string())?;
            let restore_dirty = |holder: &NativeHolder| {
                if let Some(session) = holder.session.as_ref()
                    && session.identity_pubkey_hex().eq_ignore_ascii_case(&pk)
                    && let Err(err) = session.storage().restore_dirty_from_ops(&ops_owned)
                {
                    log::warn!("Failed to restore Marmot dirty flags: {err}");
                }
            };
            if STORE_GEN.load(Ordering::SeqCst) != start_store_gen
                || !crate::stores::auth_store::session_current(start_session_gen)
            {
                restore_dirty(&guard);
                return Err(
                    "Marmot account session changed before committing encrypted partitions"
                        .to_string(),
                );
            }
            let needs_open = guard
                .store
                .as_ref()
                .is_none_or(|(stored_pk, _)| !stored_pk.eq_ignore_ascii_case(&pk));
            if needs_open {
                let open_res = (|| -> Result<NativeMarmotStore, String> {
                    let dek = load_or_create_db_dek(&pk)?;
                    let path = db_file_path(&pk);
                    NativeMarmotStore::open(&path, &pk, *dek)
                })();
                match open_res {
                    Ok(store) => {
                        guard.store = Some((pk.clone(), store));
                    }
                    Err(err) => {
                        restore_dirty(&guard);
                        return Err(err);
                    }
                }
            }
            if let Some((_, store)) = guard.store.as_mut() {
                if let Err(err) =
                    store.apply_partition_ops(&ops_owned, crate::platform::timestamp::now_secs())
                {
                    restore_dirty(&guard);
                    return Err(err);
                }
            } else {
                restore_dirty(&guard);
                return Err(
                    "Marmot native store unavailable while committing partitions".to_string(),
                );
            }
            Ok(())
        })
        .await
        .map_err(|e| format!("Marmot native partition commit task panicked: {e}"))?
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
        tokio::task::spawn_blocking(move || {
            let mut guard = holder_lock()
                .lock()
                .map_err(|_| "Marmot native holder lock poisoned".to_string())?;
            let Some((stored_pk, store)) = guard.store.as_mut() else {
                return Err(format!(
                    "Marmot native message store is not initialized for account {}",
                    &pk[..pk.len().min(12)]
                ));
            };
            if !stored_pk.eq_ignore_ascii_case(&pk) {
                return Err(format!(
                    "Marmot native message store account mismatch (loaded {}, requested {})",
                    &stored_pk[..stored_pk.len().min(12)],
                    &pk[..pk.len().min(12)]
                ));
            }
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

    #[cfg(target_arch = "wasm32")]
pub async fn persist_web_group_messages(
    pubkey_hex: &str,
    updated_groups: Vec<(String, Vec<DecryptedMarmotMessage>)>,
    deleted_groups: Vec<String>,
) -> Result<(), String> {
    imp::persist_web_group_messages(pubkey_hex, updated_groups, deleted_groups).await
}

pub async fn purge_account_storage(pubkey_hex: &str) -> Result<(), String> {
        let pk = pubkey_hex.to_ascii_lowercase();
        tokio::task::spawn_blocking(move || {
            if let Ok(mut guard) = holder_lock().lock() {
                STORE_GEN.fetch_add(1, Ordering::SeqCst);
                if guard
                    .session
                    .as_ref()
                    .is_some_and(|s| s.identity_pubkey_hex().eq_ignore_ascii_case(&pk))
                {
                    guard.session = None;
                }
                if guard
                    .store
                    .as_ref()
                    .is_some_and(|(stored_pk, _)| stored_pk.eq_ignore_ascii_case(&pk))
                {
                    guard.store = None;
                }
            } else {
                STORE_GEN.fetch_add(1, Ordering::SeqCst);
            }
            let db_path = db_file_path(&pk);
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
            let _ = secure_storage::delete_secret(&db_key_secret_name(&pk));
            let _ = secure_storage::delete_secret(&format!("marmot_kp_ref_{pk}"));
            Ok(())
        })
        .await
        .map_err(|e| format!("Marmot native purge task panicked: {e}"))?
    }

    pub async fn call(req: MarmotWorkerRequest) -> Result<MarmotWorkerResponse, String> {
        tokio::task::spawn_blocking(move || {
            let mut guard = holder_lock()
                .lock()
                .map_err(|_| "Marmot native session lock poisoned".to_string())?;
            dispatch_worker_request(&mut guard.session, req)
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
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::time::Duration;
    use wasm_bindgen::closure::Closure;
    use wasm_bindgen::{JsCast, JsValue};
    use web_sys::{ErrorEvent, MessageEvent, Worker, WorkerOptions, WorkerType};

    const MARMOT_WORKER_SCRIPT_PATH: &str = "/marmot-worker.js";
    const MARMOT_WORKER_TIMEOUT_SECS: u64 = 60;
    const BROADCAST_CHANNEL_NAME: &str = "nostrblue-marmot-v1";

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
    }

    fn partition_prefix(pubkey_hex: &str) -> String {
        format!("marmot_mdk_v1_{}_", pubkey_hex.to_ascii_lowercase())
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
                    if let Some(tx) = tx {
                        let res = if ok {
                            Ok(result_str.unwrap_or_default())
                        } else {
                            Err(error_str.unwrap_or_else(|| "Marmot MLS worker error".into()))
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

    pub fn is_loaded_for(pubkey_hex: &str) -> bool {
        WORKER.with(|c| c.borrow().is_some())
            && WORKER_READY.with(|r| *r.borrow())
            && LOADED_WORKER_PUBKEY.with(|c| {
                c.borrow()
                    .as_deref()
                    .is_some_and(|p| p.eq_ignore_ascii_case(pubkey_hex))
            })
    }

    pub fn reset_sync() {
        terminate_and_reset_worker("Marmot MLS session reset");
    }

    async fn load_partitions_only(pubkey_hex: &str) -> Result<LoadedMarmotPartitions, String> {
        let prefix = partition_prefix(pubkey_hex);
        let acct_key = account_partition_key(pubkey_hex);
        let group_prefix = format!("{prefix}group_");
        let anchors_prefix = format!("{prefix}anchors_");
        let keys = secure_storage::list_blob_keys_with_prefix(&prefix).await?;

        let mut loaded = LoadedMarmotPartitions::default();
        for key in keys {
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
    ) -> Result<(LoadedMarmotPartitions, HashMap<String, Vec<DecryptedMarmotMessage>>), String> {
        let loaded = load_partitions_only(pubkey_hex).await?;
        let msg_prefix = group_messages_prefix(pubkey_hex);
        let per_group_keys = secure_storage::list_blob_keys_with_prefix(&msg_prefix)
            .await
            .unwrap_or_default();
        let mut msgs: HashMap<String, Vec<DecryptedMarmotMessage>> = HashMap::new();
        if !per_group_keys.is_empty() {
            for key in per_group_keys {
                let Some(gid) = key.strip_prefix(&msg_prefix) else {
                    continue;
                };
                match secure_storage::lookup_blob(&key).await {
                    secure_storage::BlobLookup::Found(json) if !json.is_empty() => {
                        let list: Vec<DecryptedMarmotMessage> =
                            serde_json::from_str(&json).map_err(|e| {
                                format!(
                                    "Corrupt persisted Marmot message log for `{gid}` (refusing to overwrite): {e}"
                                )
                            })?;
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
        Ok((loaded, msgs))
    }

    pub async fn commit_partition_ops(
        pubkey_hex: &str,
        ops: &[StoragePartitionOp],
    ) -> Result<(), String> {
        if ops.is_empty() {
            return Ok(());
        }
        let mut owned_puts: Vec<(String, String)> = Vec::new();
        let mut owned_deletes: Vec<String> = Vec::new();
        for op in ops {
            match op {
                StoragePartitionOp::PutAccount { bytes_b64 } => {
                    owned_puts.push((account_partition_key(pubkey_hex), bytes_b64.clone()));
                }
                StoragePartitionOp::PutGroup {
                    group_id_hex,
                    bytes_b64,
                } => {
                    owned_puts.push((
                        group_partition_key(pubkey_hex, group_id_hex),
                        bytes_b64.clone(),
                    ));
                }
                StoragePartitionOp::DeleteGroup { group_id_hex } => {
                    owned_deletes.push(group_partition_key(pubkey_hex, group_id_hex));
                }
                StoragePartitionOp::PutGroupAnchors {
                    group_id_hex,
                    bytes_b64,
                } => {
                    owned_puts.push((
                        group_anchors_partition_key(pubkey_hex, group_id_hex),
                        bytes_b64.clone(),
                    ));
                }
                StoragePartitionOp::DeleteGroupAnchors { group_id_hex } => {
                    owned_deletes.push(group_anchors_partition_key(pubkey_hex, group_id_hex));
                }
            }
        }
        let put_refs: Vec<(&str, &str)> = owned_puts
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let del_refs: Vec<&str> = owned_deletes.iter().map(String::as_str).collect();
        if let Err(err) = secure_storage::set_blobs_batch(&put_refs, &del_refs).await {
            if LOADED_WORKER_PUBKEY.with(|c| {
                c.borrow()
                    .as_deref()
                    .is_some_and(|p| p.eq_ignore_ascii_case(pubkey_hex))
            }) {
                let _ = call_raw(MarmotWorkerRequest::RestoreDirtyPartitionOps {
                    ops: ops.to_vec(),
                })
                .await;
            }
            return Err(err);
        }
        broadcast_dirty(pubkey_hex);
        Ok(())
    }

    pub async fn persist_web_group_messages(
        pubkey_hex: &str,
        updated_groups: Vec<(String, Vec<DecryptedMarmotMessage>)>,
        deleted_groups: Vec<String>,
    ) -> Result<(), String> {
        if updated_groups.is_empty() && deleted_groups.is_empty() {
            return Ok(());
        }
        let mut owned_puts: Vec<(String, String)> = Vec::with_capacity(updated_groups.len());
        let mut owned_deletes: Vec<String> = Vec::with_capacity(deleted_groups.len());
        for (gid, msgs) in updated_groups {
            if msgs.is_empty() {
                owned_deletes.push(group_messages_blob_key(pubkey_hex, &gid));
            } else if let Ok(json) = serde_json::to_string(&msgs) {
                owned_puts.push((group_messages_blob_key(pubkey_hex, &gid), json));
            }
        }
        for gid in deleted_groups {
            let k = group_messages_blob_key(pubkey_hex, &gid);
            if !owned_deletes.contains(&k) {
                owned_deletes.push(k);
            }
        }
        let put_refs: Vec<(&str, &str)> = owned_puts
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let del_refs: Vec<&str> = owned_deletes.iter().map(String::as_str).collect();
        secure_storage::set_blobs_batch(&put_refs, &del_refs).await
    }

    pub async fn persist_chat_messages_delta(
        _pubkey_hex: &str,
        _upserts: Vec<DecryptedMarmotMessage>,
        _delete_message: Option<(String, String)>,
        _delete_group: Option<String>,
        _prune_before_secs: Option<u64>,
    ) -> Result<(), String> {
        // Web persists per-group `MARMOT_MESSAGES` blobs under `messages_write_mutex`
        // in `marmot_store` via `persist_web_group_messages`.
        Ok(())
    }

    pub async fn purge_account_storage(pubkey_hex: &str) -> Result<(), String> {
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
        let mut keys_to_delete = secure_storage::list_blob_keys_with_prefix(&prefix)
            .await
            .unwrap_or_default();
        if let Ok(msg_keys) = secure_storage::list_blob_keys_with_prefix(&msg_prefix).await {
            for k in msg_keys {
                if !keys_to_delete.contains(&k) {
                    keys_to_delete.push(k);
                }
            }
        }
        for extra in [
            messages_blob_key(&pk),
            format!("marmot_mls_state_{pk}"),
            format!("marmot_mls_state_v2_{pk}"),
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

        // Cross-tab dirty-partition sync: if another tab wrote to IndexedDB,
        // reload partitions into the worker before mutating, EXCEPT when the
        // current request continues an in-flight staged MLS, pairing, or
        // settlement operation (leaving `TAB_DIRTY_RELOAD` set so reload runs
        // at the next safe boundary).
        let allow_reload = !matches!(
            req,
            MarmotWorkerRequest::Init { .. }
                | MarmotWorkerRequest::SupplySignedProofs { .. }
                | MarmotWorkerRequest::ReloadPartitions { .. }
                | MarmotWorkerRequest::CommitCreateGroupExternalTree { .. }
                | MarmotWorkerRequest::AbortCreateGroupExternalTree { .. }
                | MarmotWorkerRequest::AttachRatchetTreeLocatorsAndFinalizeInvite { .. }
                | MarmotWorkerRequest::ConfirmPublished { .. }
                | MarmotWorkerRequest::PublishFailed { .. }
                | MarmotWorkerRequest::PairingStartNewDevice { .. }
                | MarmotWorkerRequest::PairingHandleMessage { .. }
                | MarmotWorkerRequest::PairingAnswerExistingDevice { .. }
                | MarmotWorkerRequest::PairingConfirmSas { .. }
                | MarmotWorkerRequest::PairingCancel
                | MarmotWorkerRequest::PairingLinkDeviceCommit { .. }
                | MarmotWorkerRequest::RestoreDirtyPartitionOps { .. }
                | MarmotWorkerRequest::AcknowledgePendingApplicationEvents { .. }
                | MarmotWorkerRequest::MarkSiblingWelcomeDelivered { .. }
                | MarmotWorkerRequest::MarkSiblingWelcomeSendFailed { .. }
                | MarmotWorkerRequest::BindSealedWelcome { .. }
                | MarmotWorkerRequest::MarkOutboundWelcomeDelivered { .. }
        );
        let needs_reload = allow_reload && TAB_DIRTY_RELOAD.with(|d| *d.borrow());
        if needs_reload
            && let Some(pk) = LOADED_WORKER_PUBKEY.with(|c| c.borrow().clone())
        {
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
                    commit_partition_ops(&pk, &init.partition_ops).await?;
                    Box::pin(
                        crate::stores::social::marmot_store::apply_reloaded_init_result(&pk, *init),
                    )
                    .await;
                }
                other => {
                    return Err(format!(
                        "Unexpected Marmot ReloadPartitions response: {other:?}"
                    ));
                }
            }
        }

        let resp = call_raw(req).await?;
        if let MarmotWorkerResponse::Init(ref init) = resp {
            if let Some(pk) = track_init_pubkey {
                LOADED_WORKER_PUBKEY.with(|c| *c.borrow_mut() = Some(pk));
            }
            WORKER_READY.with(|r| *r.borrow_mut() = init.ready);
        }
        Ok(resp)
    }
}

pub fn is_engine_loaded_for(pubkey_hex: &str) -> bool {
    imp::is_loaded_for(pubkey_hex)
}

pub fn reset_engine_sync() {
    imp::reset_sync();
}

pub async fn load_account_partitions_and_messages(
    pubkey_hex: &str,
) -> Result<(LoadedMarmotPartitions, HashMap<String, Vec<DecryptedMarmotMessage>>), String> {
    imp::load_partitions_and_messages(pubkey_hex).await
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

#[cfg(target_arch = "wasm32")]
pub async fn persist_web_group_messages(
    pubkey_hex: &str,
    updated_groups: Vec<(String, Vec<DecryptedMarmotMessage>)>,
    deleted_groups: Vec<String>,
) -> Result<(), String> {
    imp::persist_web_group_messages(pubkey_hex, updated_groups, deleted_groups).await
}

pub async fn purge_account_storage(pubkey_hex: &str) -> Result<(), String> {
    imp::purge_account_storage(pubkey_hex).await
}

pub async fn call_marmot_engine(req: MarmotWorkerRequest) -> Result<MarmotWorkerResponse, String> {
    imp::call(req).await
}
