//! Shop Orders — the buyer's order history.
use crate::components::shop::ReviewForm;
use crate::components::{OrderCard, OrderDetailsModal, OrdersPage};
use crate::components::icons::ShoppingCartIcon;
use crate::routes::Route;
use crate::components::{CopyButton, OrderSide, order_date, use_shop_orders};
use crate::utils::nip99::{extract_product_name_from_coordinate, OrderStatus, ShippingStatus, ShopOrder};
use dioxus::prelude::*;

/// Buyer orders page
#[component]
pub fn ShopOrders() -> Element {
    let shop_orders = use_shop_orders(OrderSide::Buyer);
    let mut selected_order = use_signal(|| None::<ShopOrder>);
    // Signing out clears the list (`use_shop_orders`), and the open details
    // with it.
    let signed_in = crate::stores::auth_store::is_authenticated();
    use_effect(use_reactive(&signed_in, move |signed_in| {
        if !signed_in {
            selected_order.set(None);
        }
    }));

    rsx! {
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
                let on_close = move |_| selected_order.set(None);
                rsx! {
                    OrderDetailsModal { order: order.clone(), on_close,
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
