//! Background monitors for Scruple pending mint quotes, melts, L1 Electrum sync,
//! and incoming `kind:9322` Scruple Tips.
//!
//! Strictly session-generation guarded so logout or account switch terminates
//! background loops immediately, and uses `platform::timer::sleep_ms` (zero `std::time`).

use std::sync::atomic::{AtomicU64, Ordering};

use dioxus::prelude::*;

use super::init::{sync_signals_from_engines, SCRUPLE_ENGINES};
use super::signals::{ScrupleWalletStatus, ScrupleWalletStoreStoreExt, SCRUPLE_WALLET};
use super::tips;
use crate::stores::{auth_store, nostr_client, relay};

static MONITOR_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Stop any running Scruple background monitor loop (called on logout).
pub fn stop_background_monitors() {
    MONITOR_GENERATION.fetch_add(1, Ordering::SeqCst);
}

/// Start the periodic background monitor for the active session if not already running.
pub fn ensure_background_monitors_started() {
    let session_gen = auth_store::session_generation();
    let monitor_gen = MONITOR_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;

    crate::platform::spawn::spawn_forever_catch_unwind("scruple_background_monitor", async move {
        let mut tick: u64 = 0;
        loop {
            crate::platform::timer::sleep_ms(30_000).await;
            if !auth_store::session_current(session_gen)
                || MONITOR_GENERATION.load(Ordering::SeqCst) != monitor_gen
            {
                break;
            }
            if *SCRUPLE_WALLET.resolve().status().peek() != ScrupleWalletStatus::Ready {
                continue;
            }
            tick = tick.wrapping_add(1);

            // Every 30s: poll pending eCash mint quotes & melts (recover_pending is fast & idempotent).
            {
                let mut guard = SCRUPLE_ENGINES.lock().await;
                if let Some(ref mut pair) = *guard {
                    let has_pending = !pair.ecash.state().pending_mint_quotes.is_empty()
                        || !pair.ecash.state().pending_melts.is_empty()
                        || !pair.ecash.state().pending_sends.is_empty();
                    if has_pending {
                        let _ = pair.ecash.recover_pending().await;
                        sync_signals_from_engines(pair);
                    }
                    // Every 2 minutes (4 ticks): refresh L1 Electrum UTXOs & DSProofs.
                    if tick.is_multiple_of(4) && pair.onchain.sync().await.is_ok() {
                        sync_signals_from_engines(pair);
                    }
                }
            }

            // Every 60s (2 ticks): claim incoming `kind:9322` Scruple Tips when online & signed in.
            if tick.is_multiple_of(2)
                && *nostr_client::HAS_SIGNER.peek()
                && *relay::USER_RELAYS_APPLIED.peek()
                && SCRUPLE_WALLET.resolve().prefs().peek().tips_auto_claim
            {
                let _ = tips::fetch_and_claim_incoming_tips().await;
            }
        }
    });
}
