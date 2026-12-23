//! Shop Merchant Orders — the seller's incoming orders.
use crate::components::icons::{MailIcon, SendIcon};
use crate::components::{OrderCard, OrderDetailsModal, OrdersPage, OrderSide, use_shop_orders};
use crate::routes::shop::header::{ShopHeader, ShopHubTab};
use crate::routes::Route;
use crate::stores::shop_store::{send_seller_payment_request, update_order_status};
use crate::utils::format::truncate_id;
use crate::utils::nip99::{OrderStatus, ShippingStatus, ShopOrder};
use dioxus::prelude::*;

/// Order filter options
#[derive(Clone, Copy, PartialEq)]
enum OrderFilter {
    All,
    Pending,
    Confirmed,
    Processing,
    Completed,
}

impl OrderFilter {
    fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Pending => "Pending",
            Self::Confirmed => "Confirmed",
            Self::Processing => "Processing",
            Self::Completed => "Completed",
        }
    }

    fn admits(self, order: &ShopOrder) -> bool {
        match self {
            Self::All => true,
            Self::Pending => order.status == OrderStatus::Pending,
            Self::Confirmed => order.status == OrderStatus::Confirmed,
            Self::Processing => order.status == OrderStatus::Processing,
            Self::Completed => order.status == OrderStatus::Completed,
        }
    }
}

