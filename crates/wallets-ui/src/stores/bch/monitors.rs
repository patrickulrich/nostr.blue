//! Background monitors for Bitcoin Cash Fulcrum push events, pending tx reconciliation,
//! and live incoming `kind:9323` / legacy `kind:9735` `#bch-tip` subscriptions.
//!
//! Strictly session-generation guarded and uses `platform::timer::sleep_ms` (zero `std::time`).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use dioxus::prelude::*;
use tokio::sync::mpsc;

use super::fulcrum_ws::{
    get_or_connect_transport, register_push_channel, FulcrumPushEvent,
};
use super::init::{sync_signals_from_holder, BCH_ENGINE};
use super::operation_gate::try_acquire_operation;
use super::signals::{BchWalletStatus, BchWalletStoreStoreExt, BCH_WALLET};
use super::tips;
use crate::stores::{auth_store, nostr_client, relay};

const PUSH_SYNC_DEBOUNCE_MS: u32 = 1_200;
const SAFETY_SYNC_INTERVAL_MS: u32 = 120_000;
const RECONNECT_INITIAL_MS: u32 = 3_000;
const RECONNECT_MAX_MS: u32 = 60_000;

static MONITOR_GENERATION: AtomicU64 = AtomicU64::new(0);
static SYNC_SCHEDULED: AtomicBool = AtomicBool::new(false);
static RECONNECT_SCHEDULED: AtomicBool = AtomicBool::new(false);
static RECONNECT_ATTEMPTS: AtomicU64 = AtomicU64::new(0);

/// Stop all BCH background monitors & live tip subscriptions (called on logout).
pub fn stop_background_monitors() {
    MONITOR_GENERATION.fetch_add(1, Ordering::SeqCst);
    SYNC_SCHEDULED.store(false, Ordering::SeqCst);
    RECONNECT_SCHEDULED.store(false, Ordering::SeqCst);
    RECONNECT_ATTEMPTS.store(0, Ordering::SeqCst);
    tips::stop_live_bch_tip_subscription();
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
    if dioxus_core::Runtime::try_current().is_none()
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
    let Ok(transport) = get_or_connect_transport(custom_srv.as_deref()).await else {
        return;
    };
    RECONNECT_ATTEMPTS.store(0, Ordering::SeqCst);
    let mut guard = BCH_ENGINE.lock().await;
    if let Some(ref mut holder) = *guard
        && holder.engine.sync(&transport).await.is_ok()
    {
        transport.subscribe_scripthashes(holder.engine.watched_scripthashes());
        sync_signals_from_holder(holder);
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

    let (push_tx, mut push_rx) = mpsc::unbounded_channel::<FulcrumPushEvent>();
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
                FulcrumPushEvent::NewTipHeight(height) => {
                    if dioxus_core::Runtime::try_current().is_some() {
                        let prev = *BCH_WALLET.resolve().chain_tip().peek();
                        if height > prev {
                            BCH_WALLET.resolve().chain_tip().set(height);
                            trigger_debounced_sync();
                        }
                    }
                }
                FulcrumPushEvent::ScripthashChanged(_) | FulcrumPushEvent::DsProofAlert => {
                    trigger_debounced_sync();
                }
                FulcrumPushEvent::Disconnected => {
                    schedule_reconnect_with_backoff();
                }
            }
        }
    });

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
        }
    });
}
