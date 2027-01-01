//! Live SDK event bridge & cancellable Receive-screen fallback poll monitor for Spark.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use dioxus::prelude::*;
use nostrblue_spark::SparkEventSummary;

use super::init::refresh_snapshot_nonblocking;
use super::signals::{SparkWalletStoreStoreExt, SPARK_WALLET};
use crate::stores::auth_store;

static REFRESH_DEBOUNCE_SCHEDULED: AtomicBool = AtomicBool::new(false);
static RECEIVE_POLL_GEN: AtomicU64 = AtomicU64::new(0);

/// Build the SDK `EventListener` callback bound to `session_gen`.
///
/// Maps live SDK events directly onto reactive `SPARK_WALLET` fields and schedules
/// a coalesced background snapshot refresh so balance/history stay current without
/// redundant network churn.
pub(crate) fn build_event_listener(
    session_gen: u64,
    engine_gen: u64,
) -> Arc<dyn Fn(SparkEventSummary) + Send + Sync> {
    Arc::new(move |event: SparkEventSummary| {
        if !super::init::is_engine_still_current(session_gen, engine_gen) {
            return;
        }
        crate::platform::spawn::spawn_forever_catch_unwind("spark_event_dispatch", async move {
            if !super::init::is_engine_still_current(session_gen, engine_gen) {
                return;
            }
            let needs_snapshot = handle_event_on_ui_thread(event);
            if needs_snapshot {
                schedule_debounced_refresh(session_gen, engine_gen);
            }
        });
    })
}

fn handle_event_on_ui_thread(event: SparkEventSummary) -> bool {
    let has_rt = dioxus::core::Runtime::try_current().is_some();
    match event {
        SparkEventSummary::Synced => true,
        SparkEventSummary::PaymentSucceeded(row)
        | SparkEventSummary::PaymentPending(row)
        | SparkEventSummary::PaymentFailed(row)
        | SparkEventSummary::PaymentMetadataUpdated(row) => {
            if has_rt {
                super::signals::upsert_live_payment_row(row);
            }
            true
        }
        SparkEventSummary::ClaimedDeposits(_)
        | SparkEventSummary::NewDeposits(_)
        | SparkEventSummary::UnilateralExitStateChanged => true,
        SparkEventSummary::UnclaimedDeposits(deposits) => {
            if has_rt {
                SPARK_WALLET.resolve().unclaimed_deposits().set(deposits);
            }
            true
        }
        SparkEventSummary::LightningAddressChanged(addr) => {
            if has_rt {
                SPARK_WALLET.resolve().lightning_address().set(addr);
            }
            false
        }
        SparkEventSummary::RecoverableFunds(sats) => {
            if has_rt {
                SPARK_WALLET.resolve().recoverable_funds_sats().set(sats);
            }
            false
        }
        SparkEventSummary::AutoOptimization { message, running } => {
            if has_rt {
                let store = SPARK_WALLET.resolve();
                store.optimization_status().set(Some(message));
                store.optimization_running().set(running);
            }
            !running
        }
    }
}

fn schedule_debounced_refresh(session_gen: u64, engine_gen: u64) {
    if REFRESH_DEBOUNCE_SCHEDULED
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    crate::platform::spawn::spawn_forever_catch_unwind("spark_debounced_refresh", async move {
        crate::platform::timer::sleep_ms(350).await;
        REFRESH_DEBOUNCE_SCHEDULED.store(false, Ordering::SeqCst);
        if !super::init::is_engine_still_current(session_gen, engine_gen) {
            return;
        }
        refresh_snapshot_nonblocking(false).await;
    });
}

/// Fallback polling interval while the Receive invoice panel is visible (15s).
/// Live `SdkEvent::PaymentSucceeded` already pushes instant updates; this timer
/// serves only as a low-frequency safety net for missed operator events.
pub const RECEIVE_FALLBACK_POLL_INTERVAL_MS: u32 = 15_000;
const RECEIVE_FALLBACK_POLL_MAX_ITERATIONS: usize = 40; // 40 * 15s = 10 minutes max

/// Start a cancellable fallback `sync_wallet()` poll while the Receive invoice panel is
/// mounted so incoming Lightning/Spark payments are reconciled even if a live event is missed.
///
/// Returns a generation token; pass it to [`stop_receive_poll`] (or let a newer call
/// supersede it) when unmounting the Receive view.
pub fn start_receive_poll() -> u64 {
    let poll_gen = RECEIVE_POLL_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let session_gen = auth_store::session_generation();
    crate::platform::spawn::spawn_forever_catch_unwind("spark_receive_poll", async move {
        // Bound total fallback-poll lifetime to 10 minutes (40 * 15s) so a forgotten tab never loops forever.
        for _ in 0..RECEIVE_FALLBACK_POLL_MAX_ITERATIONS {
            crate::platform::timer::sleep_ms(RECEIVE_FALLBACK_POLL_INTERVAL_MS).await;
            if RECEIVE_POLL_GEN.load(Ordering::SeqCst) != poll_gen
                || !auth_store::session_current(session_gen)
            {
                break;
            }
            refresh_snapshot_nonblocking(true).await;
        }
    });
    poll_gen
}

/// Stop any active Receive-screen fallback poll (called from `use_drop` and logout).
pub fn stop_receive_poll() {
    RECEIVE_POLL_GEN.fetch_add(1, Ordering::SeqCst);
    REFRESH_DEBOUNCE_SCHEDULED.store(false, Ordering::SeqCst);
}
