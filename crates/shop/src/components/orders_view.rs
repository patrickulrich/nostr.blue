//! Shared Unified Orders Workbench Primitives (`orders_view.rs`).
//!
//! Provides:
//! - `use_shop_orders(OrderSide)` gated cleanly on `CLIENT_INITIALIZED` + `HAS_SIGNER` + `USER_RELAYS_APPLIED`
//! - `OrderListRow`: O(1) active-selection row using Dioxus 0.7 `use_set_compare_equal`
//! - `OrderTimelineView`: Chronological Kind-16/17 timeline with causal `reopens` markers
//! - `OrderInlineChatPanel`: Inline encrypted Kind-16 `["type","message"]` chat isolated from `/dms`
//! - `OrderPickupQrCard`: Event Market Pickup Claim Code (`XXXX-XXXX-XXXX`) + preimage QR modal
//! - `OrderDigitalDeliveryCard`: Sanitized `http(s)` download link, license key, and SHA-256 hash

use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{
    AlertTriangleIcon, CheckCircleIcon, CheckIcon, ClockIcon, DownloadIcon, LockIcon,
    MessageCircleIcon, QrCodeIcon, SendIcon, ShieldIcon, XIcon,
};
use crate::components::modal::{DialogDescription, DialogTitle, ModalSize};
use crate::components::shop::OrderStatusBadge;
use crate::components::{CopyButton, Modal, QrCodeSvg};
use crate::stores::shop_store::{
    self, ensure_orders_loaded, fetch_my_orders, fetch_seller_orders, listen_for_order_updates,
    ReturnRequestResolution,
};
use crate::stores::{auth_store, profiles};
use crate::utils::format::{format_npub_short, truncate_id};
use crate::utils::nip99::{
    extract_product_name_from_coordinate, OrderFlowKind, OrderMessageKind, OrderStatus,
    OrderTimelineEntry, ShippingStatus, ShopOrder,
};
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr_plural;

/// Whose orders a workbench displays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrderSide {
    Buyer,
    Seller,
}

/// A side's orders, as loaded.
#[derive(Clone, Copy)]
pub struct ShopOrders {
    pub orders: Signal<Vec<ShopOrder>>,
    pub loading: Signal<bool>,
    pub error: Signal<Option<String>>,
    pub reload: Callback<()>,
}

/// The orders of `side`, for the signed-in account.
pub fn use_shop_orders(side: OrderSide) -> ShopOrders {
    let orders = use_signal(Vec::<ShopOrder>::new);
    let loading = use_signal(|| true);
    let error = use_signal(|| None::<String>);
    let reload = use_callback(move |()| {
        let mut orders = orders;
        let mut loading = loading;
        let mut error = error;
        let client_ready = *crate::stores::nostr_client::CLIENT_INITIALIZED.peek();
        let has_signer = *crate::stores::nostr_client::HAS_SIGNER.peek();
        if !client_ready || !has_signer {
            orders.set(Vec::new());
            error.set(None);
            loading.set(false);
            return;
        }
        let account = auth_store::get_pubkey();
        let still_that_account = move || auth_store::get_pubkey() == account;
        spawn(async move {
            loading.set(true);
            error.set(None);
            crate::stores::relay::wait_for_user_relays(
                std::time::Duration::from_secs(5),
                "shop::use_shop_orders",
            )
            .await;
            if let Err(e) = ensure_orders_loaded().await {
                log::warn!("Failed to ensure orders loaded: {e}");
            }
            if let Err(e) = listen_for_order_updates().await {
                log::warn!("Failed to fetch order updates: {e}");
            }
            if !still_that_account() {
                loading.set(false);
                return;
            }
            let fetched = match side {
                OrderSide::Buyer => fetch_my_orders().await,
                OrderSide::Seller => fetch_seller_orders().await,
            };
            if !still_that_account() {
                loading.set(false);
                return;
            }
            match fetched {
                Ok(fetched) => orders.set(newest_first(fetched)),
                Err(e) => {
                    log::error!(
                        "Failed to fetch {} orders: {e}",
                        if side == OrderSide::Buyer { "buyer" } else { "seller" }
                    );
                    error.set(Some(e));
                }
            }
            loading.set(false);
        });
    });

    let client_ready = *crate::stores::nostr_client::CLIENT_INITIALIZED.read();
    let has_signer = *crate::stores::nostr_client::HAS_SIGNER.read();
    let relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
    use_effect(use_reactive(
        (&client_ready, &has_signer, &relays_applied),
        move |(c, s, _)| {
            if c && s {
                reload.call(());
            } else {
                let mut orders_sig = orders;
                let mut loading_sig = loading;
                orders_sig.set(Vec::new());
                loading_sig.set(false);
            }
        },
    ));

    ShopOrders {
        orders,
        loading,
        error,
        reload,
    }
}

/// The orders, newest first.
pub fn newest_first(mut orders: Vec<ShopOrder>) -> Vec<ShopOrder> {
    orders.sort_compact_by_key(|order| std::cmp::Reverse(order.created_at));
    orders
}

/// Formatted timestamp for an order or timeline entry.
pub fn order_date(ts: u64) -> String {
    chrono::DateTime::from_timestamp(ts as i64, 0)
        .map(|at| at.format("%b %d, %Y · %H:%M").to_string())
        .unwrap_or_else(|| "Unknown".to_string())
}

pub fn flow_kind_badge(flow: OrderFlowKind) -> (&'static str, &'static str) {
    match flow {
        OrderFlowKind::Digital => ("Digital", "bg-primary/12 text-primary"),
        OrderFlowKind::EventPickup => (
            "Event Pickup",
            "bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
        ),
        OrderFlowKind::Shipping | OrderFlowKind::Unknown => {
            ("Shipping", "bg-muted text-muted-foreground")
        }
    }
}

