#![allow(unused_imports)]
use super::*;
use crate::stores::nostr_client;
use crate::stores::publish_queue::{self, types::QueueEventType};
use mostro_core::prelude::*;
use nostr::prelude::*;
use nostr_sdk::prelude::Kind as NostrKind;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

/// Singleton latch for [`start_background_trade_monitor`]: the post-login
/// init awaits it, and a second login (or a re-run of the init) used to
/// park a second handle over the first — the earlier relay subscription was
/// orphaned. The guard is held from entry until the consumer task ends, so
/// the monitor is single-instance across the whole session.
static TRADE_MONITOR_FLIGHT: crate::stores::payto_targets_cache::SingleFlight =
    crate::stores::payto_targets_cache::SingleFlight::new();

/// Start a background subscription that monitors all active trades'
/// GiftWraps.  Unlike the page-level subscriptions on the P2P home and
/// trade-detail pages, this listener is **always active** (as long as the
/// user is logged in) and processes status updates regardless of which
/// page the user is currently viewing.
///
/// This is the page-agnostic global listener pattern Mostro clients use
/// for daemon messages: a single subscription owned by the session rather
/// than by any one route.
///
/// In addition to incrementing `TRADE_UNREAD`, the listener unwraps each
/// GiftWrap, authenticates the sender against the configured daemon
/// ([`unwrap_mostro_response_from`]), applies the Mostro action via
/// [`apply_mostro_action_from`], and upserts the trade so that reactive
/// UIs (e.g. "My Trades") update in real time even when no page-level
/// subscription is mounted.
///
/// Should be called once after login.  Uses a persistent relay
/// subscription (no auto-close) and the `NotificationDispatcher` for
/// efficient event fan-out. The subscription handles are parked in a
/// session slot ([`unregister_monitors`]) so logout can tear them down.
///
/// A call while the monitor is already running returns at once (the
/// `TRADE_MONITOR_FLIGHT` latch; the dispute monitor is started from
/// here, so it is covered by the same latch).
///
/// Phase 1.6 (M5): also runs a one-shot backfill covering the 3-day window
/// before the subscription starts, so events that arrived while the app was
/// closed are processed. The backfill uses `.since(last_sync - 3 days)` on
/// a `fetch_events` call (NOT a subscription) — see `backfill_filter`'s doc
/// for the gift-wrap randomization rationale.
pub async fn start_background_trade_monitor() {
    // Every early `return` below drops `flight` and frees the slot; only the
    // consumer task keeps it, for as long as it runs.
    let Some(flight) = TRADE_MONITOR_FLIGHT.acquire() else {
        log::debug!("mostro: trade monitor already running; not starting another");
        return;
    };
    // Captured for the subscribe retry loop below: a logout or newer login
    // retires this attempt, which must not keep the latch while retrying
    // against a client that no longer exists.
    let session = crate::stores::auth_store::session_generation();
    // Phase 1.6 (M5): one-shot backfill FIRST so historical events land
    // before the live subscription starts streaming new ones. The dedup
    // LRU prevents double-application when the live subscription sees the
    // same events.
    backfill_active_trades().await;

    let key_map = build_trade_key_map();
    if key_map.is_empty() {
        return;
    }
    // Resolve the expected daemon once: every envelope below is
    // authenticated against this key. No config → nothing to verify
    // against → do not subscribe (fail closed).
    let Some(expected_daemon) = configured_daemon_pubkey() else {
        log::warn!("mostro: no daemon configured; trade monitor not started");
        return;
    };
    let all_pks: Vec<PublicKey> = key_map.keys().cloned().collect();
    let filter = active_trade_filter(&all_pks);
    let client = match crate::stores::nostr_client::get_client() {
        Some(c) => c,
        None => return,
    };
    crate::stores::relay::specialty::ensure_p2p_relays_connected(&client).await;

    let sub_id = {
        let mut attempts = 0u8;
        loop {
            match crate::stores::subscription_manager::subscribe_target(
                &client,
                crate::stores::subscription_manager::SubTarget::Auto(filter.clone()),
                None,
            )
            .await
            {
                Ok(output) => break output.value,
                Err(e) => {
                    if !crate::stores::auth_store::session_current(session) {
                        log::info!("mostro: trade monitor subscribe abandoned — session superseded");
                        return;
                    }
                    attempts += 1;
                    if attempts >= 3 {
                        log::error!(
                            "Failed to start trade monitor after {attempts} attempts: {e}. \
                             Retrying in 60s."
                        );
                        crate::platform::timer::sleep(std::time::Duration::from_secs(60)).await;
                        attempts = 0;
                    } else {
                        log::warn!(
                            "Trade monitor subscribe attempt {attempts} failed: {e}; \
                             retrying in 5s."
                        );
                        crate::platform::timer::sleep(std::time::Duration::from_secs(5)).await;
                    }
                }
            }
        }
    };
    let dispatcher =
        match crate::stores::notification_dispatcher::DispatcherHandle::create(sub_id) {
            Some(handle) => handle,
            None => return,
        };
    let (trade_handle, mut rx) = dispatcher;
    // Park the handle BEFORE spawning so it is unregisterable even if the
    // task below never runs. Dropping it would leak the subscription.
    park_monitor_handle(&TRADE_MONITOR_HANDLE, trade_handle, "trade");
    dioxus::prelude::spawn(async move {
        // Holds the single-flight slot for the life of the consumer. It is
        // released when `unregister_monitors` (logout) closes the channel
        // and this loop ends, so the next session can start its monitor.
        let _flight = flight;
        // Dedup against the global LRU (`dedup::SEEN_EVENTS`) rather than a
        // local HashSet. This bounds memory across long sessions and shares
        // dedup state with the one-shot backfill path. The LRU is sized to
        // cover the 3-day gift-wrap envelope randomization window (see
        // `nostr::nips::nip59::RANGE_RANDOM_TIMESTAMP_TWEAK`).
        while let Some(event) = rx.recv().await {
            // Phase 1.8 (M12): check dedup BEFORE incrementing TRADE_UNREAD,
            // so duplicate deliveries don't inflate the unread counter.
            if super::super::dedup::is_seen(&event.id) {
                continue;
            }
            super::super::dedup::mark_seen(event.id);

            let recipient = match event.tags.public_keys().next() {
                Some(pk) => pk,
                None => continue,
            };

            let km = build_trade_key_map();
            let (trade_index, order_id) = match km.get(&recipient) {
                Some(entry) => entry,
                None => continue,
            };

            let keys_state = super::super::keys::try_get();
            let keys = match keys_state {
                Some(k) => k,
                None => continue,
            };
            let tk = match keys.get_trade_key_by_index(*trade_index) {
                Ok(k) => k,
                Err(_) => continue,
            };

            let unwrapped = match unwrap_mostro_response_from(&event, &tk, &expected_daemon).await {
                Ok(Some(u)) => u,
                Ok(None) => continue,
                Err(e) => {
                    log::debug!("background monitor: unwrap failed for {order_id}: {e}");
                    continue;
                }
            };
            // Only now is the envelope known to be a daemon message: count
            // it as unread. A forged or undecryptable envelope must not
            // inflate the badge.
            *super::super::TRADE_UNREAD.write() += 1;

            let action = unwrapped
                .message
                .inner_action()
                .unwrap_or(mostro_core::prelude::Action::CantDo);
            let payload = unwrapped.message.get_inner_message_kind().payload.clone();
            let my_pk_hex = tk.public_key().to_hex();

            let mut trade = match super::super::trade_store::find_by_order_id(order_id) {
                Some(t) => t,
                None => continue,
            };
            let trade_before = trade.clone();

            let old_status = trade.status;
            let action_for_notify = action.clone();
            let payload_for_notify = payload.clone();
            let (new_status, toasts) = apply_mostro_action_from(
                &mut trade,
                action,
                &payload,
                unwrapped.sender,
                &expected_daemon,
                &my_pk_hex,
            );

            // Phase 2.3 (M4/M8): surface daemon refusals (CantDo) and bond
            // slash notifications (BondSlashed) arriving in the background.
            // Without this the user gets no feedback when the daemon rejects
            // an action while the trade-detail page isn't mounted.
            for t in toasts {
                let body = t.body.unwrap_or_default();
                super::super::enqueue_background_toast(t.title, body);
            }

            if let Some(ns) = new_status {
                trade = super::super::trade_store::apply_status(&trade, ns);
            }

            if trade.status != old_status || trade != trade_before {
                log::info!(
                    "background monitor: trade {order_id} status {:?} → {:?}",
                    old_status,
                    trade.status
                );
                super::super::trade_store::upsert(trade.clone());
                let _ = super::super::trade_store::publish().await;

                // Phase 9: dispatch a local notification for the status
                // change. The mapper checks p2p_settings::should_notify
                // per-category toggles and returns None for actions that
                // don't warrant a notification.
                if crate::stores::ui::p2p_settings::should_notify(&action_for_notify)
                    && let Some((title, body)) =
                        super::super::notifications::map_action_to_notification(
                            action_for_notify.clone(),
                            &trade,
                            payload_for_notify.as_ref(),
                        )
                    {
                        super::super::notifications::show_notification(&title, &body);
                    }

                if trade.status.is_terminal() {
                    super::super::waiter::prune_waiters_for_order(&trade.order_id);
                }
            }

            // B2 (notification history): persist a notification record
            // independent of whether status changed. This catches chat
            // messages (`SendDm`), disputes opened by peer, and other
            // actions that carry useful context but don't transition the
            // trade FSM. Respects the same `should_notify` per-category
            // toggle as the OS-level notification above.
            if crate::stores::ui::p2p_settings::should_notify(&action_for_notify)
                && let Some(n) = super::super::notifications::build_notification(
                    action_for_notify,
                    &trade,
                    payload_for_notify.as_ref(),
                ) {
                    super::super::notification_store::push(n);
                }
        }
    });

    // Dispute status monitor: subscribe to kind 38386 events from the
    // daemon so the local `DISPUTES` cache stays up-to-date. Without
    // this, dispute auto-close on cooperative cancel or release during
    // dispute (mostro/src/app/dispute.rs:252-334) goes unnoticed — the
    // user only sees the initial `DisputeInitiatedBy*` action and never
    // the resolution status.
    if let Some(dispute_handle) = start_background_dispute_monitor(&client).await {
        park_monitor_handle(&DISPUTE_MONITOR_HANDLE, dispute_handle, "dispute");
    }
}

