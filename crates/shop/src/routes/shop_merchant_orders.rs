//! Unified Seller Orders Triage Workbench (`/marketplace/merchant/orders`).
//!
//! Features:
//! - 6-Queue `SellerOrderQueue` triage tabs (`Paid — Fulfill`, `Payment Reported — Verify`,
//!   `Unpaid — Review`, `Shipped`, `Closed`, `All`) ordered by `seller_priority_rank()`
//! - Master-detail split layout with O(1) `use_set_compare` selection & `PanelErrorBoundary`
//! - `BuyerTrustEvidence` card (WoT status, NIP-05, prior completed/cancelled orders, spend)
//! - 1-click NWC (`generate_and_send_seller_nwc_invoice`), 1-click Cashu mint invoice
//!   (`generate_and_send_seller_cashu_invoice`), BCH fresh HD receive, Scruple eCash/L1, + manual paste
//! - Full BCH Fulcrum (DSProof + SPV Merkle) & Scruple Electrum/eCash verification + `"Mark Payment Verified"`
//! - Flow-aware fulfillment: Physical tracking, Digital delivery (`deliver_digital_order`),
//!   Event Market handoff (`send_event_handoff_update`), causal `reopen_cancelled_seller_order`
//! - Chronological `OrderTimelineView` + inline Kind-16 Type-5 `OrderInlineChatPanel`

use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{
    ArrowLeftIcon, CheckCircleIcon, MailIcon, RefreshIcon, SendIcon, ShieldIcon, ShoppingBagIcon,
    ZapOutlineIcon,
};
use crate::components::shop::OrderStatusBadge;
use crate::components::{
    flow_kind_badge, order_date, use_shop_orders, CopyButton, OrderDigitalDeliveryCard,
    OrderInlineChatPanel, OrderListRow, OrderPickupQrCard, OrderSide, OrderTimelineView,
    PanelErrorBoundary, WotAuthorCue,
};
use crate::routes::shop::header::{ShopHeader, ShopHubTab};
use crate::stores::{auth_store, nwc_store, profiles, shop_store};
use crate::utils::format::{format_npub_short, format_sats_with_separator};
#[cfg(any(feature = "scruple", feature = "bch"))]
use crate::utils::nip99::OrderPaymentOption;
use crate::utils::nip99::{
    extract_product_name_from_coordinate, OrderFlowKind, OrderStatus, SellerOrderQueue,
    ShippingStatus, ShopOrder,
};
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::time::Duration;

const QUEUE_TABS: [SellerOrderQueue; 6] = [
    SellerOrderQueue::All,
    SellerOrderQueue::PaidFulfill,
    SellerOrderQueue::VerifyPayment,
    SellerOrderQueue::UnpaidReview,
    SellerOrderQueue::Shipped,
    SellerOrderQueue::Closed,
];