/// Payment settlement flow category displayed in the flow-aware Order Workbench stepper (`3.14e`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrderPaymentFlowKind {
    /// Paid upfront at checkout without waiting for a separate merchant invoice.
    Prepaid,
    /// Order placed first; merchant issues a payment request/invoice and buyer settles later.
    InvoicePayLater,
    /// Zero-cost Event Market pickup reservation (no payment required).
    ZeroCostEventPickup,
}

impl OrderPaymentFlowKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Prepaid => "Prepaid",
            Self::InvoicePayLater => "Invoice / Pay-Later",
            Self::ZeroCostEventPickup => "Zero-Cost Event Pickup",
        }
    }

    pub fn badge_class(self) -> &'static str {
        match self {
            Self::Prepaid => "bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
            Self::InvoicePayLater => "bg-amber-500/12 text-amber-700 dark:text-amber-300",
            Self::ZeroCostEventPickup => "bg-primary/12 text-primary",
        }
    }
}

/// Classify whether an order follows Prepaid, Invoice/Pay-Later, or Zero-Cost Event Pickup.
pub fn classify_order_payment_flow(order: &ShopOrder) -> OrderPaymentFlowKind {
    let is_zero_cost = order.amount_sats == 0
        && order.amount_grains.unwrap_or(0) == 0
        && order.amount_bch_sats.unwrap_or(0) == 0;
    if order.flow_kind() == OrderFlowKind::EventPickup && is_zero_cost {
        return OrderPaymentFlowKind::ZeroCostEventPickup;
    }
    let has_invoice_request = order.payment_request.is_some()
        || !order.payment_options.is_empty()
        || order
            .timeline
            .iter()
            .any(|e| e.kind == OrderMessageKind::PaymentRequest);
    if !has_invoice_request
        && (order.paid_at.is_some()
            || order.payment_verified_at.is_some()
            || order.payment_proof.is_some())
    {
        OrderPaymentFlowKind::Prepaid
    } else {
        OrderPaymentFlowKind::InvoicePayLater
    }
}

/// Flow-aware step timeline distinguishing Prepaid vs Invoice / Pay-Later vs
/// Zero-Cost Event Pickup, plus explicit causal cancellation reopen status (`3.14e`).
#[component]
pub fn OrderFlowStepper(order: ShopOrder) -> Element {
    let payment_flow = classify_order_payment_flow(&order);
    let flow_kind = order.flow_kind();
    let is_cancelled = order.status == OrderStatus::Cancelled;
    let is_paid = order.paid_at.is_some()
        || order.payment_verified_at.is_some()
        || matches!(
            order.status,
            OrderStatus::Confirmed | OrderStatus::Processing | OrderStatus::Completed
        );
    let is_confirmed = matches!(
        order.status,
        OrderStatus::Confirmed | OrderStatus::Processing | OrderStatus::Completed
    );
    let is_invoice_sent = order.payment_request.is_some()
        || !order.payment_options.is_empty()
        || order
            .timeline
            .iter()
            .any(|e| e.kind == OrderMessageKind::PaymentRequest)
        || is_paid;
    let is_ready_event = order
        .timeline
        .iter()
        .any(|e| e.kind == OrderMessageKind::FutureMarketReady)
        || order.status == OrderStatus::Completed;
    let is_fulfilled = order.status == OrderStatus::Completed
        || order.shipping_status == Some(ShippingStatus::Delivered)
        || order.shipping_status == Some(ShippingStatus::Shipped);

    let final_step_label = match flow_kind {
        OrderFlowKind::Digital => "Delivered",
        OrderFlowKind::EventPickup => "Picked Up",
        OrderFlowKind::Shipping | OrderFlowKind::Unknown => {
            if order.shipping_status == Some(ShippingStatus::Delivered)
                || order.status == OrderStatus::Completed
            {
                "Delivered"
            } else {
                "Shipped"
            }
        }
    };

    let steps: Vec<(&'static str, bool)> = match payment_flow {
        OrderPaymentFlowKind::Prepaid => vec![
            ("Paid at Checkout", is_paid),
            ("Confirmed", is_confirmed),
            (final_step_label, is_fulfilled),
        ],
        OrderPaymentFlowKind::InvoicePayLater => vec![
            ("Order Placed", true),
            ("Invoice Sent", is_invoice_sent),
            ("Paid", is_paid),
            (final_step_label, is_fulfilled),
        ],
        OrderPaymentFlowKind::ZeroCostEventPickup => vec![
            ("Reserved (Free)", true),
            ("Confirmed", is_confirmed),
            ("Ready at Booth", is_ready_event),
            ("Handed Out", order.status == OrderStatus::Completed),
        ],
    };

    rsx! {
        div { class: "rounded-2xl border border-border/70 bg-muted/25 p-3.5 space-y-2.5 text-xs",
            div { class: "flex flex-wrap items-center justify-between gap-2",
                div { class: "flex items-center gap-2 flex-wrap",
                    span { class: "text-[11px] font-bold uppercase tracking-wider text-muted-foreground",
                        "Order Flow"
                    }
                    span { class: "px-2 py-0.5 rounded-full text-[11px] font-semibold {payment_flow.badge_class()}",
                        "{payment_flow.label()}"
                    }
                }
                if let Some(ref cancel_ev_id) = order.reopened_from {
                    span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[10px] font-semibold bg-emerald-500/15 text-emerald-700 dark:text-emerald-300",
                        CheckCircleIcon { class: "w-3 h-3 shrink-0" }
                        "Reopened ({truncate_id(cancel_ev_id, 8)})"
                    }
                }
            }
            if is_cancelled {
                div { class: "rounded-xl border border-destructive/30 bg-destructive/8 px-3 py-2 text-[11px] font-medium text-destructive",
                    "This order is currently cancelled."
                }
            } else {
                div { class: "grid grid-cols-3 sm:grid-cols-4 gap-2",
                    for (idx, (label, done)) in steps.iter().enumerate() {
                        div {
                            key: "step-{idx}-{label}",
                            class: if *done {
                                "rounded-xl border border-emerald-500/35 bg-emerald-500/10 px-2.5 py-2 flex items-center gap-1.5 text-[11px] font-semibold text-emerald-800 dark:text-emerald-200"
                            } else {
                                "rounded-xl border border-border/60 bg-background/70 px-2.5 py-2 flex items-center gap-1.5 text-[11px] font-medium text-muted-foreground"
                            },
                            span {
                                class: if *done {
                                    "w-4 h-4 rounded-full bg-emerald-600 text-white text-[10px] flex items-center justify-center shrink-0"
                                } else {
                                    "w-4 h-4 rounded-full bg-muted text-muted-foreground text-[10px] flex items-center justify-center shrink-0 tabular-nums"
                                },
                                if *done {
                                    CheckIcon { class: "w-2.5 h-2.5" }
                                } else {
                                    "{idx + 1}"
                                }
                            }
                            span { class: "truncate", "{label}" }
                        }
                    }
                }
            }
        }
    }
}

