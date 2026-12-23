//! Single authoritative Mostro live session manager.
//!
//! Always mounted in the root `Layout` (`routes/watchers.rs`). Subscribes
//! reactively to Mostro daemon DMs (kind 14 NIP-44 direct pinned to
//! `authors=[daemon]`, or kind 1059 gift-wrap fallback) on the configured
//! daemon's relays for every active trade pubkey plus the Mostro identity key.
//!
//! Owns:
//! - Dedup via shared `mostro::dedup` (coherent with `backfill_active_trades`).
//! - Action-first dispatch for account-scoped replies (`RestoreSession`,
//!   `LastTradeIndex`, `Orders`, `UserInfo`), so full privacy mode never
//!   swallows restore replies.
//! - Multi-trade privacy-mode disambiguation (`build_trade_route_map` +
//!   `select_matching_trade` using `message.id` and `request_id`).
//! - Waiter wakeups (`waiter::try_satisfy_waiter`) for in-flight action buttons.
//! - Range-order child `Action::NewOrder` parent linking.
//! - Toasts, OS notifications, notification history, `TRADE_UNREAD`, and
//!   unified `MostroPrefsBlob` persistence.

use crate::stores::mostro::client::{
    active_trade_filter, apply_mostro_action_from, build_trade_route_map,
    configured_daemon_pubkey, select_matching_trade, unwrap_mostro_response_from,
};
use crate::stores::mostro::restore::handle_restore_event;
use crate::stores::mostro::{
    apply_status, chat, chat_log, chat_read_state, dedup, emit_toasts, enqueue_background_toast,
    find_by_order_id, notification_store, notifications, publish_trades, remove_trade,
    request_last_trade_index, trade_store, try_get as try_get_mostro_keys, try_get_node_config,
    upsert_trade, waiter, ACTIVE_TRADE_VIEW_ID, TRADE_UNREAD,
};
use dioxus::prelude::*;
use mostro_core::chat::SharedKey;
use mostro_core::prelude::{Action as MostroAction, CantDoReason, Payload as MostroPayload};
use nostr::prelude::*;
use std::collections::HashMap;