#[component]
pub fn ShopMerchantOrders() -> Element {
    let navigator = use_navigator();
    let toast = consume_toast();
    let shop_orders = use_shop_orders(OrderSide::Seller);

    let mut active_queue = use_signal(|| SellerOrderQueue::All);
    let mut selected_order_id = use_signal(|| Option::<String>::None);
    let mut updating = use_signal(|| false);
    let mut tracking_number = use_signal(String::new);
    let mut carrier = use_signal(String::new);
    let mut payment_req_input = use_signal(String::new);
    let mut sending_payment_req = use_signal(|| false);
    // Digital delivery form state
    let mut digital_url = use_signal(String::new);
    let mut digital_license = use_signal(String::new);
    let mut digital_sha256 = use_signal(String::new);
    let mut digital_note = use_signal(String::new);

    #[cfg(feature = "scruple")]
    let mut scruple_verify_busy = use_signal(|| false);
    #[cfg(feature = "scruple")]
    let mut scruple_verify_status = use_signal(|| None::<Result<String, String>>);
    #[cfg(feature = "scruple")]
    let mut scruple_verify_addr_input = use_signal(String::new);
    #[cfg(feature = "bch")]
    let mut bch_verify_busy = use_signal(|| false);
    #[cfg(feature = "bch")]
    let mut bch_verify_status = use_signal(|| None::<Result<String, String>>);

    let active_compare =
        use_set_compare(move || selected_order_id.read().clone().unwrap_or_default());

    let all_orders = shop_orders.orders.read().clone();
    let mut shown: Vec<ShopOrder> = all_orders
        .iter()
        .filter(|o| {
            let q = *active_queue.read();
            q == SellerOrderQueue::All || o.seller_queue() == q
        })
        .cloned()
        .collect();
    shown.sort_compact_by(|a, b| {
        a.seller_priority_rank()
            .cmp(&b.seller_priority_rank())
            .then_with(|| b.created_at.cmp(&a.created_at))
    });

    let selected_order: Option<ShopOrder> = selected_order_id
        .read()
        .as_ref()
        .and_then(|id| all_orders.iter().find(|o| &o.order_id == id).cloned());
    let has_selected = selected_order.is_some();

    let urgent_count = all_orders
        .iter()
        .filter(|o| {
            matches!(
                o.seller_queue(),
                SellerOrderQueue::PaidFulfill
                    | SellerOrderQueue::VerifyPayment
                    | SellerOrderQueue::UnpaidReview
            )
        })
        .count();

    let signed_in = auth_store::is_authenticated();

    rsx! {
        document::Title { "Seller Orders · Marketplace · nostr.blue" }
        div { class: "min-h-screen bg-background pb-mobile-shell sm:pb-safe-player",
            ShopHeader { active_tab: ShopHubTab::Seller }

            if !signed_in {
                div { class: "max-w-xl mx-auto px-4 py-12",
                    crate::components::ApiAuthRequiredState {
                        description: Some("Sign in to triage and fulfill your incoming shop orders.".to_string()),
                        back_to: Some(crate::route_paths::shop_merchant().into()),
                        back_label: "Back to Seller Studio".to_string(),
                    }
                }
            } else {
                div { class: "max-w-6xl mx-auto px-4 py-5 space-y-5",
                    // Studio / Orders sub-navigation bar
                    div { class: "flex flex-wrap items-center justify-between gap-3 border-b border-border/70 pb-3",
                        div { class: "flex items-center gap-2",
                            Link {
                                to: crate::route_paths::shop_merchant(),
                                class: "px-3.5 py-1.5 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition",
                                "Studio & Catalog"
                            }
                            Link {
                                to: crate::route_paths::shop_merchant_orders(),
                                class: "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full text-xs font-semibold bg-foreground text-background transition",
                                "Orders Triage"
                                if urgent_count > 0 {
                                    span { class: "px-1.5 py-0.5 rounded-full text-[10px] leading-none font-bold bg-background/20 text-background tabular-nums",
                                        "{urgent_count}"
                                    }
                                }
                            }
                        }
                        button {
                            r#type: "button",
                            disabled: *shop_orders.loading.read(),
                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl text-xs font-medium border border-border bg-card hover:bg-accent transition cursor-pointer",
                            onclick: move |_| shop_orders.reload.call(()),
                            RefreshIcon { class: "w-3.5 h-3.5" }
                            if *shop_orders.loading.read() { "Syncing..." } else { "Refresh" }
                        }
                    }

                    // 6-Queue Seller Triage Strip
                    div { class: "flex items-center gap-1.5 overflow-x-auto scrollbar-hide pb-0.5",
                        for q in QUEUE_TABS {
                            {
                                let count = if q == SellerOrderQueue::All {
                                    all_orders.len()
                                } else {
                                    all_orders.iter().filter(|o| o.seller_queue() == q).count()
                                };
                                let is_act = *active_queue.read() == q;
                                rsx! {
                                    button {
                                        key: "sq-{q.label()}",
                                        r#type: "button",
                                        class: if is_act {
                                            "px-3 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground shrink-0 cursor-pointer transition"
                                        } else {
                                            "px-3 py-1.5 rounded-full text-xs font-medium bg-muted/70 text-muted-foreground hover:text-foreground shrink-0 cursor-pointer transition"
                                        },
                                        onclick: move |_| active_queue.set(q),
                                        "{q.label()} "
                                        span { class: "opacity-70 tabular-nums", "({count})" }
                                    }
                                }
                            }
                        }
                    }

                    if *shop_orders.loading.read() && all_orders.is_empty() {
                        div { class: "grid grid-cols-1 lg:grid-cols-12 gap-5 animate-pulse",
                            div { class: "lg:col-span-5 space-y-3",
                                for i in 0..4 {
                                    div { key: "mskel-{i}", class: "h-28 rounded-2xl bg-muted/60" }
                                }
                            }
                            div { class: "hidden lg:block lg:col-span-7 h-96 rounded-2xl bg-muted/40" }
                        }
                    } else if all_orders.is_empty() {
                        div { class: "rounded-3xl border border-border/80 bg-card p-12 text-center space-y-3",
                            div { class: "w-14 h-14 mx-auto rounded-2xl bg-muted flex items-center justify-center text-muted-foreground",
                                ShoppingBagIcon { class: "w-7 h-7" }
                            }
                            h2 { class: "text-lg font-bold text-foreground", "No Incoming Orders Yet" }
                            p { class: "text-xs text-muted-foreground max-w-sm mx-auto",
                                "Incoming buyer orders, payment proofs, and fulfillment queues will appear here automatically."
                            }
                        }
                    } else {
                        div { class: "grid grid-cols-1 lg:grid-cols-12 gap-5 items-start",
                            // Left Column: Priority-sorted triage queue
                            div {
                                class: if has_selected {
                                    "hidden lg:block lg:col-span-5 space-y-2.5"
                                } else {
                                    "lg:col-span-5 space-y-2.5"
                                },
                                if shown.is_empty() {
                                    div { class: "rounded-2xl border border-border bg-card p-8 text-center text-xs text-muted-foreground",
                                        "No orders in this queue."
                                    }
                                } else {
                                    for order in shown.iter() {
                                        {
                                            let row_track = order.tracking_number.clone().unwrap_or_default();
                                            let row_carrier = order.carrier.clone().unwrap_or_default();
                                            let row_dl_url = order.download_url.clone().unwrap_or_default();
                                            let row_dl_lic = order.license_key.clone().unwrap_or_default();
                                            let row_dl_sha = order.digital_content_hash.clone().unwrap_or_default();
                                            rsx! {
                                                OrderListRow {
                                                    key: "so-{order.order_id}",
                                                    order: order.clone(),
                                                    side: OrderSide::Seller,
                                                    active_compare,
                                                    on_select: move |id: String| {
                                                        tracking_number.set(row_track.clone());
                                                        carrier.set(row_carrier.clone());
                                                        digital_url.set(row_dl_url.clone());
                                                        digital_license.set(row_dl_lic.clone());
                                                        digital_sha256.set(row_dl_sha.clone());
                                                        #[cfg(feature = "scruple")]
                                                        scruple_verify_status.set(None);
                                                        #[cfg(feature = "bch")]
                                                        bch_verify_status.set(None);
                                                        selected_order_id.set(Some(id));
                                                    },
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            // Right Column: Seller Fulfillment Workbench
                            div {
                                class: if has_selected {
                                    "lg:col-span-7 lg:sticky lg:top-28"
                                } else {
                                    "hidden lg:block lg:col-span-7 lg:sticky lg:top-28"
                                },
                                PanelErrorBoundary { label: "seller order detail",
                                    if let Some(order) = selected_order {
                                        {
                                            let buyer_pk = order.buyer_pubkey.clone();
                                            let buyer_name = profiles::get_profile_tracked(&buyer_pk)
                                                .and_then(|p| p.display_name.or(p.name))
                                                .filter(|s| !s.trim().is_empty())
                                                .unwrap_or_else(|| format_npub_short(&buyer_pk));
                                            let buyer_trust = shop_store::collect_buyer_trust_evidence(
                                                &buyer_pk,
                                                &all_orders,
                                            );
                                            let (flow_lbl, flow_cls) = flow_kind_badge(order.flow_kind());
                                            let flow = order.flow_kind();
                                            let oid = order.order_id.clone();
                                            let reload_cb = shop_orders.reload;
                                            let dm_pk = buyer_pk.clone();

                                            rsx! {
                                                div { class: "rounded-3xl border border-border/80 bg-card p-5 space-y-5",
                                                    button {
                                                        r#type: "button",
                                                        class: "lg:hidden inline-flex items-center gap-1.5 text-xs font-semibold text-primary cursor-pointer",
                                                        onclick: move |_| selected_order_id.set(None),
                                                        ArrowLeftIcon { class: "w-3.5 h-3.5" }
                                                        "All Orders"
                                                    }

                                                    // Header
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
                                                                span { class: "px-2 py-0.5 rounded-full text-[11px] font-medium bg-muted text-foreground",
                                                                    "{order.seller_queue().label()}"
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

                                                    // Buyer Trust Evidence Card
                                                    div { class: "rounded-2xl border border-border/70 bg-muted/25 p-3.5 space-y-2 text-xs",
                                                        div { class: "flex items-center justify-between gap-2",
                                                            div { class: "flex items-center gap-2 min-w-0",
                                                                ShieldIcon { class: "w-4 h-4 text-primary shrink-0" }
                                                                span { class: "font-bold text-foreground truncate", "{buyer_name}" }
                                                                WotAuthorCue { author_pubkey: buyer_pk.clone() }
                                                                if buyer_trust.wot_trusted {
                                                                    span { class: "px-1.5 py-0.5 rounded bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 text-[10px] font-semibold",
                                                                        "In WoT"
                                                                    }
                                                                }
                                                            }
                                                            button {
                                                                r#type: "button",
                                                                class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-semibold cursor-pointer shrink-0",
                                                                onclick: move |_| {
                                                                    crate::stores::dms::open_conversation_with(dm_pk.clone());
                                                                    navigator.push(crate::route_paths::dms());
                                                                },
                                                                MailIcon { class: "w-3 h-3" }
                                                                "DM Buyer"
                                                            }
                                                        }
                                                        div { class: "flex flex-wrap items-center gap-3 text-[11px] text-muted-foreground tabular-nums",
                                                            span { "Orders with you: {buyer_trust.total_orders_with_us}" }
                                                            span { "Completed: {buyer_trust.completed_orders_with_us}" }
                                                            if buyer_trust.cancelled_orders_with_us > 0 {
                                                                span { class: "text-amber-600 dark:text-amber-400",
                                                                    "Cancelled: {buyer_trust.cancelled_orders_with_us}"
                                                                }
                                                            }
                                                            if buyer_trust.total_sats_spent > 0 {
                                                                span { "History: {format_sats_with_separator(buyer_trust.total_sats_spent)} sats" }
                                                            }
                                                        }
                                                    }

                                                    // Items & Shipping Address
                                                    div { class: "space-y-2 text-xs",
                                                        div { class: "rounded-2xl border border-border/70 bg-background/60 divide-y divide-border/50",
                                                            for (idx, item) in order.items.iter().enumerate() {
                                                                div {
                                                                    key: "soi-{idx}-{item.product_coordinate}",
                                                                    class: "px-3.5 py-2 flex items-center justify-between gap-2",
                                                                    span { class: "font-medium text-foreground truncate",
                                                                        "{extract_product_name_from_coordinate(&item.product_coordinate)}"
                                                                    }
                                                                    span { class: "font-mono text-muted-foreground shrink-0", "×{item.quantity}" }
                                                                }
                                                            }
                                                        }
                                                        if let Some(ref addr) = order.shipping_address {
                                                            div { class: "rounded-xl border border-border/60 bg-muted/20 p-3 space-y-1",
                                                                span { class: "text-[11px] font-bold uppercase tracking-wider text-muted-foreground", "Ship To" }
                                                                p { class: "whitespace-pre-line text-foreground", "{addr}" }
                                                            }
                                                        }
                                                    }

                                                    // Event Pickup Claim Code (for merchant verification at booth)
                                                    OrderPickupQrCard { order: order.clone() }
                                                    OrderDigitalDeliveryCard { order: order.clone() }

                                                    // ── 1-Click & Manual Invoicing (unpaid Pending orders) ──
                                                    if order.paid_at.is_none() && order.status == OrderStatus::Pending {
                                                        {
                                                            let oid_nwc = oid.clone();
                                                            #[cfg(feature = "cashu")]
                                                            let oid_cashu = oid.clone();
                                                            let oid_req = oid.clone();
                                                            #[cfg(feature = "bch")]
                                                            let oid_bch = oid.clone();
                                                            #[cfg(feature = "scruple")]
                                                            let oid_xsl = oid.clone();
                                                            let sats = order.amount_sats;
                                                            let is_btc = !order.is_bch() && !order.is_scruple();
                                                            rsx! {
                                                                div { class: "rounded-2xl border border-primary/30 bg-primary/5 p-4 space-y-3 text-xs",
                                                                    h3 { class: "font-bold text-foreground", "Send Payment Request (Kind 16)" }

                                                                    // 1-Click instant invoice generation buttons
                                                                    div { class: "flex flex-wrap gap-2",
                                                                        if is_btc && nwc_store::is_connected() && sats > 0 {
                                                                            button {
                                                                                r#type: "button",
                                                                                disabled: *sending_payment_req.read(),
                                                                                class: "inline-flex items-center gap-1.5 px-3 py-2 rounded-xl font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                                                                                onclick: move |_| {
                                                                                    let o = oid_nwc.clone();
                                                                                    let t = toast;
                                                                                    sending_payment_req.set(true);
                                                                                    spawn(async move {
                                                                                        match shop_store::generate_and_send_seller_nwc_invoice(&o, sats, &format!("Order {o}")).await {
                                                                                            Ok(_) => {
                                                                                                t.success("NWC Lightning invoice sent to buyer".to_string(), ToastOptions::new().duration(Duration::from_secs(3)));
                                                                                                reload_cb.call(());
                                                                                            }
                                                                                            Err(e) => t.error(e, ToastOptions::new().duration(Duration::from_secs(4))),
                                                                                        }
                                                                                        sending_payment_req.set(false);
                                                                                    });
                                                                                },
                                                                                ZapOutlineIcon { class: "w-3.5 h-3.5" }
                                                                                "1-Click NWC Invoice ({format_sats_with_separator(sats)} sats)"
                                                                            }
                                                                        }
                                                                        {
                                                                            #[cfg(feature = "cashu")]
                                                                            {
                                                                                let mint_opt = nostrblue_core::lifecycle::shop_wallet_settlement_port()
                                                                                    .and_then(|p| p.get_own_cashu_mints().into_iter().next());
                                                                                if is_btc && sats > 0 && let Some(mint_url) = mint_opt {
                                                                                    rsx! {
                                                                                        button {
                                                                                            r#type: "button",
                                                                                            disabled: *sending_payment_req.read(),
                                                                                            class: "inline-flex items-center gap-1.5 px-3 py-2 rounded-xl font-semibold border border-purple-500/40 bg-purple-500/10 text-purple-700 dark:text-purple-300 hover:bg-purple-500/20 disabled:opacity-50 cursor-pointer",
                                                                                            onclick: move |_| {
                                                                                                let o = oid_cashu.clone();
                                                                                                let m = mint_url.clone();
                                                                                                let t = toast;
                                                                                                sending_payment_req.set(true);
                                                                                                spawn(async move {
                                                                                                    match shop_store::generate_and_send_seller_cashu_invoice(&o, m, sats, &format!("Order {o}")).await {
                                                                                                        Ok(_) => {
                                                                                                            t.success("Cashu mint Lightning invoice sent".to_string(), ToastOptions::new().duration(Duration::from_secs(3)));
                                                                                                            reload_cb.call(());
                                                                                                        }
                                                                                                        Err(e) => t.error(e, ToastOptions::new().duration(Duration::from_secs(4))),
                                                                                                    }
                                                                                                    sending_payment_req.set(false);
                                                                                                });
                                                                                            },
                                                                                            "1-Click Cashu Invoice"
                                                                                        }
                                                                                    }
                                                                                } else {
                                                                                    rsx! {}
                                                                                }
                                                                            }
                                                                            #[cfg(not(feature = "cashu"))]
                                                                            {
                                                                                rsx! {}
                                                                            }
                                                                        }
                                                                        {
                                                                            #[cfg(feature = "bch")]
                                                                            if order.is_bch()
                                                                                && nostrblue_core::lifecycle::shop_wallet_settlement_port()
                                                                                    .is_some_and(|p| p.is_bch_wallet_ready())
                                                                            {
                                                                                rsx! {
                                                                                    button {
                                                                                        r#type: "button",
                                                                                        disabled: *sending_payment_req.read(),
                                                                                        class: "px-3 py-2 rounded-xl font-semibold border border-emerald-500/40 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300 hover:bg-emerald-500/20 disabled:opacity-50 cursor-pointer",
                                                                                        onclick: move |_| {
                                                                                            let o = oid_bch.clone();
                                                                                            sending_payment_req.set(true);
                                                                                            spawn(async move {
                                                                                                if let Some(port) = nostrblue_core::lifecycle::shop_wallet_settlement_port()
                                                                                                    && let Ok(addr) = port.allocate_bch_receive_address().await
                                                                                                {
                                                                                                    let opts = vec![OrderPaymentOption {
                                                                                                        medium: "bch".into(),
                                                                                                        reference: "onchain".into(),
                                                                                                        detail: Some(addr),
                                                                                                    }];
                                                                                                    if shop_store::send_seller_payment_options(&o, opts).await.is_ok() {
                                                                                                        reload_cb.call(());
                                                                                                    }
                                                                                                }
                                                                                                sending_payment_req.set(false);
                                                                                            });
                                                                                        },
                                                                                        "Send Fresh BCH HD Address"
                                                                                    }
                                                                                }
                                                                            } else {
                                                                                rsx! {}
                                                                            }
                                                                            #[cfg(not(feature = "bch"))]
                                                                            {
                                                                                rsx! {}
                                                                            }
                                                                        }
                                                                        {
                                                                            #[cfg(feature = "scruple")]
                                                                            if order.is_scruple()
                                                                                && let Some(wallet_info) = nostrblue_core::lifecycle::shop_wallet_settlement_port()
                                                                                    .filter(|p| p.is_scruple_wallet_ready())
                                                                                    .and_then(|p| p.merchant_scruple_wallet_info())
                                                                            {
                                                                                let feds = wallet_info.federations;
                                                                                let lock_pk = wallet_info.tip_sqisign_pk;
                                                                                let l1_addr = wallet_info.current_l1_address;
                                                                                let has_sp_connector = wallet_info.has_scruplepay_connector;
                                                                                let order_grains = order.amount_grains.unwrap_or(0);
                                                                                let oid_sp = oid_xsl.clone();
                                                                                rsx! {
                                                                                    if has_sp_connector && order_grains >= 2 {
                                                                                        button {
                                                                                            r#type: "button",
                                                                                            disabled: *sending_payment_req.read(),
                                                                                            class: "px-3 py-2 rounded-xl font-semibold bg-teal-600 hover:bg-teal-700 text-white disabled:opacity-50 cursor-pointer",
                                                                                            onclick: move |_| {
                                                                                                let o = oid_sp.clone();
                                                                                                let t = toast;
                                                                                                sending_payment_req.set(true);
                                                                                                spawn(async move {
                                                                                                    let inv_res = match nostrblue_core::lifecycle::shop_wallet_settlement_port() {
                                                                                                        Some(port) => port.create_merchant_scruplepay_invoice(
                                                                                                            o.clone(),
                                                                                                            order_grains,
                                                                                                            format!("Order #{o}"),
                                                                                                        ).await,
                                                                                                        None => Err("Scruple wallet not available".to_string()),
                                                                                                    };
                                                                                                    match inv_res {
                                                                                                        Ok((_, checkout_url)) => {
                                                                                                            match shop_store::send_seller_payment_request(&o, "scruple", &checkout_url).await {
                                                                                                                Ok(_) => {
                                                                                                                    t.success("ScruplePay hosted checkout sent to buyer".to_string(), ToastOptions::new().duration(Duration::from_secs(3)));
                                                                                                                    reload_cb.call(());
                                                                                                                }
                                                                                                                Err(e) => t.error(e, ToastOptions::new().duration(Duration::from_secs(4))),
                                                                                                            }
                                                                                                        }
                                                                                                        Err(e) => t.error(e, ToastOptions::new().duration(Duration::from_secs(4))),
                                                                                                    }
                                                                                                    sending_payment_req.set(false);
                                                                                                });
                                                                                            },
                                                                                            "1-Click ScruplePay Checkout"
                                                                                        }
                                                                                    }
                                                                                    button {
                                                                                        r#type: "button",
                                                                                        disabled: *sending_payment_req.read(),
                                                                                        class: "px-3 py-2 rounded-xl font-semibold border border-teal-500/40 bg-teal-500/10 text-teal-700 dark:text-teal-300 hover:bg-teal-500/20 disabled:opacity-50 cursor-pointer",
                                                                                        onclick: move |_| {
                                                                                            let mut opts = Vec::new();
                                                                                            if let Some(ref pk) = lock_pk {
                                                                                                for (fed_id, _) in &feds {
                                                                                                    opts.push(OrderPaymentOption {
                                                                                                        medium: "scruple".into(),
                                                                                                        reference: "ecash".into(),
                                                                                                        detail: Some(format!("{fed_id}:{pk}")),
                                                                                                    });
                                                                                                }
                                                                                            }
                                                                                            if let Some(ref addr) = l1_addr {
                                                                                                opts.push(OrderPaymentOption {
                                                                                                    medium: "scruple".into(),
                                                                                                    reference: "onchain".into(),
                                                                                                    detail: Some(addr.clone()),
                                                                                                });
                                                                                            }
                                                                                            if opts.is_empty() { return; }
                                                                                            let o = oid_xsl.clone();
                                                                                            sending_payment_req.set(true);
                                                                                            spawn(async move {
                                                                                                if shop_store::send_seller_payment_options(&o, opts).await.is_ok() {
                                                                                                    reload_cb.call(());
                                                                                                }
                                                                                                sending_payment_req.set(false);
                                                                                            });
                                                                                        },
                                                                                        "Send Scruple eCash + L1 Options"
                                                                                    }
                                                                                }
                                                                            } else {
                                                                                rsx! {}
                                                                            }
                                                                            #[cfg(not(feature = "scruple"))]
                                                                            {
                                                                                rsx! {}
                                                                            }
                                                                        }
                                                                    }

                                                                    // Manual invoice paste input
                                                                    div { class: "flex gap-2",
                                                                        input {
                                                                            r#type: "text",
                                                                            class: "flex-1 px-3 py-2 rounded-xl border border-border bg-background text-xs font-mono",
                                                                            placeholder: "Or paste lnbc1..., creq..., bitcoincash:q..., xsl1..., scruple-ecash:..., https://pay.../i/...",
                                                                            value: "{payment_req_input}",
                                                                            oninput: move |e| payment_req_input.set(e.value()),
                                                                        }
                                                                        button {
                                                                            r#type: "button",
                                                                            disabled: *sending_payment_req.read() || payment_req_input.read().trim().is_empty(),
                                                                            class: "inline-flex items-center gap-1 px-3 py-2 rounded-xl font-semibold bg-secondary text-secondary-foreground hover:bg-secondary/80 disabled:opacity-50 cursor-pointer shrink-0",
                                                                            onclick: move |_| {
                                                                                let req = payment_req_input.read().trim().to_string();
                                                                                if req.is_empty() { return; }
                                                                                let low = req.to_ascii_lowercase();
                                                                                let is_scruple_req = low.starts_with("xsl1")
                                                                                    || low.starts_with("scruple:")
                                                                                    || low.starts_with("scruple-ecash:")
                                                                                    || matches!(
                                                                                        nostrblue_protocol::scruple_uri::parse_scruple_input(&req),
                                                                                        Ok(
                                                                                            nostrblue_protocol::scruple_uri::ParsedScrupleInput::ScruplePayCheckoutUrl { .. }
                                                                                                | nostrblue_protocol::scruple_uri::ParsedScrupleInput::EcashPaymentRequest { .. }
                                                                                                | nostrblue_protocol::scruple_uri::ParsedScrupleInput::L1PaymentRequest { .. }
                                                                                        )
                                                                                    );
                                                                                let method = if low.starts_with("creq") {
                                                                                    "cashu"
                                                                                } else if is_scruple_req {
                                                                                    "scruple"
                                                                                } else if nostrblue_protocol::bch_tips::normalize_cashaddr(&req).is_ok() {
                                                                                    "bch"
                                                                                } else {
                                                                                    "lightning"
                                                                                };
                                                                                let o = oid_req.clone();
                                                                                sending_payment_req.set(true);
                                                                                spawn(async move {
                                                                                    if shop_store::send_seller_payment_request(&o, method, &req).await.is_ok() {
                                                                                        payment_req_input.set(String::new());
                                                                                        reload_cb.call(());
                                                                                    }
                                                                                    sending_payment_req.set(false);
                                                                                });
                                                                            },
                                                                            SendIcon { class: "w-3.5 h-3.5" }
                                                                            "Send"
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }

                                                    // ── Payment Proof & Multi-Asset Verification ──
                                                    if let Some(ref proof) = order.payment_proof {
                                                        {
                                                            let oid_verify = oid.clone();
                                                            rsx! {
                                                                div { class: "rounded-2xl border border-border/80 bg-muted/20 p-4 space-y-2.5 text-xs",
                                                                    div { class: "flex items-center justify-between gap-2",
                                                                        span { class: "font-bold text-foreground", "Payment Proof" }
                                                                        if let Some(ref m) = order.payment_method {
                                                                            span { class: "font-mono px-2 py-0.5 rounded bg-muted text-muted-foreground", "{m}" }
                                                                        }
                                                                    }
                                                                    div { class: "flex items-center gap-2",
                                                                        code { class: "text-[11px] font-mono break-all flex-1 bg-background px-2.5 py-1.5 rounded-lg border border-border",
                                                                            "{nostrblue_protocol::format::truncate_mid(proof, 32, 20, \"...\")}"
                                                                        }
                                                                        CopyButton {
                                                                            value: proof.clone(),
                                                                            icon: true,
                                                                            label: String::new(),
                                                                            copied_label: String::new(),
                                                                            title: "Copy proof".to_string(),
                                                                            class: "p-2 hover:bg-accent rounded transition shrink-0".to_string(),
                                                                        }
                                                                    }

                                                                    // On-chain BCH Fulcrum DSProof + SPV verification
                                                                    {
                                                                        #[cfg(feature = "bch")]
                                                                        {
                                                                            let is_bch_txid = order.is_bch()
                                                                                && proof.len() == 64
                                                                                && proof.chars().all(|c| c.is_ascii_hexdigit());
                                                                            let p_bch = proof.clone();
                                                                            let exp_bch = order.amount_bch_sats.unwrap_or(0);
                                                                            let oid_bch = oid.clone();
                                                                            let min_ts_bch = Some(order.created_at.saturating_sub(300));
                                                                            let addrs: Vec<String> = {
                                                                                let mut list = Vec::new();
                                                                                if let Some(a) = order.bch_onchain_option() {
                                                                                    list.push(a);
                                                                                }
                                                                                if list.is_empty() {
                                                                                    list = nostrblue_core::lifecycle::shop_wallet_settlement_port()
                                                                                        .map(|p| p.all_own_bch_receive_addresses())
                                                                                        .unwrap_or_default();
                                                                                }
                                                                                list
                                                                            };
                                                                            rsx! {
                                                                                if is_bch_txid && !addrs.is_empty() {
                                                                                    button {
                                                                                        r#type: "button",
                                                                                        disabled: *bch_verify_busy.read(),
                                                                                        class: "w-full py-2 rounded-xl font-semibold border border-emerald-500/40 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300 cursor-pointer",
                                                                                        onclick: move |_| {
                                                                                            let tx = p_bch.clone();
                                                                                            let ad = addrs.clone();
                                                                                            let oid_inner = oid_bch.clone();
                                                                                            bch_verify_busy.set(true);
                                                                                            bch_verify_status.set(None);
                                                                                            spawn(async move {
                                                                                                let fp = format!("bch:{}", tx.to_ascii_lowercase());
                                                                                                if shop_store::is_proof_consumed_by_other_order(&fp, &oid_inner).await {
                                                                                                    bch_verify_status.set(Some(Err("REPLAY DETECTED: this BCH txid was already verified on another order.".into())));
                                                                                                    bch_verify_busy.set(false);
                                                                                                    return;
                                                                                                }
                                                                                                let verify_res = match nostrblue_core::lifecycle::shop_wallet_settlement_port() {
                                                                                                    Some(port) => port.verify_bch_payment(tx, ad, exp_bch, min_ts_bch, true).await,
                                                                                                    None => Err("BCH wallet not available".to_string()),
                                                                                                };
                                                                                                match verify_res {
                                                                                                    Ok(v) if v.double_spend_detected => bch_verify_status.set(Some(Err("DOUBLE-SPEND DETECTED (DSProof)! Do NOT fulfill.".into()))),
                                                                                                    Ok(v) if v.paid_sats < exp_bch => bch_verify_status.set(Some(Err(format!("Underpaid: received {} sats.", v.paid_sats)))),
                                                                                                    Ok(v) => bch_verify_status.set(Some(Ok(format!("Verified {} ({} conf).", nostrblue_protocol::bch_tips::format_bch_auto(v.paid_sats), v.confirmations)))),
                                                                                                    Err(e) => bch_verify_status.set(Some(Err(e))),
                                                                                                }
                                                                                                bch_verify_busy.set(false);
                                                                                            });
                                                                                        },
                                                                                        if *bch_verify_busy.read() { "Verifying on Fulcrum..." } else { "Verify BCH Payment on Fulcrum" }
                                                                                    }
                                                                                }
                                                                                if let Some(ref res) = *bch_verify_status.read() {
                                                                                    match res {
                                                                                        Ok(m) => rsx! { p { class: "text-emerald-700 dark:text-emerald-300 bg-emerald-500/10 p-2 rounded-lg", "{m}" } },
                                                                                        Err(e) => rsx! { p { class: "text-destructive bg-destructive/10 p-2 rounded-lg font-semibold", "{e}" } },
                                                                                    }
                                                                                }
                                                                            }
                                                                        }
                                                                        #[cfg(not(feature = "bch"))]
                                                                        { rsx! {} }
                                                                    }

                                                                    // Scruple eCash claim + L1 Electrum verification
                                                                    {
                                                                        #[cfg(feature = "scruple")]
                                                                        {
                                                                            let is_scash = proof.starts_with("scashA");
                                                                            let is_l1_txid = order.is_scruple()
                                                                                && proof.len() == 64
                                                                                && proof.chars().all(|c| c.is_ascii_hexdigit());
                                                                            let p_sc = proof.clone();
                                                                            let p_l1 = proof.clone();
                                                                            let exp_g = order.amount_grains.unwrap_or(0);
                                                                            let oid_sc = oid.clone();
                                                                            let accepted_feds_sc: Vec<String> = order
                                                                                .scruple_ecash_option()
                                                                                .map(|(fid, _)| vec![fid])
                                                                                .unwrap_or_default();
                                                                            // Never fall back to `SCRUPLE_WALLET.current_l1_address()` (breaks after address
                                                                            // rotation — `P2-2`): require the order's stored L1 address or explicit merchant entry.
                                                                            let stored_l1_addr = order.scruple_l1_option().or_else(|| {
                                                                                order
                                                                                    .payment_request
                                                                                    .as_deref()
                                                                                    .and_then(|r| {
                                                                                        nostrblue_protocol::scruple_uri::parse_scruple_input(r).ok()
                                                                                    })
                                                                                    .and_then(|p| match p {
                                                                                        nostrblue_protocol::scruple_uri::ParsedScrupleInput::L1PaymentRequest {
                                                                                            address,
                                                                                            ..
                                                                                        } => Some(address),
                                                                                        _ => None,
                                                                                    })
                                                                            });
                                                                            let manual_addr_trim = scruple_verify_addr_input.read().trim().to_string();
                                                                            let l1_addr = stored_l1_addr.clone().or_else(|| {
                                                                                nostrblue_protocol::scruple_tips::is_valid_scruple_l1_address(&manual_addr_trim)
                                                                                    .then_some(manual_addr_trim)
                                                                            });
                                                                            rsx! {
                                                                                if is_scash {
                                                                                    button {
                                                                                        r#type: "button",
                                                                                        disabled: *scruple_verify_busy.read(),
                                                                                        class: "w-full py-2 rounded-xl font-semibold bg-teal-600 text-white hover:bg-teal-700 cursor-pointer",
                                                                                        onclick: move |_| {
                                                                                            let tok = p_sc.clone();
                                                                                            let oid_inner = oid_sc.clone();
                                                                                            let feds_inner = accepted_feds_sc.clone();
                                                                                            scruple_verify_busy.set(true);
                                                                                            scruple_verify_status.set(None);
                                                                                            spawn(async move {
                                                                                                let port_opt = nostrblue_core::lifecycle::shop_wallet_settlement_port();
                                                                                                let excluded_nfs: Vec<String> = shop_store::SELLER_ORDERS
                                                                                                    .peek()
                                                                                                    .iter()
                                                                                                    .filter(|o| o.order_id != oid_inner)
                                                                                                    .filter_map(|o| o.payment_proof.as_deref())
                                                                                                    .filter(|p| p.trim().starts_with("scashA"))
                                                                                                    .flat_map(|p| {
                                                                                                        port_opt
                                                                                                            .as_ref()
                                                                                                            .map(|port| port.extract_scruple_token_nullifiers_offline(p))
                                                                                                            .unwrap_or_default()
                                                                                                    })
                                                                                                    .collect();
                                                                                                let claim_res = match port_opt {
                                                                                                    Some(port) => port.receive_scruple_ecash_for_settlement(
                                                                                                        tok,
                                                                                                        exp_g,
                                                                                                        feds_inner,
                                                                                                        excluded_nfs,
                                                                                                    ).await,
                                                                                                    None => Err("Scruple wallet not available".to_string()),
                                                                                                };
                                                                                                match claim_res {
                                                                                                    Ok(claimed_grains) => {
                                                                                                        let _ = shop_store::mark_seller_payment_verified(&oid_inner).await;
                                                                                                        reload_cb.call(());
                                                                                                        scruple_verify_status.set(Some(Ok(format!(
                                                                                                            "Claimed ℈ {} into Scruple wallet and marked order paid.",
                                                                                                            nostrblue_protocol::scruple_tips::format_scruple_auto(claimed_grains)
                                                                                                        ))));
                                                                                                    }
                                                                                                    Err(e) => scruple_verify_status.set(Some(Err(e))),
                                                                                                }
                                                                                                scruple_verify_busy.set(false);
                                                                                            });
                                                                                        },
                                                                                        if *scruple_verify_busy.read() { "Claiming..." } else { "Claim Scruple eCash Token" }
                                                                                    }
                                                                                } else if is_l1_txid && stored_l1_addr.is_none() && l1_addr.is_none() {
                                                                                    div { class: "space-y-2 rounded-xl border border-amber-500/35 bg-amber-500/10 p-3",
                                                                                        p { class: "text-[11px] text-amber-800 dark:text-amber-200 font-medium",
                                                                                            "No L1 address was stored on this order — enter the exact Bech32m settlement address (xsl1p…/xsl1z…) to verify this TXID:"
                                                                                        }
                                                                                        input {
                                                                                            r#type: "text",
                                                                                            class: "w-full px-2.5 py-1.5 rounded-lg border border-border bg-background font-mono text-[11px]",
                                                                                            placeholder: "xsl1p… or xsl1z…",
                                                                                            value: "{scruple_verify_addr_input}",
                                                                                            oninput: move |e| scruple_verify_addr_input.set(e.value()),
                                                                                        }
                                                                                    }
                                                                                } else if is_l1_txid && let Some(addr) = l1_addr {
                                                                                    {
                                                                                        let oid_l1 = oid.clone();
                                                                                        let min_ts_l1 = i64::try_from(order.created_at.saturating_sub(300)).ok();
                                                                                        rsx! {
                                                                                            button {
                                                                                                r#type: "button",
                                                                                                disabled: *scruple_verify_busy.read(),
                                                                                                class: "w-full py-2 rounded-xl font-semibold border border-teal-500/40 bg-teal-500/10 text-teal-700 dark:text-teal-300 cursor-pointer",
                                                                                                onclick: move |_| {
                                                                                                    let tx = p_l1.clone();
                                                                                                    let a = addr.clone();
                                                                                                    let oid_inner = oid_l1.clone();
                                                                                                    scruple_verify_busy.set(true);
                                                                                                    scruple_verify_status.set(None);
                                                                                                    spawn(async move {
                                                                                                        let fp = format!("xsl_l1:{}", tx.to_ascii_lowercase());
                                                                                                        if shop_store::is_proof_consumed_by_other_order(&fp, &oid_inner).await {
                                                                                                            scruple_verify_status.set(Some(Err("REPLAY DETECTED: this Scruple L1 txid was already verified on another order.".into())));
                                                                                                            scruple_verify_busy.set(false);
                                                                                                            return;
                                                                                                        }
                                                                                                        let excluded: Vec<String> = shop_store::SELLER_ORDERS
                                                                                                            .peek()
                                                                                                            .iter()
                                                                                                            .filter(|o| o.order_id != oid_inner && o.payment_verified_at.is_some())
                                                                                                            .filter_map(|o| o.payment_proof.clone())
                                                                                                            .filter(|p| p.len() == 64 && p.bytes().all(|b| b.is_ascii_hexdigit()))
                                                                                                            .collect();
                                                                                                        let verify_res = match nostrblue_core::lifecycle::shop_wallet_settlement_port() {
                                                                                                            Some(port) => port.verify_scruple_l1_payment_detailed(tx, a, exp_g, min_ts_l1, excluded).await,
                                                                                                            None => Err("Scruple wallet not available".to_string()),
                                                                                                        };
                                                                                                        match verify_res {
                                                                                                            Ok(Some(v)) if v.double_spend_detected => scruple_verify_status.set(Some(Err("DOUBLE-SPEND DETECTED!".into()))),
                                                                                                            Ok(Some(v)) => {
                                                                                                                let spv = if v.spv_merkle_verified { ", SPV Merkle Verified" } else { "" };
                                                                                                                scruple_verify_status.set(Some(Ok(format!("Verified {} ({} conf{}).", nostrblue_protocol::scruple_tips::format_scruple_auto(v.paid_grains), v.confirmations, spv))));
                                                                                                            }
                                                                                                            Ok(None) => scruple_verify_status.set(Some(Err("Transaction not found, too old, replayed, or underpaid.".into()))),
                                                                                                            Err(e) => scruple_verify_status.set(Some(Err(e))),
                                                                                                        }
                                                                                                        scruple_verify_busy.set(false);
                                                                                                    });
                                                                                                },
                                                                                                if *scruple_verify_busy.read() { "Verifying..." } else { "Verify Scruple L1 Payment" }
                                                                                            }
                                                                                        }
                                                                                    }
                                                                                }
                                                                                if let Some(ref res) = *scruple_verify_status.read() {
                                                                                    match res {
                                                                                        Ok(m) => rsx! { p { class: "text-emerald-700 dark:text-emerald-300 bg-emerald-500/10 p-2 rounded-lg", "{m}" } },
                                                                                        Err(e) => rsx! { p { class: "text-destructive bg-destructive/10 p-2 rounded-lg font-semibold", "{e}" } },
                                                                                    }
                                                                                }
                                                                            }
                                                                        }
                                                                        #[cfg(not(feature = "scruple"))]
                                                                        { rsx! {} }
                                                                    }

                                                                    if order.payment_verified_at.is_none() {
                                                                        button {
                                                                            r#type: "button",
                                                                            disabled: *updating.read(),
                                                                            class: "inline-flex items-center gap-1.5 px-3 py-2 rounded-xl font-semibold bg-emerald-600 text-white hover:bg-emerald-700 disabled:opacity-50 cursor-pointer",
                                                                            onclick: move |_| {
                                                                                let o = oid_verify.clone();
                                                                                updating.set(true);
                                                                                spawn(async move {
                                                                                    let _ = shop_store::mark_seller_payment_verified(&o).await;
                                                                                    reload_cb.call(());
                                                                                    updating.set(false);
                                                                                });
                                                                            },
                                                                            CheckCircleIcon { class: "w-3.5 h-3.5" }
                                                                            "Mark Payment Verified"
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }

                                                    // ── Flow-Aware Fulfillment Actions ──
                                                    div { class: "pt-3 border-t border-border/70 space-y-3 text-xs",
                                                        h3 { class: "font-bold uppercase tracking-wider text-muted-foreground", "Fulfillment Actions" }

                                                        // Causal reopen for cancelled orders
                                                        if order.status == OrderStatus::Cancelled {
                                                            {
                                                                let oid_reopen = oid.clone();
                                                                let cancel_ev_id = order
                                                                    .timeline
                                                                    .iter()
                                                                    .rev()
                                                                    .find(|t| t.status.as_deref() == Some("cancelled"))
                                                                    .map(|t| t.event_id.clone())
                                                                    .unwrap_or_else(|| format!("cancel:{oid}"));
                                                                rsx! {
                                                                    button {
                                                                        r#type: "button",
                                                                        disabled: *updating.read(),
                                                                        class: "px-4 py-2 rounded-xl font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                                                                        onclick: move |_| {
                                                                            let o = oid_reopen.clone();
                                                                            let ce = cancel_ev_id.clone();
                                                                            updating.set(true);
                                                                            spawn(async move {
                                                                                let _ = shop_store::reopen_cancelled_seller_order(&o, OrderStatus::Confirmed, &ce).await;
                                                                                reload_cb.call(());
                                                                                updating.set(false);
                                                                            });
                                                                        },
                                                                        "Reopen Order (Restore to Confirmed)"
                                                                    }
                                                                }
                                                            }
                                                        } else if flow == OrderFlowKind::EventPickup {
                                                            // Event Market Pickup Handoff buttons
                                                            div { class: "flex flex-wrap gap-2",
                                                                for (ev_code, lbl, cls) in [
                                                                    ("future_market_ready", "Mark Ready for Pickup", "bg-primary text-primary-foreground"),
                                                                    ("future_market_handed_out", "Handed Out / Complete", "bg-emerald-600 text-white"),
                                                                    ("future_market_revoked", "Revoke Pickup Slot", "border border-destructive/40 text-destructive"),
                                                                ] {
                                                                    {
                                                                        let o = oid.clone();
                                                                        rsx! {
                                                                            button {
                                                                                key: "eh-{ev_code}",
                                                                                r#type: "button",
                                                                                disabled: *updating.read(),
                                                                                class: "px-3.5 py-2 rounded-xl font-semibold transition disabled:opacity-50 cursor-pointer {cls}",
                                                                                onclick: move |_| {
                                                                                    let o_c = o.clone();
                                                                                    updating.set(true);
                                                                                    spawn(async move {
                                                                                        let _ = shop_store::send_event_handoff_update(&o_c, ev_code, Some(lbl)).await;
                                                                                        reload_cb.call(());
                                                                                        updating.set(false);
                                                                                    });
                                                                                },
                                                                                "{lbl}"
                                                                            }
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        } else if flow == OrderFlowKind::Digital && order.status != OrderStatus::Completed {
                                                            // Digital Goods Delivery form
                                                            {
                                                                let oid_dig = oid.clone();
                                                                rsx! {
                                                                    div { class: "rounded-2xl border border-border/70 bg-background/60 p-3.5 space-y-2.5",
                                                                        input {
                                                                            r#type: "url",
                                                                            class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs",
                                                                            placeholder: "Download URL (https://...)",
                                                                            value: "{digital_url}",
                                                                            oninput: move |e| digital_url.set(e.value()),
                                                                        }
                                                                        div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2",
                                                                            input {
                                                                                r#type: "text",
                                                                                class: "px-3 py-2 rounded-xl border border-border bg-background text-xs font-mono",
                                                                                placeholder: "License key (optional)",
                                                                                value: "{digital_license}",
                                                                                oninput: move |e| digital_license.set(e.value()),
                                                                            }
                                                                            input {
                                                                                r#type: "text",
                                                                                class: "px-3 py-2 rounded-xl border border-border bg-background text-xs font-mono",
                                                                                placeholder: "SHA-256 hash (optional)",
                                                                                value: "{digital_sha256}",
                                                                                oninput: move |e| digital_sha256.set(e.value()),
                                                                            }
                                                                        }
                                                                        input {
                                                                            r#type: "text",
                                                                            class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs",
                                                                            placeholder: "Delivery note for buyer (optional)",
                                                                            value: "{digital_note}",
                                                                            oninput: move |e| digital_note.set(e.value()),
                                                                        }
                                                                        button {
                                                                            r#type: "button",
                                                                            disabled: *updating.read() || (digital_url.read().trim().is_empty() && digital_license.read().trim().is_empty()),
                                                                            class: "w-full py-2.5 rounded-xl font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                                                                            onclick: move |_| {
                                                                                let o = oid_dig.clone();
                                                                                let url = { let s = digital_url.read().trim().to_string(); (!s.is_empty()).then_some(s) };
                                                                                let lic = { let s = digital_license.read().trim().to_string(); (!s.is_empty()).then_some(s) };
                                                                                let sha = { let s = digital_sha256.read().trim().to_string(); (!s.is_empty()).then_some(s) };
                                                                                let note = { let s = digital_note.read().trim().to_string(); (!s.is_empty()).then_some(s) };
                                                                                updating.set(true);
                                                                                spawn(async move {
                                                                                    let _ = shop_store::deliver_digital_order(&o, url, lic, sha, note).await;
                                                                                    reload_cb.call(());
                                                                                    updating.set(false);
                                                                                });
                                                                            },
                                                                            "Deliver Digital Goods & Complete"
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        } else {
                                                            // Standard physical status & tracking progression
                                                            div { class: "space-y-3",
                                                                div { class: "flex flex-wrap gap-2",
                                                                    if order.status == OrderStatus::Pending {
                                                                        {
                                                                            let o = oid.clone();
                                                                            rsx! {
                                                                                button {
                                                                                    r#type: "button",
                                                                                    disabled: *updating.read(),
                                                                                    class: "px-3.5 py-2 rounded-xl font-semibold bg-emerald-600 text-white hover:bg-emerald-700 disabled:opacity-50 cursor-pointer",
                                                                                    onclick: move |_| {
                                                                                        let o_c = o.clone();
                                                                                        updating.set(true);
                                                                                        spawn(async move {
                                                                                            let _ = shop_store::update_order_status(&o_c, OrderStatus::Confirmed, None, None, None).await;
                                                                                            reload_cb.call(());
                                                                                            updating.set(false);
                                                                                        });
                                                                                    },
                                                                                    "Confirm Order"
                                                                                }
                                                                            }
                                                                        }
                                                                    }
                                                                    if order.status == OrderStatus::Confirmed {
                                                                        {
                                                                            let o = oid.clone();
                                                                            rsx! {
                                                                                button {
                                                                                    r#type: "button",
                                                                                    disabled: *updating.read(),
                                                                                    class: "px-3.5 py-2 rounded-xl font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                                                                                    onclick: move |_| {
                                                                                        let o_c = o.clone();
                                                                                        updating.set(true);
                                                                                        spawn(async move {
                                                                                            let _ = shop_store::update_order_status(&o_c, OrderStatus::Processing, None, None, None).await;
                                                                                            reload_cb.call(());
                                                                                            updating.set(false);
                                                                                        });
                                                                                    },
                                                                                    "Start Processing"
                                                                                }
                                                                            }
                                                                        }
                                                                    }
                                                                    if order.status != OrderStatus::Completed {
                                                                        {
                                                                            let o = oid.clone();
                                                                            rsx! {
                                                                                button {
                                                                                    r#type: "button",
                                                                                    disabled: *updating.read(),
                                                                                    class: "px-3.5 py-2 rounded-xl font-semibold border border-destructive/40 text-destructive hover:bg-destructive/10 disabled:opacity-50 cursor-pointer",
                                                                                    onclick: move |_| {
                                                                                        let o_c = o.clone();
                                                                                        updating.set(true);
                                                                                        spawn(async move {
                                                                                            let _ = shop_store::update_order_status(&o_c, OrderStatus::Cancelled, None, None, None).await;
                                                                                            reload_cb.call(());
                                                                                            updating.set(false);
                                                                                        });
                                                                                    },
                                                                                    "Cancel Order"
                                                                                }
                                                                            }
                                                                        }
                                                                    }
                                                                }
                                                                if order.status == OrderStatus::Processing || order.status == OrderStatus::Confirmed {
                                                                    {
                                                                        let o_ship = oid.clone();
                                                                        let o_del = oid.clone();
                                                                        rsx! {
                                                                            div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2",
                                                                                input {
                                                                                    r#type: "text",
                                                                                    class: "px-3 py-2 rounded-xl border border-border bg-background text-xs",
                                                                                    placeholder: "Tracking number",
                                                                                    value: "{tracking_number}",
                                                                                    oninput: move |e| tracking_number.set(e.value()),
                                                                                }
                                                                                input {
                                                                                    r#type: "text",
                                                                                    class: "px-3 py-2 rounded-xl border border-border bg-background text-xs",
                                                                                    placeholder: "Carrier (USPS, DHL, FedEx...)",
                                                                                    value: "{carrier}",
                                                                                    oninput: move |e| carrier.set(e.value()),
                                                                                }
                                                                            }
                                                                            div { class: "flex flex-wrap gap-2",
                                                                                button {
                                                                                    r#type: "button",
                                                                                    disabled: *updating.read(),
                                                                                    class: "px-4 py-2 rounded-xl font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                                                                                    onclick: move |_| {
                                                                                        let o_c = o_ship.clone();
                                                                                        let trk = { let s = tracking_number.read().trim().to_string(); (!s.is_empty()).then_some(s) };
                                                                                        let car = { let s = carrier.read().trim().to_string(); (!s.is_empty()).then_some(s) };
                                                                                        updating.set(true);
                                                                                        spawn(async move {
                                                                                            let _ = shop_store::update_order_status(&o_c, OrderStatus::Processing, Some(ShippingStatus::Shipped), trk, car).await;
                                                                                            reload_cb.call(());
                                                                                            updating.set(false);
                                                                                        });
                                                                                    },
                                                                                    "Mark as Shipped"
                                                                                }
                                                                                button {
                                                                                    r#type: "button",
                                                                                    disabled: *updating.read(),
                                                                                    class: "px-4 py-2 rounded-xl font-semibold bg-emerald-600 text-white hover:bg-emerald-700 disabled:opacity-50 cursor-pointer",
                                                                                    onclick: move |_| {
                                                                                        let o_c = o_del.clone();
                                                                                        updating.set(true);
                                                                                        spawn(async move {
                                                                                            let _ = shop_store::update_order_status(&o_c, OrderStatus::Completed, Some(ShippingStatus::Delivered), None, None).await;
                                                                                            reload_cb.call(());
                                                                                            updating.set(false);
                                                                                        });
                                                                                    },
                                                                                    "Mark Delivered / Complete"
                                                                                }
                                                                            }
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }

                                                    // Timeline & Inline Encrypted Chat
                                                    OrderTimelineView { order: order.clone() }
                                                    OrderInlineChatPanel {
                                                        order: order.clone(),
                                                        is_seller_side: true,
                                                        on_updated: move |_| reload_cb.call(()),
                                                    }
                                                }
                                            }
                                        }
                                    } else {
                                        div { class: "rounded-3xl border border-border/70 bg-card/60 p-12 text-center space-y-2 text-xs text-muted-foreground",
                                            ShoppingBagIcon { class: "w-9 h-9 mx-auto text-muted-foreground/40" }
                                            p { class: "text-sm font-semibold text-foreground", "Select an order to triage" }
                                            p { "Review buyer trust evidence, send 1-click NWC/Cashu/BCH/Scruple invoices, verify proofs, update tracking, or message buyers privately." }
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
