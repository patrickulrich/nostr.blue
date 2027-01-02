//! Platform-dispatched Bitcoin Cash (`BCH`) engine client:
//! - Desktop & FOSS Android (`feature = "bch_native"`): invokes
//!   `nostrblue_bch::BchWalletEngine` and native Fulcrum WSS directly in-process.
//! - Web WASM (`target_arch = "wasm32"`): lazily spawns `/bch-worker.js` which
//!   loads `/bch-sdk/nostrblue_bch_wasm_bg.wasm` on demand, keeping `nostrblue-bch`
//!   completely out of the main Web WASM bundle and running Fulcrum WSS off the UI thread.
//! - Host non-native test builds (`--no-default-features --features web` on Linux):
//!   cleanly returns an error if invoked outside a browser worker.

use nostrblue_protocol::bch_types::{BchWorkerPushEvent, BchWorkerRequest, BchWorkerResponse};
use tokio::sync::mpsc;

#[cfg_attr(
    not(all(not(feature = "bch_native"), target_arch = "wasm32")),
    allow(dead_code)
)]
const BCH_WORKER_TIMEOUT_SECS: u64 = 90;

#[cfg_attr(
    not(all(not(feature = "bch_native"), target_arch = "wasm32")),
    allow(dead_code)
)]
const BCH_WORKER_LONG_TIMEOUT_SECS: u64 = 180;

/// Select per-operation Web Worker RPC timeout: long-running scans & sweeps get 180s
/// while interactive operations keep a 90s ceiling.
#[cfg_attr(
    not(all(not(feature = "bch_native"), target_arch = "wasm32")),
    allow(dead_code)
)]
fn worker_timeout_secs(req: &BchWorkerRequest) -> u64 {
    match req {
        BchWorkerRequest::FullRescan { .. }
        | BchWorkerRequest::SweepWif { .. }
        | BchWorkerRequest::SweepExternalMnemonic { .. } => BCH_WORKER_LONG_TIMEOUT_SECS,
        _ => BCH_WORKER_TIMEOUT_SECS,
    }
}

/// Returns `true` for transient read/sync RPCs whose timeout should surface a non-fatal
/// error banner without terminating the initialized worker or locking `/wallet?asset=bch`
/// behind `BchWalletStatus::Error`.
#[cfg_attr(
    not(all(not(feature = "bch_native"), target_arch = "wasm32")),
    allow(dead_code)
)]
fn is_non_fatal_timeout_request(req: &BchWorkerRequest) -> bool {
    matches!(
        req,
        BchWorkerRequest::Sync { .. }
            | BchWorkerRequest::FullRescan { .. }
            | BchWorkerRequest::SyncHeaders { .. }
            | BchWorkerRequest::VerifyPayment { .. }
    )
}

pub fn register_push_channel(tx: mpsc::UnboundedSender<BchWorkerPushEvent>) {
    imp::register_push_channel(tx);
}

pub fn shutdown_sync() {
    imp::shutdown_sync();
}

pub async fn call_bch_engine(req: BchWorkerRequest) -> Result<BchWorkerResponse, String> {
    imp::call(req).await
}

#[cfg(feature = "bch_native")]
mod imp {
    use std::sync::{Arc, LazyLock, Mutex as StdMutex};

    use nostrblue_bch::{
        verify_payment_to_address_with_headers, BchError, BchHeaderChain, BchNetwork, BchResult,
        BchStorage, BchWalletEngine, FulcrumClient, HeaderPushOutcome,
    };
    use nostrblue_protocol::bch_types::{BchWorkerPushEvent, BchWorkerRequest, BchWorkerResponse};
    use tokio::sync::{mpsc, Mutex};

    use crate::stores::bch::fulcrum_ws::{
        disconnect_fulcrum_ws, get_or_connect_transport, register_push_channel as ws_register_push,
        stop_fulcrum_ws, try_get_active_transport, FulcrumPushEvent,
    };
    use crate::stores::bch::storage::{
        delete_account_blobs_native, NativeFileHeaderStorage, PlatformBchClock, PlatformBchStorage,
    };

    type NativeBchEngine = BchWalletEngine<PlatformBchStorage, PlatformBchClock>;
    type NativeHeaderChain = BchHeaderChain<NativeFileHeaderStorage>;

    struct NativeBchHolder {
        owner_pubkey: String,
        seed_fingerprint: String,
        engine: NativeBchEngine,
    }

    static ENGINE: LazyLock<Mutex<Option<NativeBchHolder>>> = LazyLock::new(|| Mutex::new(None));
    static HEADER_CHAIN: LazyLock<Mutex<Option<NativeHeaderChain>>> =
        LazyLock::new(|| Mutex::new(None));
    static PUSH_BRIDGE_TX: LazyLock<StdMutex<Option<mpsc::UnboundedSender<BchWorkerPushEvent>>>> =
        LazyLock::new(|| StdMutex::new(None));
    static ENGINE_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    fn emit_native_push(evt: BchWorkerPushEvent) {
        if let Some(ref tx) = *PUSH_BRIDGE_TX.lock().unwrap_or_else(|e| e.into_inner()) {
            let _ = tx.send(evt);
        }
    }

    async fn ensure_header_chain(
        guard: &mut Option<NativeHeaderChain>,
    ) -> BchResult<&mut NativeHeaderChain> {
        if guard.is_none() {
            let opened =
                BchHeaderChain::open(BchNetwork::Mainnet, Arc::new(NativeFileHeaderStorage))
                    .await?;
            *guard = Some(opened);
        }
        Ok(guard.as_mut().expect("header chain just initialized"))
    }

