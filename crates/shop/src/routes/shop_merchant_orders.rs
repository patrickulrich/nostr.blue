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
    AlertTriangleIcon, ArrowLeftIcon, CameraIcon, CheckCircleIcon, FileIcon, LockIcon, MailIcon,
    RefreshIcon, SendIcon, ShieldIcon, ShoppingBagIcon, UploadIcon, ZapOutlineIcon,
};
use crate::components::shop::OrderStatusBadge;
use crate::components::{
    flow_kind_badge, order_date, use_shop_orders, CopyButton, OrderDigitalDeliveryCard,
    OrderFlowStepper, OrderInlineChatPanel, OrderListRow, OrderPickupQrCard,
    OrderReturnRequestBanner, OrderSide, OrderTimelineView, PanelErrorBoundary, WotAuthorCue,
};
use crate::hooks::{use_file_picker, use_stale_guard, FileSpec, PickedFile};
use crate::routes::shop::header::{ShopHeader, ShopHubTab};
use crate::stores::shop_database::{StockAdjustmentDecision, StockDecisionRecord};
use crate::stores::shop_store::{StockAdjustmentPlan, StockCasSnapshot};
use crate::stores::{auth_store, nwc_store, profiles, shop_store};
use crate::utils::format::{format_npub_short, format_sats_with_separator};
#[cfg(any(feature = "scruple", feature = "bch"))]
use crate::utils::nip99::OrderPaymentOption;
use crate::utils::nip99::{
    extract_product_name_from_coordinate, OrderFlowKind, OrderStatus, Product, SellerOrderQueue,
    ShippingStatus, ShopOrder,
};
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum DigitalDeliveryMode {
    EncryptedFile,
    HttpsLink,
}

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
    let mut tracking_url_input = use_signal(String::new);
    let mut pickup_verify_input = use_signal(String::new);
    let mut pickup_qr_scanner_open = use_signal(|| false);
    let mut payment_req_input = use_signal(String::new);
    let mut sending_payment_req = use_signal(|| false);
    // Digital delivery form state
    let mut digital_delivery_mode = use_signal(|| DigitalDeliveryMode::EncryptedFile);
    let mut digital_url = use_signal(String::new);
    let mut digital_license = use_signal(String::new);
    let mut digital_sha256 = use_signal(String::new);
    let mut digital_note = use_signal(String::new);
    let mut confirm_unpaid_digital = use_signal(|| false);
    let mut selected_encrypted_file = use_signal(|| Option::<PickedFile>::None);
    let mut encrypted_file_error = use_signal(|| Option::<String>::None);
    let encrypted_file_picker = use_file_picker();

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
        .and_then(|key| shop_store::find_order_by_key_or_id(&all_orders, key).cloned());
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
                            if *shop_orders.loading.read() { "{tr(\"common.loading\")}" } else { "{tr(\"common.refresh\")}" }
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
                                            let row_key = shop_store::order_composite_key(order);
                                            let row_track = order.tracking_number.clone().unwrap_or_default();
                                            let row_carrier = order.carrier.clone().unwrap_or_default();
                                            let row_track_url = order.safe_tracking_url().unwrap_or_default();
                                            let row_dl_url = order.safe_download_url().unwrap_or_default();
                                            let row_dl_lic = order.license_key.clone().unwrap_or_default();
                                            let row_dl_sha = order.digital_content_hash.clone().unwrap_or_default();
                                            rsx! {
                                                OrderListRow {
                                                    key: "so-{row_key}",
                                                    order: order.clone(),
                                                    side: OrderSide::Seller,
                                                    active_compare,
                                                    on_select: move |id: String| {
                                                        tracking_number.set(row_track.clone());
                                                        carrier.set(row_carrier.clone());
                                                        tracking_url_input.set(row_track_url.clone());
                                                        pickup_verify_input.set(String::new());
                                                        digital_url.set(row_dl_url.clone());
                                                        digital_license.set(row_dl_lic.clone());
                                                        digital_sha256.set(row_dl_sha.clone());
                                                        confirm_unpaid_digital.set(false);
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
                                            let oid = shop_store::order_composite_key(&order);
                                            let order_id_label = order.order_id.clone();
                                            let safe_tracking_url = order.safe_tracking_url();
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

                                                    // Flow-aware step timeline & causal reopen indicator
                                                    OrderFlowStepper { order: order.clone() }

                                                    // Structured Return / Refund / Exchange review banner (merchant Accept/Decline)
                                                    OrderReturnRequestBanner {
                                                        order: order.clone(),
                                                        is_seller_side: true,
                                                        on_updated: move |_| reload_cb.call(()),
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
                                                        if let Some(ref turl) = safe_tracking_url {
                                                            div { class: "rounded-xl border border-border/60 bg-muted/20 p-3 flex items-center gap-2",
                                                                span { class: "text-[11px] font-bold uppercase tracking-wider text-muted-foreground shrink-0", "Track Link" }
                                                                a {
                                                                    href: "{turl}",
                                                                    target: "_blank",
                                                                    rel: "noopener noreferrer",
                                                                    class: "text-primary hover:underline truncate font-medium",
                                                                    "{turl}"
                                                                }
                                                            }
                                                        }
                                                    }

                                                    // Event Pickup Claim Code (for merchant verification at booth)
                                                    OrderPickupQrCard { order: order.clone() }
                                                    OrderDigitalDeliveryCard { order: order.clone() }

                                                    // Seller Order Stock Adjustment Panel (CAS revision check + shortfall + Event Market reservation)
                                                    if order.status != OrderStatus::Cancelled
                                                        && (order.status != OrderStatus::Pending
                                                            || order.paid_at.is_some()
                                                            || order.payment_verified_at.is_some())
                                                    {
                                                        SellerStockAdjustmentPanel { order: order.clone() }
                                                    }

                                                    // ── 1-Click & Manual Invoicing (unpaid Pending orders) ──
                                                    if order.paid_at.is_none() && order.status == OrderStatus::Pending {
                                                        {
                                                            let oid_nwc = oid.clone();
                                                            let memo_nwc = format!("Order {order_id_label}");
                                                            #[cfg(feature = "cashu")]
                                                            let oid_cashu = oid.clone();
                                                            #[cfg(feature = "cashu")]
                                                            let memo_cashu = format!("Order {order_id_label}");
                                                            let oid_req = oid.clone();
                                                            #[cfg(feature = "bch")]
                                                            let oid_bch = oid.clone();
                                                            #[cfg(feature = "scruple")]
                                                            let oid_xsl = oid.clone();
                                                            #[cfg(feature = "scruple")]
                                                            let oid_sp_label = order_id_label.clone();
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
                                                                                    let memo = memo_nwc.clone();
                                                                                    let t = toast;
                                                                                    sending_payment_req.set(true);
                                                                                    spawn(async move {
                                                                                        match shop_store::generate_and_send_seller_nwc_invoice(&o, sats, &memo).await {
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
                                                                                                let memo = memo_cashu.clone();
                                                                                                let m = mint_url.clone();
                                                                                                let t = toast;
                                                                                                sending_payment_req.set(true);
                                                                                                spawn(async move {
                                                                                                    match shop_store::generate_and_send_seller_cashu_invoice(&o, m, sats, &memo).await {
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
                                                                                            let t = toast;
                                                                                            sending_payment_req.set(true);
                                                                                            spawn(async move {
                                                                                                if let Some(port) = nostrblue_core::lifecycle::shop_wallet_settlement_port() {
                                                                                                    match port.allocate_bch_receive_address().await {
                                                                                                        Ok(addr) => {
                                                                                                            // Strictly 3-element Type-2 tag (`P1-115`)
                                                                                                            let opts = vec![OrderPaymentOption {
                                                                                                                medium: "bch".into(),
                                                                                                                reference: addr,
                                                                                                                detail: None,
                                                                                                            }];
                                                                                                            match shop_store::send_seller_payment_options(&o, opts).await {
                                                                                                                Ok(()) => {
                                                                                                                    t.success("Fresh BCH address sent to buyer".to_string(), ToastOptions::new().duration(Duration::from_secs(3)));
                                                                                                                    reload_cb.call(());
                                                                                                                }
                                                                                                                Err(e) => t.error(e, ToastOptions::new().duration(Duration::from_secs(4))),
                                                                                                            }
                                                                                                        }
                                                                                                        Err(e) => t.error(e, ToastOptions::new().duration(Duration::from_secs(4))),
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
                                                                                let sp_disp = oid_sp_label.clone();
                                                                                rsx! {
                                                                                    if has_sp_connector && order_grains >= 2 {
                                                                                        button {
                                                                                            r#type: "button",
                                                                                            disabled: *sending_payment_req.read(),
                                                                                            class: "px-3 py-2 rounded-xl font-semibold bg-teal-600 hover:bg-teal-700 text-white disabled:opacity-50 cursor-pointer",
                                                                                            onclick: move |_| {
                                                                                                let o = oid_sp.clone();
                                                                                                let disp = sp_disp.clone();
                                                                                                let t = toast;
                                                                                                sending_payment_req.set(true);
                                                                                                spawn(async move {
                                                                                                    let inv_res = match nostrblue_core::lifecycle::shop_wallet_settlement_port() {
                                                                                                        Some(port) => port.create_merchant_scruplepay_invoice(
                                                                                                            disp.clone(),
                                                                                                            order_grains,
                                                                                                            format!("Order #{disp}"),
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
                                                                                            // Strictly 3-element Type-2 tags (`P1-115`)
                                                                                            if let Some(ref pk) = lock_pk {
                                                                                                for (fed_id, _) in &feds {
                                                                                                    opts.push(OrderPaymentOption {
                                                                                                        medium: "scruple_ecash".into(),
                                                                                                        reference: format!("{fed_id}:{pk}"),
                                                                                                        detail: None,
                                                                                                    });
                                                                                                }
                                                                                            }
                                                                                            if let Some(ref addr) = l1_addr {
                                                                                                opts.push(OrderPaymentOption {
                                                                                                    medium: "scruple_onchain".into(),
                                                                                                    reference: addr.clone(),
                                                                                                    detail: None,
                                                                                                });
                                                                                            }
                                                                                            if opts.is_empty() { return; }
                                                                                            let o = oid_xsl.clone();
                                                                                            let t = toast;
                                                                                            sending_payment_req.set(true);
                                                                                            spawn(async move {
                                                                                                match shop_store::send_seller_payment_options(&o, opts).await {
                                                                                                    Ok(()) => {
                                                                                                        t.success("Scruple payment options sent to buyer".to_string(), ToastOptions::new().duration(Duration::from_secs(3)));
                                                                                                        reload_cb.call(());
                                                                                                    }
                                                                                                    Err(e) => t.error(e, ToastOptions::new().duration(Duration::from_secs(4))),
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
                                                                            placeholder: "Or paste lnbc1..., lno1..., bc1..., creq..., bitcoincash:q..., xsl1..., https://pay.../i/...",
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
                                                                                let is_btc_addr = low.starts_with("bitcoin:")
                                                                                    || low.starts_with("bc1")
                                                                                    || ((req.starts_with('1') || req.starts_with('3'))
                                                                                        && (25..=35).contains(&req.len()));
                                                                                let method = if low.starts_with("creq") || low.starts_with("cashu:") {
                                                                                    "ecash"
                                                                                } else if is_scruple_req {
                                                                                    "scruple"
                                                                                } else if nostrblue_protocol::bch_tips::normalize_cashaddr(&req).is_ok() {
                                                                                    "bch"
                                                                                } else if is_btc_addr {
                                                                                    "bitcoin"
                                                                                } else {
                                                                                    "lightning"
                                                                                };
                                                                                let o = oid_req.clone();
                                                                                let t = toast;
                                                                                sending_payment_req.set(true);
                                                                                spawn(async move {
                                                                                    match shop_store::send_seller_payment_request(&o, method, &req).await {
                                                                                        Ok(()) => {
                                                                                            payment_req_input.set(String::new());
                                                                                            t.success("Payment request sent to buyer".to_string(), ToastOptions::new().duration(Duration::from_secs(3)));
                                                                                            reload_cb.call(());
                                                                                        }
                                                                                        Err(e) => t.error(e, ToastOptions::new().duration(Duration::from_secs(4))),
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
                                                                                                    Ok(v) if v.confirmed && !v.spv_merkle_verified => bch_verify_status.set(Some(Err("SPV Merkle proof verification failed for confirmed transaction. Do NOT fulfill.".into()))),
                                                                                                    Ok(v) if v.paid_sats < exp_bch => bch_verify_status.set(Some(Err(format!("Underpaid: received {} sats.", v.paid_sats)))),
                                                                                                    Ok(v) => {
                                                                                                        if v.confirmed {
                                                                                                            shop_store::record_consumed_proof_for_order(&fp, &oid_inner).await;
                                                                                                        }
                                                                                                        bch_verify_status.set(Some(Ok(format!("Verified {} ({} conf{}).", nostrblue_protocol::bch_tips::format_bch_auto(v.paid_sats), v.confirmations, if v.spv_merkle_verified { " · SPV verified" } else { "" }))));
                                                                                                    }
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

                                                                     // Scruple eCash claim + ScruplePay hosted notice + L1 Electrum verification
                                                                    {
                                                                        #[cfg(feature = "scruple")]
                                                                        {
                                                                            let is_scruplepay_settled = proof.trim().starts_with("scruplepay_settled:");
                                                                            let is_scash = !is_scruplepay_settled && proof.trim().starts_with("scashA");
                                                                            let is_l1_txid = !is_scruplepay_settled
                                                                                && order.is_scruple()
                                                                                && proof.len() == 64
                                                                                && proof.chars().all(|c| c.is_ascii_hexdigit());
                                                                            let is_cancelled = order.status == OrderStatus::Cancelled;
                                                                            let p_sc = proof.clone();
                                                                            let p_l1 = proof.clone();
                                                                            let exp_g = order.amount_grains.unwrap_or(0);
                                                                            let oid_sc = oid.clone();
                                                                            let accepted_feds_sc: Vec<String> = order
                                                                                .scruple_ecash_option()
                                                                                .map(|(fid, _)| vec![fid])
                                                                                .unwrap_or_default();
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
                                                                                if is_scruplepay_settled {
                                                                                    div { class: "rounded-xl border border-teal-500/35 bg-teal-500/10 p-2.5 text-[11px] text-teal-800 dark:text-teal-200",
                                                                                        "Hosted ScruplePay settlement reference — funds settle directly into your ScruplePay store (no raw bearer token swap required). Confirm settlement in your ScruplePay store, then click Mark Payment Verified."
                                                                                    }
                                                                                } else if is_scash && is_cancelled {
                                                                                    div { class: "rounded-xl border border-destructive/40 bg-destructive/10 p-2.5 text-[11px] text-destructive font-medium",
                                                                                        "Order is cancelled — reopen the order before claiming Scruple eCash bearer tokens."
                                                                                    }
                                                                                } else if is_scash {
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
                                                                                                let candidate_nfs: Vec<String> = port_opt
                                                                                                    .as_ref()
                                                                                                    .map(|port| port.extract_scruple_token_nullifiers_offline(&tok))
                                                                                                    .unwrap_or_default();
                                                                                                for nf in &candidate_nfs {
                                                                                                    let fp = format!("xsl_nf:{nf}");
                                                                                                    if shop_store::is_proof_consumed_by_other_order(&fp, &oid_inner).await {
                                                                                                        scruple_verify_status.set(Some(Err("REPLAY DETECTED: this Scruple eCash token was already verified on another order.".into())));
                                                                                                        scruple_verify_busy.set(false);
                                                                                                        return;
                                                                                                    }
                                                                                                }
                                                                                                let excluded_nfs: Vec<String> = {
                                                                                                    let seller_orders_snapshot = shop_store::SELLER_ORDERS.peek();
                                                                                                    shop_store::collect_verified_scruple_ecash_proofs(
                                                                                                        seller_orders_snapshot.as_slice(),
                                                                                                        &oid_inner,
                                                                                                    )
                                                                                                    .into_iter()
                                                                                                    .flat_map(|p| {
                                                                                                        port_opt
                                                                                                            .as_ref()
                                                                                                            .map(|port| port.extract_scruple_token_nullifiers_offline(p))
                                                                                                            .unwrap_or_default()
                                                                                                    })
                                                                                                    .collect()
                                                                                                };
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
                                                                                                        for nf in &candidate_nfs {
                                                                                                            shop_store::record_consumed_proof_for_order(&format!("xsl_nf:{nf}"), &oid_inner).await;
                                                                                                        }
                                                                                                        let _ = shop_store::mark_seller_payment_verified(&oid_inner).await;
                                                                                                        reload_cb.call(());
                                                                                                        scruple_verify_status.set(Some(Ok(format!(
                                                                                                            "Claimed {} into Scruple wallet and marked order paid.",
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
                                                                                                            .filter(|o| shop_store::order_composite_key(o) != oid_inner && o.payment_verified_at.is_some())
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
                                                                                                                shop_store::record_consumed_proof_for_order(&fp, &oid_inner).await;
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

                                                                    if order.payment_verified_at.is_none() && order.status != OrderStatus::Cancelled {
                                                                        button {
                                                                            r#type: "button",
                                                                            disabled: *updating.read(),
                                                                            class: "inline-flex items-center gap-1.5 px-3 py-2 rounded-xl font-semibold bg-emerald-600 text-white hover:bg-emerald-700 disabled:opacity-50 cursor-pointer",
                                                                            onclick: move |_| {
                                                                                let o = oid_verify.clone();
                                                                                let t = toast;
                                                                                updating.set(true);
                                                                                spawn(async move {
                                                                                    match shop_store::mark_seller_payment_verified(&o).await {
                                                                                        Ok(()) => {
                                                                                            t.success("Payment marked verified".to_string(), ToastOptions::new().duration(Duration::from_secs(3)));
                                                                                            reload_cb.call(());
                                                                                        }
                                                                                        Err(e) => t.error(e, ToastOptions::new().duration(Duration::from_secs(4))),
                                                                                    }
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

                                                        // Causal reopen for cancelled orders (`P1-153`):
                                                        // requires real 64-hex active cancellation event ID and restores
                                                        // pre-cancellation status (never promoting unpaid orders to Confirmed).
                                                        if order.status == OrderStatus::Cancelled {
                                                            {
                                                                let oid_reopen = oid.clone();
                                                                let causal = shop_store::resolve_order_causal_status(&order);
                                                                let real_cancel_id = causal
                                                                    .as_ref()
                                                                    .and_then(|c| c.active_cancellation.as_ref())
                                                                    .map(|a| a.event_id.clone())
                                                                    .filter(|id| nostrblue_protocol::nip99_commerce::is_valid_nostr_event_id_hex(id));
                                                                let is_paid = order.paid_at.is_some()
                                                                    || order.payment_verified_at.is_some();
                                                                let restored_status = if !is_paid {
                                                                    OrderStatus::Pending
                                                                } else {
                                                                    causal
                                                                        .as_ref()
                                                                        .and_then(|c| c.pre_cancel_status.as_deref())
                                                                        .and_then(OrderStatus::from_str)
                                                                        .filter(|st| *st != OrderStatus::Cancelled)
                                                                        .unwrap_or(OrderStatus::Confirmed)
                                                                };
                                                                let restored_label = restored_status.as_str();
                                                                if let Some(cancel_ev_id) = real_cancel_id {
                                                                    rsx! {
                                                                        button {
                                                                            r#type: "button",
                                                                            disabled: *updating.read(),
                                                                            class: "px-4 py-2 rounded-xl font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                                                                            onclick: move |_| {
                                                                                let o = oid_reopen.clone();
                                                                                let ce = cancel_ev_id.clone();
                                                                                let t = toast;
                                                                                updating.set(true);
                                                                                spawn(async move {
                                                                                    match shop_store::reopen_cancelled_seller_order(&o, restored_status, &ce).await {
                                                                                        Ok(()) => {
                                                                                            t.success(format!("Order reopened ({})", restored_status.as_str()), ToastOptions::new().duration(Duration::from_secs(3)));
                                                                                            reload_cb.call(());
                                                                                        }
                                                                                        Err(e) => t.error(e, ToastOptions::new().duration(Duration::from_secs(4))),
                                                                                    }
                                                                                    updating.set(false);
                                                                                });
                                                                            },
                                                                            "Reopen Order (Restore to {restored_label})"
                                                                        }
                                                                    }
                                                                } else {
                                                                    rsx! {
                                                                        p { class: "text-[11px] text-muted-foreground bg-muted/40 rounded-xl px-3 py-2",
                                                                            "Cannot causally reopen this order because no verified 64-hex cancellation event ID is recorded."
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        } else if flow == OrderFlowKind::EventPickup {
                                                            // Event Market Pickup Handoff with payment/terminal guards (`P1-153`)
                                                            // and cryptographic buyer QR/preimage verification (`P1-164`).
                                                            {
                                                                let event_payment_verified = order.payment_verified_at.is_some()
                                                                    || matches!(order.status, OrderStatus::Confirmed | OrderStatus::Processing);
                                                                let requires_claim_preimage = order.pickup_receipt_commitment.is_some()
                                                                    || order.pickup_claim_ref.is_some();
                                                                let o_ready = oid.clone();
                                                                let o_hand = oid.clone();
                                                                let o_revoke = oid.clone();
                                                                rsx! {
                                                                    if order.status == OrderStatus::Completed {
                                                                        div { class: "rounded-xl border border-emerald-500/35 bg-emerald-500/10 p-3 text-emerald-700 dark:text-emerald-300 font-semibold",
                                                                            "Event Market pickup completed and handed out."
                                                                        }
                                                                    } else {
                                                                        if !event_payment_verified {
                                                                            div { class: "rounded-xl border border-amber-500/35 bg-amber-500/10 p-2.5 text-[11px] text-amber-800 dark:text-amber-200",
                                                                                "Verify payment before marking this Event Market order ready for pickup or handing it out."
                                                                            }
                                                                        }
                                                                        div { class: "flex flex-wrap gap-2",
                                                                            button {
                                                                                r#type: "button",
                                                                                disabled: *updating.read() || !event_payment_verified,
                                                                                class: "px-3.5 py-2 rounded-xl font-semibold transition disabled:opacity-50 cursor-pointer bg-primary text-primary-foreground",
                                                                                onclick: move |_| {
                                                                                    let o_c = o_ready.clone();
                                                                                    let t = toast;
                                                                                    updating.set(true);
                                                                                    spawn(async move {
                                                                                        match shop_store::send_event_handoff_update(&o_c, "future_market_ready", Some("Mark Ready for Pickup")).await {
                                                                                            Ok(()) => {
                                                                                                t.success("Marked ready for Event Market pickup".to_string(), ToastOptions::new().duration(Duration::from_secs(3)));
                                                                                                reload_cb.call(());
                                                                                            }
                                                                                            Err(e) => t.error(e, ToastOptions::new().duration(Duration::from_secs(4))),
                                                                                        }
                                                                                        updating.set(false);
                                                                                    });
                                                                                },
                                                                                "Mark Ready for Pickup"
                                                                            }
                                                                            button {
                                                                                r#type: "button",
                                                                                disabled: *updating.read(),
                                                                                class: "px-3.5 py-2 rounded-xl font-semibold transition disabled:opacity-50 cursor-pointer border border-destructive/40 text-destructive",
                                                                                onclick: move |_| {
                                                                                    let o_c = o_revoke.clone();
                                                                                    let t = toast;
                                                                                    updating.set(true);
                                                                                    spawn(async move {
                                                                                        match shop_store::send_event_handoff_update(&o_c, "future_market_revoked", Some("Revoke Pickup Slot")).await {
                                                                                            Ok(()) => {
                                                                                                t.success("Pickup handoff slot revoked".to_string(), ToastOptions::new().duration(Duration::from_secs(3)));
                                                                                                reload_cb.call(());
                                                                                            }
                                                                                            Err(e) => t.error(e, ToastOptions::new().duration(Duration::from_secs(4))),
                                                                                        }
                                                                                        updating.set(false);
                                                                                    });
                                                                                },
                                                                                "Revoke Pickup Slot"
                                                                            }
                                                                        }
                                                                        div { class: "rounded-2xl border border-emerald-500/30 bg-emerald-500/5 p-3 space-y-2",
                                                                            if requires_claim_preimage {
                                                                                p { class: "text-[11px] font-semibold text-emerald-800 dark:text-emerald-200",
                                                                                    "Verify Buyer Pickup QR / Claim Secret Before Handout"
                                                                                }
                                                                                div { class: "flex items-center gap-2",
                                                                                    input {
                                                                                        r#type: "text",
                                                                                        class: "flex-1 min-w-0 px-3 py-2 rounded-xl border border-border bg-background text-xs font-mono",
                                                                                        placeholder: "Scan or paste buyer's pickup QR payload or secret preimage...",
                                                                                        value: "{pickup_verify_input}",
                                                                                        oninput: move |e| pickup_verify_input.set(e.value()),
                                                                                    }
                                                                                    button {
                                                                                        r#type: "button",
                                                                                        title: "Scan buyer pickup QR with camera",
                                                                                        class: "inline-flex items-center gap-1.5 px-3 py-2 rounded-xl border border-emerald-500/40 bg-emerald-500/10 hover:bg-emerald-500/20 text-emerald-700 dark:text-emerald-300 text-xs font-semibold shrink-0 transition cursor-pointer",
                                                                                        onclick: move |_| pickup_qr_scanner_open.set(true),
                                                                                        CameraIcon { class: "w-3.5 h-3.5".to_string() }
                                                                                        "Scan QR"
                                                                                    }
                                                                                }
                                                                            }
                                                                            button {
                                                                                r#type: "button",
                                                                                disabled: *updating.read()
                                                                                    || !event_payment_verified
                                                                                    || (requires_claim_preimage && pickup_verify_input.read().trim().is_empty()),
                                                                                class: "w-full px-3.5 py-2 rounded-xl font-semibold transition disabled:opacity-50 cursor-pointer bg-emerald-600 text-white hover:bg-emerald-700",
                                                                                onclick: move |_| {
                                                                                    let o_c = o_hand.clone();
                                                                                    let qr_val = pickup_verify_input.read().trim().to_string();
                                                                                    let t = toast;
                                                                                    updating.set(true);
                                                                                    spawn(async move {
                                                                                        let res = if requires_claim_preimage {
                                                                                            shop_store::verify_and_hand_out_event_order(
                                                                                                &o_c,
                                                                                                &qr_val,
                                                                                                Some("Handed out at Event Market"),
                                                                                            )
                                                                                            .await
                                                                                        } else {
                                                                                            shop_store::send_event_handoff_update(
                                                                                                &o_c,
                                                                                                "future_market_handed_out",
                                                                                                Some("Handed out at Event Market"),
                                                                                            )
                                                                                            .await
                                                                                        };
                                                                                        match res {
                                                                                            Ok(()) => {
                                                                                                pickup_verify_input.set(String::new());
                                                                                                t.success("Pickup preimage verified & order marked handed out".to_string(), ToastOptions::new().duration(Duration::from_secs(3)));
                                                                                                reload_cb.call(());
                                                                                            }
                                                                                            Err(e) => t.error(e, ToastOptions::new().duration(Duration::from_secs(4))),
                                                                                        }
                                                                                        updating.set(false);
                                                                                    });
                                                                                },
                                                                                if requires_claim_preimage {
                                                                                    "Verify Pickup QR & Hand Out"
                                                                                } else {
                                                                                    "Handed Out / Complete"
                                                                                }
                                                                            }
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        } else if flow == OrderFlowKind::Digital && order.status != OrderStatus::Completed {
                                                            // Digital Goods Delivery: NIP-17 `kind:15` AES-GCM Encrypted File OR Kind-16 Type-4 HTTPS Link
                                                            {
                                                                let oid_dig = oid.clone();
                                                                let oid_enc = oid.clone();
                                                                let digital_payment_verified = order.payment_verified_at.is_some()
                                                                    || matches!(order.status, OrderStatus::Confirmed | OrderStatus::Processing);
                                                                let unpaid_pending = order.status == OrderStatus::Pending && !digital_payment_verified;
                                                                let current_mode = *digital_delivery_mode.read();
                                                                let enc_spec = FileSpec {
                                                                    accept: "*/*",
                                                                    max_bytes: shop_store::MAX_ORDER_ENCRYPTED_FILE_BYTES,
                                                                };
                                                                let on_file_picked = move |res: crate::hooks::FilePicked| {
                                                                    let mut picked_sig = selected_encrypted_file;
                                                                    let mut err_sig = encrypted_file_error;
                                                                    match res {
                                                                        Ok(file) => {
                                                                            picked_sig.set(Some(file));
                                                                            err_sig.set(None);
                                                                        }
                                                                        Err(err) => {
                                                                            err_sig.set(Some(err));
                                                                        }
                                                                    }
                                                                };
                                                                let on_file_picked_btn = on_file_picked;
                                                                rsx! {
                                                                    div { class: "rounded-2xl border border-border/70 bg-background/60 p-3.5 space-y-3",
                                                                        div { class: "flex items-center gap-1.5 p-1 rounded-xl bg-muted/60",
                                                                            button {
                                                                                r#type: "button",
                                                                                class: if current_mode == DigitalDeliveryMode::EncryptedFile {
                                                                                    "flex-1 inline-flex items-center justify-center gap-1.5 py-1.5 px-2.5 rounded-lg text-[11px] font-semibold bg-background text-foreground shadow-xs cursor-pointer transition"
                                                                                } else {
                                                                                    "flex-1 inline-flex items-center justify-center gap-1.5 py-1.5 px-2.5 rounded-lg text-[11px] font-medium text-muted-foreground hover:text-foreground cursor-pointer transition"
                                                                                },
                                                                                onclick: move |_| digital_delivery_mode.set(DigitalDeliveryMode::EncryptedFile),
                                                                                LockIcon { class: "w-3 h-3" }
                                                                                "Encrypted File (Kind 15)"
                                                                            }
                                                                            button {
                                                                                r#type: "button",
                                                                                class: if current_mode == DigitalDeliveryMode::HttpsLink {
                                                                                    "flex-1 inline-flex items-center justify-center gap-1.5 py-1.5 px-2.5 rounded-lg text-[11px] font-semibold bg-background text-foreground shadow-xs cursor-pointer transition"
                                                                                } else {
                                                                                    "flex-1 inline-flex items-center justify-center gap-1.5 py-1.5 px-2.5 rounded-lg text-[11px] font-medium text-muted-foreground hover:text-foreground cursor-pointer transition"
                                                                                },
                                                                                onclick: move |_| digital_delivery_mode.set(DigitalDeliveryMode::HttpsLink),
                                                                                "HTTPS Link / License"
                                                                            }
                                                                        }

                                                                        if unpaid_pending {
                                                                            div { class: "rounded-xl border border-amber-500/40 bg-amber-500/10 p-2.5 space-y-2 text-[11px] text-amber-800 dark:text-amber-200",
                                                                                p { class: "font-semibold",
                                                                                    "Payment not verified yet (Order is still Pending)"
                                                                                }
                                                                                p {
                                                                                    "Verify buyer payment before releasing encrypted files, download links, or license keys."
                                                                                }
                                                                                label { class: "flex items-start gap-2 cursor-pointer",
                                                                                    input {
                                                                                        r#type: "checkbox",
                                                                                        class: "mt-0.5",
                                                                                        checked: *confirm_unpaid_digital.read(),
                                                                                        onchange: move |e| confirm_unpaid_digital.set(e.checked()),
                                                                                    }
                                                                                    span {
                                                                                        "I confirmed payment externally and want to release digital goods now"
                                                                                    }
                                                                                }
                                                                            }
                                                                        }

                                                                        if current_mode == DigitalDeliveryMode::EncryptedFile {
                                                                            div { class: "space-y-2.5",
                                                                                p { class: "text-[11px] text-muted-foreground leading-relaxed",
                                                                                    "Encrypts your file locally with AES-256-GCM, uploads ciphertext to Blossom over HTTPS, and delivers the decryption key, nonce, and x/ox SHA-256 digests privately via NIP-17 Kind 15."
                                                                                }
                                                                                input {
                                                                                    id: "{encrypted_file_picker.input_id()}",
                                                                                    r#type: "file",
                                                                                    class: "hidden",
                                                                                    onchange: move |_| {
                                                                                        encrypted_file_picker.take_input(enc_spec, on_file_picked);
                                                                                    },
                                                                                }
                                                                                div { class: "flex flex-wrap items-center gap-2",
                                                                                    button {
                                                                                        r#type: "button",
                                                                                        disabled: *updating.read(),
                                                                                        class: "inline-flex items-center gap-1.5 px-3 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold cursor-pointer transition",
                                                                                        onclick: move |_| {
                                                                                            encrypted_file_picker.pick(enc_spec, on_file_picked_btn);
                                                                                        },
                                                                                        UploadIcon { class: "w-3.5 h-3.5" }
                                                                                        if selected_encrypted_file.read().is_some() {
                                                                                            "Change File"
                                                                                        } else {
                                                                                            "Choose File to Encrypt"
                                                                                        }
                                                                                    }
                                                                                    if let Some(ref picked) = *selected_encrypted_file.read() {
                                                                                        span { class: "inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-xl bg-primary/10 text-primary text-[11px] font-medium max-w-full truncate",
                                                                                            FileIcon { class: "w-3.5 h-3.5 shrink-0" }
                                                                                            span { class: "truncate", "{picked.name}" }
                                                                                            span { class: "opacity-75 shrink-0 tabular-nums",
                                                                                                "({picked.bytes.len()} B)"
                                                                                            }
                                                                                        }
                                                                                    }
                                                                                }
                                                                                if let Some(ref err) = *encrypted_file_error.read() {
                                                                                    p { class: "text-[11px] text-destructive", "{err}" }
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
                                                                                    disabled: *updating.read()
                                                                                        || (unpaid_pending && !*confirm_unpaid_digital.read())
                                                                                        || selected_encrypted_file.read().is_none(),
                                                                                    class: "w-full py-2.5 rounded-xl font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                                                                                    onclick: move |_| {
                                                                                        let Some(picked) = selected_encrypted_file.peek().clone() else {
                                                                                            return;
                                                                                        };
                                                                                        let o = oid_enc.clone();
                                                                                        let t = toast;
                                                                                        let note = {
                                                                                            let s = digital_note.peek().trim().to_string();
                                                                                            (!s.is_empty()).then_some(s)
                                                                                        };
                                                                                        let allow_unpaid = unpaid_pending && *confirm_unpaid_digital.peek();
                                                                                        updating.set(true);
                                                                                        encrypted_file_error.set(None);
                                                                                        spawn(async move {
                                                                                            match shop_store::deliver_encrypted_digital_file(
                                                                                                &o,
                                                                                                picked.bytes,
                                                                                                &picked.name,
                                                                                                &picked.mime_type,
                                                                                                note,
                                                                                                allow_unpaid,
                                                                                            )
                                                                                            .await
                                                                                            {
                                                                                                Ok(_) => {
                                                                                                    selected_encrypted_file.set(None);
                                                                                                    confirm_unpaid_digital.set(false);
                                                                                                    digital_note.set(String::new());
                                                                                                    t.success(
                                                                                                        "Encrypted digital file delivered via NIP-17 Kind 15".to_string(),
                                                                                                        ToastOptions::new().duration(Duration::from_secs(3)),
                                                                                                    );
                                                                                                    reload_cb.call(());
                                                                                                }
                                                                                                Err(e) => {
                                                                                                    encrypted_file_error.set(Some(e.clone()));
                                                                                                    t.error(e, ToastOptions::new().duration(Duration::from_secs(4)));
                                                                                                }
                                                                                            }
                                                                                            updating.set(false);
                                                                                        });
                                                                                    },
                                                                                    if *updating.read() {
                                                                                        "Encrypting & Uploading…"
                                                                                    } else {
                                                                                        "Encrypt, Upload & Deliver (Kind 15)"
                                                                                    }
                                                                                }
                                                                            }
                                                                        } else {
                                                                            div { class: "space-y-2.5",
                                                                                input {
                                                                                    r#type: "url",
                                                                                    class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs",
                                                                                    placeholder: "Public HTTPS Download URL (https://...)",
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
                                                                                    disabled: *updating.read()
                                                                                        || (unpaid_pending && !*confirm_unpaid_digital.read())
                                                                                        || (digital_url.read().trim().is_empty() && digital_license.read().trim().is_empty()),
                                                                                    class: "w-full py-2.5 rounded-xl font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                                                                                    onclick: move |_| {
                                                                                        let o = oid_dig.clone();
                                                                                        let t = toast;
                                                                                        let url = { let s = digital_url.peek().trim().to_string(); (!s.is_empty()).then_some(s) };
                                                                                        let lic = { let s = digital_license.peek().trim().to_string(); (!s.is_empty()).then_some(s) };
                                                                                        let sha = { let s = digital_sha256.peek().trim().to_string(); (!s.is_empty()).then_some(s) };
                                                                                        let note = { let s = digital_note.peek().trim().to_string(); (!s.is_empty()).then_some(s) };
                                                                                        let allow_unpaid = unpaid_pending && *confirm_unpaid_digital.peek();
                                                                                        updating.set(true);
                                                                                        spawn(async move {
                                                                                            match shop_store::deliver_digital_order_with_confirmation(&o, url, lic, sha, note, allow_unpaid).await {
                                                                                                Ok(()) => {
                                                                                                    confirm_unpaid_digital.set(false);
                                                                                                    t.success("Digital delivery sent to buyer".to_string(), ToastOptions::new().duration(Duration::from_secs(3)));
                                                                                                    reload_cb.call(());
                                                                                                }
                                                                                                Err(e) => t.error(e, ToastOptions::new().duration(Duration::from_secs(4))),
                                                                                            }
                                                                                            updating.set(false);
                                                                                        });
                                                                                    },
                                                                                    "Deliver Digital Goods & Complete"
                                                                                }
                                                                            }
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
                                                                                        let t = toast;
                                                                                        updating.set(true);
                                                                                        spawn(async move {
                                                                                            match shop_store::update_order_status(&o_c, OrderStatus::Confirmed, None, None, None).await {
                                                                                                Ok(()) => {
                                                                                                    t.success("Order confirmed".to_string(), ToastOptions::new().duration(Duration::from_secs(3)));
                                                                                                    reload_cb.call(());
                                                                                                }
                                                                                                Err(e) => t.error(e, ToastOptions::new().duration(Duration::from_secs(4))),
                                                                                            }
                                                                                            updating.set(false);
                                                                                        });
                                                                                    },
                                                                                    {tr("common.confirm")}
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
                                                                                        let t = toast;
                                                                                        updating.set(true);
                                                                                        spawn(async move {
                                                                                            match shop_store::update_order_status(&o_c, OrderStatus::Processing, None, None, None).await {
                                                                                                Ok(()) => {
                                                                                                    t.success("Order marked processing".to_string(), ToastOptions::new().duration(Duration::from_secs(3)));
                                                                                                    reload_cb.call(());
                                                                                                }
                                                                                                Err(e) => t.error(e, ToastOptions::new().duration(Duration::from_secs(4))),
                                                                                            }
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
                                                                                        let t = toast;
                                                                                        updating.set(true);
                                                                                        spawn(async move {
                                                                                            match shop_store::update_order_status(&o_c, OrderStatus::Cancelled, None, None, None).await {
                                                                                                Ok(()) => {
                                                                                                    t.success("Order cancelled".to_string(), ToastOptions::new().duration(Duration::from_secs(3)));
                                                                                                    reload_cb.call(());
                                                                                                }
                                                                                                Err(e) => t.error(e, ToastOptions::new().duration(Duration::from_secs(4))),
                                                                                            }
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
                                                                            input {
                                                                                r#type: "url",
                                                                                class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs",
                                                                                placeholder: "Tracking URL (optional, https://...)",
                                                                                value: "{tracking_url_input}",
                                                                                oninput: move |e| tracking_url_input.set(e.value()),
                                                                            }
                                                                            div { class: "flex flex-wrap gap-2",
                                                                                button {
                                                                                    r#type: "button",
                                                                                    disabled: *updating.read(),
                                                                                    class: "px-4 py-2 rounded-xl font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                                                                                    onclick: move |_| {
                                                                                        let o_c = o_ship.clone();
                                                                                        let t = toast;
                                                                                        let trk = { let s = tracking_number.read().trim().to_string(); (!s.is_empty()).then_some(s) };
                                                                                        let car = { let s = carrier.read().trim().to_string(); (!s.is_empty()).then_some(s) };
                                                                                        let turl = { let s = tracking_url_input.read().trim().to_string(); (!s.is_empty()).then_some(s) };
                                                                                        updating.set(true);
                                                                                        spawn(async move {
                                                                                            match shop_store::update_order_status_with_tracking_url(
                                                                                                &o_c,
                                                                                                OrderStatus::Processing,
                                                                                                Some(ShippingStatus::Shipped),
                                                                                                trk,
                                                                                                car,
                                                                                                turl,
                                                                                            )
                                                                                            .await
                                                                                            {
                                                                                                Ok(()) => {
                                                                                                    t.success("Shipping & tracking sent to buyer".to_string(), ToastOptions::new().duration(Duration::from_secs(3)));
                                                                                                    reload_cb.call(());
                                                                                                }
                                                                                                Err(e) => t.error(e, ToastOptions::new().duration(Duration::from_secs(4))),
                                                                                            }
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
                                                                                        let t = toast;
                                                                                        updating.set(true);
                                                                                        spawn(async move {
                                                                                            match shop_store::update_order_status(&o_c, OrderStatus::Completed, Some(ShippingStatus::Delivered), None, None).await {
                                                                                                Ok(()) => {
                                                                                                    t.success("Order marked delivered & complete".to_string(), ToastOptions::new().duration(Duration::from_secs(3)));
                                                                                                    reload_cb.call(());
                                                                                                }
                                                                                                Err(e) => t.error(e, ToastOptions::new().duration(Duration::from_secs(4))),
                                                                                            }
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
            if *pickup_qr_scanner_open.read() {
                crate::components::qr_scanner::QrLiveScanner {
                    hint: "Point the camera at the buyer's Event Market pickup QR code".to_string(),
                    on_scan: move |decoded: String| {
                        pickup_qr_scanner_open.set(false);
                        let trimmed = decoded.trim().to_string();
                        if !trimmed.is_empty() {
                            pickup_verify_input.set(trimmed);
                            toast.success(
                                "Pickup QR scanned — review and click Verify & Hand Out".to_string(),
                                ToastOptions::new().duration(Duration::from_secs(3)),
                            );
                        }
                    },
                    on_close: move |_| pickup_qr_scanner_open.set(false),
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct StockRowState {
    product_coord: String,
    product_title: String,
    ordered_quantity: u32,
    live_product: Option<Product>,
    plan: StockAdjustmentPlan,
    decision: Option<StockDecisionRecord>,
}

/// Seller Order Stock Adjustment Panel (`3.14e`):
/// - Fetches live `kind:30402` product revisions and persisted per-item `StockDecisionRecord`s
/// - Displays oversell `shortfall = ordered_qty.saturating_sub(current_stock)` warnings
/// - Displays Event Market tracked-allocation reservation checks (`ordinary_available`)
/// - Enforces CAS `(event_id, created_at, current_stock)` verification before decrementing stock.
#[component]
fn SellerStockAdjustmentPanel(order: ShopOrder) -> Element {
    let toast = consume_toast();
    let mut rows = use_signal(Vec::<StockRowState>::new);
    let mut loading = use_signal(|| true);
    let mut busy_coord = use_signal(|| Option::<String>::None);
    let mut panel_error = use_signal(|| Option::<String>::None);
    let refresh_guard = use_stale_guard();
    let load_guard = use_stale_guard();

    let nonce_val = refresh_guard.track();
    use_effect(use_reactive((&order, &nonce_val), move |(ord, _)| {
        let token = load_guard.bump();
        loading.set(true);
        panel_error.set(None);
        spawn(async move {
            let decisions = shop_store::load_order_stock_decisions(&ord)
                .await
                .unwrap_or_default();
            let mut next_rows: Vec<StockRowState> = Vec::with_capacity(ord.items.len());
            for item in &ord.items {
                let coord = item.product_coordinate.clone();
                let live_product = match shop_store::fetch_live_product_for_stock(&coord).await {
                    Ok(p) => p,
                    Err(_) => shop_store::get_cached_product_by_coord(&coord),
                };
                if load_guard.is_stale(token) {
                    return;
                }
                let active_allocs = shop_store::get_cached_active_event_allocations(
                    &coord,
                    &ord.merchant_pubkey,
                );
                let current_stock = live_product.as_ref().and_then(|p| p.stock);
                let plan = shop_store::compute_stock_adjustment_plan(
                    &coord,
                    item.quantity,
                    current_stock,
                    active_allocs,
                    ord.event_market_coord.is_some(),
                );
                let decision = decisions
                    .iter()
                    .find(|d| d.product_coord.eq_ignore_ascii_case(&coord))
                    .cloned();
                let product_title = live_product
                    .as_ref()
                    .map(|p| p.title.clone())
                    .filter(|t| !t.trim().is_empty())
                    .unwrap_or_else(|| extract_product_name_from_coordinate(&coord));
                next_rows.push(StockRowState {
                    product_coord: coord,
                    product_title,
                    ordered_quantity: item.quantity,
                    live_product,
                    plan,
                    decision,
                });
            }
            if !load_guard.is_stale(token) {
                rows.set(next_rows);
                loading.set(false);
            }
        });
    }));

    if order.items.is_empty() {
        return rsx! {};
    }

    rsx! {
        div { class: "rounded-2xl border border-border/80 bg-muted/20 p-4 space-y-3 text-xs",
            div { class: "flex items-center justify-between gap-2",
                div { class: "space-y-0.5",
                    h3 { class: "font-bold text-foreground", "Inventory Stock Adjustment" }
                    p { class: "text-[11px] text-muted-foreground",
                        "Verifies live listing revision (CAS) and Event Market reservations before updating Kind 30402 stock."
                    }
                }
                button {
                    r#type: "button",
                    disabled: *loading.read(),
                    class: "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-[11px] font-semibold disabled:opacity-50 cursor-pointer shrink-0",
                    onclick: move |_| {
                        refresh_guard.bump();
                    },
                    RefreshIcon { class: "w-3 h-3" }
                    {tr("common.refresh")}
                }
            }

            if let Some(ref err) = *panel_error.read() {
                div { class: "rounded-xl border border-destructive/35 bg-destructive/10 px-3 py-2 text-[11px] text-destructive",
                    "{err}"
                }
            }

            if *loading.read() && rows.read().is_empty() {
                div { class: "h-16 rounded-xl bg-muted/50 animate-pulse" }
            } else {
                div { class: "space-y-2.5",
                    for row in rows.read().iter() {
                        {
                            let coord = row.product_coord.clone();
                            let is_busy = busy_coord.read().as_deref() == Some(coord.as_str());
                            let ord_apply = order.clone();
                            let ord_decline = order.clone();
                            let ord_unpub = order.clone();
                            let cas_opt = row.live_product.as_ref().map(StockCasSnapshot::from_product);
                            let live_ev_id = row.live_product.as_ref().map(|p| p.event_id.clone());
                            let plan = row.plan.clone();
                            let qty = row.ordered_quantity;
                            rsx! {
                                div {
                                    key: "stock-row-{row.product_coord}",
                                    class: "rounded-xl border border-border/70 bg-background p-3 space-y-2",
                                    div { class: "flex flex-wrap items-center justify-between gap-2",
                                        div { class: "min-w-0",
                                            p { class: "font-semibold text-foreground truncate", "{row.product_title}" }
                                            p { class: "text-[11px] text-muted-foreground tabular-nums",
                                                "Ordered: ×{qty} · Live stock: "
                                                match plan.current_stock {
                                                    Some(s) => format!("{s}"),
                                                    None if row.live_product.is_some() => "Unlimited".to_string(),
                                                    None => "Unavailable / Unpublished".to_string(),
                                                }
                                            }
                                        }
                                        if let Some(ref dec) = row.decision {
                                            span {
                                                class: match dec.decision {
                                                    StockAdjustmentDecision::Applied => "px-2 py-0.5 rounded-full text-[10px] font-semibold bg-emerald-500/15 text-emerald-700 dark:text-emerald-300",
                                                    StockAdjustmentDecision::Declined => "px-2 py-0.5 rounded-full text-[10px] font-semibold bg-muted text-muted-foreground",
                                                    StockAdjustmentDecision::Unpublished => "px-2 py-0.5 rounded-full text-[10px] font-semibold bg-amber-500/15 text-amber-700 dark:text-amber-300",
                                                },
                                                "{dec.decision.label()}"
                                            }
                                        }
                                    }

                                    // Explicit oversell shortfall warning
                                    if plan.shortfall > 0 {
                                        div { class: "rounded-lg border border-destructive/35 bg-destructive/10 px-2.5 py-1.5 flex items-start gap-2 text-[11px] text-destructive",
                                            AlertTriangleIcon { class: "w-3.5 h-3.5 shrink-0 mt-0.5" }
                                            span {
                                                "Oversell warning: ordered {qty}, but only {plan.current_stock.unwrap_or(0)} in stock (shortfall of {plan.shortfall} unit(s)). Applying clamps stock to 0."
                                            }
                                        }
                                    }

                                    // Event Market tracked-allocation reservation warning
                                    if plan.active_event_allocations > 0 {
                                        div {
                                            class: if plan.breaches_event_reservation {
                                                "rounded-lg border border-amber-500/40 bg-amber-500/10 px-2.5 py-1.5 text-[11px] text-amber-800 dark:text-amber-200"
                                            } else {
                                                "rounded-lg border border-border/60 bg-muted/40 px-2.5 py-1.5 text-[11px] text-muted-foreground"
                                            },
                                            "Event Market reserved: {plan.active_event_allocations} unit(s)"
                                            if let Some(ord_avail) = plan.ordinary_available {
                                                " · Ordinary available: {ord_avail}"
                                            }
                                            if plan.breaches_event_reservation {
                                                " — decrementing dips into Event Market reserved units!"
                                            }
                                        }
                                    }

                                    if let Some(ref dec) = row.decision {
                                        p { class: "text-[11px] text-muted-foreground",
                                            if let (Some(prev), Some(next)) = (dec.previous_stock, dec.new_stock) {
                                                "Updated {prev} → {next} on {order_date(dec.decided_at)}"
                                            } else {
                                                "Recorded on {order_date(dec.decided_at)}"
                                            }
                                            if let Some(ref note) = dec.note {
                                                " · {note}"
                                            }
                                        }
                                    } else {
                                        div { class: "flex flex-wrap gap-2 pt-1",
                                            if let (Some(cas), Some(cur), Some(next)) = (cas_opt, plan.current_stock, plan.next_stock) {
                                                {
                                                    let coord_apply = coord.clone();
                                                    rsx! {
                                                        button {
                                                            r#type: "button",
                                                            disabled: is_busy,
                                                            class: "px-3 py-1.5 rounded-xl text-[11px] font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer",
                                                            onclick: move |_| {
                                                                if busy_coord.peek().is_some() {
                                                                    return;
                                                                }
                                                                let ord = ord_apply.clone();
                                                                let c = coord_apply.clone();
                                                                let expected = cas.clone();
                                                                let t = toast;
                                                                busy_coord.set(Some(c.clone()));
                                                                panel_error.set(None);
                                                                spawn(async move {
                                                                    match shop_store::apply_order_item_stock_decrement(&ord, &c, qty, expected).await {
                                                                        Ok(rec) => {
                                                                            t.success(
                                                                                format!(
                                                                                    "Stock updated ({} → {})",
                                                                                    rec.previous_stock.unwrap_or(0),
                                                                                    rec.new_stock.unwrap_or(0)
                                                                                ),
                                                                                ToastOptions::new().duration(Duration::from_secs(3)),
                                                                            );
                                                                            refresh_guard.bump();
                                                                        }
                                                                        Err(e) => {
                                                                            panel_error.set(Some(e.clone()));
                                                                            t.error(e, ToastOptions::new().duration(Duration::from_secs(5)));
                                                                        }
                                                                    }
                                                                    busy_coord.set(None);
                                                                });
                                                            },
                                                            if is_busy {
                                                                "Applying…"
                                                            } else {
                                                                "Apply Decrement ({cur} → {next})"
                                                            }
                                                        }
                                                    }
                                                }
                                            } else {
                                                {
                                                    let coord_unpub = coord.clone();
                                                    let ev_unpub = live_ev_id.clone();
                                                    rsx! {
                                                        button {
                                                            r#type: "button",
                                                            disabled: is_busy,
                                                            class: "px-3 py-1.5 rounded-xl text-[11px] font-semibold border border-amber-500/40 text-amber-700 dark:text-amber-300 hover:bg-amber-500/10 disabled:opacity-50 transition cursor-pointer",
                                                            onclick: move |_| {
                                                                let ord = ord_unpub.clone();
                                                                let c = coord_unpub.clone();
                                                                let ev = ev_unpub.clone();
                                                                busy_coord.set(Some(c.clone()));
                                                                panel_error.set(None);
                                                                spawn(async move {
                                                                    match shop_store::record_order_stock_decision(
                                                                        &ord,
                                                                        &c,
                                                                        qty,
                                                                        StockAdjustmentDecision::Unpublished,
                                                                        None,
                                                                        None,
                                                                        0,
                                                                        ev,
                                                                        Some("Listing unpublished or unlimited stock".to_string()),
                                                                    )
                                                                    .await
                                                                    {
                                                                        Ok(_) => {
                                                                            refresh_guard.bump();
                                                                        }
                                                                        Err(e) => panel_error.set(Some(e)),
                                                                    }
                                                                    busy_coord.set(None);
                                                                });
                                                            },
                                                            "Mark Unpublished / Manual"
                                                        }
                                                    }
                                                }
                                            }
                                            {
                                                let coord_dec = coord.clone();
                                                let ev_dec = live_ev_id;
                                                let cur_s = plan.current_stock;
                                                let sf = plan.shortfall;
                                                rsx! {
                                                    button {
                                                        r#type: "button",
                                                        disabled: is_busy,
                                                        class: "px-3 py-1.5 rounded-xl text-[11px] font-medium border border-border text-muted-foreground hover:bg-accent hover:text-foreground disabled:opacity-50 transition cursor-pointer",
                                                        onclick: move |_| {
                                                            let ord = ord_decline.clone();
                                                            let c = coord_dec.clone();
                                                            let ev = ev_dec.clone();
                                                            busy_coord.set(Some(c.clone()));
                                                            panel_error.set(None);
                                                            spawn(async move {
                                                                match shop_store::record_order_stock_decision(
                                                                    &ord,
                                                                    &c,
                                                                    qty,
                                                                    StockAdjustmentDecision::Declined,
                                                                    cur_s,
                                                                    cur_s,
                                                                    sf,
                                                                    ev,
                                                                    Some("Seller declined automatic stock adjustment".to_string()),
                                                                )
                                                                .await
                                                                {
                                                                    Ok(_) => {
                                                                        refresh_guard.bump();
                                                                    }
                                                                    Err(e) => panel_error.set(Some(e)),
                                                                }
                                                                busy_coord.set(None);
                                                            });
                                                        },
                                                        "Decline"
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
        }
    }
}
