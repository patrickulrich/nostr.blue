//! Background monitors for Bitcoin Cash Fulcrum push events, pending tx reconciliation,
//! and live incoming `kind:9323` / legacy `kind:9735` `#bch-tip` subscriptions.
//!
//! Strictly session-generation guarded and uses `platform::timer::sleep_ms` (zero `std::time`).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use dioxus::prelude::*;
use nostrblue_protocol::bch_types::{BchWorkerPushEvent, BchWorkerRequest, BchWorkerResponse};
use tokio::sync::mpsc;

use super::engine_client::{call_bch_engine, register_push_channel};
use super::init::apply_projected_snapshot;
use super::operation_gate::try_acquire_operation;
use super::signals::{BchWalletStatus, BchWalletStoreStoreExt, BCH_WALLET};
use super::tips;
use crate::stores::{auth_store, nostr_client, relay};

const PUSH_SYNC_DEBOUNCE_MS: u32 = 1_200;
const SAFETY_SYNC_INTERVAL_MS: u32 = 120_000;
const RECONNECT_INITIAL_MS: u32 = 3_000;
const RECONNECT_MAX_MS: u32 = 60_000;
const HEADER_SYNC_BATCHES_PER_STEP: u32 = 8;
const HEADER_SYNC_STEP_YIELD_MS: u32 = 50;
const HEADER_SYNC_MAX_ROUNDS_PER_RUN: usize = 32;
const SAME_HEIGHT_REORG_COOLDOWN_SECS: u64 = 10;

static MONITOR_GENERATION: AtomicU64 = AtomicU64::new(0);
static SYNC_SCHEDULED: AtomicBool = AtomicBool::new(false);
static HEADER_SYNC_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
static LAST_SAME_HEIGHT_CATCHUP_SECS: AtomicU64 = AtomicU64::new(0);
static RECONNECT_SCHEDULED: AtomicBool = AtomicBool::new(false);
static RECONNECT_ATTEMPTS: AtomicU64 = AtomicU64::new(0);

/// Update reactive SPV header sync progress lenses strictly field-by-field (`!=` guarded).
pub(crate) fn update_header_sync_signals(verified_height: u64, target_height: u64, synced: bool) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let store = BCH_WALLET.resolve();
    if *store.header_sync_height().peek() != verified_height {
        store.header_sync_height().set(verified_height);
    }
    if *store.header_sync_target().peek() != target_height {
        store.header_sync_target().set(target_height);
    }
    if *store.header_sync_verified().peek() != synced {
        store.header_sync_verified().set(synced);
    }
}

/// Stop all BCH background monitors & live tip subscriptions (called on logout).
pub fn stop_background_monitors() {
    MONITOR_GENERATION.fetch_add(1, Ordering::SeqCst);
    SYNC_SCHEDULED.store(false, Ordering::SeqCst);
    HEADER_SYNC_IN_FLIGHT.store(false, Ordering::SeqCst);
    LAST_SAME_HEIGHT_CATCHUP_SECS.store(0, Ordering::SeqCst);
    RECONNECT_SCHEDULED.store(false, Ordering::SeqCst);
    RECONNECT_ATTEMPTS.store(0, Ordering::SeqCst);
    tips::stop_live_bch_tip_subscription();
}