/// Session slot for a background monitor subscription handle.
///
/// `DispatcherHandle` has no `Drop` impl: dropping it leaves both the SDK
/// subscription and the dispatcher subscriber entry in place for the life
/// of the client, so one login/logout cycle used to leak one subscription
/// pair. Parking the handles here lets [`unregister_monitors`] tear them
/// down.
type MonitorSlot = std::sync::Mutex<Option<crate::stores::notification_dispatcher::DispatcherHandle>>;
static TRADE_MONITOR_HANDLE: MonitorSlot = std::sync::Mutex::new(None);
static DISPUTE_MONITOR_HANDLE: MonitorSlot = std::sync::Mutex::new(None);

/// Park a monitor handle in its session slot. A handle already present is
/// replaced (and dropped, as before) — that only happens if a login ran
/// without an intervening [`unregister_monitors`], which is logged.
fn park_monitor_handle(
    slot: &MonitorSlot,
    handle: crate::stores::notification_dispatcher::DispatcherHandle,
    label: &str,
) {
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    if guard.is_some() {
        log::warn!("mostro: {label} monitor started twice without an unregister; the earlier subscription is orphaned");
    }
    *guard = Some(handle);
}

/// Unsubscribe the background trade and dispute monitors and drop their
/// dispatcher subscribers. Idempotent; a no-op when no monitor is parked.
///
/// Must run at logout (`auth_store::logout` calls it) so the relay
/// subscriptions of the account being logged out do not survive into the
/// next session. `DispatcherHandle::unregister` is `async`, which is why
/// this cannot live inside the synchronous `mostro::reset_all`.
pub async fn unregister_monitors() {
    let trade = TRADE_MONITOR_HANDLE.lock().unwrap_or_else(|e| e.into_inner()).take();
    let dispute = DISPUTE_MONITOR_HANDLE.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(handle) = trade {
        handle.unregister().await;
    }
    if let Some(handle) = dispute {
        handle.unregister().await;
    }
}