    pub fn register_push_channel(tx: mpsc::UnboundedSender<BchWorkerPushEvent>) {
        *PUSH_BRIDGE_TX.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx.clone());
        let (ws_tx, mut ws_rx) = mpsc::unbounded_channel::<FulcrumPushEvent>();
        ws_register_push(ws_tx);
        crate::platform::spawn::spawn_forever_catch_unwind("bch_native_push_bridge", async move {
            while let Some(evt) = ws_rx.recv().await {
                match evt {
                    FulcrumPushEvent::NewTipHeader { height, header_hex } => {
                        let mut hdr_guard = HEADER_CHAIN.lock().await;
                        let outcome = match ensure_header_chain(&mut hdr_guard).await {
                            Ok(chain) => {
                                let res = chain
                                    .try_append_pushed_header(
                                        height,
                                        &header_hex,
                                        &PlatformBchClock,
                                    )
                                    .await;
                                let status = chain.status();
                                Some((res, status))
                            }
                            Err(e) => {
                                log::warn!("BCH native header chain open failed on push: {e}");
                                None
                            }
                        };
                        drop(hdr_guard);
                        match outcome {
                            Some((Ok(HeaderPushOutcome::Appended { new_tip_height }), st)) => {
                                if let Ok(mut eng_guard) = ENGINE.try_lock()
                                    && let Some(holder) = eng_guard.as_mut()
                                {
                                    holder.engine.apply_verified_header_tip(new_tip_height);
                                }
                                let _ = tx.send(BchWorkerPushEvent::HeaderSyncProgress {
                                    verified_height: st.verified_height,
                                    target_height: st.target_height,
                                    synced: st.synced,
                                });
                                if tx
                                    .send(BchWorkerPushEvent::NewTipHeight {
                                        height: new_tip_height,
                                    })
                                    .is_err()
                                {
                                    break;
                                }
                            }
                            Some((Ok(HeaderPushOutcome::AlreadyKnown), _)) => {}
                            Some((
                                Ok(HeaderPushOutcome::NeedsCatchUp { pushed_height, .. })
                                | Ok(HeaderPushOutcome::NeedsReorgCheck { pushed_height, .. }),
                                st,
                            )) => {
                                let _ = tx.send(BchWorkerPushEvent::HeaderSyncProgress {
                                    verified_height: st.verified_height,
                                    target_height: st.target_height.max(pushed_height),
                                    synced: false,
                                });
                                if tx
                                    .send(BchWorkerPushEvent::NewTipHeight {
                                        height: pushed_height,
                                    })
                                    .is_err()
                                {
                                    break;
                                }
                            }
                            Some((Err(e), _)) => {
                                log::warn!(
                                    "Rejected Fulcrum pushed header at height {height} (consensus validation failed): {e}"
                                );
                            }
                            None => {
                                if tx.send(BchWorkerPushEvent::NewTipHeight { height }).is_err() {
                                    break;
                                }
                            }
                        }
                    }
                    FulcrumPushEvent::ScripthashChanged(scripthash) => {
                        if tx
                            .send(BchWorkerPushEvent::ScripthashChanged { scripthash })
                            .is_err()
                        {
                            break;
                        }
                    }
                    FulcrumPushEvent::DsProofAlert => {
                        if tx.send(BchWorkerPushEvent::DsProofAlert).is_err() {
                            break;
                        }
                    }
                    FulcrumPushEvent::Disconnected => {
                        if tx.send(BchWorkerPushEvent::Disconnected).is_err() {
                            break;
                        }
                    }
                }
            }
        });
    }

    pub fn shutdown_sync() {
        *PUSH_BRIDGE_TX.lock().unwrap_or_else(|e| e.into_inner()) = None;
        stop_fulcrum_ws();
        if let Ok(mut hdr_guard) = HEADER_CHAIN.try_lock() {
            *hdr_guard = None;
        }
        let clear_gen = ENGINE_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        if let Ok(mut guard) = ENGINE.try_lock() {
            *guard = None;
        } else {
            crate::platform::spawn::spawn_cleanup_catch_unwind("bch_clear_engine", async move {
                let mut guard = ENGINE.lock().await;
                if ENGINE_GEN.load(std::sync::atomic::Ordering::SeqCst) == clear_gen {
                    *guard = None;
                }
            });
        }
    }

    fn active_owner_pubkey_hex() -> Option<String> {
        crate::stores::auth_store::mirrored_pubkey().map(|s| s.trim().to_ascii_lowercase())
    }

    pub async fn call(req: BchWorkerRequest) -> Result<BchWorkerResponse, String> {
        if !matches!(
            req,
            BchWorkerRequest::Init { .. }
                | BchWorkerRequest::Shutdown
                | BchWorkerRequest::PurgeAccountBlobs { .. }
                | BchWorkerRequest::DisconnectFulcrum
                | BchWorkerRequest::SyncHeaders { .. }
                | BchWorkerRequest::ResetHeaders
                | BchWorkerRequest::VerifyPayment { .. }
        ) {
            let mut guard = ENGINE.lock().await;
            if let Some(holder) = guard.as_ref() {
                let active = active_owner_pubkey_hex();
                if active.as_deref() != Some(holder.owner_pubkey.trim().to_ascii_lowercase().as_str())
                {
                    log::warn!("BCH native engine owner mismatch; tearing down stale engine");
                    *guard = None;
                    drop(guard);
                    stop_fulcrum_ws();
                }
            }
        }
        match req {
            BchWorkerRequest::Init {
                owner_pubkey,
                seed_fingerprint,
                mnemonic,
                storage_key,
                legacy_storage_key,
            } => {
                let owner_norm = owner_pubkey.trim().to_ascii_lowercase();
                let init_gen = ENGINE_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                {
                    let mut guard = ENGINE.lock().await;
                    if ENGINE_GEN.load(std::sync::atomic::Ordering::SeqCst) != init_gen {
                        return Err(
                            "Bitcoin Cash wallet initialization superseded by logout or account switch"
                                .to_string(),
                        );
                    }
                    if let Some(holder) = guard.as_ref()
                        && holder.owner_pubkey == owner_pubkey
                        && holder.seed_fingerprint == seed_fingerprint
                    {
                        return Ok(BchWorkerResponse::Snapshot {
                            snapshot: holder.engine.projected_snapshot(),
                        });
                    } else if guard.is_some() {
                        *guard = None;
                    }
                }

                let storage = Arc::new(PlatformBchStorage);
                let clock = Arc::new(PlatformBchClock);
                if matches!(storage.load_blob(&storage_key).await, Ok(None))
                    && let Ok(Some(legacy_blob)) = storage.load_blob(&legacy_storage_key).await
                {
                    if NativeBchEngine::load_or_create(
                        &mnemonic,
                        BchNetwork::Mainnet,
                        legacy_storage_key,
                        storage.clone(),
                        clock.clone(),
                    )
                    .await
                    .is_ok()
                    {
                        let _ = storage.save_blob(&storage_key, &legacy_blob).await;
                        log::info!(
                            "Migrated legacy BCH wallet blob to seed-scoped key for {owner_pubkey}"
                        );
                    } else {
                        log::info!(
                            "Legacy BCH wallet blob for {owner_pubkey} belongs to a superseded Funding Key; initializing fresh seed-scoped BCH wallet"
                        );
                    }
                }

                let engine = NativeBchEngine::load_or_create(
                    &mnemonic,
                    BchNetwork::Mainnet,
                    storage_key,
                    storage,
                    clock,
                )
                .await
                .map_err(|e| e.to_string())?;

                let snapshot = engine.projected_snapshot();
                let mut guard = ENGINE.lock().await;
                if ENGINE_GEN.load(std::sync::atomic::Ordering::SeqCst) != init_gen {
                    drop(engine);
                    return Err(
                        "Bitcoin Cash wallet initialization superseded by logout or account switch"
                            .to_string(),
                    );
                }
                if active_owner_pubkey_hex().as_deref() != Some(owner_norm.as_str()) {
                    drop(engine);
                    return Err(
                        "Bitcoin Cash wallet initialization aborted after account change"
                            .to_string(),
                    );
                }
                *guard = Some(NativeBchHolder {
                    owner_pubkey,
                    seed_fingerprint,
                    engine,
                });
                Ok(BchWorkerResponse::Snapshot { snapshot })
            }
            BchWorkerRequest::Sync { custom_server } => {
                let transport = get_or_connect_transport(custom_server.as_deref())
                    .await
                    .map_err(|e| e.to_string())?;
                let mut guard = ENGINE.lock().await;
                let holder = guard
                    .as_mut()
                    .ok_or_else(|| "Bitcoin Cash wallet is not initialized".to_string())?;
                transport.subscribe_scripthashes(holder.engine.watched_scripthashes());
                holder
                    .engine
                    .sync(&transport)
                    .await
                    .map_err(|e| e.to_string())?;
                transport.subscribe_scripthashes(holder.engine.watched_scripthashes());
                Ok(BchWorkerResponse::Snapshot {
                    snapshot: holder.engine.projected_snapshot(),
                })
            }
            BchWorkerRequest::FullRescan { custom_server } => {
                let transport = get_or_connect_transport(custom_server.as_deref())
                    .await
                    .map_err(|e| e.to_string())?;
                let mut guard = ENGINE.lock().await;
                let holder = guard
                    .as_mut()
                    .ok_or_else(|| "Bitcoin Cash wallet is not initialized".to_string())?;
                holder
                    .engine
                    .full_rescan(&transport)
                    .await
                    .map_err(|e| e.to_string())?;
                transport.subscribe_scripthashes(holder.engine.watched_scripthashes());
                Ok(BchWorkerResponse::Snapshot {
                    snapshot: holder.engine.projected_snapshot(),
                })
            }
            BchWorkerRequest::AllocateReceiveAddress => {
                let mut guard = ENGINE.lock().await;
                let holder = guard
                    .as_mut()
                    .ok_or_else(|| "Bitcoin Cash wallet is not initialized".to_string())?;
                let next = holder
                    .engine
                    .next_fresh_receive_address()
                    .await
                    .map_err(|e| e.to_string())?;
                if let Some(tr) = try_get_active_transport() {
                    tr.subscribe_scripthashes(holder.engine.watched_scripthashes());
                }
                Ok(BchWorkerResponse::AddressWithSnapshot {
                    cashaddr: next.cashaddr,
                    snapshot: holder.engine.projected_snapshot(),
                })
            }
            BchWorkerRequest::RotatePublishedTipAddress => {
                let mut guard = ENGINE.lock().await;
                let holder = guard
                    .as_mut()
                    .ok_or_else(|| "Bitcoin Cash wallet is not initialized".to_string())?;
                let next = holder
                    .engine
                    .rotate_published_tip_address()
                    .await
                    .map_err(|e| e.to_string())?;
                if let Some(tr) = try_get_active_transport() {
                    tr.subscribe_scripthashes(holder.engine.watched_scripthashes());
                }
                Ok(BchWorkerResponse::AddressWithSnapshot {
                    cashaddr: next.cashaddr,
                    snapshot: holder.engine.projected_snapshot(),
                })
            }
            BchWorkerRequest::SetUtxoFrozen { outpoint, frozen } => {
                let mut guard = ENGINE.lock().await;
                let holder = guard
                    .as_mut()
                    .ok_or_else(|| "Bitcoin Cash wallet is not initialized".to_string())?;
                holder
                    .engine
                    .set_utxo_frozen(&outpoint, frozen)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(BchWorkerResponse::Snapshot {
                    snapshot: holder.engine.projected_snapshot(),
                })
            }
            BchWorkerRequest::SetUtxoLabel { outpoint, label } => {
                let mut guard = ENGINE.lock().await;
                let holder = guard
                    .as_mut()
                    .ok_or_else(|| "Bitcoin Cash wallet is not initialized".to_string())?;
                holder
                    .engine
                    .set_utxo_label(&outpoint, label)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(BchWorkerResponse::Snapshot {
                    snapshot: holder.engine.projected_snapshot(),
                })
            }
            BchWorkerRequest::SetTxMemo { txid, memo } => {
                let mut guard = ENGINE.lock().await;
                let holder = guard
                    .as_mut()
                    .ok_or_else(|| "Bitcoin Cash wallet is not initialized".to_string())?;
                holder
                    .engine
                    .set_tx_memo(&txid, memo)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(BchWorkerResponse::Snapshot {
                    snapshot: holder.engine.projected_snapshot(),
                })
            }
            BchWorkerRequest::DisconnectFulcrum => {
                disconnect_fulcrum_ws();
                Ok(BchWorkerResponse::Ok)
            }
            BchWorkerRequest::SyncHeaders {
                custom_server,
                max_batches,
            } => {
                let transport = get_or_connect_transport(custom_server.as_deref())
                    .await
                    .map_err(|e| e.to_string())?;
                let client = FulcrumClient::new(&transport);
                let status = {
                    let mut guard = HEADER_CHAIN.lock().await;
                    let chain = ensure_header_chain(&mut guard)
                        .await
                        .map_err(|e| e.to_string())?;
                    chain
                        .sync_headers_step(&client, &PlatformBchClock, max_batches)
                        .await
                        .map_err(|e| e.to_string())?
                };
                emit_native_push(BchWorkerPushEvent::HeaderSyncProgress {
                    verified_height: status.verified_height,
                    target_height: status.target_height,
                    synced: status.synced,
                });
                if status.reorg_fork_height.is_some() || status.verified_height > 0 {
                    let mut eng_guard = ENGINE.lock().await;
                    if let Some(holder) = eng_guard.as_mut() {
                        if let Some(fork_h) = status.reorg_fork_height {
                            let _ = holder.engine.invalidate_headers_above(fork_h).await;
                        }
                        if status.verified_height > 0 {
                            holder
                                .engine
                                .apply_verified_header_tip(status.verified_height);
                        }
                    }
                }
                Ok(BchWorkerResponse::HeaderSyncStatus { status })
            }
            BchWorkerRequest::ResetHeaders => {
                {
                    let mut guard = HEADER_CHAIN.lock().await;
                    let chain = ensure_header_chain(&mut guard)
                        .await
                        .map_err(|e| e.to_string())?;
                    chain.reset().await.map_err(|e| e.to_string())?;
                }
                emit_native_push(BchWorkerPushEvent::HeaderSyncProgress {
                    verified_height: 0,
                    target_height: 0,
                    synced: false,
                });
                Ok(BchWorkerResponse::Ok)
            }
            BchWorkerRequest::EstimateSendFee {
                recipient_cashaddr,
                amount_sats,
                op_return_data,
                fee_rate_override,
                sig_scheme,
            } => {
                let guard = ENGINE.lock().await;
                let holder = guard
                    .as_ref()
                    .ok_or_else(|| "Bitcoin Cash wallet is not initialized".to_string())?;
                let estimate = holder
                    .engine
                    .estimate_fee_with_scheme(
                        &recipient_cashaddr,
                        amount_sats,
                        op_return_data.as_deref(),
                        fee_rate_override,
                        sig_scheme,
                    )
                    .map_err(|e| e.to_string())?;
                Ok(BchWorkerResponse::FeeEstimate { estimate })
            }
            BchWorkerRequest::EstimateSendMaxFee {
                recipient_cashaddr,
                fee_rate_override,
                sig_scheme,
            } => {
                let guard = ENGINE.lock().await;
                let holder = guard
                    .as_ref()
                    .ok_or_else(|| "Bitcoin Cash wallet is not initialized".to_string())?;
                let estimate = holder
                    .engine
                    .estimate_send_max_with_scheme(
                        &recipient_cashaddr,
                        None,
                        fee_rate_override,
                        sig_scheme,
                    )
                    .map_err(|e| e.to_string())?;
                Ok(BchWorkerResponse::FeeEstimate { estimate })
            }
            BchWorkerRequest::Send {
                custom_server,
                recipient_cashaddr,
                amount_sats,
                op_return_data,
                local_memo,
                fee_rate_override,
                sig_scheme,
            } => {
                let transport = match get_or_connect_transport(custom_server.as_deref()).await {
                    Ok(t) => t,
                    Err(e) => {
                        return Ok(BchWorkerResponse::SendResult {
                            result: Err(e),
                            snapshot: None,
                        });
                    }
                };
                let mut guard = ENGINE.lock().await;
                let Some(holder) = guard.as_mut() else {
                    return Ok(BchWorkerResponse::SendResult {
                        result: Err(BchError::InvalidArgument(
                            "Bitcoin Cash wallet is not initialized".into(),
                        )),
                        snapshot: None,
                    });
                };
                let res = holder
                    .engine
                    .send_with_scheme(
                        &transport,
                        &recipient_cashaddr,
                        amount_sats,
                        op_return_data.as_deref(),
                        local_memo,
                        fee_rate_override,
                        sig_scheme,
                    )
                    .await;
                transport.subscribe_scripthashes(holder.engine.watched_scripthashes());
                Ok(BchWorkerResponse::SendResult {
                    result: res,
                    snapshot: Some(holder.engine.projected_snapshot()),
                })
            }
            BchWorkerRequest::SendMany {
                custom_server,
                recipients,
                op_return_data,
                local_memo,
                fee_rate_override,
                sig_scheme,
            } => {
                let transport = match get_or_connect_transport(custom_server.as_deref()).await {
                    Ok(t) => t,
                    Err(e) => {
                        return Ok(BchWorkerResponse::SendResult {
                            result: Err(e),
                            snapshot: None,
                        });
                    }
                };
                let mut guard = ENGINE.lock().await;
                let Some(holder) = guard.as_mut() else {
                    return Ok(BchWorkerResponse::SendResult {
                        result: Err(BchError::InvalidArgument(
                            "Bitcoin Cash wallet is not initialized".into(),
                        )),
                        snapshot: None,
                    });
                };
                let res = holder
                    .engine
                    .send_many_with_scheme(
                        &transport,
                        &recipients,
                        op_return_data.as_deref(),
                        local_memo,
                        fee_rate_override,
                        sig_scheme,
                    )
                    .await;
                transport.subscribe_scripthashes(holder.engine.watched_scripthashes());
                Ok(BchWorkerResponse::SendResult {
                    result: res,
                    snapshot: Some(holder.engine.projected_snapshot()),
                })
            }
            BchWorkerRequest::RebroadcastPendingTx {
                custom_server,
                txid,
            } => {
                let transport = get_or_connect_transport(custom_server.as_deref())
                    .await
                    .map_err(|e| e.to_string())?;
                let mut guard = ENGINE.lock().await;
                let holder = guard
                    .as_mut()
                    .ok_or_else(|| "Bitcoin Cash wallet is not initialized".to_string())?;
                let res = holder
                    .engine
                    .rebroadcast_pending_tx(&transport, &txid)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(BchWorkerResponse::StringWithSnapshot {
                    value: res,
                    snapshot: holder.engine.projected_snapshot(),
                })
            }
            BchWorkerRequest::ReleaseAmbiguousTx {
                custom_server,
                txid,
            } => {
                let transport = get_or_connect_transport(custom_server.as_deref())
                    .await
                    .map_err(|e| e.to_string())?;
                let mut guard = ENGINE.lock().await;
                let holder = guard
                    .as_mut()
                    .ok_or_else(|| "Bitcoin Cash wallet is not initialized".to_string())?;
                let res = holder
                    .engine
                    .release_ambiguous_tx(&transport, &txid)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok(BchWorkerResponse::BoolWithSnapshot {
                    value: res,
                    snapshot: holder.engine.projected_snapshot(),
                })
            }
            BchWorkerRequest::SendMax {
                custom_server,
                recipient_cashaddr,
                local_memo,
                fee_rate_override,
                sig_scheme,
            } => {
                let transport = match get_or_connect_transport(custom_server.as_deref()).await {
                    Ok(t) => t,
                    Err(e) => {
                        return Ok(BchWorkerResponse::SendResult {
                            result: Err(e),
                            snapshot: None,
                        });
                    }
                };
                let mut guard = ENGINE.lock().await;
                let Some(holder) = guard.as_mut() else {
                    return Ok(BchWorkerResponse::SendResult {
                        result: Err(BchError::InvalidArgument(
                            "Bitcoin Cash wallet is not initialized".into(),
                        )),
                        snapshot: None,
                    });
                };
                let res = holder
                    .engine
                    .send_max_with_scheme(
                        &transport,
                        &recipient_cashaddr,
                        None,
                        local_memo,
                        fee_rate_override,
                        sig_scheme,
                    )
                    .await;
                transport.subscribe_scripthashes(holder.engine.watched_scripthashes());
                Ok(BchWorkerResponse::SendResult {
                    result: res,
                    snapshot: Some(holder.engine.projected_snapshot()),
                })
            }
            BchWorkerRequest::ConsolidateUtxos {
                custom_server,
                sig_scheme,
            } => {
                let transport = match get_or_connect_transport(custom_server.as_deref()).await {
                    Ok(t) => t,
                    Err(e) => {
                        return Ok(BchWorkerResponse::SendResult {
                            result: Err(e),
                            snapshot: None,
                        });
                    }
                };
                let mut guard = ENGINE.lock().await;
                let Some(holder) = guard.as_mut() else {
                    return Ok(BchWorkerResponse::SendResult {
                        result: Err(BchError::InvalidArgument(
                            "Bitcoin Cash wallet is not initialized".into(),
                        )),
                        snapshot: None,
                    });
                };
                let res = holder
                    .engine
                    .consolidate_utxos_with_scheme(&transport, None, sig_scheme)
                    .await;
                transport.subscribe_scripthashes(holder.engine.watched_scripthashes());
                Ok(BchWorkerResponse::SendResult {
                    result: res,
                    snapshot: Some(holder.engine.projected_snapshot()),
                })
            }
            BchWorkerRequest::SweepWif {
                custom_server,
                wif,
                sig_scheme,
            } => {
                let transport = match get_or_connect_transport(custom_server.as_deref()).await {
                    Ok(t) => t,
                    Err(e) => {
                        return Ok(BchWorkerResponse::SendResult {
                            result: Err(e),
                            snapshot: None,
                        });
                    }
                };
                let mut guard = ENGINE.lock().await;
                let Some(holder) = guard.as_mut() else {
                    return Ok(BchWorkerResponse::SendResult {
                        result: Err(BchError::InvalidArgument(
                            "Bitcoin Cash wallet is not initialized".into(),
                        )),
                        snapshot: None,
                    });
                };
                let res = holder
                    .engine
                    .sweep_wif_with_scheme(&transport, &wif, None, sig_scheme)
                    .await;
                transport.subscribe_scripthashes(holder.engine.watched_scripthashes());
                Ok(BchWorkerResponse::SendResult {
                    result: res,
                    snapshot: Some(holder.engine.projected_snapshot()),
                })
            }
            BchWorkerRequest::SweepExternalMnemonic {
                custom_server,
                external_mnemonic,
                scheme,
                sig_scheme,
            } => {
                let transport = match get_or_connect_transport(custom_server.as_deref()).await {
                    Ok(t) => t,
                    Err(e) => {
                        return Ok(BchWorkerResponse::SendResult {
                            result: Err(e),
                            snapshot: None,
                        });
                    }
                };
                let mut guard = ENGINE.lock().await;
                let Some(holder) = guard.as_mut() else {
                    return Ok(BchWorkerResponse::SendResult {
                        result: Err(BchError::InvalidArgument(
                            "Bitcoin Cash wallet is not initialized".into(),
                        )),
                        snapshot: None,
                    });
                };
                let res = holder
                    .engine
                    .sweep_external_mnemonic_with_scheme(
                        &transport,
                        &external_mnemonic,
                        scheme,
                        None,
                        sig_scheme,
                    )
                    .await;
                transport.subscribe_scripthashes(holder.engine.watched_scripthashes());
                Ok(BchWorkerResponse::SendResult {
                    result: res,
                    snapshot: Some(holder.engine.projected_snapshot()),
                })
            }
            BchWorkerRequest::RecordStrandedReceipt { receipt } => {
                let mut guard = ENGINE.lock().await;
                let Some(holder) = guard.as_mut() else {
                    return Ok(BchWorkerResponse::Ok);
                };
                let _ = holder.engine.record_stranded_receipt(receipt).await;
                Ok(BchWorkerResponse::Snapshot {
                    snapshot: holder.engine.projected_snapshot(),
                })
            }
            BchWorkerRequest::ClearStrandedReceipt { txid } => {
                let mut guard = ENGINE.lock().await;
                let Some(holder) = guard.as_mut() else {
                    return Ok(BchWorkerResponse::Ok);
                };
                let _ = holder.engine.clear_stranded_receipt(&txid).await;
                Ok(BchWorkerResponse::Snapshot {
                    snapshot: holder.engine.projected_snapshot(),
                })
            }
            BchWorkerRequest::VerifyPayment {
                custom_server,
                txid,
                expected_addresses,
                expected_vout,
                min_sats,
                require_spv_if_confirmed,
            } => {
                let transport = get_or_connect_transport(custom_server.as_deref())
                    .await
                    .map_err(|e| e.to_string())?;
                let (verification, hdr_progress) = {
                    let mut guard = HEADER_CHAIN.lock().await;
                    let chain = ensure_header_chain(&mut guard)
                        .await
                        .map_err(|e| e.to_string())?;
                    let ver = verify_payment_to_address_with_headers(
                        &transport,
                        chain,
                        &PlatformBchClock,
                        BchNetwork::Mainnet,
                        &txid,
                        &expected_addresses,
                        min_sats,
                        expected_vout,
                        require_spv_if_confirmed,
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                    let prog = chain.is_initialized().then(|| chain.status());
                    (ver, prog)
                };
                if let Some(st) = hdr_progress {
                    emit_native_push(BchWorkerPushEvent::HeaderSyncProgress {
                        verified_height: st.verified_height,
                        target_height: st.target_height,
                        synced: st.synced,
                    });
                }
                Ok(BchWorkerResponse::Verification { verification })
            }
            BchWorkerRequest::PurgeAccountBlobs { base_prefix } => {
                let _ = delete_account_blobs_native(&base_prefix).await;
                Ok(BchWorkerResponse::Ok)
            }
            BchWorkerRequest::Shutdown => {
                shutdown_sync();
                Ok(BchWorkerResponse::Ok)
            }
        }
    }
}

