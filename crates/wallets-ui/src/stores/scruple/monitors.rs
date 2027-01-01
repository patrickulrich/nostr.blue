//! Background monitors for Scruple pending mint quotes, melts, L1 Electrum sync,
//! and incoming `kind:9322` Scruple Tips.
//!
//! Strictly session-generation guarded so logout or account switch terminates
//! background loops immediately, and uses `platform::timer::sleep_ms` (zero `std::time`).

use std::sync::atomic::{AtomicU64, Ordering};

use dioxus::prelude::*;
use nostrblue_protocol::scruple_types::{
    ScrupleWorkerOutcome, ScrupleWorkerRequest, ScrupleWorkerResponse,
};

use super::engine_client::call_scruple_engine;
use super::init::{
    apply_snapshot_to_signals, build_active_recovery_inputs, has_active_pending_ecash_ops,
    record_blocked_mint_failures_from_recovery,
};
use super::operation_gate::try_acquire_operation;
use super::signals::{
    ElectrumTransportMode, ScrupleWalletStatus, ScrupleWalletStoreStoreExt, SCRUPLE_WALLET,
};
use super::tips;
use crate::stores::{auth_store, nostr_client, relay};

static MONITOR_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Stop any running Scruple background monitor loop (called on logout).
pub fn stop_background_monitors() {
    MONITOR_GENERATION.fetch_add(1, Ordering::SeqCst);
    super::electrum_ws::stop_electrum_ws();
}

/// Start the periodic background monitor and real-time Electrum WS push stream
/// for the active session if not already running.
pub fn ensure_background_monitors_started() {
    super::electrum_ws::start_electrum_ws();
    let session_gen = auth_store::session_generation();
    let monitor_gen = MONITOR_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;

    crate::platform::spawn::spawn_forever_catch_unwind("scruple_background_monitor", async move {
        let mut tick: u64 = 0;
        loop {
            crate::platform::timer::sleep_ms(15_000).await;
            if !auth_store::session_current(session_gen)
                || MONITOR_GENERATION.load(Ordering::SeqCst) != monitor_gen
            {
                break;
            }
            if *SCRUPLE_WALLET.resolve().status().peek() != ScrupleWalletStatus::Ready {
                continue;
            }
            tick = tick.wrapping_add(1);

            // Every 15s: poll actively watchable eCash mint quotes, melts, & sends
            // (serialized via try_acquire_operation so background ticks never race user ops
            // or sibling tabs).
            if let Some(_op) = try_acquire_operation("Syncing Scruple wallet…").await {
                if !auth_store::session_current(session_gen)
                    || MONITOR_GENERATION.load(Ordering::SeqCst) != monitor_gen
                {
                    break;
                }
                if let Some(owner_pk) =
                    auth_store::get_pubkey().map(|s| s.trim().to_ascii_lowercase())
                {
                    if has_active_pending_ecash_ops(&owner_pk) {
                        let (skip_ids, active_watch) =
                            build_active_recovery_inputs(&owner_pk, true);
                        if let ScrupleWorkerOutcome::Ok {
                            response:
                                ScrupleWorkerResponse::RecoveryWithSnapshot {
                                    summary, snapshot, ..
                                },
                        } = call_scruple_engine(ScrupleWorkerRequest::RecoverPending {
                            skip_mint_quote_ids: skip_ids,
                            active_watch_quote_ids: active_watch,
                        })
                        .await
                            && auth_store::session_current(session_gen)
                            && snapshot.owner_pubkey.eq_ignore_ascii_case(&owner_pk)
                        {
                            record_blocked_mint_failures_from_recovery(&owner_pk, &summary);
                            apply_snapshot_to_signals(*snapshot);
                        }
                    }

                    // L1 Electrum sync cadence: 120s safety net when live WS push is connected,
                    // 60s when running in HTTP polling fallback mode.
                    let ws_live = matches!(
                        *SCRUPLE_WALLET.resolve().electrum_transport_mode().peek(),
                        ElectrumTransportMode::LiveWebSocket
                            | ElectrumTransportMode::LiveWebSocketTor
                    );
                    let l1_interval_ticks = if ws_live { 8 } else { 4 };
                    if tick.is_multiple_of(l1_interval_ticks)
                        && auth_store::session_current(session_gen)
                        && let ScrupleWorkerOutcome::Ok {
                            response: ScrupleWorkerResponse::Snapshot { snapshot },
                        } = call_scruple_engine(ScrupleWorkerRequest::SyncOnchain).await
                        && auth_store::session_current(session_gen)
                        && snapshot.owner_pubkey.eq_ignore_ascii_case(&owner_pk)
                    {
                        apply_snapshot_to_signals(*snapshot);
                    }
                }
            }

            // Every 60s (4 ticks): claim incoming `kind:9322` Scruple Tips when online & signed in.
            if tick.is_multiple_of(4)
                && *nostr_client::HAS_SIGNER.peek()
                && *relay::USER_RELAYS_APPLIED.peek()
                && SCRUPLE_WALLET.resolve().prefs().peek().tips_auto_claim
            {
                let _ = tips::fetch_and_claim_incoming_tips().await;
            }
        }
    });
}
