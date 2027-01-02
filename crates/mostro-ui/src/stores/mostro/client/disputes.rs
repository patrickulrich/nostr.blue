use super::*;
use crate::stores::nostr_client;
use nostr::prelude::*;

use std::sync::atomic::{AtomicU64, Ordering};

/// Monotonic generation token for [`start_background_trade_monitor`].
///
/// Replaces the old `SingleFlight` latch whose guard lived inside the spawned
/// dispute loop — causing `restart_monitors_for_daemon_switch()` to race with
/// the previous task waking up to drop its guard and permanently kill the
/// dispute monitor. Bumping the generation immediately supersedes any prior
/// startup or running loop without waiting for it to wake.
static TRADE_MONITOR_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Post-login Mostro background startup:
///
/// 1. Connects the configured daemon's P2P specialty relays.
/// 2. Hydrates the daemon's kind-38385 info event on cold start.
/// 3. Runs one-shot targeted `backfill_active_trades()` (catching updates that
///    arrived while the app was closed, including post-terminal bond payouts).
/// 4. Starts the targeted kind-38386 dispute status monitor (even when the user
///    currently has 0 active trades at login, so disputes created or restored
///    later stay in sync).
pub async fn start_background_trade_monitor() {
    let generation = TRADE_MONITOR_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    let session = crate::stores::auth_store::session_generation();

    // Unregister any previously parked dispute handle before re-subscribing.
    unregister_monitor_handles_only().await;

    ensure_node_relays_connected().await;
    if TRADE_MONITOR_GENERATION.load(Ordering::SeqCst) != generation
        || !crate::stores::auth_store::session_current(session)
    {
        return;
    }

    // Hydrate kind-38385 daemon capabilities on cold start so `pow_first_contact`,
    // `invoice_expiration_window`, `lnd_networks`, `serbero`, etc. are ready
    // even before the user visits `/mostro`.
    if let Some(cfg) = super::super::node_config::try_get()
        && let Ok(node_pk) = super::super::helpers::parse_node_pubkey(&cfg.pubkey)
    {
        let _ = fetch_and_apply_daemon_info(node_pk, &cfg.relays).await;
    }

    if TRADE_MONITOR_GENERATION.load(Ordering::SeqCst) != generation
        || !crate::stores::auth_store::session_current(session)
    {
        return;
    }

    backfill_active_trades().await;

    if TRADE_MONITOR_GENERATION.load(Ordering::SeqCst) != generation
        || !crate::stores::auth_store::session_current(session)
    {
        return;
    }

    let client = match nostr_client::get_client() {
        Some(c) => c,
        None => return,
    };

    if let Some((dispute_handle, mut dispute_rx)) =
        start_background_dispute_monitor(&client).await
    {
        if TRADE_MONITOR_GENERATION.load(Ordering::SeqCst) != generation
            || !crate::stores::auth_store::session_current(session)
        {
            dispute_handle.unregister().await;
            return;
        }
        park_monitor_handle(&DISPUTE_MONITOR_HANDLE, dispute_handle, "dispute");
        crate::platform::spawn::spawn_forever_catch_unwind(
            "mostro_dispute_monitor",
            async move {
                while let Some(event) = dispute_rx.recv().await {
                    if TRADE_MONITOR_GENERATION.load(Ordering::SeqCst) != generation
                        || !crate::stores::auth_store::session_current(session)
                    {
                        break;
                    }
                    if super::super::dedup::is_seen(&event.id) {
                        continue;
                    }
                    if event.verify().is_err() {
                        continue;
                    }

                    if let Some(dispute) =
                        super::super::dispute_store::parse_dispute_event(&event)
                    {
                        super::super::dedup::mark_seen(event.id);
                        log::debug!(
                            "dispute monitor: upserting dispute {} status {:?}",
                            dispute.dispute_id,
                            dispute.status
                        );
                        super::super::dispute_store::upsert(dispute);
                    }
                }
            },
        );
    }
}

type MonitorSlot =
    std::sync::Mutex<Option<crate::stores::notification_dispatcher::DispatcherHandle>>;
static DISPUTE_MONITOR_HANDLE: MonitorSlot = std::sync::Mutex::new(None);

fn park_monitor_handle(
    slot: &MonitorSlot,
    handle: crate::stores::notification_dispatcher::DispatcherHandle,
    label: &str,
) {
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_some() {
        log::warn!(
            "mostro: {label} monitor started twice without an unregister; replacing handle"
        );
    }
    *guard = Some(handle);
}

async fn unregister_monitor_handles_only() {
    let dispute = DISPUTE_MONITOR_HANDLE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some(handle) = dispute {
        handle.unregister().await;
    }
}

/// Unsubscribe background monitors, bump generation so any running loop exits
/// immediately, and drop their dispatcher subscribers.
pub async fn unregister_monitors() {
    TRADE_MONITOR_GENERATION.fetch_add(1, Ordering::SeqCst);
    unregister_monitor_handles_only().await;
}

/// Restart the background dispute monitor after switching daemons.
pub async fn restart_monitors_for_daemon_switch() {
    unregister_monitors().await;
    start_background_trade_monitor().await;
}

/// Start a targeted subscription for kind-38386 dispute events from the
/// configured daemon on its P2P relays.
async fn start_background_dispute_monitor(
    client: &nostr_sdk::client::Client,
) -> Option<(
    crate::stores::notification_dispatcher::DispatcherHandle,
    tokio::sync::mpsc::UnboundedReceiver<std::sync::Arc<nostr::event::Event>>,
)> {
    let node_cfg = super::super::node_config::try_get()?;
    let daemon_pk: PublicKey = match super::super::helpers::parse_node_pubkey(&node_cfg.pubkey) {
        Ok(pk) => pk,
        Err(e) => {
            log::warn!(
                "mostro: invalid daemon pubkey for dispute monitor: {e} (value: {})",
                node_cfg.pubkey
            );
            return None;
        }
    };

    let connected = crate::stores::relay::specialty::ensure_p2p_relays_connected_for(
        client,
        &node_cfg.relays,
    )
    .await;
    let filter = dispute_status_filter(daemon_pk);
    let relay_urls: Vec<nostr::types::RelayUrl> = connected
        .iter()
        .filter_map(|u| nostr::types::RelayUrl::parse(u).ok())
        .collect();
    if relay_urls.is_empty() {
        log::warn!(
            "mostro: refusing to start dispute monitor without connected daemon relays (fail-closed)"
        );
        return None;
    }
    let targets: Vec<_> = relay_urls
        .into_iter()
        .map(|u| (u, vec![filter.clone()]))
        .collect();
    let sub_target = crate::stores::subscription_manager::SubTarget::Targeted(targets);

    // Pre-register the dispatcher listener BEFORE issuing the REQ so fast
    // relay responses are never dropped and a missing dispatcher never leaks a
    // live relay subscription.
    let sub_id = nostr::message::SubscriptionId::generate();
    let (handle, rx) =
        crate::stores::notification_dispatcher::DispatcherHandle::create(sub_id.clone())?;

    if let Err(e) = crate::stores::subscription_manager::subscribe_target_with_id(
        client,
        sub_target,
        None,
        sub_id,
    )
    .await
    {
        log::warn!("Failed to start dispute monitor: {e}");
        drop(handle);
        return None;
    }
    Some((handle, rx))
}