#[cfg(all(not(feature = "bch_native"), target_arch = "wasm32"))]
mod imp {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use dioxus::prelude::{ReadableExt, WritableExt};
    use futures::channel::oneshot;
    use futures::FutureExt;
    use js_sys::{Object, Reflect};
    use nostrblue_protocol::bch_types::{BchWorkerPushEvent, BchWorkerRequest, BchWorkerResponse};
    use tokio::sync::mpsc;
    use wasm_bindgen::closure::Closure;
    use wasm_bindgen::{JsCast, JsValue};
    use web_sys::{ErrorEvent, MessageEvent, Worker, WorkerOptions, WorkerType};

    use crate::stores::bch::signals::{
        BchTransportMode, BchWalletStatus, BchWalletStoreStoreExt, BCH_WALLET,
    };

    const BCH_WORKER_SCRIPT_PATH: &str = "/bch-worker.js";

    static NEXT_WORKER_GEN: AtomicU64 = AtomicU64::new(1);

    struct WorkerState {
        worker_gen: u64,
        worker: Worker,
        owner_pubkey: Option<String>,
        next_id: u64,
        pending: HashMap<u64, oneshot::Sender<Result<String, String>>>,
        _on_message: Closure<dyn FnMut(MessageEvent)>,
        _on_error: Closure<dyn FnMut(ErrorEvent)>,
        _on_message_error: Closure<dyn FnMut(MessageEvent)>,
    }

