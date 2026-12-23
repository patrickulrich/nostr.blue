//! Admin/solver dispute detail page.
//!
//! `/mostro/admin/dispute/:dispute_id` — solver workflow:
//! 1. Explicitly take/claim a dispute (no accidental auto-claim on page open).
//! 2. Receives `AdminTookDispute` with `SolverDisputeInfo`.
//! 3. Queries live daemon ground truth via `AdminOrderInfo` (`mostro-core 0.18.0`).
//! 4. Renders clearly labeled Buyer Chat & Seller Chat with E2E attachment decryption.
//! 5. Action buttons: Settle / Cancel with optional bond slash.

use crate::components::icons::{LockIcon, RefreshIcon};
use crate::components::mostro::admin::bond_slash_picker::BondSlashPicker;
use crate::components::mostro::admin::{ObserverChatPanel, SerberoTranscriptPanel};
use crate::components::{ChatFlavor, ClientInitializing, EncryptedChat};
use crate::hooks::use_mostro_chat_channel;
use crate::routes::mostro::header::MostroHeader;
use crate::routes::Route;
use crate::stores::mostro::chat_log::ChatHistory;
use crate::stores::mostro::{
    admin_keys, client as mostro_client, dispute_store, flow, node_config, parse_node_pubkey,
    solver_dms,
};
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use mostro_core::chat::SharedKey;
use mostro_core::prelude;
use nostr::prelude::*;
use std::time::Duration;

#[derive(Clone)]
struct MemoSharedKey {
    cache_key: String,
    shared: SharedKey,
}

impl PartialEq for MemoSharedKey {
    fn eq(&self, other: &Self) -> bool {
        self.cache_key == other.cache_key
    }
}