/// Explicit Return / Refund / Exchange review banner with merchant Accept/Decline controls (`3.14e`).
#[component]
pub fn OrderReturnRequestBanner(
    order: ShopOrder,
    is_seller_side: bool,
    on_updated: EventHandler<()>,
) -> Element {
    let mut merchant_note = use_signal(String::new);
    let mut busy = use_signal(|| false);
    let mut action_error = use_signal(|| Option::<String>::None);

    let record = shop_store::get_order_return_request(&order);
    if record.is_none() && !order.refund_requested {
        return rsx! {};
    }

    let order_key = shop_store::order_composite_key(&order);
    let (kind_label, reason_text, requested_at, resolution) = match record {
        Some(rec) => (
            rec.request_kind.label(),
            rec.reason,
            rec.requested_at,
            rec.resolution,
        ),
        None => (
            "Refund",
            "Buyer requested a refund on this order.".to_string(),
            order.updated_at,
            ReturnRequestResolution::PendingReview,
        ),
    };

    let (border_cls, title_text, pill_cls, pill_text) = match &resolution {
        ReturnRequestResolution::PendingReview => (
            "border-amber-500/40 bg-amber-500/10",
            format!("{kind_label} Request — Awaiting Merchant Review"),
            "bg-amber-500/20 text-amber-800 dark:text-amber-200",
            "RefundRequested",
        ),
        ReturnRequestResolution::Accepted { .. } => (
            "border-emerald-500/40 bg-emerald-500/10",
            format!("{kind_label} Request Accepted"),
            "bg-emerald-500/20 text-emerald-800 dark:text-emerald-200",
            "Accepted",
        ),
        ReturnRequestResolution::Declined { .. } => (
            "border-rose-500/40 bg-rose-500/10",
            format!("{kind_label} Request Declined"),
            "bg-rose-500/20 text-rose-800 dark:text-rose-200",
            "Declined",
        ),
    };

    let oid_accept = order_key.clone();
    let oid_decline = order_key;

    rsx! {
        div { class: "rounded-2xl border p-4 space-y-2.5 text-xs {border_cls}",
            div { class: "flex flex-wrap items-center justify-between gap-2",
                div { class: "flex items-center gap-2 font-bold text-foreground",
                    AlertTriangleIcon { class: "w-4 h-4 text-amber-600 dark:text-amber-400 shrink-0" }
                    span { "{title_text}" }
                }
                span { class: "px-2 py-0.5 rounded-full text-[10px] font-semibold {pill_cls}",
                    "{pill_text}"
                }
            }
            if !reason_text.trim().is_empty() {
                p { class: "text-foreground/90 leading-relaxed", "{reason_text}" }
            }
            p { class: "text-[11px] text-muted-foreground", "Submitted {order_date(requested_at)}" }

            match &resolution {
                ReturnRequestResolution::Accepted { note, resolved_at, .. } => rsx! {
                    div { class: "pt-2 border-t border-border/50 space-y-1 text-[11px]",
                        p { class: "font-semibold text-emerald-800 dark:text-emerald-200",
                            "Merchant accepted on {order_date(*resolved_at)}"
                        }
                        if let Some(n) = note {
                            p { class: "text-foreground/90", "{n}" }
                        }
                    }
                },
                ReturnRequestResolution::Declined { note, resolved_at, .. } => rsx! {
                    div { class: "pt-2 border-t border-border/50 space-y-1 text-[11px]",
                        p { class: "font-semibold text-rose-800 dark:text-rose-200",
                            "Merchant declined on {order_date(*resolved_at)}"
                        }
                        if let Some(n) = note {
                            p { class: "text-foreground/90", "{n}" }
                        }
                    }
                },
                ReturnRequestResolution::PendingReview => rsx! {
                    if is_seller_side {
                        div { class: "pt-2 border-t border-border/50 space-y-2",
                            input {
                                r#type: "text",
                                class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs",
                                placeholder: "Optional response note for buyer (return instructions, refund timeline, or reason)...",
                                disabled: *busy.read(),
                                value: "{merchant_note}",
                                oninput: move |e| merchant_note.set(e.value()),
                            }
                            if let Some(ref err) = *action_error.read() {
                                p { class: "text-[11px] text-destructive", "{err}" }
                            }
                            div { class: "flex flex-wrap gap-2",
                                button {
                                    r#type: "button",
                                    disabled: *busy.read(),
                                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl text-xs font-semibold bg-emerald-600 text-white hover:bg-emerald-700 disabled:opacity-50 transition cursor-pointer",
                                    onclick: move |_| {
                                        if *busy.peek() {
                                            return;
                                        }
                                        let oid = oid_accept.clone();
                                        let note = merchant_note.peek().trim().to_string();
                                        let note_opt = (!note.is_empty()).then_some(note);
                                        busy.set(true);
                                        action_error.set(None);
                                        spawn(async move {
                                            match shop_store::resolve_seller_return_request(
                                                &oid,
                                                true,
                                                note_opt.as_deref(),
                                            )
                                            .await
                                            {
                                                Ok(_) => {
                                                    merchant_note.set(String::new());
                                                    on_updated.call(());
                                                }
                                                Err(e) => action_error.set(Some(e)),
                                            }
                                            busy.set(false);
                                        });
                                    },
                                    CheckIcon { class: "w-3.5 h-3.5" }
                                    "Accept Request"
                                }
                                button {
                                    r#type: "button",
                                    disabled: *busy.read(),
                                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl text-xs font-semibold border border-destructive/40 text-destructive hover:bg-destructive/10 disabled:opacity-50 transition cursor-pointer",
                                    onclick: move |_| {
                                        if *busy.peek() {
                                            return;
                                        }
                                        let oid = oid_decline.clone();
                                        let note = merchant_note.peek().trim().to_string();
                                        let note_opt = (!note.is_empty()).then_some(note);
                                        busy.set(true);
                                        action_error.set(None);
                                        spawn(async move {
                                            match shop_store::resolve_seller_return_request(
                                                &oid,
                                                false,
                                                note_opt.as_deref(),
                                            )
                                            .await
                                            {
                                                Ok(_) => {
                                                    merchant_note.set(String::new());
                                                    on_updated.call(());
                                                }
                                                Err(e) => action_error.set(Some(e)),
                                            }
                                            busy.set(false);
                                        });
                                    },
                                    XIcon { class: "w-3.5 h-3.5" }
                                    "Decline Request"
                                }
                            }
                        }
                    }
                },
            }
        }
    }
}