    fn active_owner_pubkey_hex() -> Option<String> {
        crate::stores::auth_store::mirrored_pubkey().map(|s| s.trim().to_ascii_lowercase())
    }

    thread_local! {
        static WORKER: RefCell<Option<WorkerState>> = const { RefCell::new(None) };
        static PUSH_TX: RefCell<Option<mpsc::UnboundedSender<BchWorkerPushEvent>>> =
            const { RefCell::new(None) };
    }

    pub fn register_push_channel(tx: mpsc::UnboundedSender<BchWorkerPushEvent>) {
        PUSH_TX.with(|c| *c.borrow_mut() = Some(tx));
    }

    fn terminate_and_reset_worker(
        reason: &str,
        expected_gen: Option<u64>,
        mark_wallet_fault: bool,
    ) {
        let (terminated, drained): (bool, Vec<oneshot::Sender<Result<String, String>>>) =
            WORKER.with(|c| {
                let mut slot = c.borrow_mut();
                let matches = match (expected_gen, slot.as_ref()) {
                    (Some(exp), Some(st)) => st.worker_gen == exp,
                    (None, Some(_)) => true,
                    _ => false,
                };
                if !matches {
                    return (false, Vec::new());
                }
                let txs = slot
                    .as_mut()
                    .map(|st| st.pending.drain().map(|(_, tx)| tx).collect())
                    .unwrap_or_default();
                if let Some(st) = slot.take() {
                    st.worker.terminate();
                }
                (true, txs)
            });
        for tx in drained {
            let _ = tx.send(Err(reason.to_string()));
        }
        if terminated && mark_wallet_fault && dioxus::core::Runtime::try_current().is_some() {
            let store = BCH_WALLET.resolve();
            store.transport_mode().set(BchTransportMode::Offline);
            let cur = store.status().peek().clone();
            if cur == BchWalletStatus::Ready || cur == BchWalletStatus::Loading {
                store.status().set(BchWalletStatus::Error(reason.to_string()));
            }
            store.last_error().set(Some(reason.to_string()));
        }
    }