#[component]
pub fn MostroAdminDisputeDetail(dispute_id: String) -> Element {
    let nav = navigator();
    let client_initialized = *crate::stores::nostr_client::CLIENT_INITIALIZED.read();

    // All hooks MUST run unconditionally above any early return (Rules of Hooks).
    use_effect(move || {
        admin_keys::init();
        solver_dms::init_from_cache();
    });

    let mut solver_info: Signal<Option<prelude::SolverDisputeInfo>> =
        use_signal(|| solver_dms::get_solver_dispute_info(&dispute_id));
    let mut live_order_info: Signal<Option<prelude::OrderInfo>> = use_signal(|| None);
    let mut order_info_busy: Signal<bool> = use_signal(|| false);
    let mut manual_order_id_input: Signal<String> = use_signal(String::new);
    let mut taking: Signal<bool> = use_signal(|| false);
    let mut error: Signal<Option<String>> = use_signal(|| None);
    let mut show_slash_picker: Signal<Option<bool>> = use_signal(|| None);
    let mut action_busy: Signal<bool> = use_signal(|| false);
    let mut pending_req_id: Signal<Option<u64>> = use_signal(|| None);
    let mut auto_queried_order: Signal<Option<uuid::Uuid>> = use_signal(|| None);

    // Reset page-local state & rehydrate persisted solver info when navigating between disputes.
    let mut last_dispute_id = use_signal(|| dispute_id.clone());
    use_effect(use_reactive!(|dispute_id| {
        if *last_dispute_id.peek() != dispute_id {
            last_dispute_id.set(dispute_id.clone());
            solver_info.set(solver_dms::get_solver_dispute_info(&dispute_id));
            live_order_info.set(None);
            auto_queried_order.set(None);
            error.set(None);
            taking.set(false);
            action_busy.set(false);
            order_info_busy.set(false);
            pending_req_id.set(None);
            show_slash_picker.set(None);
        }
    }));

    // Keep local `solver_info` hydrated reactively when `dispute_id` or `SOLVER_DISPUTE_INFO_MAP` changes.
    use_effect(use_reactive!(|dispute_id| {
        let cached = solver_dms::get_solver_dispute_info(&dispute_id);
        if solver_info.peek().is_none()
            && let Some(info) = cached
        {
            solver_info.set(Some(info));
        }
    }));

    let admin = admin_keys::try_get();
    let node = node_config::try_get();
    let node_pk_res = node
        .as_ref()
        .map(|n| parse_node_pubkey(&n.pubkey));
    let node_relays: Vec<String> = node
        .as_ref()
        .map(|n| n.relays.clone())
        .unwrap_or_default();

    let info_snapshot = solver_info.read().clone();
    let admin_keys_opt = admin.as_ref().map(|a| a.keys.clone());
    let admin_pubkey_hex = admin_keys_opt
        .as_ref()
        .map(|k| k.public_key().to_hex())
        .unwrap_or_default();

    // Memoize ECDH shared-key derivation so we don't recompute secp256k1 on every render.
    let buyer_pk_hex = info_snapshot
        .as_ref()
        .and_then(|s| s.buyer_pubkey.clone());
    let seller_pk_hex = info_snapshot
        .as_ref()
        .and_then(|s| s.seller_pubkey.clone());

    let buyer_shared = {
        let admin_keys_opt = admin_keys_opt.clone();
        let buyer_pk_hex = buyer_pk_hex.clone();
        use_memo(use_reactive!(|(admin_keys_opt, buyer_pk_hex)| {
            let keys = admin_keys_opt?;
            let pk_hex = buyer_pk_hex?;
            let cp = PublicKey::from_hex(&pk_hex).ok()?;
            let shared = SharedKey::derive(keys.secret_key(), &cp).ok()?;
            Some(MemoSharedKey {
                cache_key: format!("{}:{pk_hex}", keys.public_key().to_hex()),
                shared,
            })
        }))
    };

    let seller_shared = {
        let admin_keys_opt = admin_keys_opt.clone();
        let seller_pk_hex = seller_pk_hex.clone();
        use_memo(use_reactive!(|(admin_keys_opt, seller_pk_hex)| {
            let keys = admin_keys_opt?;
            let pk_hex = seller_pk_hex?;
            let cp = PublicKey::from_hex(&pk_hex).ok()?;
            let shared = SharedKey::derive(keys.secret_key(), &cp).ok()?;
            Some(MemoSharedKey {
                cache_key: format!("{}:{pk_hex}", keys.public_key().to_hex()),
                shared,
            })
        }))
    };

    let buyer_shared_val = buyer_shared.read().as_ref().map(|m| m.shared.clone());
    let seller_shared_val = seller_shared.read().as_ref().map(|m| m.shared.clone());

    let buyer_chat = use_mostro_chat_channel(
        admin_keys_opt.clone(),
        buyer_shared_val.clone(),
        buyer_pk_hex.clone(),
        admin_pubkey_hex.clone(),
        node_relays.clone(),
        ChatHistory::Dispute(Some(format!("solver-buyer-{dispute_id}"))),
        false,
    );
    let seller_chat = use_mostro_chat_channel(
        admin_keys_opt.clone(),
        seller_shared_val.clone(),
        seller_pk_hex.clone(),
        admin_pubkey_hex.clone(),
        node_relays.clone(),
        ChatHistory::Dispute(Some(format!("solver-seller-{dispute_id}"))),
        false,
    );

    // Targeted live subscription on the daemon's own relays for admin responses
    // (AdminTookDispute, AdminOrderInfo, AdminSettled, AdminCanceled, PaymentFailed, CantDo).
    {
        let admin_pk_parsed = if client_initialized {
            admin_keys_opt.as_ref().map(|k| k.public_key())
        } else {
            None
        };
        let filter: Option<nostr::filter::Filter> =
            admin_pk_parsed.map(|pk| mostro_client::active_trade_filter(&[pk]));
        let keys_for_cb = admin_keys_opt.clone();
        let current_did_for_cb = dispute_id.clone();
        let daemon_pk_for_cb = node_pk_res
            .as_ref()
            .and_then(|r| r.as_ref().ok().copied());
        crate::hooks::use_relay_subscription_to(
            filter,
            None,
            node_relays.clone(),
            move |event: &nostr::event::Event| {
                let Some(keys) = keys_for_cb.clone() else {
                    return;
                };
                let event = event.clone();
                let current_did = current_did_for_cb.clone();
                let daemon_pk_opt = daemon_pk_for_cb;
                spawn(async move {
                    if crate::stores::mostro::dedup::is_seen(&event.id) {
                        return;
                    }
                    let Ok(Some(u)) = mostro_client::unwrap_mostro_response(&event, &keys).await
                    else {
                        return;
                    };
                    // Mark seen ONLY AFTER signature/decryption succeeds (post-verify dedup).
                    crate::stores::mostro::dedup::mark_seen(event.id);
                    // When admin key == daemon key (self-hosted admin), skip our own
                    // outbound signed v2 request DMs (matching `admin_protocol_dms.rs:161`).
                    if daemon_pk_opt.is_some_and(|dpk| dpk == keys.public_key()) {
                        let req_action = u.message.inner_action();
                        if matches!(
                            req_action,
                            Some(
                                prelude::Action::AdminTakeDispute
                                    | prelude::Action::AdminSettle
                                    | prelude::Action::AdminCancel
                                    | prelude::Action::AdminOrderInfo
                            )
                        ) {
                            return;
                        }
                    }
                    let inner = u.message.get_inner_message_kind();
                    let action = u.message.inner_action().unwrap_or(prelude::Action::CantDo);
                    let payload = inner.payload.clone();
                    let current_order_id = solver_info.peek().as_ref().map(|i| i.id);
                    let matches_current_req = inner.request_id.is_some()
                        && inner.request_id == *pending_req_id.peek();
                    let matches_current_id = inner.id.is_some_and(|id| {
                        id.to_string().eq_ignore_ascii_case(&current_did)
                            || current_order_id == Some(id)
                    });
                    match action {
                        prelude::Action::AdminTookDispute => {
                            if let Some(prelude::Payload::Dispute(did_uuid, Some(info))) = payload {
                                let did_str = did_uuid.to_string();
                                solver_dms::save_solver_dispute_info(did_str.clone(), info.clone());
                                if did_str.eq_ignore_ascii_case(&current_did) {
                                    *solver_info.write() = Some(info);
                                    *taking.write() = false;
                                    *pending_req_id.write() = None;
                                    *error.write() = None;
                                    let toast = consume_toast();
                                    toast.info(
                                        "Dispute taken".into(),
                                        ToastOptions::new().duration(Duration::from_secs(3)),
                                    );
                                }
                            }
                        }
                        prelude::Action::AdminOrderInfo => {
                            if let Some(prelude::Payload::OrderInfo(info)) = payload
                                && (matches_current_req
                                    || current_order_id.is_none()
                                    || current_order_id == Some(info.id))
                            {
                                *live_order_info.write() = Some(info);
                                *order_info_busy.write() = false;
                                *pending_req_id.write() = None;
                                *error.write() = None;
                                let toast = consume_toast();
                                toast.info(
                                    "Live order state refreshed".into(),
                                    ToastOptions::new().duration(Duration::from_secs(2)),
                                );
                            }
                        }
                        prelude::Action::AdminSettled | prelude::Action::AdminCanceled => {
                            if matches_current_req || matches_current_id {
                                let label = if action == prelude::Action::AdminSettled {
                                    "Settled"
                                } else {
                                    "Canceled"
                                };
                                let toast = consume_toast();
                                toast.info(
                                    format!("Dispute {label}"),
                                    ToastOptions::new().duration(Duration::from_secs(5)),
                                );
                                *action_busy.write() = false;
                                *pending_req_id.write() = None;
                            }
                        }
                        prelude::Action::CooperativeCancelAccepted | prelude::Action::Released => {
                            if matches_current_id {
                                if action == prelude::Action::Released {
                                    dispute_store::mark_auto_closed_by_release(&current_did);
                                } else {
                                    dispute_store::mark_auto_closed_by_cancel(&current_did);
                                }
                                let toast = consume_toast();
                                toast.info(
                                    "Dispute closed by parties".into(),
                                    ToastOptions::new()
                                        .description(
                                            "The trade parties resolved or cooperatively canceled this order."
                                                .to_string(),
                                        )
                                        .duration(Duration::from_secs(5)),
                                );
                                *action_busy.write() = false;
                            }
                        }
                        prelude::Action::PaymentFailed => {
                            if (matches_current_req || matches_current_id)
                                && let Some(prelude::Payload::PaymentFailed(info)) = &payload
                            {
                                let guidance = info
                                    .reason
                                    .as_ref()
                                    .map(|r| mostro_client::payment_failed_reason_guidance(*r))
                                    .unwrap_or("Daemon will retry automatically.");
                                let toast = consume_toast();
                                toast.warning(
                                    "Payout failed".into(),
                                    ToastOptions::new()
                                        .description(format!(
                                            "Buyer invoice payment failed (attempt {}, retry in {}s). {guidance}",
                                            info.payment_attempts,
                                            info.payment_retries_interval
                                        ))
                                        .duration(Duration::from_secs(8)),
                                );
                            }
                        }
                        prelude::Action::CantDo
                            if matches_current_req
                                || matches_current_id
                                || inner.id.is_none() =>
                        {
                            if let Some(prelude::Payload::CantDo(Some(reason))) = payload {
                                *error.write() =
                                    Some(crate::stores::mostro::cant_do_message(&reason));
                            }
                            *taking.write() = false;
                            *action_busy.write() = false;
                            *order_info_busy.write() = false;
                            *pending_req_id.write() = None;
                        }
                        _ => {}
                    }
                });
            },
        );
    }

    // Auto-query live daemon ground truth (`Action::AdminOrderInfo`) once when
    // `solver_info` is available so the solver immediately sees live escrow & bond state.
    {
        let order_uuid_opt = info_snapshot.as_ref().map(|s| s.id);
        let keys_opt = admin_keys_opt.clone();
        let node_opt = node.clone();
        let node_pk_opt = node_pk_res
            .as_ref()
            .and_then(|r| r.as_ref().ok().copied());
        use_effect(use_reactive!(|(client_initialized, order_uuid_opt)| {
            if !client_initialized {
                return;
            }
            let Some(order_uuid) = order_uuid_opt else {
                return;
            };
            if *auto_queried_order.peek() == Some(order_uuid) || live_order_info.peek().is_some() {
                return;
            }
            let (Some(keys), Some(node), Some(node_pk)) =
                (keys_opt.clone(), node_opt.clone(), node_pk_opt)
            else {
                return;
            };
            auto_queried_order.set(Some(order_uuid));
            order_info_busy.set(true);
            spawn(async move {
                mostro_client::ensure_node_relays_connected().await;
                let message = flow::admin_order_info(order_uuid);
                let req_id = message.get_inner_message_kind().request_id;
                pending_req_id.set(req_id);
                let pow = mostro_client::resolve_effective_pow_for_action(
                    &node,
                    node_pk,
                    &prelude::Action::AdminOrderInfo,
                )
                .await;
                if mostro_client::send_mostro_message(
                    &message,
                    &keys,
                    &keys,
                    node_pk,
                    &node.relays,
                    pow,
                )
                .await
                .is_err()
                {
                    order_info_busy.set(false);
                    return;
                }
                crate::platform::timer::sleep(Duration::from_secs(12)).await;
                if *order_info_busy.peek() && *pending_req_id.peek() == req_id {
                    order_info_busy.set(false);
                }
            });
        }));
    }

    if !client_initialized {
        return rsx! {
            div { class: "min-h-screen bg-background pb-24",
                MostroHeader {
                    back_to: Some(Route::MostroAdminDisputes {}),
                    title: Some("Dispute Resolution".to_string()),
                }
                div { class: "max-w-4xl mx-auto px-4 py-6", ClientInitializing {} }
            }
        };
    }

    let Some(admin) = admin else {
        return rsx! {
            div { class: "min-h-screen bg-background pb-24",
                MostroHeader {
                    back_to: Some(Route::MostroAdminDisputes {}),
                    title: Some("Dispute Resolution".to_string()),
                }
                div { class: "max-w-3xl mx-auto px-4 py-12",
                    div { class: "p-8 rounded-2xl border border-border bg-card text-center space-y-4",
                        div { class: "w-14 h-14 mx-auto rounded-full nb-orb-surface flex items-center justify-center text-primary",
                            LockIcon { class: "w-6 h-6".to_string() }
                        }
                        h3 { class: "text-lg font-semibold", "Solver keys not loaded" }
                        p { class: "text-sm text-muted-foreground",
                            "Load your solver key in Settings → Mostro to view or mediate disputes."
                        }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 bg-primary text-primary-foreground rounded-xl text-sm font-medium cursor-pointer",
                            onclick: move |_| { let _ = nav.push(Route::SettingsMostro {}); },
                            "Go to Mostro Settings"
                        }
                    }
                }
            }
        };
    };

    let Some(node) = node else {
        return rsx! { div { class: "p-8 text-center text-muted-foreground", "Daemon not configured." } };
    };
    let node_pk = match node_pk_res {
        Some(Ok(p)) => p,
        Some(Err(e)) => return rsx! { div { class: "p-8 text-center text-red-500", "{e}" } },
        None => return rsx! { div { class: "p-8 text-center text-muted-foreground", "Daemon not configured." } },
    };

    let existing_dispute = dispute_store::find_by_id(&dispute_id);
    let dispute_is_closed = existing_dispute.as_ref().is_some_and(|d| {
        matches!(
            d.status,
            dispute_store::DisputeStatus::Settled
                | dispute_store::DisputeStatus::SellerRefunded
                | dispute_store::DisputeStatus::Released
                | dispute_store::DisputeStatus::CooperativelyCanceled
        )
    });

    // Explicit Take Dispute action (never fires automatically on mount), with 15s timeout guard.
    let on_take_dispute = {
        let keys = admin.keys.clone();
        let did = dispute_id.clone();
        let node = node.clone();
        move |_| {
            if *taking.read() || dispute_is_closed {
                return;
            }
            *taking.write() = true;
            *error.write() = None;
            let keys = keys.clone();
            let did = did.clone();
            let node = node.clone();
            spawn(async move {
                mostro_client::ensure_node_relays_connected().await;
                let dispute_uuid = match uuid::Uuid::parse_str(&did) {
                    Ok(u) => u,
                    Err(e) => {
                        *error.write() = Some(format!("Invalid dispute ID: {e}"));
                        *taking.write() = false;
                        return;
                    }
                };
                let req_id = flow::next_request_id();
                *pending_req_id.write() = Some(req_id);
                let message = prelude::Message::new_dispute(
                    Some(dispute_uuid),
                    Some(req_id),
                    None,
                    prelude::Action::AdminTakeDispute,
                    None,
                );
                let pow = mostro_client::resolve_effective_pow_for_action(
                    &node,
                    node_pk,
                    &prelude::Action::AdminTakeDispute,
                )
                .await;
                if let Err(e) = mostro_client::send_mostro_message(
                    &message,
                    &keys,
                    &keys,
                    node_pk,
                    &node.relays,
                    pow,
                )
                .await
                {
                    *error.write() = Some(format!("Failed to take dispute: {e}"));
                    *taking.write() = false;
                    *pending_req_id.write() = None;
                    return;
                }
                crate::platform::timer::sleep(Duration::from_secs(15)).await;
                if *taking.peek() && *pending_req_id.peek() == Some(req_id) {
                    *taking.write() = false;
                    *pending_req_id.write() = None;
                    *error.write() = Some(
                        "Timed out waiting for daemon confirmation to take dispute (15s).".to_string(),
                    );
                }
            });
        }
    };

    // Query live daemon ground truth via `Action::AdminOrderInfo` (with 15s timeout guard).
    let on_refresh_order_info = {
        let keys = admin.keys.clone();
        let node = node.clone();
        move |target_order_id: Option<uuid::Uuid>| {
            let order_uuid = target_order_id.or_else(|| {
                let raw = manual_order_id_input.read().trim().to_string();
                uuid::Uuid::parse_str(&raw).ok()
            });
            let Some(order_uuid) = order_uuid else {
                *error.write() = Some("Enter a valid order UUID to query live order state.".to_string());
                return;
            };
            *order_info_busy.write() = true;
            *error.write() = None;
            let keys = keys.clone();
            let node = node.clone();
            spawn(async move {
                mostro_client::ensure_node_relays_connected().await;
                let message = flow::admin_order_info(order_uuid);
                let req_id = message.get_inner_message_kind().request_id;
                *pending_req_id.write() = req_id;
                let pow = mostro_client::resolve_effective_pow_for_action(
                    &node,
                    node_pk,
                    &prelude::Action::AdminOrderInfo,
                )
                .await;
                if let Err(e) = mostro_client::send_mostro_message(
                    &message,
                    &keys,
                    &keys,
                    node_pk,
                    &node.relays,
                    pow,
                )
                .await
                {
                    *error.write() = Some(format!("Failed to query order info: {e}"));
                    *order_info_busy.write() = false;
                    *pending_req_id.write() = None;
                    return;
                }
                crate::platform::timer::sleep(Duration::from_secs(15)).await;
                if *order_info_busy.peek() && *pending_req_id.peek() == req_id {
                    *order_info_busy.write() = false;
                    *pending_req_id.write() = None;
                    *error.write() = Some(
                        "Timed out waiting for live order state from daemon (15s).".to_string(),
                    );
                }
            });
        }
    };

    let on_settle = move |_| {
        *show_slash_picker.write() = Some(true);
    };
    let on_cancel = move |_| {
        *show_slash_picker.write() = Some(false);
    };

    let on_slash_confirm = {
        let admin_keys_clone = admin.keys.clone();
        let node_clone = node.clone();
        move |(slash_seller, slash_buyer): (bool, bool)| {
            let is_settle = show_slash_picker.read().unwrap_or(true);
            *show_slash_picker.write() = None;
            // Per `mostro/src/app/admin_settle.rs:49` and `admin_cancel.rs:70`,
            // the daemon calls `get_order(&msg, pool)` expecting the ORDER UUID
            // (`solver_info.id`), NOT the dispute UUID!
            let Some(order_uuid) = solver_info.read().as_ref().map(|i| i.id) else {
                *error.write() = Some(
                    "Order ID unavailable — take the dispute or refresh live order state first."
                        .to_string(),
                );
                return;
            };
            *action_busy.write() = true;
            let keys = admin_keys_clone.clone();
            let node_relays = node_clone.relays.clone();
            let node_for_pow = node_clone.clone();
            spawn(async move {
                mostro_client::ensure_node_relays_connected().await;
                let payload = if slash_seller || slash_buyer {
                    Some(prelude::Payload::BondResolution(prelude::BondResolution {
                        slash_seller,
                        slash_buyer,
                    }))
                } else {
                    None
                };
                let action = if is_settle {
                    prelude::Action::AdminSettle
                } else {
                    prelude::Action::AdminCancel
                };
                let req_id = flow::next_request_id();
                *pending_req_id.write() = Some(req_id);
                let message = prelude::Message::new_dispute(
                    Some(order_uuid),
                    Some(req_id),
                    None,
                    action.clone(),
                    payload,
                );
                let pow = mostro_client::resolve_effective_pow_for_action(
                    &node_for_pow,
                    node_pk,
                    &action,
                )
                .await;
                if let Err(e) = mostro_client::send_mostro_message(
                    &message,
                    &keys,
                    &keys,
                    node_pk,
                    &node_relays,
                    pow,
                )
                .await
                {
                    *error.write() = Some(format!("Send failed: {e}"));
                    *action_busy.write() = false;
                    *pending_req_id.write() = None;
                    return;
                }
                crate::platform::timer::sleep(Duration::from_secs(15)).await;
                if *action_busy.peek() && *pending_req_id.peek() == Some(req_id) {
                    *action_busy.write() = false;
                    *pending_req_id.write() = None;
                    *error.write() = Some(
                        "Timed out waiting for daemon settlement/cancellation confirmation (15s)."
                            .to_string(),
                    );
                }
            });
        }
    };

    let info = solver_info.read().clone();
    let order_info = live_order_info.read().clone();
    let buyer_key_hex = buyer_shared_val.as_ref().map(|sk| sk.to_hex());
    let seller_key_hex = seller_shared_val.as_ref().map(|sk| sk.to_hex());

    let short_did = if dispute_id.len() > 14 {
        format!(
            "{}…{}",
            &dispute_id[..8],
            &dispute_id[dispute_id.len() - 4..]
        )
    } else {
        dispute_id.clone()
    };
    let header_status_extra = existing_dispute.as_ref().map(|d| {
        let label = d.status.label();
        rsx! {
            span { class: "text-xs font-medium px-2.5 py-1 rounded-full bg-muted text-foreground border border-border",
                "{label}"
            }
        }
    });
    let live_bond_summary: Option<Vec<String>> = order_info.as_ref().map(|oi| {
        let mut lines = vec![format!(
            "Order status: {} · {} sats ({} {})",
            oi.status, oi.amount, oi.fiat_amount, oi.fiat_code
        )];
        if let Some(ref hi) = oi.hold_invoice {
            lines.push(format!("Hold invoice: {:?}", hi.state));
        }
        if let Some(ref ce) = oi.cashu_escrow {
            lines.push(format!(
                "Cashu escrow: {}",
                if ce.locked_at.is_some() { "Locked" } else { "Unlocked" }
            ));
        }
        for bond in &oi.bonds {
            lines.push(format!(
                "{:?} bond ({:?}): {} sats — {:?}",
                bond.role, bond.kind, bond.amount, bond.state
            ));
        }
        lines
    });

    rsx! {
        div { class: "min-h-screen bg-background pb-24",
            MostroHeader {
                back_to: Some(Route::MostroAdminDisputes {}),
                title: Some("Dispute Resolution".to_string()),
                subtitle: Some(short_did),
                right_extra: header_status_extra,
            }

            div { class: "max-w-5xl mx-auto px-3 sm:px-4 py-4 space-y-4",

            if let Some(ref err) = *error.read() {
                div { class: "p-3.5 bg-red-500/10 border border-red-500/25 rounded-2xl",
                    p { class: "text-sm text-red-500", "{err}" }
                }
            }

            SerberoTranscriptPanel { dispute_id: dispute_id.clone() }

            // Explicit Take Dispute card (when solver hasn't claimed/loaded details yet)
            if info.is_none() {
                div { class: "p-5 bg-card border border-border rounded-2xl space-y-3",
                    h2 { class: "text-base font-semibold", "Claim or Inspect Dispute" }
                    p { class: "text-sm text-muted-foreground",
                        "Taking a dispute assigns it to your solver key and asks the daemon for buyer/seller chat keys and order details."
                    }
                    div { class: "flex items-center gap-2 flex-wrap",
                        button {
                            class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg text-sm font-medium disabled:opacity-50",
                            disabled: *taking.read() || dispute_is_closed,
                            onclick: on_take_dispute,
                            if dispute_is_closed {
                                "Dispute Already Closed"
                            } else if *taking.read() {
                                "Claiming Dispute…"
                            } else if existing_dispute.as_ref().is_some_and(|d| d.status == dispute_store::DisputeStatus::InProgress) {
                                "Take Over Dispute"
                            } else {
                                "Take Dispute"
                            }
                        }
                    }
                    div { class: "pt-3 border-t border-border/60 space-y-2",
                        p { class: "text-xs font-medium text-muted-foreground",
                            "Or inspect live daemon order state by Order UUID without claiming:"
                        }
                        div { class: "flex gap-2",
                            input {
                                class: "flex-1 px-3 py-1.5 border border-border rounded-lg bg-background text-xs font-mono",
                                r#type: "text",
                                placeholder: "Order UUID (optional)",
                                value: "{manual_order_id_input}",
                                oninput: move |e| manual_order_id_input.set(e.value()),
                            }
                            button {
                                class: "px-3 py-1.5 border border-border rounded-lg text-xs font-medium hover:bg-accent disabled:opacity-50",
                                disabled: *order_info_busy.read() || manual_order_id_input.read().trim().is_empty(),
                                onclick: {
                                    let mut on_refresh = on_refresh_order_info.clone();
                                    move |_| on_refresh(None)
                                },
                                if *order_info_busy.read() { "Querying…" } else { "Inspect Order" }
                            }
                        }
                    }
                }
            }

            if let Some(ref s) = info {
                div { class: "p-4 sm:p-5 bg-card border border-border rounded-2xl space-y-3",
                    div { class: "flex items-center justify-between gap-2 flex-wrap",
                        h3 { class: "text-sm font-semibold", "Dispute Order Details" }
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 border border-border rounded-xl text-xs font-medium hover:bg-accent disabled:opacity-50 cursor-pointer",
                            disabled: *order_info_busy.read(),
                            onclick: {
                                let mut on_refresh = on_refresh_order_info.clone();
                                let order_uuid = s.id;
                                move |_| on_refresh(Some(order_uuid))
                            },
                            RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                            if *order_info_busy.read() { "Refreshing…" } else { "Refresh Live Order State" }
                        }
                    }
                    div { class: "grid grid-cols-2 sm:grid-cols-3 gap-2 text-sm tabular-nums",
                        div { span { class: "text-muted-foreground", "Order: " } span { class: "font-mono text-xs", "{s.id}" } }
                        div { span { class: "text-muted-foreground", "Kind: " } span { class: "font-medium", "{s.kind}" } }
                        div { span { class: "text-muted-foreground", "Amount: " } span { class: "font-medium", "{s.amount} sats" } }
                        div { span { class: "text-muted-foreground", "Fiat: " } span { class: "font-medium", "{s.fiat_amount}" } }
                        div { span { class: "text-muted-foreground", "Premium: " } span { class: "font-medium", "{s.premium}%" } }
                        div { span { class: "text-muted-foreground", "Payment: " } span { class: "font-medium", "{s.payment_method}" } }
                    }
                    if let Some(ref bp) = s.buyer_pubkey {
                        div { class: "text-xs break-all", span { class: "text-muted-foreground", "Buyer pubkey: " } span { class: "font-mono", "{bp}" } }
                    }
                    if let Some(ref sp) = s.seller_pubkey {
                        div { class: "text-xs break-all", span { class: "text-muted-foreground", "Seller pubkey: " } span { class: "font-mono", "{sp}" } }
                    }
                    if let Some(ref hash) = s.hash {
                        div { class: "text-xs break-all", span { class: "text-muted-foreground", "Hold hash: " } span { class: "font-mono", "{hash}" } }
                    }
                }

                if dispute_is_closed {
                    div { class: "p-3 rounded-lg bg-muted/50 border border-border text-xs text-muted-foreground",
                        "This dispute is already closed — settlement and cancellation actions are disabled."
                    }
                } else if !*action_busy.read() {
                    div { class: "flex gap-2",
                        button {
                            class: "flex-1 px-4 py-2 bg-green-600 hover:bg-green-700 text-white rounded-lg text-sm font-medium transition",
                            onclick: on_settle,
                            "Settle (Pay Buyer)"
                        }
                        button {
                            class: "flex-1 px-4 py-2 bg-red-600 hover:bg-red-700 text-white rounded-lg text-sm font-medium transition",
                            onclick: on_cancel,
                            "Cancel (Refund Seller)"
                        }
                    }
                } else {
                    div { class: "flex justify-center py-2",
                        span { class: "inline-block w-4 h-4 border-2 border-current border-t-transparent rounded-full animate-spin text-muted-foreground" }
                    }
                }
            }

            // Live ground-truth `OrderInfo` card from `Action::AdminOrderInfo`
            if let Some(ref oi) = order_info {
                div { class: "p-4 sm:p-5 bg-card border border-primary/30 rounded-2xl space-y-3",
                    div { class: "flex items-center justify-between gap-2",
                        h3 { class: "text-sm font-semibold", "Live Daemon Order State" }
                        span { class: "text-xs font-mono px-2 py-0.5 rounded bg-primary/10 text-primary",
                            "{oi.status}"
                        }
                    }
                    div { class: "grid grid-cols-2 sm:grid-cols-3 gap-2 text-xs tabular-nums",
                        div { span { class: "text-muted-foreground", "Amount: " } span { class: "font-medium", "{oi.amount} sats" } }
                        div { span { class: "text-muted-foreground", "Fee: " } span { class: "font-medium", "{oi.fee} sats (routing {oi.routing_fee})" } }
                        div { span { class: "text-muted-foreground", "Fiat: " } span { class: "font-medium", "{oi.fiat_amount} {oi.fiat_code}" } }
                        div {
                            span { class: "text-muted-foreground", "Hold invoice: " }
                            span { class: "font-medium",
                                match &oi.hold_invoice {
                                    Some(hi) => format!("{:?}", hi.state),
                                    None => "None".to_string(),
                                }
                            }
                        }
                        div {
                            span { class: "text-muted-foreground", "Payout: " }
                            span { class: "font-medium",
                                match &oi.payout {
                                    Some(p) => match p.failure_reason {
                                        Some(r) => format!("{:?} ({:?})", p.state, r),
                                        None => format!("{:?}", p.state),
                                    },
                                    None => if oi.failed_payment {
                                        format!("Failed ({} attempts)", oi.payment_attempts)
                                    } else {
                                        "None".to_string()
                                    },
                                }
                            }
                        }
                        if let Some(ref ce) = oi.cashu_escrow {
                            div {
                                span { class: "text-muted-foreground", "Cashu escrow: " }
                                span { class: "font-medium",
                                    if ce.locked_at.is_some() { "Locked" } else { "Unlocked" }
                                }
                            }
                        }
                    }
                    if !oi.bonds.is_empty() {
                        div { class: "pt-2 border-t border-border/60 space-y-1",
                            p { class: "text-xs font-semibold text-muted-foreground uppercase", "Bonds" }
                            for bond in &oi.bonds {
                                div { class: "flex items-center justify-between text-xs tabular-nums",
                                    span { class: "font-medium", "{bond.role:?} ({bond.kind:?})" }
                                    span { "{bond.amount} sats — {bond.state:?}" }
                                }
                            }
                        }
                    }
                }
            }

            // Side-by-side Buyer & Seller encrypted chats on desktop
            if info.is_some() {
                div { class: "grid grid-cols-1 lg:grid-cols-2 gap-4",
                    if buyer_shared_val.is_some() {
                        EncryptedChat {
                            flavor: ChatFlavor::Dispute,
                            title_override: Some("Buyer Chat".to_string()),
                            header_badge: Some("E2E Encrypted".to_string()),
                            messages: buyer_chat.messages.read().clone(),
                            locked: false,
                            on_send: buyer_chat.send,
                            on_upload_file: buyer_chat.upload_file,
                            shared_key_hex: buyer_key_hex,
                            uploading: *buyer_chat.uploading.read(),
                            upload_error: buyer_chat.upload_error.read().clone(),
                        }
                    }
                    if seller_shared_val.is_some() {
                        EncryptedChat {
                            flavor: ChatFlavor::Dispute,
                            title_override: Some("Seller Chat".to_string()),
                            header_badge: Some("E2E Encrypted".to_string()),
                            messages: seller_chat.messages.read().clone(),
                            locked: false,
                            on_send: seller_chat.send,
                            on_upload_file: seller_chat.upload_file,
                            shared_key_hex: seller_key_hex,
                            uploading: *seller_chat.uploading.read(),
                            upload_error: seller_chat.upload_error.read().clone(),
                        }
                    }
                }
            }

            // Phase 12.4: Read-only Scruple On-Chain Verifier for XSL disputes
            {
                let is_xsl_dispute = order_info
                    .as_ref()
                    .is_some_and(|oi| nostrblue_mostro::scruple::is_scruple_currency(&oi.fiat_code))
                    || info.as_ref().is_some_and(|s| {
                        s.payment_method.to_ascii_lowercase().contains("scruple")
                    });
                if is_xsl_dispute {
                    let expected_xsl = order_info
                        .as_ref()
                        .map(|oi| oi.fiat_amount.max(0) as u64)
                        .or_else(|| info.as_ref().map(|s| s.fiat_amount.max(0) as u64))
                        .unwrap_or(0);
                    let buyer_msgs = buyer_chat.messages.read();
                    let seller_msgs = seller_chat.messages.read();
                    let all_texts: Vec<&str> = buyer_msgs
                        .iter()
                        .chain(seller_msgs.iter())
                        .map(|m| m.content.as_str())
                        .collect();
                    let hints = nostrblue_mostro::scruple::extract_scruple_chat_hints(&all_texts);
                    let detected_addresses: Vec<String> =
                        hints.addresses.into_iter().map(|a| a.bech32m).collect();
                    rsx! {
                        crate::components::mostro::scruple_settlement_panel::ScrupleSolverVerifier {
                            expected_xsl,
                            detected_addresses,
                            detected_txids: hints.txids,
                        }
                    }
                } else {
                    rsx! {}
                }
            }

            // Phase 10.5: Shared-Key Chat Observer Mode (auto-detects keys shared in buyer/seller chat)
            {
                let mut detected_keys: Vec<(String, String)> = Vec::new();
                for msg in buyer_chat.messages.read().iter() {
                    if let Some(k) = nostrblue_mostro::observer::extract_observer_shared_key(&msg.content)
                        && !detected_keys.iter().any(|(_, existing)| existing == &k)
                    {
                        detected_keys.push(("Buyer".to_string(), k));
                    }
                }
                for msg in seller_chat.messages.read().iter() {
                    if let Some(k) = nostrblue_mostro::observer::extract_observer_shared_key(&msg.content)
                        && !detected_keys.iter().any(|(_, existing)| existing == &k)
                    {
                        detected_keys.push(("Seller".to_string(), k));
                    }
                }
                rsx! {
                    ObserverChatPanel {
                        dispute_id: dispute_id.clone(),
                        buyer_pubkey: buyer_pk_hex.clone(),
                        seller_pubkey: seller_pk_hex.clone(),
                        relays: node_relays.clone(),
                        detected_keys,
                    }
                }
            }
            }
        }

        if let Some(is_settle) = *show_slash_picker.read() {
            BondSlashPicker {
                show: true,
                is_settle: is_settle,
                live_summary: live_bond_summary,
                on_confirm: on_slash_confirm,
                on_cancel: move |_| *show_slash_picker.write() = None,
            }
        }
    }
}