/// Run chunked non-blocking background ASERT SPV header-chain catch-up (`8` batches per worker
/// call so every RPC stays well inside the Web Worker timeout and yields cleanly to wallet actions).
pub fn trigger_header_sync_catchup() {
    if HEADER_SYNC_IN_FLIGHT.swap(true, Ordering::SeqCst) {
        return;
    }
    let session_gen = auth_store::session_generation();
    let monitor_gen = MONITOR_GENERATION.load(Ordering::SeqCst);
    crate::platform::spawn::spawn_forever_catch_unwind("bch_header_sync_catchup", async move {
        let mut prev_verified = 0u64;
        for _ in 0..HEADER_SYNC_MAX_ROUNDS_PER_RUN {
            if !auth_store::session_current(session_gen)
                || MONITOR_GENERATION.load(Ordering::SeqCst) != monitor_gen
            {
                break;
            }
            let custom_srv = if dioxus::core::Runtime::try_current().is_some() {
                BCH_WALLET
                    .resolve()
                    .prefs()
                    .peek()
                    .custom_server_url
                    .clone()
            } else {
                None
            };
            match call_bch_engine(BchWorkerRequest::SyncHeaders {
                custom_server: custom_srv,
                max_batches: Some(HEADER_SYNC_BATCHES_PER_STEP),
            })
            .await
            {
                Ok(BchWorkerResponse::HeaderSyncStatus { status }) => {
                    if !auth_store::session_current(session_gen)
                        || MONITOR_GENERATION.load(Ordering::SeqCst) != monitor_gen
                    {
                        break;
                    }
                    update_header_sync_signals(
                        status.verified_height,
                        status.target_height,
                        status.synced,
                    );
                    if status.reorg_fork_height.is_some() {
                        trigger_debounced_sync();
                    }
                    if status.synced || status.verified_height <= prev_verified {
                        break;
                    }
                    prev_verified = status.verified_height;
                    crate::platform::timer::sleep_ms(HEADER_SYNC_STEP_YIELD_MS).await;
                }
                Ok(_) => break,
                Err(e) => {
                    log::warn!("BCH SPV header catch-up paused: {e}");
                    break;
                }
            }
        }
        HEADER_SYNC_IN_FLIGHT.store(false, Ordering::SeqCst);
    });
}

/// Schedule one debounced incremental Fulcrum sync (coalescing rapid push/tip bursts).
pub fn trigger_debounced_sync() {
    if SYNC_SCHEDULED.swap(true, Ordering::SeqCst) {
        return;
    }
    let session_gen = auth_store::session_generation();
    let monitor_gen = MONITOR_GENERATION.load(Ordering::SeqCst);
    crate::platform::spawn::spawn_forever_catch_unwind("bch_debounced_sync", async move {
        crate::platform::timer::sleep_ms(PUSH_SYNC_DEBOUNCE_MS).await;
        SYNC_SCHEDULED.store(false, Ordering::SeqCst);
        if !auth_store::session_current(session_gen)
            || MONITOR_GENERATION.load(Ordering::SeqCst) != monitor_gen
        {
            return;
        }
        run_incremental_sync().await;
    });
}

async fn run_incremental_sync() {
    if dioxus::core::Runtime::try_current().is_none()
        || *BCH_WALLET.resolve().status().peek() != BchWalletStatus::Ready
    {
        return;
    }
    let Some(_op) = try_acquire_operation("Updating BCH balance…") else {
        return;
    };
    let custom_srv = BCH_WALLET
        .resolve()
        .prefs()
        .peek()
        .custom_server_url
        .clone();
    if let Ok(BchWorkerResponse::Snapshot { snapshot }) =
        call_bch_engine(BchWorkerRequest::Sync {
            custom_server: custom_srv,
        })
        .await
    {
        RECONNECT_ATTEMPTS.store(0, Ordering::SeqCst);
        apply_projected_snapshot(&snapshot);
    }
}

fn schedule_reconnect_with_backoff() {
    if RECONNECT_SCHEDULED.swap(true, Ordering::SeqCst) {
        return;
    }
    let attempt = RECONNECT_ATTEMPTS.fetch_add(1, Ordering::SeqCst).min(5) as u32;
    let delay_ms = RECONNECT_INITIAL_MS
        .saturating_mul(1u32 << attempt)
        .min(RECONNECT_MAX_MS);
    let session_gen = auth_store::session_generation();
    let monitor_gen = MONITOR_GENERATION.load(Ordering::SeqCst);
    crate::platform::spawn::spawn_forever_catch_unwind("bch_fulcrum_reconnect", async move {
        crate::platform::timer::sleep_ms(delay_ms).await;
        RECONNECT_SCHEDULED.store(false, Ordering::SeqCst);
        if !auth_store::session_current(session_gen)
            || MONITOR_GENERATION.load(Ordering::SeqCst) != monitor_gen
        {
            return;
        }
        run_incremental_sync().await;
    });
}

