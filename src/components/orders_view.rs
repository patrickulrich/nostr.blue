//! The orders pages' shared parts: loading a side's orders, the page around
//! the list, a card in it, and the details dialog's common facts.
//!
//! The buyer's page and the seller's page differ in what a card says between
//! its header and its total, and in what the details dialog offers below the
//! facts (a review, or the status changes) — those are the pages' own.

use crate::components::icons::{ArrowLeftIcon, RefreshIcon, XIcon};
use crate::components::shop::OrderStatusBadge;
use crate::components::modal::{DialogDescription, DialogTitle, ModalSize};
use crate::components::Modal;
use crate::stores::shop_store::{
    ensure_orders_loaded, fetch_my_orders, fetch_seller_orders, listen_for_order_updates,
};
use crate::utils::format::truncate_id;
use crate::utils::nip99::{extract_product_name_from_coordinate, ShopOrder};
use dioxus::prelude::*;

/// Whose orders a page shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrderSide {
    /// Bought by the signed-in account.
    Buyer,
    /// Placed with the signed-in account's shop.
    Seller,
}

/// A side's orders, as loaded.
#[derive(Clone, Copy)]
pub struct ShopOrders {
    /// Newest first.
    pub orders: Signal<Vec<ShopOrder>>,
    pub loading: Signal<bool>,
    pub error: Signal<Option<String>>,
    /// Load again — the first time, after a failure, or on refresh.
    pub reload: Callback<()>,
}

/// The orders of `side`, for the signed-in account. Not signed in: nothing,
/// and nothing asked for. The orders that arrive are dropped if the account
/// changed while they were on their way.
pub fn use_shop_orders(side: OrderSide) -> ShopOrders {
    let orders = use_signal(Vec::<ShopOrder>::new);
    let loading = use_signal(|| true);
    let error = use_signal(|| None::<String>);
    let reload = use_callback(move |()| {
        // Written through copies: this closure is `Fn`.
        let mut orders = orders;
        let mut loading = loading;
        let mut error = error;
        if !crate::stores::auth_store::is_authenticated() {
            orders.set(Vec::new());
            error.set(None);
            loading.set(false);
            return;
        }
        let account = crate::stores::auth_store::get_pubkey();
        let still_that_account = move || crate::stores::auth_store::get_pubkey() == account;
        spawn(async move {
            loading.set(true);
            error.set(None);
            if side == OrderSide::Buyer
                && let Err(e) = ensure_orders_loaded().await {
                    log::warn!("Failed to ensure orders loaded: {}", e);
                }
            // What came in since the last load; the fetch below reads the store they update.
            if let Err(e) = listen_for_order_updates().await {
                log::warn!("Failed to fetch order updates: {}", e);
            }
            if !still_that_account() {
                log::debug!("Account changed during the order fetch, discarding results");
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
                    log::error!("Failed to fetch {} orders: {}", if side == OrderSide::Buyer { "my" } else { "seller" }, e);
                    error.set(Some(e));
                }
            }
            loading.set(false);
        });
    });
    // First load, once the account is known to the page: the effect re-runs
    // when the account changes, so a sign-in loads and a sign-out clears.
    let signed_in = crate::stores::auth_store::is_authenticated();
    use_effect(use_reactive(&signed_in, move |_| reload.call(())));
    ShopOrders {
        orders,
        loading,
        error,
        reload,
    }
}

/// The orders, newest first.
pub fn newest_first(mut orders: Vec<ShopOrder>) -> Vec<ShopOrder> {
    orders.sort_by_key(|order| std::cmp::Reverse(order.created_at));
    orders
}

/// When an order was placed, for a line of text.
pub fn order_date(created_at: u64) -> String {
    chrono::DateTime::from_timestamp(created_at as i64, 0)
        .map(|at| at.format("%b %d, %Y at %H:%M").to_string())
        .unwrap_or_else(|| "Unknown".to_string())
}

/// An order's id, shortened for a card.
fn short(id: &str) -> String {
    if id.len() > 8 {
        format!("{}...", truncate_id(id, 8))
    } else {
        id.to_string()
    }
}