/// Start a background subscription for kind 38386 dispute events from
/// the current daemon. Parses and upserts each dispute event into the
/// global `DISPUTES` cache so that reactive UIs update in real time.
///
/// Returns the subscription handle so the caller can park it for
/// later [`unregister_monitors`]; `None` when the monitor did not start.
async fn start_background_dispute_monitor(
    client: &nostr_sdk::client::Client,
) -> Option<crate::stores::notification_dispatcher::DispatcherHandle> {
    let node_cfg = match super::super::node_config::try_get() {
        Some(c) => c,
        None => return None,
    };
    // Bug #2 fix: use `parse_node_pubkey` (accepts both hex and npub
    // formats) rather than `PublicKey::from_str` which only accepts hex.
    // Previously, if the user configured an npub-format daemon pubkey in
    // Settings, the dispute monitor would silently fail to start —
    // dispute events would never be received.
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

    let filter = dispute_status_filter(daemon_pk);
    let sub_id = match crate::stores::subscription_manager::subscribe_target(
        client,
        crate::stores::subscription_manager::SubTarget::Auto(filter),
        None,
    )
    .await
    {
        Ok(output) => output.value,
        Err(e) => {
            log::warn!("Failed to start dispute monitor: {e}");
            return None;
        }
    };
    let dispatcher =
        match crate::stores::notification_dispatcher::DispatcherHandle::create(sub_id) {
            Some(handle) => handle,
            None => return None,
        };
    let (dispute_handle, mut dispute_rx) = dispatcher;
    dioxus::prelude::spawn(async move {
        while let Some(event) = dispute_rx.recv().await {
            if super::super::dedup::is_seen(&event.id) {
                continue;
            }
            super::super::dedup::mark_seen(event.id);

            if let Some(dispute) = super::super::dispute_store::parse_dispute_event(&event) {
                log::debug!(
                    "dispute monitor: upserting dispute {} status {:?}",
                    dispute.dispute_id,
                    dispute.status
                );
                super::super::dispute_store::upsert(dispute);
            }
        }
    });
    Some(dispute_handle)
}

