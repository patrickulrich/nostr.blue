//! Unified 52px Two-Row Frosted Marketplace Hub Header + Persistent Slide-Over `CartSheet`.
//!
//! Compliant with `docs/ui-design-system.md`:
//! - Single 52px frosted top row (`bg-background/85 backdrop-blur-md`) with mobile
//!   avatar drawer trigger (`MobileMenuAvatarTrigger`), inline search, `WotTogglePill`,
//!   Geohash "Around Me" location pill, Cart badge trigger (opens `CartSheet`),
//!   and clean overflow menu (Orders, Seller Studio, Payments Portal, Legacy NIP-15).
//! - Scrollable Row 2 primary hub tabs (`Discover`, `Merchants`, `Events`, `Collections`,
//!   `My Orders`, `Seller Studio`).
//! - Zero raw emojis and zero redundant page-level `+` buttons (global `+` keystone handles product creation).

use crate::components::icons::{
    CalendarDaysIcon, CheckIcon, CloseIcon, CompassIcon, GlobeIcon, MapPinIcon, MoreHorizontalIcon,
    SearchIcon, SettingsIcon, ShoppingBagIcon, TrashIcon, UsersIcon, WalletIcon,
};
use crate::components::{PopoverBackdrop, Sheet, SheetContent, SheetSide, WotTogglePill};
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::routes::Route;
use crate::stores::{profiles, shop_store};
use crate::utils::format::truncate_pubkey;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostrblue_protocol::nip99_commerce::format_sats_exact;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShopHubTab {
    Discover,
    Merchants,
    Events,
    Collections,
    Orders,
    Seller,
    Legacy,
    Other,
}