/// Merchant orders page
#[component]
pub fn ShopMerchantOrders() -> Element {
    let navigator = use_navigator();
    let shop_orders = use_shop_orders(OrderSide::Seller);
    let mut filter = use_signal(|| OrderFilter::All);
    let mut selected_order = use_signal(|| None::<ShopOrder>);
    let updating = use_signal(|| false);
    let mut tracking_number = use_signal(String::new);
    let mut carrier = use_signal(String::new);
    let mut payment_req_input = use_signal(String::new);
    let mut sending_payment_req = use_signal(|| false);

    let shown: Vec<ShopOrder> = shop_orders
        .orders
        .read()
        .iter()
        .filter(|order| filter.read().admits(order))
        .cloned()
        .collect();
    let pending_count = shop_orders
        .orders
        .read()
        .iter()
        .filter(|order| order.status == OrderStatus::Pending)
        .count();

    // Change an order's status — and its shipment, when the change is a
    // shipment — then load the orders again and close the details. A plain
    // `Fn` closure, so every button can hold it: it holds the signals as
    // they are, and writes them through its own copies.
    let for_status = (selected_order, updating, shop_orders.reload);
    let set_status = move |status: OrderStatus, shipping: Option<ShippingStatus>, tracking: Option<String>, carrier: Option<String>| {
        let (selected_order, updating, reload) = for_status;
        let Some(order) = selected_order.read().clone() else { return };
        let mut updating = updating;
        updating.set(true);
        spawn(async move {
            if let Err(e) = update_order_status(&order.order_id, status, shipping, tracking, carrier).await {
                log::error!("Failed to update order: {}", e);
            }
            reload.call(());
            updating.set(false);
            let mut selected_order = selected_order;
            selected_order.set(None);
        });
    };

    // Opening an order: what was already shipped, if anything, is the
    // starting point of its shipping form.
    let for_select = (selected_order, tracking_number, carrier);
    let select = move |order: ShopOrder| {
        let (selected_order, tracking_number, carrier) = for_select;
        let mut tracking_number = tracking_number;
        let mut carrier = carrier;
        let mut selected_order = selected_order;
        tracking_number.set(order.tracking_number.clone().unwrap_or_default());
        carrier.set(order.carrier.clone().unwrap_or_default());
        selected_order.set(Some(order));
    };

    rsx! {
        div { class: "min-h-screen bg-background pb-24",
            ShopHeader { active_tab: ShopHubTab::Seller }
        if crate::stores::auth_store::is_authenticated() {
            OrdersPage {
                title: "My Shop".to_string(),
                header_extra: rsx! {},
                below_header: rsx! {
                    div { class: "flex border-b border-border",
                        Link {
                            to: Route::ShopMerchant {},
                            class: "flex-1 py-3 text-center text-muted-foreground hover:text-foreground transition",
                            "Products"
                        }
                        Link {
                            to: Route::ShopMerchantOrders {},
                            class: "flex-1 py-3 text-center font-medium border-b-2 border-blue-500 text-blue-500 relative",
                            "Orders"
                            if pending_count > 0 {
                                span { class: "absolute top-2 ml-1 bg-red-500 text-white text-xs rounded-full px-1.5",
                                    "{pending_count}"
                                }
                            }
                        }
                    }
                    div { class: "flex overflow-x-auto gap-2 px-4 py-3",
                        for f in [OrderFilter::All, OrderFilter::Pending, OrderFilter::Confirmed, OrderFilter::Processing, OrderFilter::Completed] {
                            button {
                                key: "{f.label()}",
                                class: if *filter.read() == f { "px-3 py-1 text-sm bg-blue-500 text-white rounded-full whitespace-nowrap" } else { "px-3 py-1 text-sm text-muted-foreground hover:text-foreground rounded-full whitespace-nowrap" },
                                onclick: move |_| filter.set(f),
                                "{f.label()}"
                            }
                        }
                    }
                },
                loading: *shop_orders.loading.read(),
                error: shop_orders.error.read().clone(),
                on_retry: shop_orders.reload,
                on_refresh: shop_orders.reload,
                count: shown.len(),
                empty: rsx! {
                    div { class: "text-center py-12",
                        div { class: "text-6xl mb-4", "📦" }
                        h2 { class: "text-xl font-semibold mb-2",
                            if *filter.read() == OrderFilter::All { "No Incoming Orders" } else { "No Orders" }
                        }
                        p { class: "text-muted-foreground",
                            if *filter.read() == OrderFilter::All {
                                "Orders from buyers will appear here"
                            } else {
                                "No orders match this filter"
                            }
                        }
                    }
                },
                div { class: "space-y-4",
                    for order in shown.iter() {
                        {
                            let buyer = if order.buyer_pubkey.len() > 8 {
                                format!("{}...", truncate_id(&order.buyer_pubkey, 8))
                            } else {
                                order.buyer_pubkey.clone()
                            };
                            rsx! {
                                OrderCard {
                                    order: order.clone(),
                                    on_select: select,
                                    beside_total: rsx! {
                                        span { class: "text-xs text-muted-foreground", "from {buyer}" }
                                    },
                                    div { class: "text-sm text-muted-foreground mb-2",
                                        "{order.items.len()} item(s)"
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if let Some(order) = selected_order.read().clone() {
                {
                    let on_close = move |_| selected_order.set(None);
                    rsx! {
                        OrderDetailsModal { order: order.clone(), on_close,
                            div { class: "border-t border-border pt-4 flex items-center justify-between gap-2",
                                div { class: "min-w-0",
                                    h3 { class: "font-medium mb-1", "Buyer" }
                                    p { class: "text-xs font-mono text-muted-foreground truncate", "{order.buyer_pubkey}" }
                                }
                                {
                                    let buyer_pk = order.buyer_pubkey.clone();
                                    rsx! {
                                        button {
                                            r#type: "button",
                                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-xs font-semibold border border-border hover:bg-accent transition shrink-0 cursor-pointer",
                                            onclick: move |_| {
                                                selected_order.set(None);
                                                crate::stores::dms::open_conversation_with(buyer_pk.clone());
                                                navigator.push(Route::DMs {});
                                            },
                                            MailIcon { class: "w-3.5 h-3.5" }
                                            "Chat with Buyer"
                                        }
                                    }
                                }
                            }
                            if order.paid_at.is_none() && order.status == OrderStatus::Pending {
                                {
                                    let oid_for_req = order.order_id.clone();
                                    let reload_cb = shop_orders.reload;
                                    rsx! {
                                        div { class: "border-t border-border pt-4 space-y-2",
                                            h3 { class: "font-medium text-sm", "Send Payment Request (Kind 16)" }
                                            p { class: "text-xs text-muted-foreground",
                                                "Paste a BOLT11 Lightning invoice or Cashu payment request for this Pay-Later order."
                                            }
                                            div { class: "flex gap-2",
                                                input {
                                                    r#type: "text",
                                                    class: "flex-1 px-3 py-2 rounded-lg border border-border bg-background text-xs font-mono",
                                                    placeholder: "lnbc1... or creq...",
                                                    value: "{payment_req_input}",
                                                    oninput: move |e| payment_req_input.set(e.value()),
                                                }
                                                button {
                                                    r#type: "button",
                                                    disabled: *sending_payment_req.read() || payment_req_input.read().trim().is_empty(),
                                                    class: "inline-flex items-center gap-1 px-3 py-2 rounded-lg text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer shrink-0",
                                                    onclick: move |_| {
                                                        let req = payment_req_input.read().trim().to_string();
                                                        if req.is_empty() {
                                                            return;
                                                        }
                                                        let method = if req.to_ascii_lowercase().starts_with("creq") {
                                                            "cashu"
                                                        } else {
                                                            "lightning"
                                                        };
                                                        let oid = oid_for_req.clone();
                                                        sending_payment_req.set(true);
                                                        spawn(async move {
                                                            if send_seller_payment_request(&oid, method, &req).await.is_ok() {
                                                                payment_req_input.set(String::new());
                                                                reload_cb.call(());
                                                            }
                                                            sending_payment_req.set(false);
                                                        });
                                                    },
                                                    SendIcon { class: "w-3.5 h-3.5" }
                                                    if *sending_payment_req.read() { "Sending..." } else { "Send" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            div { class: "border-t border-border pt-4 space-y-4",
                                h3 { class: "font-medium", "Update Status" }
                                div { class: "flex flex-wrap gap-2",
                                    if order.status == OrderStatus::Pending {
                                        button {
                                            class: "px-4 py-2 bg-green-500 hover:bg-green-600 text-white rounded-lg text-sm font-medium transition disabled:opacity-50 disabled:cursor-not-allowed",
                                            disabled: *updating.read(),
                                            onclick: move |_| set_status(OrderStatus::Confirmed, None, None, None),
                                            "Confirm Order"
                                        }
                                    }
                                    if order.status == OrderStatus::Confirmed {
                                        button {
                                            class: "px-4 py-2 bg-blue-500 hover:bg-blue-600 text-white rounded-lg text-sm font-medium transition disabled:opacity-50 disabled:cursor-not-allowed",
                                            disabled: *updating.read(),
                                            onclick: move |_| set_status(OrderStatus::Processing, None, None, None),
                                            "Start Processing"
                                        }
                                    }
                                    if order.status == OrderStatus::Processing {
                                        div { class: "w-full space-y-3",
                                            div { class: "grid grid-cols-2 gap-2",
                                                input {
                                                    r#type: "text",
                                                    class: "px-3 py-2 bg-muted rounded-lg text-sm",
                                                    placeholder: "Tracking number",
                                                    value: "{tracking_number}",
                                                    oninput: move |e| tracking_number.set(e.value()),
                                                }
                                                input {
                                                    r#type: "text",
                                                    class: "px-3 py-2 bg-muted rounded-lg text-sm",
                                                    placeholder: "Carrier (USPS, FedEx...)",
                                                    value: "{carrier}",
                                                    oninput: move |e| carrier.set(e.value()),
                                                }
                                            }
                                            button {
                                                class: "w-full py-2 bg-purple-500 hover:bg-purple-600 text-white rounded-lg text-sm font-medium transition disabled:opacity-50 disabled:cursor-not-allowed",
                                                disabled: *updating.read(),
                                                onclick: move |_| {
                                                    let tracking = (!tracking_number.read().is_empty()).then(|| tracking_number.read().clone());
                                                    let carrier = (!carrier.read().is_empty()).then(|| carrier.read().clone());
                                                    set_status(OrderStatus::Processing, Some(ShippingStatus::Shipped), tracking, carrier)
                                                },
                                                "Mark as Shipped"
                                            }
                                        }
                                    }
                                    {
                                        // Something that ships can only be completed once it is shipped.
                                        let ships = order.shipping_address.is_some();
                                        let shipped = order.shipping_status == Some(ShippingStatus::Shipped);
                                        (order.status == OrderStatus::Processing && (!ships || shipped)).then(|| rsx! {
                                            button {
                                                class: "px-4 py-2 bg-green-500 hover:bg-green-600 text-white rounded-lg text-sm font-medium transition disabled:opacity-50 disabled:cursor-not-allowed",
                                                disabled: *updating.read(),
                                                onclick: move |_| set_status(OrderStatus::Completed, Some(ShippingStatus::Delivered), None, None),
                                                if ships { "Mark Delivered" } else { "Complete Order" }
                                            }
                                        })
                                    }
                                }
                            }
                        }
                    }
                }
            }
        } else {
            crate::components::ApiAuthRequiredState {
                description: Some("Sign in to see your shop's orders".to_string()),
                back_to: Some(Route::ShopMerchant {}),
                back_label: "Back to My Shop".to_string(),
            }
        }
        }
    }
}