    pub fn shutdown_sync() {
        PUSH_TX.with(|c| *c.borrow_mut() = None);
        terminate_and_reset_worker("BCH wallet session reset", None, false);
    }

    fn handle_worker_event(evt: BchWorkerPushEvent) {
        if dioxus::core::Runtime::try_current().is_some() {
            match evt {
                BchWorkerPushEvent::TransportState {
                    ref mode,
                    ref server_url,
                } => {
                    let mapped = match mode.as_str() {
                        "live_web_socket" => BchTransportMode::LiveWebSocket,
                        "live_web_socket_tor" => BchTransportMode::LiveWebSocketTor,
                        "connecting" => BchTransportMode::Connecting,
                        _ => BchTransportMode::Offline,
                    };
                    let store = BCH_WALLET.resolve();
                    store.transport_mode().set(mapped);
                    if let Some(url) = server_url {
                        store.active_server().set(url.clone());
                    }
                }
                BchWorkerPushEvent::HeaderSyncProgress {
                    verified_height,
                    target_height,
                    synced,
                } => {
                    crate::stores::bch::monitors::update_header_sync_signals(
                        verified_height,
                        target_height,
                        synced,
                    );
                }
                _ => {}
            }
        }
        PUSH_TX.with(|c| {
            if let Some(ref tx) = *c.borrow() {
                let _ = tx.send(evt);
            }
        });
    }