/// Start the Fulcrum push listener, periodic safety-net reconciliation timer, and live
/// incoming BCH tip Nostr subscription for the active session.
pub fn ensure_background_monitors_started() {
    let session_gen = auth_store::session_generation();
    let monitor_gen = MONITOR_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;

    let (push_tx, mut push_rx) = mpsc::unbounded_channel::<BchWorkerPushEvent>();
    register_push_channel(push_tx);

    // 1. Live Fulcrum push event listener (headers, scripthashes, DSProofs).
    crate::platform::spawn::spawn_forever_catch_unwind("bch_fulcrum_push_listener", async move {
        while let Some(evt) = push_rx.recv().await {
            if !auth_store::session_current(session_gen)
                || MONITOR_GENERATION.load(Ordering::SeqCst) != monitor_gen
            {
                break;
            }
            match evt {
                BchWorkerPushEvent::NewTipHeight { height } => {
                    if dioxus::core::Runtime::try_current().is_some() {
                        let store = BCH_WALLET.resolve();
                        let prev = *store.chain_tip().peek();
                        if height > prev {
                            store.chain_tip().set(height);
                            trigger_debounced_sync();
                        }
                        if height > *store.header_sync_height().peek() {
                            trigger_header_sync_catchup();
                        }
                    }
                }
                BchWorkerPushEvent::HeaderSyncProgress {
                    verified_height,
                    target_height,
                    synced,
                } => {
                    update_header_sync_signals(verified_height, target_height, synced);
                    if !synced {
                        if target_height > verified_height {
                            trigger_header_sync_catchup();
                        } else {
                            // Same-height competing tip or reorg signal: trigger catch-up with
                            // rate-limiting so equal-work ties or transient errors never spin.
                            let now = crate::platform::timestamp::now_secs();
                            let prev = LAST_SAME_HEIGHT_CATCHUP_SECS.load(Ordering::Acquire);
                            if (prev == 0
                                || now.saturating_sub(prev) >= SAME_HEIGHT_REORG_COOLDOWN_SECS)
                                && LAST_SAME_HEIGHT_CATCHUP_SECS
                                    .compare_exchange(
                                        prev,
                                        now.max(1),
                                        Ordering::AcqRel,
                                        Ordering::Relaxed,
                                    )
                                    .is_ok()
                            {
                                trigger_header_sync_catchup();
                            }
                        }
                    }
                }
                BchWorkerPushEvent::ScripthashChanged { .. }
                | BchWorkerPushEvent::DsProofAlert => {
                    trigger_debounced_sync();
                }
                BchWorkerPushEvent::Disconnected => {
                    schedule_reconnect_with_backoff();
                }
                BchWorkerPushEvent::TransportState { .. } => {}
            }
        }
    });

    // Kick off non-blocking ASERT SPV header-chain catch-up immediately after wallet boot.
    trigger_header_sync_catchup();

    // 2. 120s safety-net reconciliation & live Nostr tip subscription keeper.
    crate::platform::spawn::spawn_forever_catch_unwind("bch_safety_monitor", async move {
        let mut tip_sub_started = false;
        loop {
            if !auth_store::session_current(session_gen)
                || MONITOR_GENERATION.load(Ordering::SeqCst) != monitor_gen
            {
                break;
            }
            if !tip_sub_started
                && *nostr_client::HAS_SIGNER.peek()
                && *relay::USER_RELAYS_APPLIED.peek()
            {
                tips::start_live_bch_tip_subscription();
                tip_sub_started = true;
            }
            crate::platform::timer::sleep_ms(SAFETY_SYNC_INTERVAL_MS).await;
            if !auth_store::session_current(session_gen)
                || MONITOR_GENERATION.load(Ordering::SeqCst) != monitor_gen
            {
                break;
            }
            run_incremental_sync().await;
            if dioxus::core::Runtime::try_current().is_some()
                && !*BCH_WALLET.resolve().header_sync_verified().peek()
            {
                trigger_header_sync_catchup();
            }
        }
    });
}