#[component]
pub fn OrdersPage(
    title: String,
    /// What the title bar offers beside the refresh button.
    header_extra: Element,
    loading: bool,
    error: Option<String>,
    /// Called to load again after a failure.
    on_retry: EventHandler<()>,
    /// Called by the refresh button.
    on_refresh: EventHandler<()>,
    /// What the page offers between the title bar and the list (tabs,
    /// filters); shown whatever state the list is in.
    below_header: Element,
    /// How many orders there are to show; when none, `empty` is shown.
    count: usize,
    empty: Element,
    /// The list.
    children: Element,
) -> Element {
    rsx! {
        div { class: "min-h-screen",
            div { class: "sticky top-0 z-10 bg-background/80 backdrop-blur-sm border-b border-border",
                div { class: "flex items-center gap-4 p-4",
                    button {
                        class: "p-2 hover:bg-accent rounded-full transition",
                        aria_label: "Back",
                        onclick: move |_| navigator().go_back(),
                        ArrowLeftIcon { class: "w-5 h-5" }
                    }
                    h1 { class: "text-xl font-bold flex-1", "{title}" }
                    {header_extra}
                    button {
                        class: "p-2 hover:bg-accent rounded-full transition",
                        disabled: loading,
                        aria_label: "Refresh",
                        onclick: move |_| on_refresh.call(()),
                        if loading {
                            div { class: "w-5 h-5 border-2 border-current border-t-transparent rounded-full animate-spin" }
                        } else {
                            RefreshIcon { class: "w-5 h-5" }
                        }
                    }
                }
                {below_header}
            }
            div { class: "p-4",
                if loading {
                    div { class: "space-y-4",
                        for i in 0..4 {
                            div {
                                key: "{i}",
                                class: "h-32 bg-muted rounded-lg animate-pulse",
                            }
                        }
                    }
                } else if let Some(err) = error.as_ref() {
                    div { class: "text-center py-12",
                        div { class: "text-6xl mb-4", "😢" }
                        h2 { class: "text-xl font-semibold mb-2", "Failed to load orders" }
                        p { class: "text-muted-foreground mb-4", "{err}" }
                        button {
                            class: "px-4 py-2 bg-blue-500 hover:bg-blue-600 text-white rounded-lg transition",
                            onclick: move |_| on_retry.call(()),
                            "Try Again"
                        }
                    }
                } else if count == 0 {
                    {empty}
                } else {
                    {children}
                }
            }
        }
    }
}

/// One order in the list: its id and date and status on top, `children` in
/// the middle (what the page says about it), and the total under that, with
/// `beside_total` at the other end of that line. Selecting it opens its
/// details.
#[component]
pub fn OrderCard(
    order: ShopOrder,
    on_select: EventHandler<ShopOrder>,
    #[props(default)]
    beside_total: Option<Element>,
    children: Element,
) -> Element {
    let order_id = short(&order.order_id);
    let created = order_date(order.created_at);
    let is_scruple = order.is_scruple();
    let total_display = order.display_total();
    let order_status = order.status;
    let order_key = order.order_id.clone();
    rsx! {
        div {
            key: "{order_key}",
            class: "bg-card border border-border rounded-lg p-4 cursor-pointer hover:border-ring transition",
            onclick: move |_| on_select.call(order.clone()),
            div { class: "flex items-start justify-between mb-3",
                div {
                    p { class: "font-medium text-sm font-mono", "Order #{order_id}" }
                    p { class: "text-xs text-muted-foreground", "{created}" }
                }
                OrderStatusBadge { status: order_status }
            }
            {children}
            div { class: "flex items-center justify-between",
                span {
                    class: if is_scruple { "text-teal-500 font-medium" } else { "text-amber-500 font-medium" },
                    "{total_display}"
                }
                {beside_total}
            }
        }
    }
}

