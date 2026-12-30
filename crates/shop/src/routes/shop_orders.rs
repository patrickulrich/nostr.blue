//! Unified Buyer Orders Workbench (`/marketplace/orders`).
//!
//! Master-detail split layout with:
//! - Single frosted `ShopHeader` (zero double-stacked headers, zero raw emojis)
//! - Status filter strip + O(1) active row selection via `use_set_compare`
//! - Live Pay-Later / Multi-Asset (`BTC`, `BCH`, `Scruple`) settlement via `WalletRailPicker` + `LightningInvoicePanel`
//! - Chronological Kind-16/17 `OrderTimelineView` + inline encrypted Kind-16 Type-5 `OrderInlineChatPanel`
//! - Event Pickup Claim QR (`OrderPickupQrCard`) + Digital Delivery (`OrderDigitalDeliveryCard`)
//! - Buyer actions: `Cancel Order` (unpaid pending), `Request Refund`, `Order Again`, and inline `ReviewForm`

use crate::components::icons::{
    ArrowLeftIcon, MailIcon, RefreshIcon, ShoppingBagIcon, StarFilledIcon, WalletIcon,
};
use crate::components::shop::{OrderStatusBadge, ReviewForm};
use crate::components::{
    flow_kind_badge, order_date, use_shop_orders, CopyButton, LightningInvoicePanel,
    OrderDigitalDeliveryCard, OrderInlineChatPanel, OrderListRow, OrderPickupQrCard, OrderSide,
    OrderTimelineView, PanelErrorBoundary, WalletRailPicker,
};
use crate::routes::shop::header::{ShopHeader, ShopHubTab};
use crate::services::payments::asset::PaymentAsset;
use crate::services::payments::coordinator::{self, CoordinatorPayOutcome, PaymentTarget};
use crate::stores::{auth_store, profiles, shop_store};
use crate::utils::format::{format_npub_short, format_sats_with_separator};
use crate::utils::nip99::{
    extract_product_name_from_coordinate, OrderStatus, ShippingStatus, ShopOrder,
};
use crate::utils::nips::nipa3::PayToTarget;
use dioxus::prelude::*;
use nostr::prelude::ToBech32;
use nostrblue_protocol::bch_tips::format_bch_auto;
use nostrblue_protocol::bch_uri::format_bch_payment_uri;
use nostrblue_protocol::scruple_tips::format_scruple_auto;
use nostrblue_protocol::wallet_keys::rail_ids;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
enum BuyerFilter {
    All,
    Active,
    Unpaid,
    Shipped,
    Completed,
    Cancelled,
}

impl BuyerFilter {
    const ALL: [Self; 6] = [
        Self::All,
        Self::Active,
        Self::Unpaid,
        Self::Shipped,
        Self::Completed,
        Self::Cancelled,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Active => "Active",
            Self::Unpaid => "Pending Payment",
            Self::Shipped => "Shipped",
            Self::Completed => "Completed",
            Self::Cancelled => "Cancelled",
        }
    }

    fn matches(self, order: &ShopOrder) -> bool {
        match self {
            Self::All => true,
            Self::Active => order.status.is_active(),
            Self::Unpaid => order.paid_at.is_none() && order.status == OrderStatus::Pending,
            Self::Shipped => order.shipping_status == Some(ShippingStatus::Shipped),
            Self::Completed => order.status == OrderStatus::Completed,
            Self::Cancelled => order.status == OrderStatus::Cancelled,
        }
    }
}

fn shipping_label(status: ShippingStatus) -> &'static str {
    match status {
        ShippingStatus::Processing => "Preparing",
        ShippingStatus::Shipped => "Shipped",
        ShippingStatus::Delivered => "Delivered",
        ShippingStatus::Exception => "Delivery Exception",
    }
}