    fn ensure_worker() -> Result<u64, String> {
        WORKER.with(|cell| {
            if let Some(st) = cell.borrow().as_ref() {
                return Ok(st.worker_gen);
            }
            let worker_gen = NEXT_WORKER_GEN.fetch_add(1, Ordering::SeqCst);
            let opts = WorkerOptions::new();
            opts.set_type(WorkerType::Module);
            let worker = Worker::new_with_options(BCH_WORKER_SCRIPT_PATH, &opts).map_err(|e| {
                format!("Failed to start {BCH_WORKER_SCRIPT_PATH}: {e:?}")
            })?;

            let on_message = Closure::wrap(Box::new(move |ev: MessageEvent| {
                let is_current = WORKER.with(|c| {
                    c.borrow()
                        .as_ref()
                        .is_some_and(|st| st.worker_gen == worker_gen)
                });
                if !is_current {
                    return;
                }
                let data = ev.data();
                let msg_type = Reflect::get(&data, &JsValue::from_str("type"))
                    .ok()
                    .and_then(|v| v.as_string())
                    .unwrap_or_default();
                if msg_type == "event" {
                    if let Some(ev_json) = Reflect::get(&data, &JsValue::from_str("eventJson"))
                        .ok()
                        .and_then(|v| v.as_string())
                        && let Ok(parsed) = serde_json::from_str::<BchWorkerPushEvent>(&ev_json)
                    {
                        handle_worker_event(parsed);
                    }
                    return;
                }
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
                            .filter(|st| st.worker_gen == worker_gen)
                            .and_then(|st| st.pending.remove(&req_id))
                    });
                    if let Some(tx) = tx {
                        let res = if ok {
                            Ok(result_str.unwrap_or_default())
                        } else {
                            Err(error_str.unwrap_or_else(|| "BCH worker error".into()))
                        };
                        let _ = tx.send(res);
                    }
                }
            }) as Box<dyn FnMut(MessageEvent)>);