/// An order's details, as both pages show them: the id, the date, the status,
/// the total, the items, and the address when it ships. `children` is what
/// the page adds under them.
#[component]
pub fn OrderDetailsModal(
    order: ShopOrder,
    on_close: EventHandler<()>,
    children: Element,
) -> Element {
    let open = use_signal(|| true);
    let created = order_date(order.created_at);
    rsx! {
        Modal {
            open,
            size: ModalSize::Lg,
            class: "bg-background max-h-[90vh] overflow-y-auto scrollbar-styled".to_string(),
            on_close: Some(EventHandler::new(move |_| on_close.call(()))),
            div { class: "sticky top-0 bg-background border-b border-border p-4 flex items-center justify-between",
                DialogTitle { class: "text-lg font-semibold", "Order Details" }
                DialogDescription { class: "sr-only", "Order {order.order_id}, placed {created}" }
                button {
                    class: "p-2 hover:bg-accent rounded-full transition",
                    aria_label: "Close",
                    onclick: move |_| on_close.call(()),
                    XIcon { class: "w-5 h-5" }
                }
            }
            div { class: "p-4 space-y-4",
                div { class: "space-y-2",
                    div { class: "flex items-center justify-between",
                        span { class: "text-sm text-muted-foreground", "Order ID" }
                        span { class: "font-mono text-sm", "{order.order_id}" }
                    }
                    div { class: "flex items-center justify-between",
                        span { class: "text-sm text-muted-foreground", "Date" }
                        span { class: "text-sm", "{created}" }
                    }
                    div { class: "flex items-center justify-between",
                        span { class: "text-sm text-muted-foreground", "Status" }
                        OrderStatusBadge { status: order.status }
                    }
                    div { class: "flex items-center justify-between",
                        span { class: "text-sm text-muted-foreground", "Total" }
                        span {
                            class: if order.is_scruple() { "text-teal-500 font-medium" } else { "text-amber-500 font-medium" },
                            "{order.display_total()}"
                        }
                    }
                }
                div { class: "border-t border-border pt-4",
                    h3 { class: "font-medium mb-3", "Items" }
                    div { class: "space-y-3",
                        for item in order.items.iter() {
                            {
                                let product_name = extract_product_name_from_coordinate(&item.product_coordinate);
                                rsx! {
                                    div { class: "flex items-center gap-3",
                                        div { class: "w-12 h-12 bg-muted rounded-lg flex items-center justify-center text-lg",
                                            "📦"
                                        }
                                        div { class: "flex-1",
                                            p { class: "font-medium text-sm", "{product_name}" }
                                            p { class: "text-xs text-muted-foreground", "Qty: {item.quantity}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if let Some(address) = order.shipping_address.as_ref() {
                    div { class: "border-t border-border pt-4",
                        h3 { class: "font-medium mb-2", "Shipping Address" }
                        p { class: "text-sm whitespace-pre-wrap", "{address}" }
                    }
                }
                {children}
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
            buyer_pubkey: String::new(),
            merchant_pubkey: String::new(),
            items: Vec::new(),
            amount_sats: 0,
            currency: None,
            amount_grains: None,
            amount_bch_sats: None,
            status: Default::default(),
            shipping_status: None,
            shipping_option: None,
            shipping_address: None,
            tracking_number: None,
            carrier: None,
            email: None,
            phone: None,
            created_at,
            updated_at: 0,
            paid_at: None,
            shipped_at: None,
            delivered_at: None,
            note: None,
            download_url: None,
            license_key: None,
            payment_method: None,
            payment_proof: None,
            payment_request: None,
            payment_options: Vec::new(),
            event_market_coord: None,
            event_occurrence_coord: None,
            fulfillment_mode: None,
        }
    }

    /// The list is newest first, whatever order they arrived in.
    #[test]
    fn orders_are_newest_first() {
        let sorted = newest_first(vec![order("a", 10), order("b", 30), order("c", 20)]);
        let ids: Vec<&str> = sorted.iter().map(|o| o.order_id.as_str()).collect();
        assert_eq!(ids, ["b", "c", "a"]);
        assert!(newest_first(Vec::new()).is_empty());
    }
}
