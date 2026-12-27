//! Live-Apply P2P Order Filter Sheet Body
//!
//! Powered by the shared 29-currency + Scruple (`XSL`) regional payment
//! directory (`nostrblue_mostro::payment_methods`). Every control updates
//! `filters` immediately while the sticky footer displays the live match count.

use crate::stores::p2p_store::{OrderSortBy, P2PFilterState};
use crate::utils::nip69::{Layer, Network, OrderStatus};
use dioxus::prelude::*;
use nostrblue_mostro::payment_methods::{
    payment_methods_for_currency, COMMON_CURRENCIES, DEFAULT_PAYMENT_METHODS,
};

/// NIP-69 `y`-tag wire values shown only in `All Networks` scope.
const KNOWN_PLATFORMS: &[&str] = &["mostro", "robosats", "lnp2pbot", "peach"];

#[component]
fn FilterChip(label: String, is_active: bool, on_toggle: EventHandler<()>) -> Element {
    rsx! {
        button {
            r#type: "button",
            aria_pressed: is_active,
            class: if is_active {
                "px-3 py-1 text-xs font-semibold rounded-full bg-primary text-primary-foreground transition cursor-pointer"
            } else {
                "px-3 py-1 text-xs font-medium rounded-full bg-muted text-foreground/90 hover:bg-accent transition cursor-pointer"
            },
            onclick: move |_| on_toggle.call(()),
            "{label}"
        }
    }
}