            let on_error = Closure::wrap(Box::new(move |ev: ErrorEvent| {
                let msg = ev.message();
                terminate_and_reset_worker(
                    &format!("BCH worker crashed: {msg}"),
                    Some(worker_gen),
                    true,
                );
            }) as Box<dyn FnMut(ErrorEvent)>);

            let on_message_error = Closure::wrap(Box::new(move |_ev: MessageEvent| {
                terminate_and_reset_worker(
                    "BCH worker message deserialization error",
                    Some(worker_gen),
                    true,
                );
            }) as Box<dyn FnMut(MessageEvent)>);

            worker.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
            worker.set_onerror(Some(on_error.as_ref().unchecked_ref()));
            worker.set_onmessageerror(Some(on_message_error.as_ref().unchecked_ref()));

            *cell.borrow_mut() = Some(WorkerState {
                worker_gen,
                worker,
                owner_pubkey: None,
                next_id: 1,
                pending: HashMap::new(),
                _on_message: on_message,
                _on_error: on_error,
                _on_message_error: on_message_error,
            });
            Ok(worker_gen)
        })
    }

    pub async fn call(req: BchWorkerRequest) -> Result<BchWorkerResponse, String> {
        if matches!(req, BchWorkerRequest::Shutdown) {
            shutdown_sync();
            return Ok(BchWorkerResponse::Ok);
        }
        let init_owner = match &req {
            BchWorkerRequest::Init { owner_pubkey, .. } => {
                Some(owner_pubkey.trim().to_ascii_lowercase())
            }
            _ => None,
        };
        let owner_mismatch = WORKER.with(|cell| {
            let slot = cell.borrow();
            let Some(st) = slot.as_ref() else {
                return false;
            };
            let Some(worker_owner) = st.owner_pubkey.as_deref() else {
                return false;
            };
            match &init_owner {
                Some(new_owner) => new_owner.as_str() != worker_owner,
                None => active_owner_pubkey_hex().as_deref() != Some(worker_owner),
            }
        });
        if owner_mismatch {
            log::warn!("BCH Web Worker owner mismatch; terminating stale worker");
            terminate_and_reset_worker("BCH worker reset after account change", None, false);
        }
        let worker_gen = ensure_worker()?;
        if let Some(new_owner) = init_owner {
            WORKER.with(|cell| {
                if let Some(st) = cell.borrow_mut().as_mut()
                    && st.worker_gen == worker_gen
                {
                    st.owner_pubkey = Some(new_owner);
                }
            });
        }
        let timeout_secs = super::worker_timeout_secs(&req);
        let non_fatal_timeout = super::is_non_fatal_timeout_request(&req);
        let payload_json = serde_json::to_string(&req)
            .map_err(|e| format!("Failed serializing BCH worker request: {e}"))?;

        let (tx, rx) = oneshot::channel();
        let req_id = WORKER.with(|cell| -> Result<u64, String> {
            let mut slot = cell.borrow_mut();
            let st = slot
                .as_mut()
                .filter(|st| st.worker_gen == worker_gen)
                .ok_or_else(|| "BCH worker unavailable".to_string())?;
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
                return Err(format!("Failed posting message to BCH worker: {e:?}"));
            }
            Ok(id)
        })?;

        let timeout = crate::platform::timer::sleep(Duration::from_secs(timeout_secs));
        let raw_json = futures::select! {
            res = rx.fuse() => {
                match res {
                    Ok(inner) => inner?,
                    Err(_) => {
                        let msg = "BCH worker channel closed unexpectedly".to_string();
                        terminate_and_reset_worker(&msg, Some(worker_gen), true);
                        return Err(msg);
                    }
                }
            }
            _ = timeout.fuse() => {
                WORKER.with(|c| {
                    if let Some(st) = c.borrow_mut().as_mut()
                        && st.worker_gen == worker_gen
                    {
                        st.pending.remove(&req_id);
                    }
                });
                let msg = format!("BCH worker timed out after {timeout_secs}s");
                if non_fatal_timeout {
                    // Preserve an already-initialized wallet session on transient sync/rescan/verify
                    // timeouts so `/wallet?asset=bch` stays usable with its hydrated balance instead
                    // of locking behind `BchWalletStatus::Error`.
                    if dioxus::core::Runtime::try_current().is_some() {
                        let store = BCH_WALLET.resolve();
                        store.transport_mode().set(BchTransportMode::Offline);
                        store.last_error().set(Some(msg.clone()));
                    }
                } else {
                    terminate_and_reset_worker(&msg, Some(worker_gen), true);
                }
                return Err(msg);
            }
        };

        serde_json::from_str(&raw_json)
            .map_err(|e| format!("Failed deserializing BCH worker response: {e}"))
    }
}