/// Mount the global Mostro session manager. Call once from `routes/watchers.rs`.
pub fn use_mostro_session() {
    let keys_state = try_get_mostro_keys();
    let node_cfg = try_get_node_config();
    let identity_keys = keys_state.as_ref().map(|k| k.identity_keys.clone());
    let identity_pk = identity_keys.as_ref().map(|k| k.public_key());
    let node_relays_for_sub = node_cfg.map(|n| n.relays).unwrap_or_default();

    // Reading `build_trade_route_map()` subscribes Layout to `TRADES` changes,
    // automatically rebuilding the targeted subscription whenever a trade is
    // created, taken, restored, or finalized.
    let route_map = build_trade_route_map();
    let mut all_pks: Vec<PublicKey> = route_map.keys().copied().collect();
    if let Some(ipk) = identity_pk
        && !all_pks.contains(&ipk)
    {
        all_pks.push(ipk);
    }

    let session_filter =
        if session_filter_ready(!all_pks.is_empty(), !node_relays_for_sub.is_empty()) {
            Some(active_trade_filter(&all_pks))
        } else {
            None
        };

    let id_keys_for_cb = identity_keys.clone();
    crate::hooks::use_relay_subscription_to(
        session_filter,
        None,
        node_relays_for_sub.clone(),
        move |event: &nostr::event::Event| {
            let event = event.clone();
            if dedup::is_seen(&event.id) {
                return;
            }

            let id_keys = id_keys_for_cb.clone();
            spawn(async move {
                let Some(expected_daemon) = configured_daemon_pubkey() else {
                    return;
                };
                let recipient_pk = match event.tags.public_keys().next() {
                    Some(pk) => pk,
                    None => return,
                };

                // Step 1: If addressed to the identity key, check account-scoped
                // restore/info actions FIRST before trade routing.
                if let Some(ref ik) = id_keys
                    && recipient_pk == ik.public_key()
                    && handle_restore_event(&event, ik).await
                {
                    dedup::mark_seen(event.id);
                    return;
                }

                // Step 2: Route to active trade(s) matching `recipient_pk`.
                let rm = build_trade_route_map();
                let Some(candidates) = rm.get(&recipient_pk) else {
                    return;
                };
                let Some(keys) = try_get_mostro_keys() else {
                    return;
                };
                let first = &candidates[0];
                let Ok(tk) = keys.get_trade_key_for_trade(
                    if first.trade_index > 0 {
                        Some(first.trade_index)
                    } else {
                        None
                    },
                    first.privacy_mode,
                ) else {
                    return;
                };

                let unwrapped =
                    match unwrap_mostro_response_from(&event, &tk, &expected_daemon).await {
                        Ok(Some(u)) => u,
                        Ok(None) => return,
                        Err(e) => {
                            log::debug!("mostro session unwrap failed: {e}");
                            return;
                        }
                    };
                // Mark seen ONLY AFTER signature/decryption verification succeeds
                // (prevents pre-verify event-ID censorship poisoning).
                dedup::mark_seen(event.id);

                let inner = unwrapped.message.get_inner_message_kind();
                let action = unwrapped
                    .message
                    .inner_action()
                    .unwrap_or(MostroAction::CantDo);

                // Double-check account-scoped actions (e.g. if delivered via
                // legacy path) so they never get misrouted to a trade.
                if matches!(
                    action,
                    MostroAction::RestoreSession
                        | MostroAction::LastTradeIndex
                        | MostroAction::Orders
                        | MostroAction::UserInfo
                ) {
                    if let Some(ref ik) = id_keys {
                        let _ = handle_restore_event(&event, ik).await;
                    }
                    return;
                }

                let Some(matched) = select_matching_trade(candidates, inner.id, inner.request_id)
                else {
                    log::debug!(
                        "mostro session: unable to disambiguate {action:?} among {} trades on {}",
                        candidates.len(),
                        recipient_pk
                    );
                    return;
                };
                let matched_order_id = matched.order_id.clone();

                // Wake any TradeDetail button waiter immediately.
                waiter::try_satisfy_waiter(
                    &matched_order_id,
                    inner.request_id,
                    unwrapped.message.clone(),
                );
                if let Some(msg_uuid) = inner.id {
                    let uuid_str = msg_uuid.to_string();
                    if uuid_str != matched_order_id {
                        waiter::try_satisfy_waiter(
                            &uuid_str,
                            inner.request_id,
                            unwrapped.message.clone(),
                        );
                    }
                }

                let Some(mut trade) = find_by_order_id(&matched_order_id) else {
                    return;
                };

                let trade_before = trade.clone();
                let original_order_id = trade.order_id.clone();
                let old_status = trade.status;
                let payload = inner.payload.clone();
                let my_pk_hex = tk.public_key().to_hex();

                // Handle range-child `Action::NewOrder` BEFORE `apply_mostro_action_from`
                // mutates `trade.order_id`: when `trade` is a `range-child-pending-*`
                // placeholder, link its parent's `child_order_id` cleanly.
                if action == MostroAction::NewOrder
                    && original_order_id.starts_with("range-child-pending-")
                    && let Some(MostroPayload::Order(ref ord)) = payload
                    && let Some(real_id) = ord.id
                {
                    let real_id_str = real_id.to_string();
                    if let Some(ref parent_id) = trade.parent_order_id
                        && let Some(mut parent) = find_by_order_id(parent_id)
                    {
                        parent.child_order_id = Some(real_id_str.clone());
                        upsert_trade(parent);
                    }
                    if ord.fiat_amount > 0 {
                        trade.fiat_amount = ord.fiat_amount.to_string();
                    }
                    if ord.min_amount.is_some() {
                        trade.min_fiat = ord.min_amount.map(|v| v as f64);
                    }
                    if ord.max_amount.is_some() {
                        trade.max_fiat = ord.max_amount.map(|v| v as f64);
                    }
                    if ord.amount > 0 {
                        trade.sats_amount = Some(ord.amount);
                    }
                }

                let action_for_side_effects = action.clone();
                let payload_for_notify = payload.clone();
                let (new_status, toasts) = apply_mostro_action_from(
                    &mut trade,
                    action,
                    &payload,
                    unwrapped.sender,
                    &expected_daemon,
                    &my_pk_hex,
                );

                // Emit toasts (surface cleanly whether on a Mostro route or in background).
                let event_age = crate::platform::timestamp::now_secs() as i64
                    - event.created_at.as_secs() as i64;
                if event_age < 120 {
                    if dioxus_core::Runtime::try_current().is_some() {
                        emit_toasts(&toasts);
                    } else {
                        for t in toasts {
                            enqueue_background_toast(t.title, t.body.unwrap_or_default());
                        }
                    }
                }

                // Handle CantDo side effects.
                if action_for_side_effects == MostroAction::CantDo
                    && let Some(MostroPayload::CantDo(Some(reason))) = &payload_for_notify
                {
                    match reason {
                        CantDoReason::PendingOrderExists | CantDoReason::NotFound
                            if trade.is_placeholder() =>
                        {
                            remove_trade(&original_order_id);
                            let _ = publish_trades().await;
                            return;
                        }
                        CantDoReason::InvalidTradeIndex => {
                            crate::stores::mostro::pending_retry::activate();
                            spawn(async move {
                                let _ = request_last_trade_index().await;
                            });
                        }
                        _ => {}
                    }
                }

                if let Some(ns) = new_status
                    && trade_store::is_status_transition_allowed_for_role(
                        trade.role,
                        &trade.status,
                        &ns,
                    )
                {
                    trade = apply_status(&trade, ns);
                }

                let trade_changed = trade.status != old_status || trade != trade_before;
                let viewing_this_trade = ACTIVE_TRADE_VIEW_ID
                    .read()
                    .as_deref()
                    .is_some_and(|open_id| {
                        open_id == trade.order_id || open_id == original_order_id
                    });

                if trade_changed {
                    if !viewing_this_trade {
                        *TRADE_UNREAD.write() += 1;
                    }
                    log::info!(
                        "mostro session: trade {} status {:?} → {:?}",
                        trade.order_id,
                        old_status,
                        trade.status
                    );
                    if original_order_id != trade.order_id
                        && (original_order_id.starts_with("maker-")
                            || original_order_id.starts_with("taker-")
                            || original_order_id.starts_with("range-child-pending-"))
                    {
                        remove_trade(&original_order_id);
                    }
                    upsert_trade(trade.clone());
                    let _ = publish_trades().await;

                    // Schedule a delayed own-reputation refresh after PurchaseCompleted
                    // so newly received ratings reflect automatically.
                    if action_for_side_effects == MostroAction::PurchaseCompleted
                        && !*crate::stores::mostro::MOSTRO_PRIVACY_MODE.read()
                    {
                        spawn(async move {
                            crate::platform::timer::sleep(std::time::Duration::from_secs(45)).await;
                            let _ = crate::stores::mostro::fetch_own_user_info().await;
                        });
                    }

                    if !viewing_this_trade
                        && crate::stores::ui::p2p_settings::should_notify(&action_for_side_effects)
                        && let Some((title, body)) = notifications::map_action_to_notification(
                            action_for_side_effects.clone(),
                            &trade,
                            payload_for_notify.as_ref(),
                        )
                    {
                        notifications::show_notification(&title, &body);
                    }

                    if trade.status.is_terminal() {
                        waiter::prune_waiters_for_order(&trade.order_id);
                    }

                    // Push inbox notification ONLY when the trade actually changed
                    // (avoiding phantom unread counts on pure metadata/rejected events).
                    if crate::stores::ui::p2p_settings::should_notify(&action_for_side_effects)
                        && let Some(mut n) = notifications::build_notification_at(
                            action_for_side_effects,
                            &trade,
                            payload_for_notify.as_ref(),
                            Some(event.created_at.as_secs() as i64),
                        )
                    {
                        if viewing_this_trade {
                            n.read_at = Some(crate::platform::timestamp::now_secs() as i64);
                        }
                        notification_store::push(n);
                    }
                }
            });
        },
    );

    // Background peer & solver chat listener for monitored trades (active +
    // post-terminal bond/rating grace window) so sidebar unread badges, chat
    // history, and OS notifications work while browsing other routes.
    let bg_chat_routes = build_background_chat_routes();
    let bg_chat_sign_pks: Vec<PublicKey> = bg_chat_routes.keys().copied().collect();
    let bg_chat_filter = if !bg_chat_sign_pks.is_empty() && !node_relays_for_sub.is_empty() {
        Some(
            Filter::new()
                .kind(Kind::PrivateDirectMessage)
                .authors(bg_chat_sign_pks)
                .limit(0),
        )
    } else {
        None
    };
    let bg_chat_routes_cb = bg_chat_routes;
    crate::hooks::use_relay_subscription_to(
        bg_chat_filter,
        None,
        node_relays_for_sub,
        move |event: &nostr::event::Event| {
            if dedup::is_seen(&event.id) {
                return;
            }
            let Some(candidates) = bg_chat_routes_cb.get(&event.pubkey).cloned() else {
                return;
            };
            let event = event.clone();
            let session = crate::stores::auth_store::session_generation();
            spawn(async move {
                // Try each candidate route sharing this `sign_pubkey` until one decrypts.
                let mut matched = None;
                for route in candidates {
                    if let Ok(decoded) = chat::decode_chat_event(
                        &route.shared_key,
                        &route.sign_pubkey,
                        &route.allowed_signers,
                        &event,
                    )
                    .await
                    {
                        matched = Some((route, decoded));
                        break;
                    }
                }
                let Some((route, decoded)) = matched else {
                    return;
                };
                if !crate::stores::auth_store::session_current(session) {
                    return;
                }
                dedup::mark_seen(event.id);
                // Ignore our own echoes.
                if decoded.sender == route.my_trade_pubkey {
                    return;
                }
                let (content, attachments) = chat_log::decode_chat_content(&decoded.content);
                // Persist into the per-trade/dispute chat log so opening or viewing
                // the trade immediately reflects it (via `CHAT_UNREAD_VERSION`).
                let history_key = if route.is_solver {
                    chat_log::ChatHistory::Dispute(route.dispute_id.clone())
                } else {
                    chat_log::ChatHistory::Trade(route.order_id.clone())
                };
                let mut existing = history_key.load();
                let msg = chat_log::ChatMsg {
                    sender_hex: decoded.sender.to_hex(),
                    content: content.clone(),
                    timestamp: decoded.created_at.as_secs() as i64,
                    is_me: false,
                    attachments,
                };
                if !chat_log::ChatMsg::is_in(&existing, &msg) {
                    existing.push(msg);
                    history_key.save(&existing);
                }

                let viewing_this_trade = ACTIVE_TRADE_VIEW_ID
                    .read()
                    .as_deref()
                    .is_some_and(|open_id| open_id == route.order_id);
                if viewing_this_trade {
                    return;
                }

                chat_read_state::bump_unread_version();

                let action_str = if route.is_solver {
                    "dispute-chat-message"
                } else {
                    "chat-message"
                };
                let title = if route.is_solver {
                    "New dispute message"
                } else {
                    "New trade message"
                };
                let preview: String = content.chars().take(90).collect();
                let body = if preview.is_empty() {
                    "Encrypted attachment received".to_string()
                } else {
                    preview
                };
                let ts = decoded.created_at.as_secs() as i64;
                // Mark chat notification as already accounted for in `chat_read_state`
                // so the sidebar badge does not double-count chat messages alongside
                // `notification_store::unread_count_for_daemon`.
                notification_store::push(notification_store::MostroNotification {
                    id: format!("{action_str}-{}-{}", route.order_id, event.id.to_hex()),
                    order_id: Some(route.order_id.clone()),
                    dispute_id: route.dispute_id.clone(),
                    daemon_pubkey: route.daemon_pubkey.clone(),
                    action_str: action_str.to_string(),
                    title: title.to_string(),
                    body: body.clone(),
                    created_at: ts,
                    read_at: Some(ts),
                });
                if crate::stores::ui::p2p_settings::should_notify(&MostroAction::SendDm) {
                    notifications::show_notification(title, &body);
                }
            });
        },
    );
}