#[component]
pub fn P2POrderFilters(
    mut filters: Signal<P2PFilterState>,
    on_apply: EventHandler<()>,
    on_clear: EventHandler<()>,
    /// When `true` (`This Daemon` scope), hides non-Mostro platform pills and closed statuses.
    #[props(default = false)]
    this_daemon_scope: bool,
    /// Live count of orders matching current filters (for `"Show N Orders"` footer CTA).
    #[props(default)]
    matching_count: Option<usize>,
    /// Optional sort signal so mobile users can adjust ordering inside the Filter Sheet.
    #[props(default)]
    sort_by: Option<Signal<OrderSortBy>>,
) -> Element {
    let mut currency_input = use_signal(|| filters.read().currency.clone().unwrap_or_default());
    let mut payment_search = use_signal(|| filters.read().payment_method.clone().unwrap_or_default());
    let mut min_amount = use_signal(|| {
        filters
            .read()
            .min_amount
            .map(|a| a.to_string())
            .unwrap_or_default()
    });
    let mut max_amount = use_signal(|| {
        filters
            .read()
            .max_amount
            .map(|a| a.to_string())
            .unwrap_or_default()
    });
    let mut range_error = use_signal(|| Option::<String>::None);

    let current_currency = filters.read().currency.clone();
    let suggested_methods: &'static [&'static str] = match current_currency.as_deref() {
        Some(c) if !c.trim().is_empty() => payment_methods_for_currency(c),
        _ => DEFAULT_PAYMENT_METHODS,
    };

    let has_active_filters = !filters.read().is_empty();
    let show_cta_label = match matching_count {
        Some(1) => "Show 1 Order".to_string(),
        Some(n) => format!("Show {n} Orders"),
        None => "Done".to_string(),
    };

    let mut apply_range_live = move |min_str: String, max_str: String| {
        let parsed_min = min_str
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v >= 0.0);
        let parsed_max = max_str
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v >= 0.0);
        if let (Some(mn), Some(mx)) = (parsed_min, parsed_max)
            && mn > mx
        {
            range_error.set(Some("Minimum amount cannot exceed maximum amount.".to_string()));
            return;
        }
        range_error.set(None);
        let mut f = filters.write();
        f.min_amount = parsed_min;
        f.max_amount = parsed_max;
    };

    let clear_filters = move |_| {
        filters.write().clear();
        currency_input.set(String::new());
        payment_search.set(String::new());
        min_amount.set(String::new());
        max_amount.set(String::new());
        range_error.set(None);
        on_clear.call(());
    };

    rsx! {
        div { class: "flex flex-col h-full min-h-0",
            div { class: "flex-1 overflow-y-auto scrollbar-minimal p-4 space-y-5",
                // Currency (29-currency + XSL regional directory)
                div { class: "space-y-2",
                    div { class: "flex items-center justify-between",
                        h4 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                            "Currency"
                        }
                        if current_currency.is_some() {
                            button {
                                r#type: "button",
                                class: "text-[11px] font-medium text-primary hover:underline cursor-pointer",
                                onclick: move |_| {
                                    filters.write().currency = None;
                                    currency_input.set(String::new());
                                },
                                "Any"
                            }
                        }
                    }
                    div { class: "flex flex-wrap gap-1.5",
                        for curr in COMMON_CURRENCIES.iter() {
                            {
                                let active = current_currency
                                    .as_deref()
                                    .is_some_and(|c| c.eq_ignore_ascii_case(curr));
                                let curr_val = (*curr).to_string();
                                rsx! {
                                    FilterChip {
                                        key: "fcur-{curr}",
                                        label: curr_val.clone(),
                                        is_active: active,
                                        on_toggle: move |_| {
                                            let cur = filters.read().currency.clone();
                                            if cur.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(&curr_val)) {
                                                filters.write().currency = None;
                                                currency_input.set(String::new());
                                            } else {
                                                filters.write().currency = Some(curr_val.clone());
                                                currency_input.set(curr_val.clone());
                                            }
                                        },
                                    }
                                }
                            }
                        }
                    }
                    input {
                        r#type: "text",
                        class: "w-full py-2 px-3 bg-background border border-border rounded-xl text-xs font-mono uppercase text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                        placeholder: "Other ISO code (e.g., CRC, PHP, KES, CLP, NGN)…",
                        value: "{currency_input}",
                        oninput: move |evt| {
                            let val = evt.value();
                            let trimmed = val.trim().to_ascii_uppercase();
                            currency_input.set(val);
                            filters.write().currency = if trimmed.is_empty() {
                                None
                            } else {
                                Some(trimmed)
                            };
                        },
                    }
                }

                // Payment Methods (dynamic based on selected currency + free-text search)
                div { class: "space-y-2",
                    div { class: "flex items-center justify-between",
                        h4 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                            if let Some(ref c) = current_currency {
                                "Payment Methods ({c})"
                            } else {
                                "Payment Methods"
                            }
                        }
                        if filters.read().payment_method.is_some() {
                            button {
                                r#type: "button",
                                class: "text-[11px] font-medium text-primary hover:underline cursor-pointer",
                                onclick: move |_| {
                                    filters.write().payment_method = None;
                                    payment_search.set(String::new());
                                },
                                "Clear"
                            }
                        }
                    }
                    div { class: "flex flex-wrap gap-1.5",
                        for method in suggested_methods.iter() {
                            {
                                let m = (*method).to_string();
                                let active = filters
                                    .read()
                                    .payment_method
                                    .as_deref()
                                    .is_some_and(|cur| cur.eq_ignore_ascii_case(&m));
                                rsx! {
                                    FilterChip {
                                        key: "fpm-{m}",
                                        label: m.clone(),
                                        is_active: active,
                                        on_toggle: move |_| {
                                            let cur = filters.read().payment_method.clone();
                                            if cur.as_deref().is_some_and(|v| v.eq_ignore_ascii_case(&m)) {
                                                filters.write().payment_method = None;
                                                payment_search.set(String::new());
                                            } else {
                                                filters.write().payment_method = Some(m.clone());
                                                payment_search.set(m.clone());
                                            }
                                        },
                                    }
                                }
                            }
                        }
                    }
                    input {
                        r#type: "text",
                        class: "w-full py-2 px-3 bg-background border border-border rounded-xl text-xs text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                        placeholder: "Filter custom payment method (e.g., Bizum, SINPE, M-PESA)…",
                        value: "{payment_search}",
                        oninput: move |evt| {
                            let val = evt.value();
                            let trimmed = val.trim().to_string();
                            payment_search.set(val);
                            filters.write().payment_method = if trimmed.is_empty() {
                                None
                            } else {
                                Some(trimmed)
                            };
                        },
                    }
                }

                // Fiat Amount Range + Range-Only Toggle
                div { class: "space-y-2.5",
                    h4 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                        "Amount Range"
                    }
                    div { class: "flex gap-2 items-center",
                        input {
                            r#type: "number",
                            class: "flex-1 py-2 px-3 bg-background border border-border rounded-xl text-xs font-mono tabular-nums",
                            placeholder: "Min",
                            value: "{min_amount}",
                            oninput: move |evt| {
                                let v = evt.value();
                                min_amount.set(v.clone());
                                apply_range_live(v, max_amount.peek().clone());
                            },
                        }
                        span { class: "text-muted-foreground text-xs", "–" }
                        input {
                            r#type: "number",
                            class: "flex-1 py-2 px-3 bg-background border border-border rounded-xl text-xs font-mono tabular-nums",
                            placeholder: "Max",
                            value: "{max_amount}",
                            oninput: move |evt| {
                                let v = evt.value();
                                max_amount.set(v.clone());
                                apply_range_live(min_amount.peek().clone(), v);
                            },
                        }
                    }
                    if let Some(ref err) = *range_error.read() {
                        p { class: "text-xs text-destructive font-medium", "{err}" }
                    }
                    label { class: "flex items-center justify-between gap-2 p-2.5 rounded-xl border border-border bg-muted/30 cursor-pointer",
                        div { class: "min-w-0",
                            p { class: "text-xs font-medium text-foreground", "Range orders only" }
                            p { class: "text-[11px] text-muted-foreground", "Only show flexible min–max orders" }
                        }
                        input {
                            r#type: "checkbox",
                            class: "rounded border-border accent-primary h-4 w-4 cursor-pointer",
                            checked: filters.read().range_only,
                            onchange: move |e| {
                                filters.write().range_only = e.checked();
                            },
                        }
                    }
                }

                // Escrow Mode (All | Lightning | Cashu; plus On-chain / Liquid in All Networks)
                div { class: "space-y-2",
                    h4 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                        "Escrow / Settlement Layer"
                    }
                    div { class: "flex flex-wrap gap-1.5",
                        FilterChip {
                            label: "All".to_string(),
                            is_active: filters.read().layer.is_none(),
                            on_toggle: move |_| filters.write().layer = None,
                        }
                        LayerFilterChip {
                            layer: Layer::Lightning,
                            filters,
                            label: "Lightning",
                        }
                        LayerFilterChip {
                            layer: Layer::Cashu,
                            filters,
                            label: "Cashu",
                        }
                        if !this_daemon_scope {
                            LayerFilterChip {
                                layer: Layer::Onchain,
                                filters,
                                label: "On-chain",
                            }
                            LayerFilterChip {
                                layer: Layer::Liquid,
                                filters,
                                label: "Liquid",
                            }
                        }
                    }
                }

                // Minimum Maker Rating
                div { class: "space-y-2",
                    h4 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                        "Minimum Maker Rating"
                    }
                    div { class: "flex flex-wrap gap-1.5",
                        for preset in [0.0_f64, 3.0, 4.0, 4.5] {
                            {
                                let is_active = if preset == 0.0 {
                                    filters.read().min_rating.is_none()
                                } else {
                                    filters.read().min_rating == Some(preset)
                                };
                                let label = if preset == 0.0 {
                                    "Any".to_string()
                                } else {
                                    format!("{preset:.1}+ ★")
                                };
                                rsx! {
                                    FilterChip {
                                        key: "frat-{label}",
                                        label,
                                        is_active,
                                        on_toggle: move |_| {
                                            filters.write().min_rating = if preset == 0.0 {
                                                None
                                            } else {
                                                Some(preset)
                                            };
                                        },
                                    }
                                }
                            }
                        }
                    }
                }

                // Sort (accessible inside Filter Sheet on compact viewports)
                if let Some(mut sort_sig) = sort_by {
                    div { class: "space-y-2",
                        h4 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                            "Sort By"
                        }
                        select {
                            class: "w-full text-xs bg-background border border-border rounded-xl px-3 py-2 text-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                            aria_label: "Sort orders",
                            value: "{sort_sig.read():?}",
                            onchange: move |evt| {
                                let new_sort = match evt.value().as_str() {
                                    "Newest" => OrderSortBy::Newest,
                                    "Oldest" => OrderSortBy::Oldest,
                                    "PremiumLow" => OrderSortBy::PremiumLow,
                                    "PremiumHigh" => OrderSortBy::PremiumHigh,
                                    "AmountLow" => OrderSortBy::AmountLow,
                                    "AmountHigh" => OrderSortBy::AmountHigh,
                                    "RatingHigh" => OrderSortBy::RatingHigh,
                                    "RatingLow" => OrderSortBy::RatingLow,
                                    _ => OrderSortBy::Newest,
                                };
                                sort_sig.set(new_sort);
                            },
                            option { value: "Newest", "Newest first" }
                            option { value: "Oldest", "Oldest first" }
                            option { value: "PremiumLow", "Lowest premium (best BTC rate)" }
                            option { value: "PremiumHigh", "Highest premium" }
                            option { value: "AmountLow", "Smallest amount" }
                            option { value: "AmountHigh", "Largest amount" }
                            option { value: "RatingHigh", "Highest maker rating" }
                            option { value: "RatingLow", "Lowest maker rating" }
                        }
                    }
                }

                // Network
                div { class: "space-y-2",
                    h4 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                        "Bitcoin Network"
                    }
                    div { class: "flex flex-wrap gap-1.5",
                        NetworkFilterChip { network: Network::Mainnet, filters, label: "Mainnet" }
                        NetworkFilterChip { network: Network::Testnet, filters, label: "Testnet" }
                        NetworkFilterChip { network: Network::Signet, filters, label: "Signet" }
                        NetworkFilterChip { network: Network::Regtest, filters, label: "Regtest" }
                    }
                }

                // Status & Platform — hidden in `This Daemon` scope (which shows open Mostro orders only)
                if !this_daemon_scope {
                    div { class: "space-y-2",
                        h4 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                            "Order Status"
                        }
                        div { class: "flex flex-wrap gap-1.5",
                            StatusFilterChip { status: OrderStatus::Pending, filters, label: "Pending" }
                            StatusFilterChip { status: OrderStatus::InProgress, filters, label: "In Progress" }
                            StatusFilterChip { status: OrderStatus::Success, filters, label: "Completed" }
                        }
                    }
                    div { class: "space-y-2",
                        h4 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                            "NIP-69 Platform"
                        }
                        div { class: "flex flex-wrap gap-1.5",
                            for platform in KNOWN_PLATFORMS.iter() {
                                {
                                    let plat = (*platform).to_string();
                                    let active = filters
                                        .read()
                                        .platform
                                        .as_deref()
                                        .is_some_and(|p| p.eq_ignore_ascii_case(&plat));
                                    rsx! {
                                        FilterChip {
                                            key: "fplat-{plat}",
                                            label: plat.clone(),
                                            is_active: active,
                                            on_toggle: move |_| {
                                                let cur = filters.read().platform.clone();
                                                if cur.as_deref().is_some_and(|p| p.eq_ignore_ascii_case(&plat)) {
                                                    filters.write().platform = None;
                                                } else {
                                                    filters.write().platform = Some(plat.clone());
                                                }
                                            },
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Sticky footer with live match count + Reset
            div { class: "p-3.5 border-t border-border bg-card flex items-center gap-2 shrink-0",
                if has_active_filters {
                    button {
                        r#type: "button",
                        class: "px-3.5 py-2.5 bg-muted hover:bg-accent rounded-xl text-xs font-semibold text-foreground transition cursor-pointer",
                        onclick: clear_filters,
                        "Reset"
                    }
                }
                button {
                    r#type: "button",
                    class: "flex-1 py-2.5 bg-primary text-primary-foreground rounded-xl text-sm font-semibold hover:bg-primary/90 transition cursor-pointer disabled:opacity-50",
                    disabled: range_error.read().is_some(),
                    onclick: move |_| on_apply.call(()),
                    "{show_cta_label}"
                }
            }
        }
    }
}

#[component]
fn StatusFilterChip(
    status: OrderStatus,
    mut filters: Signal<P2PFilterState>,
    label: &'static str,
) -> Element {
    let is_active = filters.read().status == Some(status);
    rsx! {
        FilterChip {
            label: label.to_string(),
            is_active,
            on_toggle: move |_| {
                if filters.read().status == Some(status) {
                    filters.write().status = None;
                } else {
                    filters.write().status = Some(status);
                }
            },
        }
    }
}

#[component]
fn NetworkFilterChip(
    network: Network,
    mut filters: Signal<P2PFilterState>,
    label: &'static str,
) -> Element {
    let is_active = filters.read().network == Some(network);
    rsx! {
        FilterChip {
            label: label.to_string(),
            is_active,
            on_toggle: move |_| {
                if filters.read().network == Some(network) {
                    filters.write().network = None;
                } else {
                    filters.write().network = Some(network);
                }
            },
        }
    }
}

#[component]
fn LayerFilterChip(
    layer: Layer,
    mut filters: Signal<P2PFilterState>,
    label: &'static str,
) -> Element {
    let is_active = filters.read().layer == Some(layer);
    rsx! {
        FilterChip {
            label: label.to_string(),
            is_active,
            on_toggle: move |_| {
                if filters.read().layer == Some(layer) {
                    filters.write().layer = None;
                } else {
                    filters.write().layer = Some(layer);
                }
            },
        }
    }
}