fn kind_label(kind: OrderMessageKind) -> &'static str {
    match kind {
        OrderMessageKind::Order => "Order Placed",
        OrderMessageKind::PaymentRequest => "Invoice Sent",
        OrderMessageKind::StatusUpdate => "Status Update",
        OrderMessageKind::ShippingUpdate => "Fulfillment Update",
        OrderMessageKind::Message => "Order Message",
        OrderMessageKind::PaymentReceipt => "Payment Receipt",
        OrderMessageKind::FutureMarketReady => "Ready for Event Pickup",
        OrderMessageKind::FutureMarketRevoked => "Event Pickup Updated",
        OrderMessageKind::FutureMarketHandedOut => "Picked Up In Person",
        OrderMessageKind::Unknown => "Order Update",
    }
}

/// O(1) reactive workbench list row using `use_set_compare_equal`.
#[component]
pub fn OrderListRow(
    order: ShopOrder,
    side: OrderSide,
    active_compare: SetCompare<String>,
    on_select: EventHandler<String>,
) -> Element {
    let order_key = shop_store::order_composite_key(&order);
    let is_selected = use_set_compare_equal(order_key.clone(), active_compare);
    let counterparty_pk = match side {
        OrderSide::Buyer => &order.merchant_pubkey,
        OrderSide::Seller => &order.buyer_pubkey,
    };
    let counterparty_name = profiles::get_profile_tracked(counterparty_pk)
        .and_then(|p| p.display_name.or(p.name))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format_npub_short(counterparty_pk));

    let first_item = order
        .items
        .first()
        .map(|i| {
            format!(
                "{} ×{}",
                extract_product_name_from_coordinate(&i.product_coordinate),
                i.quantity
            )
        })
        .unwrap_or_else(|| {
            let count = order.items.len();
            tr_plural("marketplace.items", count as u64, &[("count", &count.to_string())])
        });
    let extra_items = order.items.len().saturating_sub(1);
    let (flow_lbl, flow_cls) = flow_kind_badge(order.flow_kind());
    let short_id = if order.order_id.len() > 10 {
        format!("{}…", truncate_id(&order.order_id, 10))
    } else {
        order.order_id.clone()
    };
    let oid = order_key;

    let row_cls = if *is_selected.read() {
        "w-full text-left rounded-2xl border-2 border-primary bg-primary/6 p-3.5 space-y-2 transition cursor-pointer"
    } else {
        "w-full text-left rounded-2xl border border-border/80 bg-card hover:border-primary/40 p-3.5 space-y-2 transition cursor-pointer"
    };

    rsx! {
        button {
            r#type: "button",
            class: "{row_cls}",
            onclick: move |_| on_select.call(oid.clone()),
            div { class: "flex items-start justify-between gap-2",
                div { class: "min-w-0",
                    div { class: "flex items-center gap-1.5 flex-wrap",
                        span { class: "text-xs font-mono font-bold text-foreground", "#{short_id}" }
                        span { class: "text-[10px] font-semibold px-1.5 py-0.5 rounded-full {flow_cls}",
                            "{flow_lbl}"
                        }
                        if order.refund_requested {
                            span { class: "text-[10px] font-semibold px-1.5 py-0.5 rounded-full bg-amber-500/15 text-amber-700 dark:text-amber-300",
                                "Refund Req"
                            }
                        }
                    }
                    p { class: "text-[11px] text-muted-foreground truncate mt-0.5",
                        if side == OrderSide::Buyer { "Seller: " } else { "Buyer: " }
                        span { class: "font-medium text-foreground/85", "{counterparty_name}" }
                    }
                }
                OrderStatusBadge { status: order.status }
            }
            p { class: "text-xs text-muted-foreground truncate",
                "{first_item}"
                if extra_items > 0 {
                    " +{extra_items} more"
                }
            }
            div { class: "flex items-center justify-between gap-2 pt-1.5 border-t border-border/50 text-xs",
                span { class: "font-mono font-bold text-foreground tabular-nums",
                    "{order.display_total()}"
                }
                span { class: "text-[11px] text-muted-foreground",
                    "{order_date(order.created_at)}"
                }
            }
        }
    }
}