#[derive(Clone)]
struct BackgroundChatRoute {
    order_id: String,
    dispute_id: Option<String>,
    daemon_pubkey: String,
    my_trade_pubkey: PublicKey,
    sign_pubkey: PublicKey,
    allowed_signers: [PublicKey; 2],
    shared_key: SharedKey,
    is_solver: bool,
}

fn build_background_chat_routes() -> HashMap<PublicKey, Vec<BackgroundChatRoute>> {
    let mut map: HashMap<PublicKey, Vec<BackgroundChatRoute>> = HashMap::new();
    let Some(keys) = try_get_mostro_keys() else {
        return map;
    };
    for trade in trade_store::monitored_trades_for_daemon() {
        let Ok(tk) = keys.get_trade_key_for_trade(trade.trade_index, trade.privacy_mode) else {
            continue;
        };
        let my_pk = tk.public_key();
        if let Some(ref cp_hex) = trade.counterparty_pubkey
            && let Ok(cp_pk) = PublicKey::from_hex(cp_hex)
            && let Ok(shared) = SharedKey::derive(tk.secret_key(), &cp_pk)
            && let Ok((_, sign)) = shared.chat_keys()
        {
            let sign_pk = sign.public_key();
            map.entry(sign_pk).or_default().push(BackgroundChatRoute {
                order_id: trade.order_id.clone(),
                dispute_id: trade.dispute_id.clone(),
                daemon_pubkey: trade.daemon_pubkey.clone(),
                my_trade_pubkey: my_pk,
                sign_pubkey: sign_pk,
                allowed_signers: [my_pk, cp_pk],
                shared_key: shared,
                is_solver: false,
            });
        }
        if let Some(ref sp_hex) = trade.solver_pubkey
            && let Ok(sp_pk) = PublicKey::from_hex(sp_hex)
            && let Ok(shared) = SharedKey::derive(tk.secret_key(), &sp_pk)
            && let Ok((_, sign)) = shared.chat_keys()
        {
            let sign_pk = sign.public_key();
            map.entry(sign_pk).or_default().push(BackgroundChatRoute {
                order_id: trade.order_id.clone(),
                dispute_id: trade.dispute_id.clone(),
                daemon_pubkey: trade.daemon_pubkey.clone(),
                my_trade_pubkey: my_pk,
                sign_pubkey: sign_pk,
                allowed_signers: [my_pk, sp_pk],
                shared_key: shared,
                is_solver: true,
            });
        }
    }
    map
}

/// Pure decision (R9): may the session filter be built? Only with at least
/// one key to listen for AND at least one daemon relay to target.
pub(crate) fn session_filter_ready(has_keys: bool, has_relays: bool) -> bool {
    has_keys && has_relays
}

#[cfg(test)]
mod tests {
    use super::session_filter_ready;

    #[test]
    fn filter_requires_keys_and_relays() {
        assert!(session_filter_ready(true, true));
        assert!(!session_filter_ready(false, true));
        assert!(!session_filter_ready(true, false));
        assert!(!session_filter_ready(false, false));
    }
}
