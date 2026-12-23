//! Shop Orders — the buyer's order history.
use crate::components::icons::{MailIcon, ShoppingCartIcon, WalletIcon};
use crate::components::shop::ReviewForm;
use crate::components::{
    CopyButton, LightningInvoicePanel, OrderCard, OrderDetailsModal, OrderSide, OrdersPage,
    WalletRailPicker, order_date, use_shop_orders,
};
use crate::routes::shop::header::{ShopHeader, ShopHubTab};
use crate::routes::Route;
use crate::services::payments::coordinator::{
    self, CoordinatorPayOutcome, PaymentTarget,
};
use crate::stores::shop_store;
use crate::utils::nip99::{extract_product_name_from_coordinate, OrderStatus, ShippingStatus, ShopOrder};
use dioxus::prelude::*;
use nostrblue_protocol::wallet_keys::rail_ids;

/// Buyer orders page
#[component]
pub fn ShopOrders() -> Element {
    let navigator = use_navigator();
    let shop_orders = use_shop_orders(OrderSide::Buyer);
    let mut selected_order = use_signal(|| None::<ShopOrder>);
    let mut selected_pay_rail = use_signal(|| None::<String>);
    let mut paying_order = use_signal(|| false);
    let mut pay_order_error = use_signal(|| None::<String>);
    let mut show_manual_invoice = use_signal(|| None::<String>);
    // Signing out clears the list (`use_shop_orders`), and the open details
    // with it.
    let signed_in = crate::stores::auth_store::is_authenticated();
    use_effect(use_reactive(&signed_in, move |signed_in| {
        if !signed_in {
            selected_order.set(None);
        }
    }));

    rsx! {
        div { class: "min-h-screen bg-background pb-24",
            ShopHeader { active_tab: ShopHubTab::Orders }
        OrdersPage {
            title: "My Orders".to_string(),
            header_extra: rsx! {
                Link {
                    to: Route::ShopCart {},
                    class: "p-2 hover:bg-accent rounded-full transition",
                    aria_label: "Cart",
                    ShoppingCartIcon { class: "w-5 h-5" }
                }
            },
            below_header: rsx! {},
            loading: *shop_orders.loading.read(),
            error: shop_orders.error.read().clone(),
            on_retry: shop_orders.reload,
            on_refresh: shop_orders.reload,
            count: shop_orders.orders.read().len(),
            empty: rsx! {
                div { class: "text-center py-12",
                    div { class: "text-6xl mb-4", "📋" }
                    h2 { class: "text-xl font-semibold mb-2", "No Orders Yet" }
                    p { class: "text-muted-foreground mb-4",
                        "Your purchase history will appear here"
                    }
                    Link {
                        to: Route::ShopHome {},
                        class: "inline-block px-6 py-3 bg-blue-500 hover:bg-blue-600 text-white rounded-full transition font-medium",
                        "Browse Products"
                    }
                }
            },
            div { class: "space-y-4",
                for order in shop_orders.orders.read().iter() {
                    {
                        // The first two items by name; how many more there are.
                        let items: Vec<String> = order
                            .items
                            .iter()
                            .take(2)
                            .map(|item| {
                                format!(
                                    "{} x{}",
                                    extract_product_name_from_coordinate(&item.product_coordinate),
                                    item.quantity
                                )
                            })
                            .collect();
                        let remaining = order.items.len().saturating_sub(items.len());
                        rsx! {
                            OrderCard {
                                order: order.clone(),
                                on_select: move |order| selected_order.set(Some(order)),
                                beside_total: order.shipping_status.map(|shipping| rsx! {
                                    span { class: "text-xs px-2 py-1 bg-muted rounded-full",
                                        {shipping_label(shipping)}
                                    }
                                }),
                                div { class: "space-y-1 mb-3",
                                    for (i, item) in items.iter().enumerate() {
                                        p { key: "{i}", class: "text-sm text-muted-foreground truncate", "{item}" }
                                    }
                                    if remaining > 0 {
                                        p { class: "text-sm text-muted-foreground", "...and {remaining} more item(s)" }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Some(order) = selected_order.read().clone() {
            {
                let on_close = move |_| {
                    selected_order.set(None);
                    pay_order_error.set(None);
                    show_manual_invoice.set(None);
                };
                let merchant_pk_for_dm = order.merchant_pubkey.clone();
                let is_unpaid = order.paid_at.is_none()
                    && matches!(order.status, OrderStatus::Pending);
                let payment_req_str = order.payment_request.clone();
                rsx! {
                    OrderDetailsModal { order: order.clone(), on_close,
                        // Inline Order Chat with Merchant
                        div { class: "flex items-center justify-between gap-2 pb-2",
                            if let Some(ref mode) = order.fulfillment_mode {
                                span { class: "text-xs font-medium px-2.5 py-1 rounded-full bg-muted text-foreground capitalize",
                                    "Fulfillment: {mode}"
                                }
                            } else {
                                span {}
                            }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-xs font-semibold border border-border hover:bg-accent transition cursor-pointer",
                                onclick: move |_| {
                                    selected_order.set(None);
                                    crate::stores::dms::open_conversation_with(merchant_pk_for_dm.clone());
                                    navigator.push(Route::DMs {});
                                },
                                MailIcon { class: "w-3.5 h-3.5" }
                                "Chat with Seller"
                            }
                        }

                        // Inline Pay-Later / Merchant Payment Request Settlement
                        if is_unpaid {
                            {
                                let bolt11 = payment_req_str
                                    .as_deref()
                                    .filter(|s| {
                                        let l = s.to_ascii_lowercase();
                                        l.starts_with("lnbc") || l.starts_with("lntb")
                                    })
                                    .map(str::to_string);
                                let target = PaymentTarget {
                                    amount_sats: order.amount_sats,
                                    bolt11: bolt11.clone(),
                                    recipient_pubkey: Some(order.merchant_pubkey.clone()),
                                    allow_pay_later: false,
                                    ..Default::default()
                                };
                                let options = coordinator::evaluate_available_rails(&target);
                                let active_rail = selected_pay_rail
                                    .read()
                                    .clone()
                                    .or_else(|| coordinator::default_selected_rail(&options));
                                let order_id_for_pay = order.order_id.clone();
                                rsx! {
                                    div { class: "border-t border-border pt-4 space-y-3",
                                        div { class: "flex items-center gap-2 text-sm font-semibold text-foreground",
                                            WalletIcon { class: "w-4 h-4 text-primary" }
                                            span {
                                                if bolt11.is_some() {
                                                    "Seller Requested Payment"
                                                } else {
                                                    "Awaiting Seller Invoice"
                                                }
                                            }
                                        }
                                        if let Some(ref err) = *pay_order_error.read() {
                                            p { class: "text-xs text-destructive bg-destructive/10 p-2.5 rounded-lg", "{err}" }
                                        }
                                        if let Some(ref inv) = *show_manual_invoice.read() {
                                            LightningInvoicePanel {
                                                invoice: inv.clone(),
                                                expected_sats: Some(order.amount_sats),
                                                on_paid: move |_| {
                                                    let oid = order_id_for_pay.clone();
                                                    spawn(async move {
                                                        let _ = shop_store::record_buyer_order_payment(
                                                            &oid,
                                                            "lightning",
                                                            "manual_payment",
                                                        ).await;
                                                        show_manual_invoice.set(None);
                                                        selected_order.set(None);
                                                    });
                                                },
                                            }
                                        } else if let Some(ref inv) = bolt11 {
                                            WalletRailPicker {
                                                options: options.clone(),
                                                selected_rail: active_rail.clone(),
                                                on_select: move |r| selected_pay_rail.set(Some(r)),
                                                compact: true,
                                            }
                                            {
                                                let rail_to_run = active_rail.clone();
                                                let inv_for_btn = inv.clone();
                                                let target_for_btn = target.clone();
                                                let oid_for_btn = order.order_id.clone();
                                                rsx! {
                                                    button {
                                                        r#type: "button",
                                                        disabled: *paying_order.read() || rail_to_run.is_none(),
                                                        class: "w-full py-2.5 rounded-xl text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer",
                                                        onclick: move |_| {
                                                            let Some(rail) = rail_to_run.clone() else { return; };
                                                            if rail == rail_ids::EXTERNAL_QR {
                                                                show_manual_invoice.set(Some(inv_for_btn.clone()));
                                                                return;
                                                            }
                                                            paying_order.set(true);
                                                            pay_order_error.set(None);
                                                            let t = target_for_btn.clone();
                                                            let oid = oid_for_btn.clone();
                                                            spawn(async move {
                                                                match coordinator::pay_via_rail(&rail, &t, None).await {
                                                                    CoordinatorPayOutcome::Paid { proof_medium, proof, .. } => {
                                                                        let _ = shop_store::record_buyer_order_payment(&oid, &proof_medium, &proof).await;
                                                                        selected_order.set(None);
                                                                    }
                                                                    CoordinatorPayOutcome::Ambiguous { reason, .. }
                                                                    | CoordinatorPayOutcome::Failed { reason, .. } => {
                                                                        pay_order_error.set(Some(reason));
                                                                    }
                                                                }
                                                                paying_order.set(false);
                                                            });
                                                        },
                                                        if *paying_order.read() { "Paying..." } else { "Pay Order Now" }
                                                    }
                                                }
                                            }
                                        } else {
                                            p { class: "text-xs text-muted-foreground",
                                                "Your Pay-Later order was sent to the seller. Once they send a Lightning or Cashu payment request, you can pay directly here."
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        if order.shipping_status.is_some() || order.tracking_number.is_some() || order.carrier.is_some() {
                            div { class: "border-t border-border pt-4",
                                h3 { class: "font-medium mb-3", "Shipping" }
                                div { class: "space-y-2",
                                    if let Some(shipping) = order.shipping_status {
                                        div { class: "flex items-center justify-between",
                                            span { class: "text-sm text-muted-foreground", "Status" }
                                            span { class: "text-sm", {shipping_label(shipping)} }
                                        }
                                    }
                                    if let Some(tracking) = order.tracking_number.as_ref() {
                                        div { class: "flex items-center justify-between",
                                            span { class: "text-sm text-muted-foreground", "Tracking" }
                                            span { class: "text-sm font-mono", "{tracking}" }
                                        }
                                    }
                                    if let Some(carrier) = order.carrier.as_ref() {
                                        div { class: "flex items-center justify-between",
                                            span { class: "text-sm text-muted-foreground", "Carrier" }
                                            span { class: "text-sm", "{carrier}" }
                                        }
                                    }
                                }
                            }
                        }
                        if order.download_url.is_some() || order.license_key.is_some() {
                            div { class: "border-t border-border pt-4",
                                h3 { class: "font-medium mb-3 flex items-center gap-2",
                                    span { class: "text-lg", "📦" }
                                    "Digital Delivery"
                                }
                                div { class: "space-y-3",
                                    if let Some(url) = order.download_url.as_ref() {
                                        div { class: "bg-muted/50 rounded-lg p-3",
                                            p { class: "text-xs text-muted-foreground mb-1", "Download Link" }
                                            if let Some(href) = crate::utils::validation::safe_external_href(url) {
                                                a {
                                                    href: "{href}",
                                                    target: "_blank",
                                                    rel: "noopener noreferrer",
                                                    class: "text-blue-500 hover:underline text-sm break-all",
                                                    "{url}"
                                                }
                                            } else {
                                                span { class: "text-blue-500 text-sm break-all", "{url}" }
                                            }
                                        }
                                    }
                                    if let Some(key) = order.license_key.as_ref() {
                                        div { class: "bg-muted/50 rounded-lg p-3",
                                            p { class: "text-xs text-muted-foreground mb-1", "License Key" }
                                            div { class: "flex items-center gap-2",
                                                code { class: "text-sm font-mono bg-background px-2 py-1 rounded border border-border flex-1 break-all",
                                                    "{key}"
                                                }
                                                CopyButton {
                                                    value: key.clone(),
                                                    icon: true,
                                                    label: String::new(),
                                                    copied_label: String::new(),
                                                    title: "Copy license key".to_string(),
                                                    class: "p-2 hover:bg-accent rounded transition shrink-0".to_string(),
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        div { class: "border-t border-border pt-4",
                            h3 { class: "font-medium mb-2", "Seller" }
                            p { class: "text-sm font-mono text-muted-foreground", "{order.merchant_pubkey}" }
                        }
                        if let Some(paid_at) = order.paid_at {
                            div { class: "border-t border-border pt-4",
                                h3 { class: "font-medium mb-2", "Payment" }
                                div { class: "flex items-center gap-2",
                                    span { class: "text-green-500", "✓" }
                                    span { class: "text-sm text-muted-foreground", "Paid on {order_date(paid_at)}" }
                                }
                            }
                        }
                        if order.status == OrderStatus::Completed {
                            div { class: "border-t border-border pt-4",
                                h3 { class: "font-medium mb-3 flex items-center gap-2",
                                    span { class: "text-lg", "⭐" }
                                    "Leave a Review"
                                }
                                p { class: "text-sm text-muted-foreground mb-4",
                                    "Share your experience with these products"
                                }
                                div { class: "space-y-4",
                                    for item in order.items.iter() {
                                        {
                                            // The name is the identifier in the coordinate's `d` tag.
                                            let product_name = item
                                                .product_coordinate
                                                .splitn(3, ':')
                                                .nth(2)
                                                .unwrap_or(&item.product_coordinate)
                                                .to_string();
                                            rsx! {
                                                div { class: "border border-border rounded-lg p-4",
                                                    p { class: "font-medium text-sm mb-3", "{product_name}" }
                                                    ReviewForm { product_coordinate: item.product_coordinate.clone() }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            div { class: "border-t border-border pt-4 mt-4",
                                Link {
                                    to: Route::ShopHome {},
                                    class: "block w-full text-center py-3 bg-blue-500 hover:bg-blue-600 text-white rounded-lg font-medium transition",
                                    "Order Again"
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

/// How a shipment's state reads on a card: the short form on the list, the
/// long one in the details.
fn shipping_label(shipping: ShippingStatus) -> &'static str {
    match shipping {
        ShippingStatus::Processing => "Processing",
        ShippingStatus::Shipped => "Shipped",
        ShippingStatus::Delivered => "Delivered",
        ShippingStatus::Exception => "Exception",
    }
}