#[component]
pub fn ShopOrders() -> Element {
    let navigator = use_navigator();
    let toast = consume_toast();
    let shop_orders = use_shop_orders(OrderSide::Buyer);

    let mut active_filter = use_signal(|| BuyerFilter::All);
    let mut selected_order_id = use_signal(|| Option::<String>::None);
    let selected_pay_rail = use_signal(|| None::<String>);
    let paying_order = use_signal(|| false);
    let mut pay_order_error = use_signal(|| None::<String>);
    let ambiguous_order_lock = use_signal(|| None::<(String, String)>);
    let mut show_manual_invoice = use_signal(|| None::<String>);
    let mut show_manual_scruple_l1 = use_signal(|| None::<String>);
    let manual_scruple_txid = use_signal(String::new);
    let mut show_manual_bch = use_signal(|| None::<String>);
    let manual_bch_txid = use_signal(String::new);
    let mut show_review_for = use_signal(|| Option::<String>::None);
    let mut action_busy = use_signal(|| false);

    let signed_in = auth_store::is_authenticated();
    use_effect(use_reactive(&signed_in, move |authed| {
        if !authed {
            selected_order_id.set(None);
        }
    }));

    // O(1) selected-row compare set
    let active_compare =
        use_set_compare(move || selected_order_id.read().clone().unwrap_or_default());

    let all_orders = shop_orders.orders.read().clone();
    let filtered_orders: Vec<ShopOrder> = all_orders
        .iter()
        .filter(|o| active_filter.read().matches(o))
        .cloned()
        .collect();

    let selected_order: Option<ShopOrder> = selected_order_id
        .read()
        .as_ref()
        .and_then(|key| shop_store::find_order_by_key_or_id(&all_orders, key).cloned());
    let has_selected = selected_order.is_some();

    rsx! {
        document::Title { "My Orders · Marketplace · nostr.blue" }
        div { class: "min-h-screen bg-background pb-mobile-shell sm:pb-safe-player",
            ShopHeader { active_tab: ShopHubTab::Orders }

            if !signed_in {
                div { class: "max-w-xl mx-auto px-4 py-12",
                    crate::components::ApiAuthRequiredState {
                        description: Some("Sign in to view and manage your encrypted marketplace orders.".to_string()),
                        back_to: Some(crate::route_paths::shop_home().into()),
                        back_label: "Back to Marketplace".to_string(),
                    }
                }
            } else {
                div { class: "max-w-6xl mx-auto px-4 py-5 space-y-5",
                    // Workbench Filter & Refresh Bar
                    div { class: "flex flex-wrap items-center justify-between gap-3",
                        div { class: "flex items-center gap-1.5 overflow-x-auto scrollbar-hide pb-0.5 flex-1 min-w-0",
                            for f in BuyerFilter::ALL {
                                {
                                    let count = all_orders.iter().filter(|o| f.matches(o)).count();
                                    let is_act = *active_filter.read() == f;
                                    rsx! {
                                        button {
                                            key: "bf-{f.label()}",
                                            r#type: "button",
                                            class: if is_act {
                                                "px-3 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground shrink-0 cursor-pointer transition"
                                            } else {
                                                "px-3 py-1.5 rounded-full text-xs font-medium bg-muted/70 text-muted-foreground hover:text-foreground shrink-0 cursor-pointer transition"
                                            },
                                            onclick: move |_| active_filter.set(f),
                                            "{f.label()} "
                                            span { class: "opacity-70 tabular-nums", "({count})" }
                                        }
                                    }
                                }
                            }
                        }
                        button {
                            r#type: "button",
                            disabled: *shop_orders.loading.read(),
                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl text-xs font-medium border border-border bg-card hover:bg-accent transition cursor-pointer shrink-0",
                            onclick: move |_| shop_orders.reload.call(()),
                            RefreshIcon { class: "w-3.5 h-3.5" }
                            if *shop_orders.loading.read() { "Syncing..." } else { "Refresh" }
                        }
                    }

                    if let Some(ref err) = *shop_orders.error.read() {
                        div { class: "rounded-2xl border border-destructive/30 bg-destructive/10 p-4 text-xs text-destructive flex items-center justify-between gap-3",
                            span { "{err}" }
                            button {
                                r#type: "button",
                                class: "px-3 py-1 rounded-lg bg-destructive text-destructive-foreground font-semibold cursor-pointer",
                                onclick: move |_| shop_orders.reload.call(()),
                                "Retry"
                            }
                        }
                    }

                    if *shop_orders.loading.read() && all_orders.is_empty() {
                        div { class: "grid grid-cols-1 lg:grid-cols-12 gap-5 animate-pulse",
                            div { class: "lg:col-span-5 space-y-3",
                                for i in 0..4 {
                                    div { key: "oskel-{i}", class: "h-28 rounded-2xl bg-muted/60" }
                                }
                            }
                            div { class: "hidden lg:block lg:col-span-7 h-96 rounded-2xl bg-muted/40" }
                        }
                    } else if all_orders.is_empty() {
                        div { class: "rounded-3xl border border-border/80 bg-card p-12 text-center space-y-4",
                            div { class: "w-14 h-14 mx-auto rounded-2xl bg-muted flex items-center justify-center text-muted-foreground",
                                ShoppingBagIcon { class: "w-7 h-7" }
                            }
                            div { class: "space-y-1",
                                h2 { class: "text-lg font-bold text-foreground", "No Orders Yet" }
                                p { class: "text-xs text-muted-foreground max-w-sm mx-auto",
                                    "Your private NIP-17 purchase history, tracking updates, and encrypted seller messages will appear here."
                                }
                            }
                            Link {
                                to: crate::route_paths::shop_home(),
                                class: "inline-flex items-center gap-2 px-5 py-2.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition",
                                "Browse Products"
                            }
                        }
                    } else {
                        // Responsive Master-Detail Split Workbench
                        div { class: "grid grid-cols-1 lg:grid-cols-12 gap-5 items-start",
                            // Left Column: Order List (hidden on mobile when an order is open)
                            div {
                                class: if has_selected {
                                    "hidden lg:block lg:col-span-5 space-y-2.5"
                                } else {
                                    "lg:col-span-5 space-y-2.5"
                                },
                                if filtered_orders.is_empty() {
                                    div { class: "rounded-2xl border border-border bg-card p-8 text-center text-xs text-muted-foreground",
                                        "No orders in this filter."
                                    }
                                } else {
                                    for order in filtered_orders.iter() {
                                        OrderListRow {
                                            key: "bo-{shop_store::order_composite_key(order)}",
                                            order: order.clone(),
                                            side: OrderSide::Buyer,
                                            active_compare,
                                            on_select: move |id: String| {
                                                selected_order_id.set(Some(id));
                                                pay_order_error.set(None);
                                                show_manual_invoice.set(None);
                                                show_manual_bch.set(None);
                                                show_manual_scruple_l1.set(None);
                                                show_review_for.set(None);
                                            },
                                        }
                                    }
                                }
                            }

                            // Right Column: Detail Workbench wrapped in PanelErrorBoundary
                            div {
                                class: if has_selected {
                                    "lg:col-span-7 lg:sticky lg:top-28"
                                } else {
                                    "hidden lg:block lg:col-span-7 lg:sticky lg:top-28"
                                },
                                PanelErrorBoundary { label: "order detail",
                                    if let Some(order) = selected_order {
                                        {
                                            let merchant_pk = order.merchant_pubkey.clone();
                                            let merchant_npub = nostr::key::PublicKey::from_hex(&merchant_pk)
                                                .ok()
                                                .and_then(|k| k.to_bech32().ok())
                                                .unwrap_or_else(|| merchant_pk.clone());
                                            let merchant_name = profiles::get_profile_tracked(&merchant_pk)
                                                .and_then(|p| p.display_name.or(p.name))
                                                .filter(|s| !s.trim().is_empty())
                                                .unwrap_or_else(|| format_npub_short(&merchant_pk));
                                            let (flow_lbl, flow_cls) = flow_kind_badge(order.flow_kind());
                                            let is_unpaid = order.paid_at.is_none()
                                                && order.payment_verified_at.is_none()
                                                && !matches!(
                                                    order.status,
                                                    OrderStatus::Cancelled | OrderStatus::Completed
                                                );
                                            let can_cancel = is_unpaid;
                                            let can_request_refund = order.paid_at.is_some()
                                                && !order.refund_requested
                                                && order.status != OrderStatus::Cancelled;

                                            let order_key = shop_store::order_composite_key(&order);
                                            let oid_cancel = order_key.clone();
                                            let oid_refund = order_key;
                                            let safe_tracking_url = order.safe_tracking_url();
                                            let items_for_reorder = order.items.clone();
                                            let first_product_coord = order
                                                .items
                                                .first()
                                                .map(|i| i.product_coordinate.clone());
                                            let dm_pk = merchant_pk.clone();

                                            rsx! {
                                                div { class: "rounded-3xl border border-border/80 bg-card p-5 space-y-5",
                                                    // Mobile back button
                                                    button {
                                                        r#type: "button",
                                                        class: "lg:hidden inline-flex items-center gap-1.5 text-xs font-semibold text-primary cursor-pointer",
                                                        onclick: move |_| selected_order_id.set(None),
                                                        ArrowLeftIcon { class: "w-3.5 h-3.5" }
                                                        "All Orders"
                                                    }

                                                    // Header summary
                                                    div { class: "flex flex-wrap items-start justify-between gap-3 pb-4 border-b border-border/70",
                                                        div { class: "space-y-1 min-w-0",
                                                            div { class: "flex items-center gap-2 flex-wrap",
                                                                h2 { class: "text-base font-bold text-foreground font-mono",
                                                                    "Order #{order.order_id}"
                                                                }
                                                                CopyButton {
                                                                    value: order.order_id.clone(),
                                                                    icon: true,
                                                                    label: String::new(),
                                                                    copied_label: String::new(),
                                                                    title: "Copy order ID".to_string(),
                                                                    class: "p-1 hover:bg-accent rounded transition".to_string(),
                                                                }
                                                            }
                                                            div { class: "flex flex-wrap items-center gap-2 text-xs text-muted-foreground",
                                                                span { class: "px-2 py-0.5 rounded-full text-[11px] font-semibold {flow_cls}", "{flow_lbl}" }
                                                                Link {
                                                                    to: crate::route_paths::shop_storefront(&(merchant_npub)),
                                                                    class: "font-medium text-foreground hover:text-primary transition",
                                                                    "Seller: {merchant_name}"
                                                                }
                                                                span { "· {order_date(order.created_at)}" }
                                                            }
                                                        }
                                                        div { class: "text-right space-y-1",
                                                            OrderStatusBadge { status: order.status }
                                                            p { class: "text-sm font-bold font-mono text-foreground tabular-nums",
                                                                "{order.display_total()}"
                                                            }
                                                        }
                                                    }

                                                    // Ordered Items
                                                    div { class: "space-y-2",
                                                        h3 { class: "text-xs font-bold uppercase tracking-wider text-muted-foreground",
                                                            "Items ({order.items.len()})"
                                                        }
                                                        div { class: "rounded-2xl border border-border/70 bg-background/60 divide-y divide-border/50",
                                                            for (idx, item) in order.items.iter().enumerate() {
                                                                div {
                                                                    key: "oi-{idx}-{item.product_coordinate}",
                                                                    class: "px-3.5 py-2.5 flex items-center justify-between gap-2 text-xs",
                                                                    span { class: "font-medium text-foreground truncate",
                                                                        "{extract_product_name_from_coordinate(&item.product_coordinate)}"
                                                                    }
                                                                    span { class: "font-mono text-muted-foreground shrink-0",
                                                                        "×{item.quantity}"
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }

                                                    // Event Pickup Claim Code & QR
                                                    OrderPickupQrCard { order: order.clone() }

                                                    // Digital Goods Delivery
                                                    OrderDigitalDeliveryCard { order: order.clone() }

                                                    // Shipping & Tracking Details
                                                    if order.shipping_status.is_some()
                                                        || order.tracking_number.is_some()
                                                        || safe_tracking_url.is_some()
                                                        || order.carrier.is_some()
                                                        || order.shipping_address.is_some()
                                                    {
                                                        div { class: "rounded-2xl border border-border/70 bg-muted/25 p-3.5 space-y-1.5 text-xs",
                                                            h3 { class: "font-bold text-foreground", "Shipping & Delivery" }
                                                            if let Some(st) = order.shipping_status {
                                                                p { class: "text-muted-foreground", "Status: ", span { class: "text-foreground font-medium", "{shipping_label(st)}" } }
                                                            }
                                                            if let Some(ref c) = order.carrier {
                                                                p { class: "text-muted-foreground", "Carrier: ", span { class: "text-foreground font-medium", "{c}" } }
                                                            }
                                                            if let Some(ref trk) = order.tracking_number {
                                                                div { class: "flex items-center gap-2",
                                                                    span { class: "text-muted-foreground", "Tracking:" }
                                                                    code { class: "font-mono text-foreground", "{trk}" }
                                                                    CopyButton {
                                                                        value: trk.clone(),
                                                                        icon: true,
                                                                        label: String::new(),
                                                                        copied_label: String::new(),
                                                                        title: "Copy tracking".to_string(),
                                                                        class: "p-1 hover:bg-accent rounded transition".to_string(),
                                                                    }
                                                                }
                                                            }
                                                            if let Some(ref turl) = safe_tracking_url {
                                                                div { class: "flex items-center gap-2",
                                                                    span { class: "text-muted-foreground shrink-0", "Track Link:" }
                                                                    a {
                                                                        href: "{turl}",
                                                                        target: "_blank",
                                                                        rel: "noopener noreferrer",
                                                                        class: "text-primary hover:underline truncate font-medium",
                                                                        "{turl}"
                                                                    }
                                                                    CopyButton {
                                                                        value: turl.clone(),
                                                                        icon: true,
                                                                        label: String::new(),
                                                                        copied_label: String::new(),
                                                                        title: "Copy tracking URL".to_string(),
                                                                        class: "p-1 hover:bg-accent rounded transition shrink-0".to_string(),
                                                                    }
                                                                }
                                                            }
                                                            if let Some(ref addr) = order.shipping_address {
                                                                p { class: "text-[11px] text-muted-foreground whitespace-pre-line pt-1 border-t border-border/50",
                                                                    "{addr}"
                                                                }
                                                            }
                                                        }
                                                    }

                                                    // Pay-Later / Pending Multi-Asset Payment Settlement
                                                    if is_unpaid {
                                                        BuyerPendingPaymentBox {
                                                            order: order.clone(),
                                                            selected_pay_rail,
                                                            paying_order,
                                                            pay_order_error,
                                                            ambiguous_order_lock,
                                                            show_manual_invoice,
                                                            show_manual_scruple_l1,
                                                            manual_scruple_txid,
                                                            show_manual_bch,
                                                            manual_bch_txid,
                                                            on_paid: move |_| shop_orders.reload.call(()),
                                                        }
                                                    }

                                                    // Quick Buyer Actions Bar
                                                    div { class: "flex flex-wrap items-center gap-2 pt-2 border-t border-border/70",
                                                        button {
                                                            r#type: "button",
                                                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl text-xs font-semibold border border-border hover:bg-accent transition cursor-pointer",
                                                            onclick: move |_| {
                                                                crate::stores::dms::open_conversation_with(dm_pk.clone());
                                                                navigator.push(crate::route_paths::dms());
                                                            },
                                                            MailIcon { class: "w-3.5 h-3.5" }
                                                            "Open DM"
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl text-xs font-semibold border border-border hover:bg-accent transition cursor-pointer",
                                                            onclick: move |_| {
                                                                let mut added = 0usize;
                                                                for it in &items_for_reorder {
                                                                    if let Some(prod) = shop_store::get_cached_product_by_coord(&it.product_coordinate) {
                                                                        shop_store::add_to_cart(prod, it.quantity);
                                                                        added += 1;
                                                                    }
                                                                }
                                                                if added > 0 {
                                                                    shop_store::open_cart_drawer();
                                                                    toast.success(
                                                                        format!("Added {added} item(s) back to cart"),
                                                                        ToastOptions::new().duration(Duration::from_secs(2)),
                                                                    );
                                                                } else {
                                                                    navigator.push(crate::route_paths::shop_home());
                                                                }
                                                            },
                                                            ShoppingBagIcon { class: "w-3.5 h-3.5" }
                                                            "Order Again"
                                                        }
                                                        if order.status == OrderStatus::Completed
                                                            && let Some(ref coord) = first_product_coord
                                                        {
                                                            {
                                                                let c = coord.clone();
                                                                let open = show_review_for.read().as_deref() == Some(c.as_str());
                                                                rsx! {
                                                                    button {
                                                                        r#type: "button",
                                                                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl text-xs font-semibold bg-primary/12 text-primary hover:bg-primary/20 transition cursor-pointer",
                                                                        onclick: move |_| {
                                                                            if open {
                                                                                show_review_for.set(None);
                                                                            } else {
                                                                                show_review_for.set(Some(c.clone()));
                                                                            }
                                                                        },
                                                                        StarFilledIcon { class: "w-3.5 h-3.5 text-amber-500" }
                                                                        if open { "Close Review" } else { "Write Review" }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                        if can_cancel {
                                                            button {
                                                                r#type: "button",
                                                                disabled: *action_busy.read(),
                                                                class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl text-xs font-semibold border border-destructive/40 text-destructive hover:bg-destructive/10 disabled:opacity-50 transition cursor-pointer",
                                                                onclick: move |_| {
                                                                    let oid = oid_cancel.clone();
                                                                    let t = toast;
                                                                    action_busy.set(true);
                                                                    spawn(async move {
                                                                        match shop_store::cancel_buyer_pending_order(&oid, None).await {
                                                                            Ok(()) => {
                                                                                t.success("Order cancelled".to_string(), ToastOptions::new().duration(Duration::from_secs(2)));
                                                                                shop_orders.reload.call(());
                                                                            }
                                                                            Err(e) => {
                                                                                t.error(e, ToastOptions::new().duration(Duration::from_secs(3)));
                                                                            }
                                                                        }
                                                                        action_busy.set(false);
                                                                    });
                                                                },
                                                                "Cancel Order"
                                                            }
                                                        }
                                                        if can_request_refund {
                                                            button {
                                                                r#type: "button",
                                                                disabled: *action_busy.read(),
                                                                class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl text-xs font-semibold border border-amber-500/40 text-amber-700 dark:text-amber-300 hover:bg-amber-500/10 disabled:opacity-50 transition cursor-pointer",
                                                                onclick: move |_| {
                                                                    let oid = oid_refund.clone();
                                                                    let t = toast;
                                                                    action_busy.set(true);
                                                                    spawn(async move {
                                                                        match shop_store::send_order_chat_message(
                                                                            &oid,
                                                                            "Buyer requested a refund on this order.",
                                                                            false,
                                                                            true,
                                                                        )
                                                                        .await
                                                                        {
                                                                            Ok(_) => {
                                                                                t.success("Refund request sent to seller".to_string(), ToastOptions::new().duration(Duration::from_secs(3)));
                                                                                shop_orders.reload.call(());
                                                                            }
                                                                            Err(e) => {
                                                                                t.error(e, ToastOptions::new().duration(Duration::from_secs(3)));
                                                                            }
                                                                        }
                                                                        action_busy.set(false);
                                                                    });
                                                                },
                                                                "Request Refund"
                                                            }
                                                        }
                                                    }

                                                    // Inline 1-tap Review Drawer
                                                    if let Some(ref rev_coord) = *show_review_for.read() {
                                                        ReviewForm {
                                                            product_coordinate: rev_coord.clone(),
                                                            on_submitted: move |_| {
                                                                show_review_for.set(None);
                                                                toast.success(
                                                                    "Review published".to_string(),
                                                                    ToastOptions::new().duration(Duration::from_secs(2)),
                                                                );
                                                            },
                                                        }
                                                    }

                                                    // Chronological Timeline
                                                    OrderTimelineView { order: order.clone() }

                                                    // Inline Kind-16 Type-5 Encrypted Order Chat
                                                    OrderInlineChatPanel {
                                                        order: order.clone(),
                                                        is_seller_side: false,
                                                        on_updated: move |_| shop_orders.reload.call(()),
                                                    }
                                                }
                                            }
                                        }
                                    } else {
                                        div { class: "rounded-3xl border border-border/70 bg-card/60 p-12 text-center space-y-2 text-xs text-muted-foreground",
                                            ShoppingBagIcon { class: "w-9 h-9 mx-auto text-muted-foreground/40" }
                                            p { class: "text-sm font-semibold text-foreground", "Select an order" }
                                            p { "Inspect live timelines, pay pending requests, show event pickup QR codes, and chat privately with the seller." }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn BuyerPendingPaymentBox(
    order: ShopOrder,
    mut selected_pay_rail: Signal<Option<String>>,
    mut paying_order: Signal<bool>,
    mut pay_order_error: Signal<Option<String>>,
    mut ambiguous_order_lock: Signal<Option<(String, String)>>,
    mut show_manual_invoice: Signal<Option<String>>,
    mut show_manual_scruple_l1: Signal<Option<String>>,
    mut manual_scruple_txid: Signal<String>,
    mut show_manual_bch: Signal<Option<String>>,
    mut manual_bch_txid: Signal<String>,
    on_paid: EventHandler<()>,
) -> Element {
    let is_scruple_order = order.is_scruple();
    let is_bch_order = order.is_bch();
    let scruple_ecash = order.scruple_ecash_option();
    let scruple_l1 = order.scruple_l1_option();
    let parsed_scruple_req = order
        .payment_request
        .as_deref()
        .and_then(|r| nostrblue_protocol::scruple_uri::parse_scruple_input(r).ok());
    let scruplepay_checkout = match &parsed_scruple_req {
        Some(nostrblue_protocol::scruple_uri::ParsedScrupleInput::ScruplePayCheckoutUrl {
            origin,
            invoice_id,
            raw_url,
        }) => Some((origin.clone(), invoice_id.clone(), raw_url.clone())),
        _ => None,
    };
    let scruple_ecash_uri = match &parsed_scruple_req {
        Some(nostrblue_protocol::scruple_uri::ParsedScrupleInput::EcashPaymentRequest {
            fed_id,
            amount_grains,
            mint_url,
            memo,
        }) => Some((fed_id.clone(), *amount_grains, mint_url.clone(), memo.clone())),
        _ => None,
    };
    let scruple_l1_from_req = match &parsed_scruple_req {
        Some(nostrblue_protocol::scruple_uri::ParsedScrupleInput::L1PaymentRequest {
            address,
            ..
        }) => Some(address.clone()),
        _ => None,
    };
    let effective_scruple_l1 = scruple_l1.clone().or(scruple_l1_from_req);
    let bch_addr = order.bch_onchain_option();
    let has_scruple_request = scruple_ecash.is_some()
        || effective_scruple_l1.is_some()
        || scruplepay_checkout.is_some()
        || scruple_ecash_uri.is_some();
    #[cfg(feature = "scruple")]
    let mut scruplepay_modal_open = use_signal(|| false);
    let has_bch_request = bch_addr.is_some();
    let raw_bolt11 = order
        .payment_request
        .as_deref()
        .map(str::trim)
        .map(|s| {
            s.strip_prefix("lightning:")
                .or_else(|| s.strip_prefix("LIGHTNING:"))
                .unwrap_or(s)
                .trim()
        })
        .filter(|s| {
            let l = s.to_ascii_lowercase();
            l.starts_with("lnbc")
                || l.starts_with("lntb")
                || l.starts_with("lnbcrt")
                || l.starts_with("lnbs")
        });
    let pending_amount_update = shop_store::pending_type2_amount_update(&order);
    let mut approving_amount = use_signal(|| false);
    let mut manual_alt_proof = use_signal(String::new);

    let (bolt11, bolt11_validation_error): (Option<String>, Option<String>) = match raw_bolt11 {
        Some(raw) => {
            let expected_sats = pending_amount_update
                .as_ref()
                .filter(|(_, u)| u == "sat")
                .map(|(amt, _)| *amt)
                .unwrap_or(order.amount_sats);
            if expected_sats == 0 {
                (
                    None,
                    Some("Refusing merchant BOLT11 invoice: order satoshi total is 0.".to_string()),
                )
            } else {
                match crate::utils::bolt11::InvoiceExpectation::for_sats(expected_sats)
                    .and_then(|exp| crate::utils::bolt11::validate_invoice(raw, exp))
                {
                    Ok(_) => (Some(raw.to_string()), None),
                    Err(err) => (
                        None,
                        Some(format!(
                            "Merchant Lightning invoice failed pre-payment verification: {err}"
                        )),
                    ),
                }
            }
        }
        None => (None, None),
    };
    // Recognize foreign Type-2 payment requests (BTC on-chain, LUD-16, LNURL, BOLT12, Cashu `creq`)
    // when no Scruple/BCH/BOLT11 handler claims the request (`P1-114`).
    let alt_type2_request: Option<(&'static str, String, &'static str)> = if !has_scruple_request
        && !has_bch_request
        && scruplepay_checkout.is_none()
        && bolt11.is_none()
        && bolt11_validation_error.is_none()
    {
        order.payment_request.as_deref().and_then(|raw| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return None;
            }
            let low = trimmed.to_ascii_lowercase();
            let stripped_btc = trimmed
                .strip_prefix("bitcoin:")
                .or_else(|| trimmed.strip_prefix("BITCOIN:"))
                .map(|r| r.split('?').next().unwrap_or(r))
                .unwrap_or(trimmed);
            let low_btc = stripped_btc.to_ascii_lowercase();
            if low.starts_with("bitcoin:")
                || low_btc.starts_with("bc1")
                || low_btc.starts_with("tb1")
                || ((stripped_btc.starts_with('1') || stripped_btc.starts_with('3'))
                    && (25..=35).contains(&stripped_btc.len()))
            {
                Some(("bitcoin", trimmed.to_string(), "Bitcoin On-Chain Address"))
            } else if low.starts_with("lno1") {
                Some(("lightning", trimmed.to_string(), "BOLT12 Lightning Offer"))
            } else if low.starts_with("lnurl1") {
                Some(("lightning", trimmed.to_string(), "LNURL Payment Request"))
            } else if nostrblue_protocol::nip99_commerce::is_valid_fee_lightning_address(trimmed) {
                Some(("lightning", trimmed.to_string(), "Lightning Address (LUD-16)"))
            } else if low.starts_with("creq") || low.starts_with("cashu:") {
                Some(("ecash", trimmed.to_string(), "Cashu eCash Payment Request"))
            } else {
                None
            }
        })
    } else {
        None
    };
    let mut pending_proof_retry = use_signal(|| Option::<(String, String, String)>::None);

    let target = if is_scruple_order {
        let recipient_feds = if let Some((fid, _)) = scruple_ecash.as_ref() {
            vec![(fid.clone(), String::new())]
        } else if let Some((fid, _, mint_url, _)) = scruple_ecash_uri.as_ref() {
            vec![(fid.clone(), mint_url.clone().unwrap_or_default())]
        } else {
            Vec::new()
        };
        PaymentTarget {
            asset: PaymentAsset::ScrupleGrains,
            amount_grains: order
                .amount_grains
                .or_else(|| scruple_ecash_uri.as_ref().and_then(|(_, amt, _, _)| *amt)),
            recipient_pubkey: Some(order.merchant_pubkey.clone()),
            recipient_scruple_federations: recipient_feds,
            recipient_scruple_lock_pubkey: scruple_ecash.as_ref().map(|(_, pk)| pk.clone()),
            recipient_scruple_l1_address: effective_scruple_l1.clone(),
            recipient_payto: effective_scruple_l1
                .as_ref()
                .map(|addr| vec![PayToTarget { payto_type: "scruple".into(), address: addr.clone() }])
                .unwrap_or_default(),
            allow_pay_later: false,
            ..Default::default()
        }
    } else if is_bch_order {
        PaymentTarget {
            asset: PaymentAsset::BchSats,
            amount_bch_sats: order.amount_bch_sats,
            recipient_pubkey: Some(order.merchant_pubkey.clone()),
            recipient_bch_address: bch_addr.clone(),
            recipient_payto: bch_addr
                .as_ref()
                .map(|addr| vec![PayToTarget { payto_type: "bitcoincash".into(), address: addr.clone() }])
                .unwrap_or_default(),
            allow_pay_later: false,
            ..Default::default()
        }
    } else {
        PaymentTarget {
            amount_sats: order.amount_sats,
            bolt11: bolt11.clone(),
            recipient_pubkey: Some(order.merchant_pubkey.clone()),
            allow_pay_later: false,
            ..Default::default()
        }
    };

    let options = coordinator::evaluate_available_rails(&target);
    let active_rail = selected_pay_rail
        .read()
        .clone()
        .filter(|r| options.iter().any(|o| &o.rail_id == r))
        .or_else(|| coordinator::default_selected_rail(&options));

    let order_id_for_pay = shop_store::order_composite_key(&order);
    let ambiguous_reason = ambiguous_order_lock
        .read()
        .as_ref()
        .filter(|(oid, _)| oid == &order_id_for_pay)
        .map(|(_, r)| r.clone());
    let is_ambiguous_locked = ambiguous_reason.is_some();
    let has_pending_amount_review = pending_amount_update.is_some();

    rsx! {
        div { class: "rounded-2xl border border-primary/30 bg-primary/5 p-4 space-y-3 text-xs",
            div { class: "flex items-center gap-2 font-bold text-foreground",
                WalletIcon { class: "w-4 h-4 text-primary" }
                span {
                    if bolt11.is_some()
                        || has_scruple_request
                        || has_bch_request
                        || alt_type2_request.is_some()
                    {
                        "Seller Requested Payment"
                    } else {
                        "Awaiting Seller Invoice"
                    }
                }
            }

            if let Some((new_minor, ref unit)) = pending_amount_update {
                {
                    let formatted_new = match unit.as_str() {
                        "grains" => format_scruple_auto(new_minor),
                        "bch-sat" => format_bch_auto(new_minor),
                        _ => format!("{} sats", format_sats_with_separator(new_minor)),
                    };
                    let okey_accept = order_id_for_pay.clone();
                    rsx! {
                        div { class: "rounded-xl border border-amber-500/45 bg-amber-500/10 p-3 space-y-2 text-amber-800 dark:text-amber-200",
                            p { class: "font-semibold", "Merchant Updated Order Total — Review Required" }
                            p {
                                "Initial order total: "
                                span { class: "font-mono font-semibold", "{order.display_total()}" }
                                " → Merchant payment request asks for: "
                                span { class: "font-mono font-bold", "{formatted_new}" }
                            }
                            p { class: "text-[11px] opacity-85",
                                "Confirm you accept the revised total (for example, adjusted shipping or fees) before paying."
                            }
                            button {
                                r#type: "button",
                                disabled: *approving_amount.read(),
                                class: "px-3 py-1.5 rounded-lg bg-amber-600 text-white font-semibold hover:bg-amber-700 disabled:opacity-50 cursor-pointer",
                                onclick: move |_| {
                                    let k = okey_accept.clone();
                                    approving_amount.set(true);
                                    spawn(async move {
                                        match shop_store::accept_buyer_updated_payment_amount(&k).await {
                                            Ok(()) => on_paid.call(()),
                                            Err(e) => pay_order_error.set(Some(e)),
                                        }
                                        approving_amount.set(false);
                                    });
                                },
                                if *approving_amount.read() { "Approving..." } else { "Accept Updated Total ({formatted_new})" }
                            }
                        }
                    }
                }
            }

            if let Some(ref inv_err) = bolt11_validation_error {
                div { class: "text-xs text-destructive bg-destructive/10 border border-destructive/30 p-3 rounded-xl space-y-1",
                    p { class: "font-semibold", "Merchant Invoice Rejected" }
                    p { "{inv_err}" }
                    p { class: "text-[11px] opacity-85",
                        "Payment is blocked until the merchant sends a valid, non-expired mainnet invoice matching the exact order amount."
                    }
                }
            }

            if let Some((ref retry_oid, ref retry_med, ref retry_proof)) = *pending_proof_retry.read()
                && retry_oid == &order_id_for_pay
            {
                {
                    let roid = retry_oid.clone();
                    let rmed = retry_med.clone();
                    let rprf = retry_proof.clone();
                    rsx! {
                        div { class: "text-xs text-amber-700 dark:text-amber-300 bg-amber-500/10 border border-amber-500/40 p-3 rounded-xl space-y-2",
                            p { class: "font-semibold", "Payment Sent — Proof Delivery Needs Retry" }
                            p { "Your wallet payment succeeded and was saved locally, but delivering the encrypted proof to the merchant failed. Click below to resend without paying again." }
                            button {
                                r#type: "button",
                                class: "px-3 py-1.5 rounded-lg bg-amber-600 text-white font-semibold hover:bg-amber-700 cursor-pointer",
                                onclick: move |_| {
                                    let roid_c = roid.clone();
                                    let rmed_c = rmed.clone();
                                    let rprf_c = rprf.clone();
                                    crate::platform::spawn::spawn_forever_catch_unwind(
                                        "retry_order_payment_proof",
                                        async move {
                                            match shop_store::record_buyer_order_payment(
                                                &roid_c, &rmed_c, &rprf_c,
                                            )
                                            .await
                                            {
                                                Ok(()) => {
                                                    let _ = shop_store::remove_crash_receipt(&format!("paylater:{roid_c}")).await;
                                                    if let Ok(mut w) = pending_proof_retry.try_write() {
                                                        *w = None;
                                                    }
                                                    if let Ok(mut w) = pay_order_error.try_write() {
                                                        *w = None;
                                                    }
                                                    on_paid.call(());
                                                }
                                                Err(e) => {
                                                    if let Ok(mut w) = pay_order_error.try_write() {
                                                        *w = Some(format!("Proof delivery retry failed: {e}"));
                                                    }
                                                }
                                            }
                                        },
                                    );
                                },
                                "Resend Payment Proof"
                            }
                        }
                    }
                }
            }

            if let Some(ref ambig) = ambiguous_reason {
                div { class: "text-xs text-amber-700 dark:text-amber-300 bg-amber-500/10 border border-amber-500/40 p-3 rounded-xl space-y-2",
                    p { class: "font-semibold", "Payment Retry Locked — Verify Wallet First" }
                    p { "{ambig}" }
                    button {
                        r#type: "button",
                        class: "px-2.5 py-1 rounded border border-amber-500/50 text-[11px] font-semibold hover:bg-amber-500/20 cursor-pointer",
                        onclick: move |_| {
                            ambiguous_order_lock.set(None);
                            pay_order_error.set(None);
                        },
                        "I've Checked My Wallet — Unlock Retry"
                    }
                }
            } else if let Some(ref err) = *pay_order_error.read() {
                p { class: "text-destructive bg-destructive/10 p-2.5 rounded-xl", "{err}" }
            }

            if let Some(ref bch_target_addr) = *show_manual_bch.read() {
                {
                    let bch_sats = order.amount_bch_sats.unwrap_or(0);
                    let bip21 = format_bch_payment_uri(
                        bch_target_addr,
                        (bch_sats > 0).then_some(bch_sats),
                        None,
                    )
                    .unwrap_or_else(|_| bch_target_addr.clone());
                    let oid = order_id_for_pay.clone();
                    rsx! {
                        div { class: "rounded-xl border border-emerald-500/40 bg-emerald-500/5 p-3 space-y-3",
                            div { class: "flex justify-center",
                                div { class: "bg-white p-3 rounded-lg",
                                    crate::components::QrCodeSvg {
                                        value: bip21.clone(),
                                        label: Some("Bitcoin Cash BIP-21 QR".to_string()),
                                        class: Some("w-36 h-36".to_string()),
                                    }
                                }
                            }
                            p { class: "text-center font-bold text-emerald-600 dark:text-emerald-400",
                                "{format_bch_auto(bch_sats)}"
                            }
                            div { class: "flex items-center gap-2",
                                code { class: "text-[11px] font-mono break-all flex-1 bg-background p-2 rounded border border-border", "{bch_target_addr}" }
                                CopyButton {
                                    value: bch_target_addr.clone(),
                                    icon: true,
                                    label: String::new(),
                                    copied_label: String::new(),
                                    title: "Copy BCH address".to_string(),
                                    class: "p-2 hover:bg-accent rounded transition shrink-0".to_string(),
                                }
                            }
                            {
                                #[cfg(feature = "external_payment_uris")]
                                {
                                    rsx! {
                                        a {
                                            href: "{bip21}",
                                            class: "block w-full text-center py-1.5 rounded-lg font-semibold border border-emerald-500/40 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300",
                                            "Open in External BCH Wallet"
                                        }
                                    }
                                }
                                #[cfg(not(feature = "external_payment_uris"))]
                                {
                                    rsx! {}
                                }
                            }
                            input {
                                r#type: "text",
                                class: "w-full px-3 py-2 bg-background border border-border rounded-lg font-mono text-xs",
                                placeholder: "Optional 64-hex BCH txid",
                                value: "{manual_bch_txid}",
                                oninput: move |e| manual_bch_txid.set(e.value()),
                            }
                            button {
                                r#type: "button",
                                class: "w-full py-2 rounded-lg font-semibold bg-emerald-600 text-white hover:bg-emerald-700 cursor-pointer",
                                onclick: move |_| {
                                    let raw = manual_bch_txid.read().trim().to_string();
                                    let proof = if raw.len() == 64 && raw.chars().all(|c| c.is_ascii_hexdigit()) {
                                        raw.to_ascii_lowercase()
                                    } else {
                                        "manual_payment".to_string()
                                    };
                                    let oid_c = oid.clone();
                                    crate::platform::spawn::spawn_forever_catch_unwind(
                                        "record_manual_bch_payment",
                                        async move {
                                            match shop_store::record_buyer_order_payment(&oid_c, "bch_onchain", &proof).await {
                                                Ok(()) => {
                                                    if let Ok(mut w) = show_manual_bch.try_write() {
                                                        *w = None;
                                                    }
                                                    if let Ok(mut w) = manual_bch_txid.try_write() {
                                                        w.clear();
                                                    }
                                                    on_paid.call(());
                                                }
                                                Err(e) => {
                                                    if let Ok(mut w) = pending_proof_retry.try_write() {
                                                        *w = Some((oid_c, "bch_onchain".to_string(), proof));
                                                    }
                                                    if let Ok(mut w) = pay_order_error.try_write() {
                                                        *w = Some(format!("Failed to deliver payment proof to merchant: {e}"));
                                                    }
                                                }
                                            }
                                        },
                                    );
                                },
                                "I've Sent Bitcoin Cash Payment"
                            }
                        }
                    }
                }
            } else if let Some(ref l1_addr) = *show_manual_scruple_l1.read() {
                {
                    let oid = order_id_for_pay.clone();
                    rsx! {
                        div { class: "rounded-xl border border-teal-500/40 bg-teal-500/5 p-3 space-y-3",
                            div { class: "flex justify-center",
                                div { class: "bg-white p-3 rounded-lg",
                                    crate::components::QrCodeSvg {
                                        value: l1_addr.clone(),
                                        label: Some("Scruple L1 address QR".to_string()),
                                        class: Some("w-36 h-36".to_string()),
                                    }
                                }
                            }
                            p { class: "text-center font-bold text-teal-600 dark:text-teal-400",
                                "{format_scruple_auto(order.amount_grains.unwrap_or(0))}"
                            }
                            div { class: "flex items-center gap-2",
                                code { class: "text-[11px] font-mono break-all flex-1 bg-background p-2 rounded border border-border", "{l1_addr}" }
                                CopyButton {
                                    value: l1_addr.clone(),
                                    icon: true,
                                    label: String::new(),
                                    copied_label: String::new(),
                                    title: "Copy Scruple address".to_string(),
                                    class: "p-2 hover:bg-accent rounded transition shrink-0".to_string(),
                                }
                            }
                            input {
                                r#type: "text",
                                class: "w-full px-3 py-2 bg-background border border-border rounded-lg font-mono text-xs",
                                placeholder: "Optional 64-hex Scruple txid",
                                value: "{manual_scruple_txid}",
                                oninput: move |e| manual_scruple_txid.set(e.value()),
                            }
                            button {
                                r#type: "button",
                                class: "w-full py-2 rounded-lg font-semibold bg-teal-600 text-white hover:bg-teal-700 cursor-pointer",
                                onclick: move |_| {
                                    let raw = manual_scruple_txid.read().trim().to_string();
                                    let proof = if raw.len() == 64 && raw.chars().all(|c| c.is_ascii_hexdigit()) {
                                        raw.to_ascii_lowercase()
                                    } else {
                                        "manual_payment".to_string()
                                    };
                                    let oid_c = oid.clone();
                                    crate::platform::spawn::spawn_forever_catch_unwind(
                                        "record_manual_scruple_payment",
                                        async move {
                                            match shop_store::record_buyer_order_payment(&oid_c, "scruple_onchain", &proof).await {
                                                Ok(()) => {
                                                    if let Ok(mut w) = show_manual_scruple_l1.try_write() {
                                                        *w = None;
                                                    }
                                                    if let Ok(mut w) = manual_scruple_txid.try_write() {
                                                        w.clear();
                                                    }
                                                    on_paid.call(());
                                                }
                                                Err(e) => {
                                                    if let Ok(mut w) = pending_proof_retry.try_write() {
                                                        *w = Some((oid_c, "scruple_onchain".to_string(), proof));
                                                    }
                                                    if let Ok(mut w) = pay_order_error.try_write() {
                                                        *w = Some(format!("Failed to deliver payment proof to merchant: {e}"));
                                                    }
                                                }
                                            }
                                        },
                                    );
                                },
                                "I've Sent Scruple Payment"
                            }
                        }
                    }
                }
            } else if let Some(ref inv) = *show_manual_invoice.read() {
                {
                    let oid = order_id_for_pay.clone();
                    rsx! {
                        LightningInvoicePanel {
                            invoice: inv.clone(),
                            expected_sats: Some(order.amount_sats),
                            on_paid: move |_| {
                                let oid_c = oid.clone();
                                crate::platform::spawn::spawn_forever_catch_unwind(
                                    "record_manual_lightning_payment",
                                    async move {
                                        match shop_store::record_buyer_order_payment(&oid_c, "lightning", "manual_payment").await {
                                            Ok(()) => {
                                                if let Ok(mut w) = show_manual_invoice.try_write() {
                                                    *w = None;
                                                }
                                                on_paid.call(());
                                            }
                                            Err(e) => {
                                                if let Ok(mut w) = pending_proof_retry.try_write() {
                                                    *w = Some((oid_c, "lightning".to_string(), "manual_payment".to_string()));
                                                }
                                                if let Ok(mut w) = pay_order_error.try_write() {
                                                    *w = Some(format!("Failed to notify merchant of manual payment: {e}"));
                                                }
                                            }
                                        }
                                    },
                                );
                            },
                        }
                    }
                }
            } else if let Some((ref sp_origin, ref sp_inv_id, ref sp_raw_url)) = scruplepay_checkout {
                div { class: "rounded-xl border border-teal-500/35 bg-teal-500/10 p-3.5 space-y-2.5",
                    p { class: "font-semibold text-foreground",
                        "Hosted ScruplePay Checkout Ready"
                    }
                    p { class: "font-mono text-[11px] text-muted-foreground break-all",
                        "{sp_origin} · Invoice {sp_inv_id}"
                    }
                    {
                        #[cfg(feature = "scruple")]
                        {
                            let _ = sp_raw_url;
                            let oid_sp = order_id_for_pay.clone();
                            let mpk_sp = order.merchant_pubkey.clone();
                            let grains_sp = order.amount_grains.unwrap_or(0);
                            rsx! {
                                button {
                                    r#type: "button",
                                    disabled: has_pending_amount_review,
                                    class: "w-full py-2.5 rounded-xl bg-teal-600 hover:bg-teal-700 text-white font-semibold disabled:opacity-50 transition cursor-pointer",
                                    onclick: move |_| scruplepay_modal_open.set(true),
                                    "Pay via ScruplePay (1-Tap eCash / L1)"
                                }
                                crate::components::scruple::ScruplePayCheckoutModal {
                                    open: scruplepay_modal_open,
                                    origin: sp_origin.clone(),
                                    invoice_id: sp_inv_id.clone(),
                                    on_close: move |_| scruplepay_modal_open.set(false),
                                    on_settled: move |(medium, proof): (String, String)| {
                                        let oid_c = oid_sp.clone();
                                        let mpk_c = mpk_sp.clone();
                                        crate::platform::spawn::spawn_forever_catch_unwind(
                                            "record_scruplepay_order_payment",
                                            async move {
                                                let receipt_id = format!("paylater:{oid_c}");
                                                let rec = crate::stores::shop_database::PersistedShopReceipt {
                                                    id: receipt_id.clone(),
                                                    merchant_pubkey: mpk_c,
                                                    merchant_name: String::new(),
                                                    asset: "xsl".to_string(),
                                                    amount_minor: grains_sp,
                                                    proof_medium: medium.clone(),
                                                    proof: proof.clone(),
                                                    reference: Some(oid_c.clone()),
                                                    paid_at: crate::platform::timestamp::now_secs(),
                                                };
                                                let _ = shop_store::save_crash_receipt(&rec).await;
                                                match shop_store::record_buyer_order_payment(&oid_c, &medium, &proof).await {
                                                    Ok(()) => {
                                                        let _ = shop_store::remove_crash_receipt(&receipt_id).await;
                                                        if let Ok(mut w) = scruplepay_modal_open.try_write() {
                                                            *w = false;
                                                        }
                                                        if let Ok(mut w) = pending_proof_retry.try_write() {
                                                            *w = None;
                                                        }
                                                        if let Ok(mut w) = pay_order_error.try_write() {
                                                            *w = None;
                                                        }
                                                        on_paid.call(());
                                                    }
                                                    Err(e) => {
                                                        if let Ok(mut w) = scruplepay_modal_open.try_write() {
                                                            *w = false;
                                                        }
                                                        if let Ok(mut w) = pending_proof_retry.try_write() {
                                                            *w = Some((oid_c, medium, proof));
                                                        }
                                                        if let Ok(mut w) = pay_order_error.try_write() {
                                                            *w = Some(format!("ScruplePay succeeded and receipt was saved, but proof delivery failed: {e}"));
                                                        }
                                                    }
                                                }
                                            },
                                        );
                                    },
                                }
                            }
                        }
                        #[cfg(not(feature = "scruple"))]
                        {
                            rsx! {
                                div { class: "flex items-center gap-2",
                                    code { class: "text-[11px] font-mono break-all flex-1 bg-background p-2 rounded border border-border", "{sp_raw_url}" }
                                    CopyButton {
                                        value: sp_raw_url.clone(),
                                        label: Some("Copy Link".to_string()),
                                        icon: true,
                                    }
                                }
                            }
                        }
                    }
                }
            } else if (is_bch_order && has_bch_request)
                || (is_scruple_order && has_scruple_request)
                || bolt11.is_some()
            {
                {
                    let asset_kind = if is_bch_order {
                        PaymentAsset::BchSats
                    } else if is_scruple_order {
                        PaymentAsset::ScrupleGrains
                    } else {
                        PaymentAsset::BtcSats
                    };
                    let rail_to_run = active_rail.clone();
                    let inv_for_btn = bolt11.clone();
                    let bch_for_btn = bch_addr.clone();
                    let l1_for_btn = effective_scruple_l1.clone();
                    let target_for_btn = target.clone();
                    let oid_for_btn = order_id_for_pay.clone();
                    let merchant_pk_for_btn = order.merchant_pubkey.clone();
                    let expected_sats_for_btn = order.amount_sats;
                    let expected_minor_for_btn = if is_scruple_order {
                        order.amount_grains.unwrap_or(0)
                    } else if is_bch_order {
                        order.amount_bch_sats.unwrap_or(0)
                    } else {
                        order.amount_sats
                    };
                    let asset_label_for_btn = if is_scruple_order {
                        "xsl"
                    } else if is_bch_order {
                        "bch"
                    } else {
                        "btc"
                    };
                    rsx! {
                        WalletRailPicker {
                            options,
                            selected_rail: active_rail,
                            asset: Some(asset_kind),
                            on_select: move |r| selected_pay_rail.set(Some(r)),
                            compact: true,
                        }
                        button {
                            r#type: "button",
                            disabled: *paying_order.read()
                                || is_ambiguous_locked
                                || has_pending_amount_review
                                || rail_to_run.is_none()
                                || bolt11_validation_error.is_some(),
                            class: "w-full py-2.5 rounded-xl font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer",
                            onclick: move |_| {
                                let Some(rail) = rail_to_run.clone() else { return; };
                                if !is_bch_order && !is_scruple_order {
                                    // Re-validate BOLT11 right before paying (amount, expiry, mainnet, signature).
                                    let Some(ref inv) = inv_for_btn else {
                                        pay_order_error.set(Some("No validated Lightning invoice available.".to_string()));
                                        return;
                                    };
                                    if expected_sats_for_btn == 0 {
                                        pay_order_error.set(Some("Refusing to pay 0-sat order invoice.".to_string()));
                                        return;
                                    }
                                    if let Err(err) = crate::utils::bolt11::InvoiceExpectation::for_sats(expected_sats_for_btn)
                                        .and_then(|exp| crate::utils::bolt11::validate_invoice(inv, exp))
                                    {
                                        pay_order_error.set(Some(format!("Invoice verification failed: {err}")));
                                        return;
                                    }
                                }
                                if is_bch_order && (rail == rail_ids::NIP_A3_PAYTO || rail == rail_ids::EXTERNAL_QR) {
                                    if let Some(addr) = bch_for_btn.clone() {
                                        show_manual_bch.set(Some(addr));
                                    }
                                    return;
                                }
                                if is_scruple_order && rail == rail_ids::NIP_A3_PAYTO {
                                    if let Some(addr) = l1_for_btn.clone() {
                                        show_manual_scruple_l1.set(Some(addr));
                                    }
                                    return;
                                }
                                if !is_bch_order && !is_scruple_order && rail == rail_ids::EXTERNAL_QR {
                                    if let Some(inv) = inv_for_btn.clone() {
                                        show_manual_invoice.set(Some(inv));
                                    }
                                    return;
                                }
                                paying_order.set(true);
                                pay_order_error.set(None);
                                let t = target_for_btn.clone();
                                let oid = oid_for_btn.clone();
                                let mpk = merchant_pk_for_btn.clone();
                                let inv_ref = inv_for_btn.clone();
                                crate::platform::spawn::spawn_forever_catch_unwind(
                                    "pay_later_order_settlement",
                                    async move {
                                        let receipt_id = format!("paylater:{oid}");
                                        // Persist a durable pre-payment receipt record BEFORE wallet debit.
                                        let pre_receipt = crate::stores::shop_database::PersistedShopReceipt {
                                            id: receipt_id.clone(),
                                            merchant_pubkey: mpk.clone(),
                                            merchant_name: String::new(),
                                            asset: asset_label_for_btn.to_string(),
                                            amount_minor: expected_minor_for_btn,
                                            proof_medium: rail.clone(),
                                            proof: "in_flight".to_string(),
                                            reference: inv_ref.clone().or_else(|| Some(oid.clone())),
                                            paid_at: crate::platform::timestamp::now_secs(),
                                        };
                                        if let Err(e) = shop_store::save_crash_receipt(&pre_receipt).await {
                                            log::warn!("Failed to persist pre-payment receipt for {oid}: {e}");
                                        }
                                        match coordinator::pay_via_rail(&rail, &t, None).await {
                                            CoordinatorPayOutcome::Paid { proof_medium, proof, .. } => {
                                                let paid_receipt = crate::stores::shop_database::PersistedShopReceipt {
                                                    proof_medium: proof_medium.clone(),
                                                    proof: proof.clone(),
                                                    paid_at: crate::platform::timestamp::now_secs(),
                                                    ..pre_receipt
                                                };
                                                let _ = shop_store::save_crash_receipt(&paid_receipt).await;
                                                match shop_store::record_buyer_order_payment(&oid, &proof_medium, &proof).await {
                                                    Ok(()) => {
                                                        let _ = shop_store::remove_crash_receipt(&receipt_id).await;
                                                        if let Ok(mut w) = pending_proof_retry.try_write() {
                                                            *w = None;
                                                        }
                                                        on_paid.call(());
                                                    }
                                                    Err(e) => {
                                                        if let Ok(mut w) = pending_proof_retry.try_write() {
                                                            *w = Some((oid.clone(), proof_medium, proof));
                                                        }
                                                        if let Ok(mut w) = pay_order_error.try_write() {
                                                            *w = Some(format!(
                                                                "Payment succeeded and receipt was saved, but proof delivery failed: {e}"
                                                            ));
                                                        }
                                                    }
                                                }
                                            }
                                            CoordinatorPayOutcome::Ambiguous { reason, .. } => {
                                                if let Ok(mut w) = ambiguous_order_lock.try_write() {
                                                    *w = Some((oid, reason.clone()));
                                                }
                                                if let Ok(mut w) = pay_order_error.try_write() {
                                                    *w = Some(reason);
                                                }
                                            }
                                            CoordinatorPayOutcome::Failed { reason, .. } => {
                                                let _ = shop_store::remove_crash_receipt(&receipt_id).await;
                                                if let Ok(mut w) = pay_order_error.try_write() {
                                                    *w = Some(reason);
                                                }
                                            }
                                        }
                                        if let Ok(mut w) = paying_order.try_write() {
                                            *w = false;
                                        }
                                    },
                                );
                            },
                            if *paying_order.read() { "Paying..." } else { "Pay Order Now" }
                        }
                    }
                }
            } else if let Some((alt_method, ref alt_ref, alt_label)) = alt_type2_request {
                {
                    let oid_alt = order_id_for_pay.clone();
                    let alt_ref_for_qr = alt_ref.clone();
                    let alt_placeholder = match alt_method {
                        "bitcoin" => "64-hex Bitcoin txid",
                        "ecash" => "Cashu token (cashuA.../cashuB...)",
                        _ => "Optional 64-hex Lightning preimage",
                    };
                    rsx! {
                        div { class: "rounded-xl border border-primary/30 bg-background/70 p-3.5 space-y-3",
                            p { class: "font-semibold text-foreground", "{alt_label}" }
                            div { class: "flex justify-center",
                                div { class: "bg-white p-3 rounded-lg",
                                    crate::components::QrCodeSvg {
                                        value: alt_ref_for_qr.clone(),
                                        label: Some(alt_label.to_string()),
                                        class: Some("w-36 h-36".to_string()),
                                    }
                                }
                            }
                            div { class: "flex items-center gap-2",
                                code { class: "text-[11px] font-mono break-all flex-1 bg-background p-2 rounded border border-border", "{alt_ref}" }
                                CopyButton {
                                    value: alt_ref.clone(),
                                    icon: true,
                                    label: String::new(),
                                    copied_label: String::new(),
                                    title: "Copy payment request".to_string(),
                                    class: "p-2 hover:bg-accent rounded transition shrink-0".to_string(),
                                }
                            }
                            {
                                #[cfg(feature = "external_payment_uris")]
                                {
                                    let ext_uri = if alt_method == "bitcoin" {
                                        if alt_ref.to_ascii_lowercase().starts_with("bitcoin:") {
                                            Some(alt_ref.clone())
                                        } else {
                                            Some(format!("bitcoin:{alt_ref}"))
                                        }
                                    } else if alt_method == "lightning" {
                                        if alt_ref.to_ascii_lowercase().starts_with("lightning:") {
                                            Some(alt_ref.clone())
                                        } else {
                                            Some(format!("lightning:{alt_ref}"))
                                        }
                                    } else {
                                        None
                                    };
                                    if let Some(uri) = ext_uri {
                                        rsx! {
                                            a {
                                                href: "{uri}",
                                                class: "block w-full text-center py-1.5 rounded-lg font-semibold border border-primary/40 bg-primary/10 text-primary hover:bg-primary/15",
                                                "Open in External Wallet"
                                            }
                                        }
                                    } else {
                                        rsx! {}
                                    }
                                }
                                #[cfg(not(feature = "external_payment_uris"))]
                                {
                                    rsx! {}
                                }
                            }
                            input {
                                r#type: "text",
                                class: "w-full px-3 py-2 bg-background border border-border rounded-lg font-mono text-xs",
                                placeholder: "{alt_placeholder}",
                                value: "{manual_alt_proof}",
                                oninput: move |e| manual_alt_proof.set(e.value()),
                            }
                            button {
                                r#type: "button",
                                disabled: has_pending_amount_review,
                                class: "w-full py-2 rounded-lg font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                                onclick: move |_| {
                                    let raw = manual_alt_proof.read().trim().to_string();
                                    let proof = if raw.is_empty() && alt_method == "lightning" {
                                        "manual_payment".to_string()
                                    } else {
                                        raw
                                    };
                                    let oid_c = oid_alt.clone();
                                    crate::platform::spawn::spawn_forever_catch_unwind(
                                        "record_alt_type2_payment",
                                        async move {
                                            match shop_store::record_buyer_order_payment(&oid_c, alt_method, &proof).await {
                                                Ok(()) => {
                                                    if let Ok(mut w) = manual_alt_proof.try_write() {
                                                        w.clear();
                                                    }
                                                    on_paid.call(());
                                                }
                                                Err(e) => {
                                                    if let Ok(mut w) = pay_order_error.try_write() {
                                                        *w = Some(format!("Could not record payment proof: {e}"));
                                                    }
                                                }
                                            }
                                        },
                                    );
                                },
                                "Submit Payment Proof"
                            }
                        }
                    }
                }
            } else {
                p { class: "text-muted-foreground",
                    "Your Pay-Later order was delivered to the seller. Once they send a Lightning, Cashu, BCH, Bitcoin, or Scruple payment request, you can settle it right here."
                }
            }
        }
    }
}