#[cfg(all(not(feature = "bch_native"), not(target_arch = "wasm32")))]
mod imp {
    use nostrblue_protocol::bch_types::{BchWorkerPushEvent, BchWorkerRequest, BchWorkerResponse};
    use tokio::sync::mpsc;

    pub fn register_push_channel(_tx: mpsc::UnboundedSender<BchWorkerPushEvent>) {}

    pub fn shutdown_sync() {}

    pub async fn call(_req: BchWorkerRequest) -> Result<BchWorkerResponse, String> {
        Err("Bitcoin Cash wallet engine requires bch_native or wasm32 browser worker".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostrblue_protocol::bch_types::{BchDerivationScheme, BchSigScheme};

    #[test]
    fn worker_timeout_policy_gives_scans_and_sweeps_180s_and_keeps_sync_non_fatal() {
        let sync = BchWorkerRequest::Sync { custom_server: None };
        let rescan = BchWorkerRequest::FullRescan { custom_server: None };
        let sync_headers = BchWorkerRequest::SyncHeaders {
            custom_server: None,
            max_batches: Some(8),
        };
        let sweep_wif = BchWorkerRequest::SweepWif {
            custom_server: None,
            wif: String::new(),
            sig_scheme: BchSigScheme::Ecdsa,
        };
        let sweep_seed = BchWorkerRequest::SweepExternalMnemonic {
            custom_server: None,
            external_mnemonic: String::new(),
            scheme: BchDerivationScheme::StandardBip44Coin145,
            sig_scheme: BchSigScheme::Ecdsa,
        };
        let verify = BchWorkerRequest::VerifyPayment {
            custom_server: None,
            txid: "00".repeat(32),
            expected_addresses: vec![],
            expected_vout: None,
            min_sats: 546,
            require_spv_if_confirmed: false,
        };
        let send = BchWorkerRequest::Send {
            custom_server: None,
            recipient_cashaddr: String::new(),
            amount_sats: 1_000,
            op_return_data: None,
            local_memo: None,
            fee_rate_override: None,
            sig_scheme: BchSigScheme::Ecdsa,
        };

        assert_eq!(worker_timeout_secs(&sync), 90);
        assert_eq!(worker_timeout_secs(&sync_headers), 90);
        assert_eq!(worker_timeout_secs(&rescan), 180);
        assert_eq!(worker_timeout_secs(&sweep_wif), 180);
        assert_eq!(worker_timeout_secs(&sweep_seed), 180);
        assert_eq!(worker_timeout_secs(&send), 90);

        assert!(is_non_fatal_timeout_request(&sync));
        assert!(is_non_fatal_timeout_request(&sync_headers));
        assert!(is_non_fatal_timeout_request(&rescan));
        assert!(is_non_fatal_timeout_request(&verify));
        assert!(!is_non_fatal_timeout_request(&send));
        assert!(!is_non_fatal_timeout_request(&sweep_wif));
    }
}