/// Chronological Kind-16/17 order timeline with causal `reopens` markers.
#[component]
pub fn OrderTimelineView(order: ShopOrder) -> Element {
    let entries: Vec<OrderTimelineEntry> = if !order.timeline.is_empty() {
        let mut list = order.timeline.clone();
        list.sort_compact_by_key(|e| e.timestamp);
        list
    } else {
        let mut synth = vec![OrderTimelineEntry {
            event_id: format!("created:{}", order.order_id),
            timestamp: order.created_at,
            actor_pubkey: order.buyer_pubkey.clone(),
            kind: OrderMessageKind::Order,
            status: Some("pending".into()),
            summary: format!("Order placed ({})", order.display_total()),
            reopens_event_id: None,
            tracking_number: None,
            carrier: None,
        }];
        if let Some(paid_at) = order.paid_at {
            synth.push(OrderTimelineEntry {
                event_id: format!("paid:{}", order.order_id),
                timestamp: paid_at,
                actor_pubkey: order.buyer_pubkey.clone(),
                kind: OrderMessageKind::PaymentReceipt,
                status: None,
                summary: format!(
                    "Payment recorded via {}",
                    order.payment_method.as_deref().unwrap_or("wallet")
                ),
                reopens_event_id: None,
                tracking_number: None,
                carrier: None,
            });
        }
        if let Some(shipped_at) = order.shipped_at {
            synth.push(OrderTimelineEntry {
                event_id: format!("shipped:{}", order.order_id),
                timestamp: shipped_at,
                actor_pubkey: order.merchant_pubkey.clone(),
                kind: OrderMessageKind::ShippingUpdate,
                status: Some("shipped".into()),
                summary: "Order shipped".into(),
                reopens_event_id: None,
                tracking_number: order.tracking_number.clone(),
                carrier: order.carrier.clone(),
            });
        }
        if let Some(delivered_at) = order.delivered_at {
            synth.push(OrderTimelineEntry {
                event_id: format!("delivered:{}", order.order_id),
                timestamp: delivered_at,
                actor_pubkey: order.merchant_pubkey.clone(),
                kind: OrderMessageKind::StatusUpdate,
                status: Some("completed".into()),
                summary: "Order completed / delivered".into(),
                reopens_event_id: None,
                tracking_number: None,
                carrier: None,
            });
        }
        synth
    };

    rsx! {
        section { class: "space-y-3",
            div { class: "flex items-center gap-2 text-xs font-bold uppercase tracking-wider text-muted-foreground",
                ClockIcon { class: "w-3.5 h-3.5 text-primary" }
                span { "Order Timeline ({entries.len()})" }
            }
            ol { class: "relative border-l border-border/80 ml-2 pl-4 space-y-3",
                for entry in entries.iter() {
                    li { key: "tl-{entry.event_id}", class: "relative text-xs space-y-0.5",
                        span { class: "absolute -left-[21px] top-1 w-2.5 h-2.5 rounded-full bg-primary/80 ring-2 ring-background" }
                        div { class: "flex flex-wrap items-center justify-between gap-2",
                            span { class: "font-semibold text-foreground", "{kind_label(entry.kind)}" }
                            span { class: "text-[11px] text-muted-foreground tabular-nums", "{order_date(entry.timestamp)}" }
                        }
                        if !entry.summary.is_empty() {
                            p { class: "text-muted-foreground leading-relaxed", "{entry.summary}" }
                        }
                        if let Some(ref trk) = entry.tracking_number {
                            p { class: "font-mono text-[11px] text-foreground",
                                if let Some(ref c) = entry.carrier { "{c}: " }
                                "{trk}"
                            }
                        }
                        if entry.reopens_event_id.is_some() {
                            span { class: "inline-block text-[10px] font-semibold px-1.5 py-0.5 rounded bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                                "Reopened after cancellation"
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Inline encrypted Kind-16 `["type","message"]` order conversation (isolated from `/dms`).
#[component]
pub fn OrderInlineChatPanel(
    order: ShopOrder,
    is_seller_side: bool,
    on_updated: EventHandler<()>,
) -> Element {
    let mut draft = use_signal(String::new);
    let mut chat_error = use_signal(|| Option::<String>::None);
    let mut is_submitting = use_signal(|| false);
    let my_pk = auth_store::get_pubkey().unwrap_or_default();
    let order_id_for_send = shop_store::order_composite_key(&order);

    let messages = &order.chat_messages;

    rsx! {
        section { class: "space-y-3 pt-4 border-t border-border/70",
            div { class: "flex items-center justify-between gap-2",
                div { class: "flex items-center gap-2 text-xs font-bold uppercase tracking-wider text-muted-foreground",
                    MessageCircleIcon { class: "w-3.5 h-3.5 text-primary" }
                    span { "Encrypted Order Chat ({messages.len()})" }
                }
                span { class: "text-[10px] text-muted-foreground", "NIP-17 Kind 16 · Isolated from DMs" }
            }

            if messages.is_empty() {
                p { class: "text-xs text-muted-foreground bg-muted/30 rounded-xl px-3 py-2.5",
                    "No order messages yet. Send shipping updates, delivery questions, or pickup notes directly inside this order."
                }
            } else {
                div { class: "space-y-2 max-h-64 overflow-y-auto scrollbar-styled pr-1",
                    for msg in messages.iter() {
                        {
                            let is_mine = !my_pk.is_empty() && msg.sender_pubkey.eq_ignore_ascii_case(&my_pk);
                            let align_cls = if is_mine { "ml-auto bg-primary/12 border-primary/25" } else { "mr-auto bg-muted/60 border-border/70" };
                            let sender_label = if is_mine {
                                "You".to_string()
                            } else if msg.sender_pubkey.eq_ignore_ascii_case(&order.merchant_pubkey) {
                                "Seller".to_string()
                            } else {
                                "Buyer".to_string()
                            };
                            rsx! {
                                div {
                                    key: "ochat-{msg.event_id}",
                                    class: "max-w-[85%] rounded-2xl border px-3 py-2 text-xs space-y-1 {align_cls}",
                                    div { class: "flex items-center justify-between gap-3 text-[10px] text-muted-foreground",
                                        span { class: "font-semibold text-foreground", "{sender_label}" }
                                        span { "{order_date(msg.timestamp)}" }
                                    }
                                    p { class: "text-foreground whitespace-pre-wrap leading-relaxed", "{msg.body}" }
                                }
                            }
                        }
                    }
                }
            }

            if let Some(ref err) = *chat_error.read() {
                p { class: "text-xs text-destructive", "{err}" }
            }

            div { class: "flex gap-2",
                input {
                    r#type: "text",
                    class: "flex-1 px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground placeholder:text-muted-foreground",
                    placeholder: "Send an encrypted message on this order...",
                    disabled: *is_submitting.read(),
                    value: "{draft}",
                    oninput: move |e| draft.set(e.value()),
                }
                button {
                    r#type: "button",
                    disabled: *is_submitting.read() || draft.read().trim().is_empty(),
                    class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer shrink-0",
                    onclick: move |_| {
                        if *is_submitting.peek() {
                            return;
                        }
                        let body = draft.peek().trim().to_string();
                        if body.is_empty() {
                            return;
                        }
                        is_submitting.set(true);
                        chat_error.set(None);
                        let oid = order_id_for_send.clone();
                        spawn(async move {
                            match shop_store::send_order_chat_message(
                                &oid,
                                &body,
                                is_seller_side,
                                false,
                            )
                            .await
                            {
                                Ok(_) => {
                                    draft.set(String::new());
                                    on_updated.call(());
                                }
                                Err(e) => {
                                    chat_error.set(Some(format!("Failed to send message: {e}")));
                                }
                            }
                            is_submitting.set(false);
                        });
                    },
                    SendIcon { class: "w-3.5 h-3.5" }
                    if *is_submitting.read() { "Sending..." } else { "Send" }
                }
            }
        }
    }
}

/// Event Market Pickup Claim Code (`XXXX-XXXX-XXXX`) + expandable preimage QR modal (`P1-164`).
///
/// Security invariant: the buyer QR strictly encodes the device-local `pickup_claim_secret`
/// preimage via `encode_pickup_claim_qr_payload` — NEVER the already-transmitted
/// `pickup_receipt_commitment` hash!
#[component]
pub fn OrderPickupQrCard(order: ShopOrder) -> Element {
    let mut show_qr_modal = use_signal(|| false);
    let Some(ref claim_code) = order.pickup_claim_code else {
        return rsx! {};
    };
    let qr_payload: Option<String> = order.pickup_claim_secret.as_deref().and_then(|secret| {
        nostrblue_protocol::nip99_commerce::encode_pickup_claim_qr_payload(
            secret,
            order.pickup_claim_ref.as_deref(),
        )
        .ok()
    });

    rsx! {
        div { class: "rounded-2xl border border-emerald-500/35 bg-emerald-500/8 p-4 space-y-2.5 text-xs",
            div { class: "flex items-center justify-between gap-2",
                div { class: "flex items-center gap-2 font-bold text-emerald-700 dark:text-emerald-300",
                    ShieldIcon { class: "w-4 h-4 shrink-0" }
                    span { "Event Pickup Claim Code" }
                }
                if qr_payload.is_some() {
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg bg-emerald-600 text-white font-semibold hover:bg-emerald-700 transition cursor-pointer",
                        onclick: move |_| show_qr_modal.set(true),
                        QrCodeIcon { class: "w-3.5 h-3.5" }
                        "Show Pickup QR"
                    }
                }
            }
            div { class: "flex items-center gap-2",
                code { class: "flex-1 font-mono text-base font-bold tracking-widest text-foreground bg-background px-3 py-2 rounded-xl border border-border text-center",
                    "{claim_code}"
                }
                CopyButton {
                    value: claim_code.clone(),
                    icon: true,
                    label: String::new(),
                    copied_label: String::new(),
                    title: "Copy pickup claim code".to_string(),
                    class: "p-2 hover:bg-accent rounded-xl transition shrink-0".to_string(),
                }
            }
            if qr_payload.is_some() {
                p { class: "text-[11px] text-muted-foreground",
                    "Show the Pickup QR at the Event Market booth so the merchant or organizer can verify your secret claim preimage."
                }
            } else {
                p { class: "text-[11px] text-muted-foreground",
                    "Lookup code only — the private pickup QR secret is stored solely on the buyer's ordering device."
                }
            }
        }

        if *show_qr_modal.read()
            && let Some(ref payload) = qr_payload
        {
            Modal {
                open: show_qr_modal,
                on_close: move |_| show_qr_modal.set(false),
                size: ModalSize::Sm,
                div { class: "p-5 space-y-4 text-center",
                    DialogTitle { "Event Pickup Verification QR" }
                    DialogDescription { "Present this QR code to the merchant or organizer at pickup to prove ownership." }
                    div { class: "flex justify-center",
                        div { class: "bg-white p-4 rounded-2xl border border-border",
                            QrCodeSvg {
                                value: payload.clone(),
                                label: Some("Event Market Pickup Claim Preimage QR".to_string()),
                                class: Some("w-48 h-48".to_string()),
                            }
                        }
                    }
                    code { class: "block font-mono text-lg font-bold tracking-widest text-foreground",
                        "{claim_code}"
                    }
                    div { class: "flex items-center justify-center gap-2",
                        CopyButton {
                            value: payload.clone(),
                            icon: false,
                            label: "Copy Pickup Proof".to_string(),
                            copied_label: "Copied!".to_string(),
                            title: "Copy pickup verification payload".to_string(),
                            class: "px-3 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium transition".to_string(),
                        }
                    }
                    button {
                        r#type: "button",
                        class: "w-full py-2.5 rounded-xl text-xs font-semibold bg-primary text-primary-foreground cursor-pointer",
                        onclick: move |_| show_qr_modal.set(false),
                        "Done"
                    }
                }
            }
        }
    }
}

fn format_file_size_label(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

/// Digital Goods Delivery Card:
/// - NIP-17 `kind:15` AES-256-GCM encrypted files with fail-closed `x` (ciphertext) + `ox`
///   (plaintext) SHA-256 verification before/after decryption
/// - Kind-16 Type-4 sanitized public `https://` download URL, license key, and SHA-256 hash.
#[component]
pub fn OrderDigitalDeliveryCard(order: ShopOrder) -> Element {
    let mut downloading_id = use_signal(|| Option::<String>::None);
    let mut download_error = use_signal(|| Option::<String>::None);
    let mut download_ok_msg = use_signal(|| Option::<String>::None);

    let safe_download_url = order.safe_download_url();
    let encrypted_files = shop_store::get_order_encrypted_files(&order);
    if safe_download_url.is_none()
        && order.license_key.is_none()
        && order.digital_content_hash.is_none()
        && encrypted_files.is_empty()
    {
        return rsx! {};
    }

    rsx! {
        div { class: "rounded-2xl border border-primary/30 bg-primary/8 p-4 space-y-3 text-xs",
            div { class: "flex items-center justify-between gap-2",
                div { class: "flex items-center gap-2 font-bold text-primary",
                    DownloadIcon { class: "w-4 h-4 shrink-0" }
                    span { "Digital Delivery" }
                }
                if !encrypted_files.is_empty() {
                    span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[10px] font-semibold bg-emerald-500/15 text-emerald-700 dark:text-emerald-300",
                        LockIcon { class: "w-3 h-3" }
                        "AES-256-GCM Verified"
                    }
                }
            }
            if !encrypted_files.is_empty() {
                div { class: "space-y-2",
                    for file in encrypted_files.iter() {
                        {
                            let file_for_dl = file.clone();
                            let rumor_id = file.rumor_id.clone();
                            let is_downloading = downloading_id.read().as_deref() == Some(rumor_id.as_str());
                            let display_name = file
                                .filename
                                .clone()
                                .unwrap_or_else(|| "encrypted-digital-file.bin".to_string());
                            let size_label = file
                                .size
                                .map(format_file_size_label)
                                .unwrap_or_else(|| "Encrypted blob".to_string());
                            rsx! {
                                div {
                                    key: "enc-file-{file.rumor_id}",
                                    class: "rounded-xl border border-border bg-background p-3 space-y-2",
                                    div { class: "flex items-center justify-between gap-2",
                                        div { class: "min-w-0 space-y-0.5",
                                            p { class: "font-semibold text-foreground truncate", "{display_name}" }
                                            p { class: "text-[11px] text-muted-foreground",
                                                "{file.file_type} · {size_label} · NIP-17 Kind 15"
                                            }
                                        }
                                        button {
                                            r#type: "button",
                                            disabled: downloading_id.read().is_some(),
                                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer shrink-0",
                                            onclick: move |_| {
                                                if downloading_id.peek().is_some() {
                                                    return;
                                                }
                                                let target = file_for_dl.clone();
                                                let dl_name = target
                                                    .filename
                                                    .clone()
                                                    .unwrap_or_else(|| "digital-delivery.bin".to_string());
                                                let dl_mime = target.file_type.clone();
                                                downloading_id.set(Some(target.rumor_id.clone()));
                                                download_error.set(None);
                                                download_ok_msg.set(None);
                                                spawn(async move {
                                                    match shop_store::download_and_decrypt_order_file(&target).await {
                                                        Ok(plaintext) => {
                                                            match crate::platform::download::save_bytes(
                                                                &dl_name,
                                                                &plaintext,
                                                                &dl_mime,
                                                            ) {
                                                                Ok(()) => {
                                                                    download_ok_msg.set(Some(format!(
                                                                        "Verified x/ox SHA-256 & decrypted {dl_name}"
                                                                    )));
                                                                }
                                                                Err(e) => {
                                                                    download_error.set(Some(format!(
                                                                        "Decrypted file verified, but save failed: {e}"
                                                                    )));
                                                                }
                                                            }
                                                        }
                                                        Err(e) => {
                                                            download_error.set(Some(e));
                                                        }
                                                    }
                                                    downloading_id.set(None);
                                                });
                                            },
                                            DownloadIcon { class: "w-3.5 h-3.5" }
                                            if is_downloading { "Verifying & Decrypting…" } else { "Download & Decrypt" }
                                        }
                                    }
                                    if let Some(ref note) = file.summary {
                                        p { class: "text-[11px] text-muted-foreground", "{note}" }
                                    }
                                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-1.5 text-[10px] font-mono text-muted-foreground",
                                        span { class: "truncate", title: "{file.ciphertext_sha256}", "x: {truncate_id(&file.ciphertext_sha256, 16)}" }
                                        span { class: "truncate", title: "{file.plaintext_sha256}", "ox: {truncate_id(&file.plaintext_sha256, 16)}" }
                                    }
                                }
                            }
                        }
                    }
                    if let Some(ref ok_msg) = *download_ok_msg.read() {
                        p { class: "text-[11px] font-medium text-emerald-700 dark:text-emerald-300", "{ok_msg}" }
                    }
                    if let Some(ref err) = *download_error.read() {
                        p { class: "text-[11px] font-medium text-destructive", "{err}" }
                    }
                }
            }
            if let Some(ref url) = safe_download_url {
                div { class: "flex items-center gap-2",
                    a {
                        href: "{url}",
                        target: "_blank",
                        rel: "noopener noreferrer",
                        class: "flex-1 truncate font-medium text-primary hover:underline bg-background px-3 py-2 rounded-xl border border-border",
                        "{url}"
                    }
                    CopyButton {
                        value: url.clone(),
                        icon: true,
                        label: String::new(),
                        copied_label: String::new(),
                        title: "Copy download link".to_string(),
                        class: "p-2 hover:bg-accent rounded-xl transition shrink-0".to_string(),
                    }
                }
            }
            if let Some(ref key) = order.license_key {
                div { class: "space-y-1",
                    span { class: "text-[11px] font-semibold text-muted-foreground", "License Key" }
                    div { class: "flex items-center gap-2",
                        code { class: "flex-1 font-mono text-[11px] break-all bg-background px-3 py-2 rounded-xl border border-border",
                            "{key}"
                        }
                        CopyButton {
                            value: key.clone(),
                            icon: true,
                            label: String::new(),
                            copied_label: String::new(),
                            title: "Copy license key".to_string(),
                            class: "p-2 hover:bg-accent rounded-xl transition shrink-0".to_string(),
                        }
                    }
                }
            }
            if let Some(ref sha) = order.digital_content_hash {
                div { class: "space-y-1",
                    span { class: "text-[11px] font-semibold text-muted-foreground inline-flex items-center gap-1",
                        CheckCircleIcon { class: "w-3 h-3 text-emerald-500" }
                        "SHA-256 Verification Hash"
                    }
                    div { class: "flex items-center gap-2",
                        code { class: "flex-1 font-mono text-[10px] break-all bg-background px-3 py-1.5 rounded-xl border border-border text-muted-foreground",
                            "{sha}"
                        }
                        CopyButton {
                            value: sha.clone(),
                            icon: true,
                            label: String::new(),
                            copied_label: String::new(),
                            title: "Copy SHA-256".to_string(),
                            class: "p-2 hover:bg-accent rounded-xl transition shrink-0".to_string(),
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order(id: &str, created_at: u64) -> ShopOrder {
        ShopOrder {
            order_id: id.to_string(),
            created_at,
            ..Default::default()
        }
    }

    #[test]
    fn orders_are_newest_first() {
        let sorted = newest_first(vec![order("a", 10), order("b", 30), order("c", 20)]);
        let ids: Vec<&str> = sorted.iter().map(|o| o.order_id.as_str()).collect();
        assert_eq!(ids, ["b", "c", "a"]);
        assert!(newest_first(Vec::new()).is_empty());
    }

    #[test]
    fn classify_order_payment_flow_distinguishes_prepaid_invoice_and_free_event_pickup() {
        let free_pickup = ShopOrder {
            order_id: "free-1".into(),
            fulfillment_mode: Some("pickup".into()),
            event_market_coord: Some("30409:aaaa:mkt".into()),
            amount_sats: 0,
            amount_grains: None,
            amount_bch_sats: None,
            ..Default::default()
        };
        assert_eq!(
            classify_order_payment_flow(&free_pickup),
            OrderPaymentFlowKind::ZeroCostEventPickup
        );

        let prepaid = ShopOrder {
            order_id: "pre-1".into(),
            amount_sats: 5_000,
            paid_at: Some(1_750_000_100),
            payment_proof: Some("aa".repeat(32)),
            ..Default::default()
        };
        assert_eq!(
            classify_order_payment_flow(&prepaid),
            OrderPaymentFlowKind::Prepaid
        );

        let invoice_pay_later = ShopOrder {
            order_id: "inv-1".into(),
            amount_sats: 5_000,
            payment_request: Some("lnbc50u1...".into()),
            paid_at: Some(1_750_000_200),
            ..Default::default()
        };
        assert_eq!(
            classify_order_payment_flow(&invoice_pay_later),
            OrderPaymentFlowKind::InvoicePayLater
        );
    }
}