#[component]
pub fn ShopHeader(
    active_tab: ShopHubTab,
    #[props(default)] wot_only: Option<bool>,
    #[props(default)] on_toggle_wot: Option<EventHandler<()>>,
    #[props(default)] around_me_label: Option<String>,
    #[props(default)] on_select_geohash: Option<EventHandler<Option<(String, String)>>>,
    #[props(default)] initial_search: String,
    #[props(default)] on_search_change: Option<EventHandler<String>>,
) -> Element {
    let navigator = use_navigator();
    let toast = consume_toast();
    let mut search_input = use_signal(move || initial_search);
    let mut overflow_open = use_signal(|| false);
    let mut geo_popover_open = use_signal(|| false);
    let mut locating = use_signal(|| false);
    let mut manual_geo_input = use_signal(String::new);

    let cart_count = shop_store::get_cart_count();
    let active_buyer_orders = shop_store::get_active_order_count();
    let active_seller_orders = shop_store::get_seller_active_order_count();
    let cart_open = *shop_store::CART_DRAWER_OPEN.read();

    let trigger_gps_around_me = move |_| {
        if *locating.peek() {
            return;
        }
        locating.set(true);
        geo_popover_open.set(false);
        let on_sel = on_select_geohash;
        spawn(async move {
            match crate::platform::geolocation::get_current_position().await {
                Ok((lat, lon)) => match geohash::encode(geohash::Coord { x: lon, y: lat }, 4) {
                    Ok(gh) => {
                        let label =
                            nostrblue_services_api::geocoding::reverse_geocode_city(lat, lon)
                                .await
                                .ok()
                                .flatten()
                                .map(|g| {
                                    g.city
                                        .filter(|c| !c.trim().is_empty())
                                        .unwrap_or(g.display_name)
                                })
                                .filter(|s| !s.trim().is_empty())
                                .unwrap_or_else(|| format!("Geohash {gh}"));
                        if let Some(cb) = on_sel {
                            cb.call(Some((gh, label)));
                        }
                    }
                    Err(e) => {
                        toast.error(
                            format!("Could not encode location: {e}"),
                            ToastOptions::new().duration(Duration::from_secs(3)),
                        );
                    }
                },
                Err(e) => {
                    toast.error(
                        format!("Location unavailable: {e}"),
                        ToastOptions::new().duration(Duration::from_secs(3)),
                    );
                }
            }
            locating.set(false);
        });
    };

    rsx! {
        header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top",
            // Row 1: 52px primary bar
            div { class: "h-[52px] px-3 sm:px-4 flex items-center justify-between gap-2.5",
                // Left: mobile drawer avatar + wordmark
                div { class: "flex items-center gap-2 min-w-0 shrink-0",
                    div { class: "lg:hidden shrink-0",
                        MobileMenuAvatarTrigger {}
                    }
                    Link {
                        to: Route::ShopHome {},
                        class: "inline-flex items-center gap-2 text-foreground hover:text-primary transition",
                        ShoppingBagIcon { class: "w-5 h-5 text-primary shrink-0" }
                        span { class: "text-base font-bold tracking-tight", "Marketplace" }
                    }
                }

                // Center: desktop inline search bar
                form {
                    class: "hidden md:flex flex-1 max-w-md items-center relative",
                    onsubmit: move |evt| {
                        evt.prevent_default();
                        let q = search_input.read().trim().to_string();
                        if let Some(cb) = on_search_change {
                            cb.call(q);
                        } else if !q.is_empty() {
                            navigator.push(Route::ShopSearch { q });
                        }
                    },
                    SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 pointer-events-none" }
                    input {
                        r#type: "search",
                        class: "w-full pl-9 pr-3 py-1.5 rounded-full bg-muted/60 border border-border/70 focus:border-primary/60 focus:bg-background text-sm text-foreground placeholder:text-muted-foreground focus:outline-hidden transition",
                        placeholder: "Search products, stores, tags...",
                        value: "{search_input}",
                        oninput: move |evt| {
                            let val = evt.value();
                            search_input.set(val.clone());
                            if let Some(cb) = on_search_change {
                                cb.call(val);
                            }
                        },
                    }
                }

                // Right actions: WoT pill, Around Me, Search (mobile), Cart drawer, Overflow
                div { class: "flex items-center gap-1.5 shrink-0",
                    if let (Some(wot_active), Some(on_wot)) = (wot_only, on_toggle_wot) {
                        WotTogglePill {
                            active: wot_active,
                            compact: true,
                            on_toggle: on_wot,
                        }
                    }

                    // Around Me (Geohash) trigger
                    if on_select_geohash.is_some() {
                        div { class: "relative",
                            button {
                                r#type: "button",
                                title: "Filter listings near a location (Geohash)",
                                class: if around_me_label.is_some() {
                                    "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-semibold bg-primary/12 text-primary border border-primary/35 hover:bg-primary/20 transition cursor-pointer"
                                } else {
                                    "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                                },
                                onclick: move |_| geo_popover_open.with_mut(|o| *o = !*o),
                                MapPinIcon { class: "w-3.5 h-3.5 shrink-0" }
                                span { class: "hidden sm:inline max-w-[110px] truncate",
                                    if let Some(ref lbl) = around_me_label {
                                        "{lbl}"
                                    } else if *locating.read() {
                                        "Locating..."
                                    } else {
                                        "Near Me"
                                    }
                                }
                            }
                            if *geo_popover_open.read() {
                                PopoverBackdrop {
                                    on_close: move |_| geo_popover_open.set(false),
                                }
                                div { class: "absolute right-0 mt-2 w-72 rounded-2xl border border-border bg-popover text-popover-foreground shadow-xl p-3.5 z-50 space-y-3",
                                    div { class: "flex items-center justify-between",
                                        span { class: "text-xs font-semibold text-foreground", "Location Filter (Geohash)" }
                                        if around_me_label.is_some() {
                                            button {
                                                r#type: "button",
                                                class: "text-xs text-primary hover:underline cursor-pointer",
                                                onclick: move |_| {
                                                    geo_popover_open.set(false);
                                                    if let Some(cb) = on_select_geohash {
                                                        cb.call(None);
                                                    }
                                                },
                                                "Clear"
                                            }
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "w-full inline-flex items-center justify-center gap-1.5 px-3 py-2 rounded-xl text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                                        disabled: *locating.read(),
                                        onclick: trigger_gps_around_me,
                                        MapPinIcon { class: "w-3.5 h-3.5" }
                                        if *locating.read() { "Finding location..." } else { "Use My Current Location" }
                                    }
                                    div { class: "flex gap-1.5",
                                        input {
                                            r#type: "text",
                                            class: "flex-1 px-2.5 py-1.5 rounded-lg border border-border bg-background text-xs font-mono",
                                            placeholder: "Or enter geohash (e.g. 9q8y)",
                                            value: "{manual_geo_input}",
                                            oninput: move |evt| manual_geo_input.set(evt.value()),
                                        }
                                        button {
                                            r#type: "button",
                                            class: "px-2.5 py-1.5 rounded-lg text-xs font-semibold bg-secondary text-secondary-foreground hover:bg-secondary/80 transition cursor-pointer",
                                            onclick: move |_| {
                                                let gh = manual_geo_input.read().trim().to_ascii_lowercase();
                                                if !gh.is_empty() {
                                                    geo_popover_open.set(false);
                                                    if let Some(cb) = on_select_geohash {
                                                        cb.call(Some((gh.clone(), format!("Area {gh}"))));
                                                    }
                                                }
                                            },
                                            "Apply"
                                        }
                                    }
                                    Link {
                                        to: Route::Maps { query: Default::default() },
                                        onclick: move |_| geo_popover_open.set(false),
                                        class: "w-full inline-flex items-center justify-center gap-1.5 px-3 py-1.5 rounded-xl text-xs font-medium border border-border hover:bg-accent transition",
                                        GlobeIcon { class: "w-3.5 h-3.5" }
                                        "Explore Listings on Map"
                                    }
                                }
                            }
                        }
                    }

                    // Mobile search button
                    Link {
                        to: Route::ShopSearch { q: String::new() },
                        class: "md:hidden p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition",
                        aria_label: "Search marketplace",
                        SearchIcon { class: "w-4.5 h-4.5" }
                    }

                    // Slide-over Cart button
                    button {
                        r#type: "button",
                        class: "relative inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-full bg-muted/60 hover:bg-accent text-foreground transition cursor-pointer",
                        aria_label: "Open shopping cart",
                        onclick: move |_| shop_store::open_cart_drawer(),
                        ShoppingBagIcon { class: "w-4 h-4" }
                        if cart_count > 0 {
                            span { class: "inline-flex items-center justify-center min-w-[18px] h-[18px] px-1 rounded-full bg-primary text-primary-foreground text-[10px] font-bold tabular-nums",
                                "{cart_count}"
                            }
                        }
                    }

                    // Overflow menu
                    div { class: "relative",
                        button {
                            r#type: "button",
                            class: "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                            aria_label: "More marketplace tools",
                            onclick: move |_| overflow_open.with_mut(|o| *o = !*o),
                            MoreHorizontalIcon { class: "w-4.5 h-4.5" }
                        }
                        if *overflow_open.read() {
                            PopoverBackdrop {
                                on_close: move |_| overflow_open.set(false),
                            }
                            div { class: "absolute right-0 mt-2 w-60 rounded-2xl border border-border bg-popover text-popover-foreground shadow-xl py-1.5 z-50 text-sm",
                                Link {
                                    to: Route::ShopOrders {},
                                    onclick: move |_| overflow_open.set(false),
                                    class: "flex items-center justify-between px-3.5 py-2 hover:bg-accent transition",
                                    span { "My Orders" }
                                    if active_buyer_orders > 0 {
                                        span { class: "text-xs font-semibold px-1.5 py-0.5 rounded-full bg-primary/15 text-primary",
                                            "{active_buyer_orders}"
                                        }
                                    }
                                }
                                Link {
                                    to: Route::ShopMerchant {},
                                    onclick: move |_| overflow_open.set(false),
                                    class: "flex items-center justify-between px-3.5 py-2 hover:bg-accent transition",
                                    span { "Seller Studio" }
                                    if active_seller_orders > 0 {
                                        span { class: "text-xs font-semibold px-1.5 py-0.5 rounded-full bg-amber-500/15 text-amber-600 dark:text-amber-300",
                                            "{active_seller_orders}"
                                        }
                                    }
                                }
                                Link {
                                    to: Route::SettingsPayments {},
                                    onclick: move |_| overflow_open.set(false),
                                    class: "flex items-center gap-2 px-3.5 py-2 hover:bg-accent transition",
                                    WalletIcon { class: "w-4 h-4 text-primary" }
                                    span { "Payments & Wallets Portal" }
                                }
                                Link {
                                    to: Route::Maps { query: Default::default() },
                                    onclick: move |_| overflow_open.set(false),
                                    class: "flex items-center gap-2 px-3.5 py-2 hover:bg-accent transition",
                                    MapPinIcon { class: "w-4 h-4 text-muted-foreground" }
                                    span { "Marketplace Map" }
                                }
                                div { class: "my-1.5 border-t border-border/70" }
                                Link {
                                    to: Route::ShopLegacy {},
                                    onclick: move |_| overflow_open.set(false),
                                    class: "flex items-center justify-between px-3.5 py-2 text-muted-foreground hover:text-foreground hover:bg-accent transition",
                                    div {
                                        span { class: "block text-xs font-medium", "Legacy NIP-15 Stalls" }
                                        span { class: "block text-[10px] text-muted-foreground", "Read-only archive & auctions" }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Row 2: Horizontal scrollable primary navigation strip
            nav {
                aria_label: "Marketplace sections",
                class: "px-3 sm:px-4 pb-2 flex items-center gap-1.5 overflow-x-auto scrollbar-none",
                ShopNavPill {
                    to: Route::ShopHome {},
                    active: active_tab == ShopHubTab::Discover,
                    label: "Discover",
                    badge: None,
                    icon: rsx! { CompassIcon { class: "w-3.5 h-3.5" } },
                }
                ShopNavPill {
                    to: Route::ShopMerchants {},
                    active: active_tab == ShopHubTab::Merchants,
                    label: "Merchants",
                    badge: None,
                    icon: rsx! { UsersIcon { class: "w-3.5 h-3.5" } },
                }
                ShopNavPill {
                    to: Route::ShopEvents {},
                    active: active_tab == ShopHubTab::Events,
                    label: "Events",
                    badge: None,
                    icon: rsx! { CalendarDaysIcon { class: "w-3.5 h-3.5" } },
                }
                ShopNavPill {
                    to: Route::ShopCollections {},
                    active: active_tab == ShopHubTab::Collections,
                    label: "Collections",
                    badge: None,
                    icon: rsx! { GlobeIcon { class: "w-3.5 h-3.5" } },
                }
                ShopNavPill {
                    to: Route::ShopOrders {},
                    active: active_tab == ShopHubTab::Orders,
                    label: "My Orders",
                    badge: (active_buyer_orders > 0).then_some(active_buyer_orders),
                    icon: rsx! { CheckIcon { class: "w-3.5 h-3.5" } },
                }
                ShopNavPill {
                    to: Route::ShopMerchant {},
                    active: active_tab == ShopHubTab::Seller,
                    label: "Seller Studio",
                    badge: (active_seller_orders > 0).then_some(active_seller_orders),
                    icon: rsx! { SettingsIcon { class: "w-3.5 h-3.5" } },
                }
            }
        }

        // Persistent Slide-Over CartSheet accessible from every Marketplace route
        if cart_open {
            ShopCartSheet {}
        }
    }
}

#[component]
fn ShopNavPill(
    to: Route,
    active: bool,
    label: &'static str,
    badge: Option<usize>,
    icon: Element,
) -> Element {
    let cls = if active {
        "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-semibold bg-foreground text-background shrink-0 transition"
    } else {
        "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent shrink-0 transition"
    };
    rsx! {
        Link { to, class: "{cls}",
            {icon}
            span { "{label}" }
            if let Some(count) = badge {
                span { class: if active {
                    "px-1.5 py-0.2 rounded-full text-[10px] font-bold bg-background/20 text-background"
                } else {
                    "px-1.5 py-0.2 rounded-full text-[10px] font-bold bg-primary/15 text-primary"
                },
                    "{count}"
                }
            }
        }
    }
}

/// Slide-over Shopping Cart Drawer grouped cleanly by merchant.
#[component]
fn ShopCartSheet() -> Element {
    let navigator = use_navigator();
    let items = shop_store::CART_ITEMS.read().clone();
    let total_sats = *shop_store::CART_TOTAL_SATS.read();
    let total_grains = *shop_store::CART_TOTAL_GRAINS.read();
    let total_bch_sats = *shop_store::CART_TOTAL_BCH_SATS.read();
    let grouped = shop_store::group_cart_by_merchant(&items);

    rsx! {
        Sheet {
            open: true,
            on_open_change: move |next: bool| {
                if !next {
                    shop_store::close_cart_drawer();
                }
            },
            SheetContent {
                side: SheetSide::Right,
                class: "bg-card h-full p-0 border-l border-border flex flex-col overflow-hidden".to_string(),
                style: "width: min(24rem, 100vw); gap: 0;",
                aria_label: "Shopping cart",
                div { class: "px-4 py-3.5 border-b border-border flex items-center justify-between gap-2 shrink-0",
                    div { class: "flex items-center gap-2",
                        ShoppingBagIcon { class: "w-4.5 h-4.5 text-primary" }
                        h2 { class: "text-sm font-bold text-foreground",
                            "Shopping Cart ({shop_store::get_cart_count()})"
                        }
                    }
                    button {
                        r#type: "button",
                        class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                        aria_label: "Close cart",
                        onclick: move |_| shop_store::close_cart_drawer(),
                        CloseIcon { class: "w-4 h-4" }
                    }
                }

                div { class: "flex-1 overflow-y-auto scrollbar-styled p-4 space-y-4",
                    if grouped.is_empty() {
                        div { class: "py-14 text-center space-y-3",
                            ShoppingBagIcon { class: "w-10 h-10 text-muted-foreground/50 mx-auto" }
                            p { class: "text-sm font-medium text-foreground", "Your cart is empty" }
                            p { class: "text-xs text-muted-foreground", "Add products from any storefront or Event Market to check out." }
                        }
                    } else {
                        for (merchant_pk, merchant_items) in grouped.iter() {
                            {
                                let merchant_name = profiles::get_profile_tracked(merchant_pk)
                                    .and_then(|p| p.display_name.or(p.name))
                                    .filter(|s| !s.trim().is_empty())
                                    .unwrap_or_else(|| truncate_pubkey(merchant_pk));
                                rsx! {
                                    div {
                                        key: "cart-merchant-{merchant_pk}",
                                        class: "rounded-xl border border-border/80 bg-background/70 p-3 space-y-2.5",
                                        div { class: "flex items-center justify-between text-xs font-semibold text-muted-foreground pb-1.5 border-b border-border/50",
                                            span { class: "truncate", "{merchant_name}" }
                                            span { "{merchant_items.len()} item(s)" }
                                        }
                                        for item in merchant_items.iter() {
                                            {
                                                let naddr = item.product.naddr.clone();
                                                let naddr_dec = naddr.clone();
                                                let naddr_inc = naddr.clone();
                                                let naddr_rm = naddr.clone();
                                                let qty = item.quantity;
                                                let img = item.product.images.first().map(|i| i.url.clone());
                                                rsx! {
                                                    div {
                                                        key: "cart-item-{naddr}",
                                                        class: "flex items-start gap-2.5",
                                                        if let Some(ref url) = img {
                                                            img {
                                                                src: "{url}",
                                                                alt: "{item.product.title}",
                                                                class: "w-12 h-12 rounded-lg object-cover shrink-0 bg-muted",
                                                            }
                                                        } else {
                                                            div { class: "w-12 h-12 rounded-lg bg-muted flex items-center justify-center shrink-0",
                                                                ShoppingBagIcon { class: "w-5 h-5 text-muted-foreground" }
                                                            }
                                                        }
                                                        div { class: "flex-1 min-w-0",
                                                            p { class: "text-xs font-semibold text-foreground line-clamp-1",
                                                                "{item.product.title}"
                                                            }
                                                            p { class: "text-xs text-muted-foreground",
                                                                "{item.product.price.display_compact()}"
                                                            }
                                                            if item.fulfillment_mode.as_deref() == Some("pickup") {
                                                                span { class: "inline-block mt-0.5 text-[10px] font-semibold px-1.5 py-0.5 rounded bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                                                                    "Event Pickup"
                                                                }
                                                            }
                                                            div { class: "flex items-center justify-between mt-1.5",
                                                                div { class: "inline-flex items-center rounded-lg border border-border bg-card",
                                                                    button {
                                                                        r#type: "button",
                                                                        class: "px-2 py-0.5 text-xs hover:bg-accent cursor-pointer",
                                                                        onclick: move |_| {
                                                                            shop_store::update_cart_quantity(&naddr_dec, qty.saturating_sub(1));
                                                                        },
                                                                        "-"
                                                                    }
                                                                    span { class: "px-2 py-0.5 text-xs font-mono", "{qty}" }
                                                                    button {
                                                                        r#type: "button",
                                                                        class: "px-2 py-0.5 text-xs hover:bg-accent cursor-pointer",
                                                                        onclick: move |_| {
                                                                            shop_store::update_cart_quantity(&naddr_inc, qty.saturating_add(1));
                                                                        },
                                                                        "+"
                                                                    }
                                                                }
                                                                button {
                                                                    r#type: "button",
                                                                    class: "p-1 text-muted-foreground hover:text-destructive transition cursor-pointer",
                                                                    aria_label: "Remove item",
                                                                    onclick: move |_| shop_store::remove_from_cart(&naddr_rm),
                                                                    TrashIcon { class: "w-3.5 h-3.5" }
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

                if !items.is_empty() {
                    div { class: "p-4 border-t border-border bg-background/95 space-y-2.5 shrink-0",
                        div { class: "flex items-center justify-between text-sm",
                            span { class: "text-muted-foreground font-medium", "Estimated Total" }
                            div { class: "text-right font-bold font-mono space-y-0.5",
                                if total_sats > 0 {
                                    div { class: "text-foreground", "{format_sats_exact(total_sats)}" }
                                }
                                if total_grains > 0 {
                                    div { class: "text-teal-500",
                                        "℈ {nostrblue_protocol::scruple_tips::format_scruple_auto(total_grains)}"
                                    }
                                }
                                if total_bch_sats > 0 {
                                    div { class: "text-emerald-600 dark:text-emerald-400",
                                        "{nostrblue_protocol::bch_tips::format_bch_auto(total_bch_sats)}"
                                    }
                                }
                                if total_sats == 0 && total_grains == 0 && total_bch_sats == 0 {
                                    div { class: "text-foreground", "Calculated at checkout" }
                                }
                            }
                        }
                        div { class: "grid grid-cols-2 gap-2",
                            button {
                                r#type: "button",
                                class: "py-2.5 rounded-xl text-xs font-semibold border border-border bg-card hover:bg-accent transition cursor-pointer",
                                onclick: move |_| {
                                    shop_store::close_cart_drawer();
                                    navigator.push(Route::ShopCart {});
                                },
                                "View Full Cart"
                            }
                            button {
                                r#type: "button",
                                class: "py-2.5 rounded-xl text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                                onclick: move |_| {
                                    shop_store::close_cart_drawer();
                                    navigator.push(Route::ShopCheckout {});
                                },
                                "Checkout →"
                            }
                        }
                    }
                }
            }
        }
    }
}
