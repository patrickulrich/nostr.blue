//! Unified 52px Marketplace Hub Header (Hub + Compact Back Modes) & Root-Mounted `ShopCartSheet`.
//!
//! Compliant with `docs/ui-design-system.md`:
//! - Hub Mode: 52px frosted primary bar (`MobileMenuAvatarTrigger`, Marketplace brand,
//!   desktop inline search with local cache typeahead, mobile `PublishQueueIndicator`,
//!   `WotTogglePill`, `Near Me` GPS + city geocoding + manual geohash popover, Cart badge,
//!   overflow menu) + scrollable 6-tab primary strip (`Discover`, `Merchants`, `Events`,
//!   `Collections`, `Orders`, `Seller Studio`).
//! - Compact Back Mode (`back_to` / `compact_title`): single 52px frosted bar for detail,
//!   cart, checkout, storefront, and sub-screens so content gets maximum vertical breathing room.
//! - `ShopCartSheet` is mounted once at root level in `src/routes/layout.rs`.

use crate::components::icons::{
    ArrowLeftIcon, CalendarDaysIcon, CheckIcon, CloseIcon, CompassIcon, GlobeIcon, MapPinIcon,
    MoreHorizontalIcon, PinIcon, SearchIcon, SettingsIcon, ShoppingBagIcon, SpinnerIcon,
    TrashIcon, UsersIcon, WalletIcon,
};
use crate::components::{
    PopoverBackdrop, PublishQueueIndicator, ResilientImage, Sheet, SheetContent, SheetSide,
    WotTogglePill,
};
use crate::hooks::use_stale_guard;
use crate::routes::shop::browse_query::ShopBrowseQuery;
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::routes::MapQuery;
use crate::stores::map_store::MapLayer;
use crate::stores::{profiles, shop_store};
use crate::utils::format::format_npub_short;
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::{tr, tr_plural};
use nostr::prelude::ToBech32;
use nostrblue_protocol::nip99_commerce::{
    format_sats_exact, partition_checkout_batches, CartLaneItem, CheckoutAssetKey, FulfillmentLane,
};
use nostrblue_services_api::geocoding::GeoLocation;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::collections::BTreeSet;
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

#[derive(Clone, Debug, PartialEq)]
struct TypeaheadProductHit {
    naddr: String,
    title: String,
    price_compact: String,
    image: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
struct TypeaheadMerchantHit {
    npub: String,
    display_name: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct TypeaheadSuggestions {
    products: Vec<TypeaheadProductHit>,
    categories: Vec<String>,
    merchants: Vec<TypeaheadMerchantHit>,
}

impl TypeaheadSuggestions {
    fn is_empty(&self) -> bool {
        self.products.is_empty() && self.categories.is_empty() && self.merchants.is_empty()
    }
}

fn compute_local_typeahead(query: &str) -> TypeaheadSuggestions {
    let trimmed = query.trim();
    if trimmed.len() < 2 {
        return TypeaheadSuggestions::default();
    }
    let needle = trimmed.to_ascii_lowercase();
    let cached = shop_store::get_cached_products();

    let mut products = Vec::new();
    let mut categories_set = BTreeSet::new();
    let mut merchant_pks = BTreeSet::new();

    for p in cached.iter() {
        if !p.is_visible() {
            continue;
        }
        let title_match = p.title.to_ascii_lowercase().contains(&needle);
        let summary_match = p
            .summary
            .as_deref()
            .is_some_and(|s| s.to_ascii_lowercase().contains(&needle));
        let tag_match = p
            .categories
            .iter()
            .any(|c| c.to_ascii_lowercase().contains(&needle));

        if (title_match || summary_match || tag_match) && products.len() < 4 {
            products.push(TypeaheadProductHit {
                naddr: p.naddr.clone(),
                title: p.title.clone(),
                price_compact: p.price.display_compact(),
                image: p.images.first().map(|i| i.url.clone()),
            });
        }
        for c in &p.categories {
            if c.to_ascii_lowercase().contains(&needle) && categories_set.len() < 4 {
                categories_set.insert(c.clone());
            }
        }
        merchant_pks.insert(p.pubkey.clone());
    }

    let mut merchants = Vec::new();
    for pk in merchant_pks {
        if merchants.len() >= 3 {
            break;
        }
        let profile = profiles::get_profile(&pk);
        let name = profile
            .as_ref()
            .and_then(|p| p.display_name.clone().or_else(|| p.name.clone()))
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format_npub_short(&pk));
        if name.to_ascii_lowercase().contains(&needle)
            || profile
                .as_ref()
                .and_then(|p| p.nip05.as_deref())
                .is_some_and(|n| n.to_ascii_lowercase().contains(&needle))
        {
            let npub = nostr::key::PublicKey::from_hex(&pk)
                .ok()
                .and_then(|k| k.to_bech32().ok())
                .unwrap_or(pk);
            merchants.push(TypeaheadMerchantHit {
                npub,
                display_name: name,
            });
        }
    }

    TypeaheadSuggestions {
        products,
        categories: categories_set.into_iter().collect(),
        merchants,
    }
}

#[component]
pub fn ShopHeader(
    active_tab: ShopHubTab,
    #[props(default)] wot_only: Option<bool>,
    #[props(default)] on_toggle_wot: Option<EventHandler<()>>,
    #[props(default)] around_me_label: Option<String>,
    #[props(default)] on_select_geohash: Option<EventHandler<Option<(String, String)>>>,
    #[props(default)] geohash_precision: Option<usize>,
    #[props(default)] on_select_precision: Option<EventHandler<usize>>,
    #[props(default)] initial_search: String,
    #[props(default)] on_search_change: Option<EventHandler<String>>,
    #[props(default)] back_to: Option<NavigationTarget>,
    #[props(default)] compact_title: Option<String>,
) -> Element {
    let navigator = use_navigator();
    let toast = consume_toast();
    let initial_search_copy = initial_search.clone();
    let mut search_input = use_signal(move || initial_search_copy);
    let mut search_dropdown_open = use_signal(|| false);
    let overflow_open = use_signal(|| false);
    let mut geo_popover_open = use_signal(|| false);
    let mut locating = use_signal(|| false);
    let mut city_query = use_signal(String::new);
    let mut city_results = use_signal(Vec::<GeoLocation>::new);
    let mut city_searching = use_signal(|| false);
    let mut manual_geo_input = use_signal(String::new);
    let geo_search_guard = use_stale_guard();

    // Keep search input synchronized with URL / parent prop changes.
    use_effect(use_reactive(&initial_search, move |next| {
        if *search_input.peek() != next {
            search_input.set(next);
        }
    }));

    // Debounced city geocoding inside the Near Me popover.
    use_effect(move || {
        let q = city_query.read().trim().to_string();
        let stamp = geo_search_guard.bump();
        if q.len() < 2 {
            city_results.set(Vec::new());
            city_searching.set(false);
            return;
        }
        city_searching.set(true);
        spawn(async move {
            crate::platform::timer::sleep_ms(320).await;
            if geo_search_guard.is_stale(stamp) {
                return;
            }
            let found = nostrblue_services_api::geocoding::geocode_suggestions(&q, 4)
                .await
                .unwrap_or_default();
            if !geo_search_guard.is_stale(stamp) {
                city_results.set(found);
                city_searching.set(false);
            }
        });
    });

    let cart_count = *shop_store::CART_TOTAL_ITEMS.read();
    let active_buyer_orders = *shop_store::BUYER_ACTIVE_ORDERS_COUNT.read();
    let active_seller_orders = *shop_store::SELLER_ACTION_COUNT.read();
    let is_compact = back_to.is_some() || compact_title.is_some();

    let map_route = crate::route_paths::maps_with_query(&(MapQuery::layers(vec![MapLayer::Shop])));

    let trigger_gps_around_me = move |_| {
        if *locating.peek() {
            return;
        }
        locating.set(true);
        geo_popover_open.set(false);
        let on_sel = on_select_geohash;
        spawn(async move {
            match crate::platform::geolocation::get_current_position().await {
                Ok((lat, lon)) => match geohash::encode(geohash::Coord { x: lon, y: lat }, 6) {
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

    // Compact Back Mode (detail, cart, checkout, storefront, sub-screens)
    if is_compact {
        let fallback_route: NavigationTarget = back_to.unwrap_or_else(|| crate::route_paths::shop_home().into());
        let title_text = compact_title.unwrap_or_else(|| "Marketplace".to_string());
        return rsx! {
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top",
                div { class: "h-[52px] px-3 sm:px-4 flex items-center justify-between gap-2.5",
                    div { class: "flex items-center gap-2 min-w-0 flex-1",
                        button {
                            r#type: "button",
                            aria_label: "Go back",
                            class: "p-2 -ml-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer shrink-0",
                            onclick: move |_| {
                                if navigator.can_go_back() {
                                    navigator.go_back();
                                } else {
                                    navigator.push(fallback_route.clone());
                                }
                            },
                            ArrowLeftIcon { class: "w-4.5 h-4.5" }
                        }
                        h1 { class: "text-sm sm:text-base font-bold tracking-tight text-foreground truncate",
                            "{title_text}"
                        }
                    }
                    div { class: "flex items-center gap-1.5 shrink-0",
                        div { class: "lg:hidden",
                            PublishQueueIndicator {}
                        }
                        button {
                            r#type: "button",
                            class: "relative inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-full bg-muted/60 hover:bg-accent text-foreground transition cursor-pointer",
                            aria_label: "{tr(\"marketplace.cart\")}",
                            title: "{tr(\"marketplace.cart\")}",
                            onclick: move |_| shop_store::open_cart_drawer(),
                            ShoppingBagIcon { class: "w-4 h-4" }
                            if cart_count > 0 {
                                span { class: "inline-flex items-center justify-center min-w-[18px] h-[18px] px-1 rounded-full bg-primary text-primary-foreground text-[10px] font-bold tabular-nums",
                                    "{cart_count}"
                                }
                            }
                        }
                        ShopOverflowMenu {
                            open: overflow_open,
                            active_buyer_orders,
                            active_seller_orders,
                            map_route,
                        }
                    }
                }
            }
        };
    }

    // Hub Mode (two-row frosted header with exact 6 primary tabs)
    let typeahead = if *search_dropdown_open.read() {
        compute_local_typeahead(&search_input.read())
    } else {
        TypeaheadSuggestions::default()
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
                        to: crate::route_paths::shop_home(),
                        class: "inline-flex items-center gap-2 text-foreground hover:text-primary transition",
                        ShoppingBagIcon { class: "w-5 h-5 text-primary shrink-0" }
                        span { class: "text-base font-bold tracking-tight", "Marketplace" }
                    }
                }

                // Center: desktop inline search bar with live local cache typeahead
                form {
                    class: "hidden md:flex flex-1 max-w-md items-center relative",
                    onsubmit: move |evt| {
                        evt.prevent_default();
                        search_dropdown_open.set(false);
                        let q = search_input.read().trim().to_string();
                        if let Some(cb) = on_search_change {
                            cb.call(q);
                        } else if !q.is_empty() {
                            navigator.push(crate::route_paths::shop_search(&(q)));
                        }
                    },
                    SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 pointer-events-none z-10" }
                    input {
                        r#type: "search",
                        class: "w-full pl-9 pr-3 py-1.5 rounded-full bg-muted/60 border border-border/70 focus:border-primary/60 focus:bg-background text-sm text-foreground placeholder:text-muted-foreground focus:outline-hidden transition",
                        placeholder: "Search products, stores, tags...",
                        value: "{search_input}",
                        onfocus: move |_| search_dropdown_open.set(true),
                        onkeydown: move |evt| {
                            if evt.key() == Key::Escape {
                                search_dropdown_open.set(false);
                            }
                        },
                        oninput: move |evt| {
                            let val = evt.value();
                            search_input.set(val.clone());
                            search_dropdown_open.set(true);
                            if let Some(cb) = on_search_change {
                                cb.call(val);
                            }
                        },
                    }
                    if *search_dropdown_open.read() && !typeahead.is_empty() {
                        PopoverBackdrop {
                            on_close: move |_| search_dropdown_open.set(false),
                        }
                        div { class: "absolute left-0 right-0 top-full mt-2 rounded-2xl border border-border bg-popover text-popover-foreground shadow-xl p-2 z-50 space-y-2 max-h-96 overflow-y-auto scrollbar-styled",
                            if !typeahead.products.is_empty() {
                                div { class: "space-y-0.5",
                                    p { class: "px-2.5 py-1 text-[10px] font-semibold uppercase tracking-wider text-muted-foreground",
                                        "Products"
                                    }
                                    for hit in typeahead.products.iter() {
                                        Link {
                                            key: "th-prod-{hit.naddr}",
                                            to: crate::route_paths::shop_product_detail(&(hit.naddr.clone())),
                                            onclick: move |_| search_dropdown_open.set(false),
                                            class: "flex items-center gap-2.5 px-2.5 py-1.5 rounded-xl hover:bg-accent transition",
                                            if let Some(ref img) = hit.image {
                                                img {
                                                    src: "{img}",
                                                    alt: "{hit.title}",
                                                    class: "w-8 h-8 rounded-lg object-cover shrink-0 bg-muted",
                                                }
                                            } else {
                                                div { class: "w-8 h-8 rounded-lg bg-muted flex items-center justify-center shrink-0",
                                                    ShoppingBagIcon { class: "w-3.5 h-3.5 text-muted-foreground" }
                                                }
                                            }
                                            div { class: "min-w-0 flex-1",
                                                p { class: "text-xs font-semibold text-foreground truncate", "{hit.title}" }
                                                p { class: "text-[11px] text-muted-foreground font-mono", "{hit.price_compact}" }
                                            }
                                        }
                                    }
                                }
                            }
                            if !typeahead.categories.is_empty() {
                                div { class: "space-y-1 px-2 pt-1 border-t border-border/50",
                                    p { class: "text-[10px] font-semibold uppercase tracking-wider text-muted-foreground",
                                        "Categories"
                                    }
                                    div { class: "flex flex-wrap gap-1.5 pb-1",
                                        for cat in typeahead.categories.iter() {
                                            Link {
                                                key: "th-cat-{cat}",
                                                to: crate::route_paths::shop_home_with_query(&(ShopBrowseQuery::with_category(cat.clone())).to_string()),
                                                onclick: move |_| search_dropdown_open.set(false),
                                                class: "px-2.5 py-1 rounded-full text-xs font-medium bg-muted/70 hover:bg-primary/15 hover:text-primary transition",
                                                "#{cat}"
                                            }
                                        }
                                    }
                                }
                            }
                            if !typeahead.merchants.is_empty() {
                                div { class: "space-y-0.5 pt-1 border-t border-border/50",
                                    p { class: "px-2.5 py-1 text-[10px] font-semibold uppercase tracking-wider text-muted-foreground",
                                        "Merchants"
                                    }
                                    for m in typeahead.merchants.iter() {
                                        Link {
                                            key: "th-merch-{m.npub}",
                                            to: crate::route_paths::shop_storefront(&(m.npub.clone())),
                                            onclick: move |_| search_dropdown_open.set(false),
                                            class: "flex items-center gap-2 px-2.5 py-1.5 rounded-xl hover:bg-accent transition text-xs font-medium text-foreground",
                                            UsersIcon { class: "w-3.5 h-3.5 text-primary shrink-0" }
                                            span { class: "truncate", "{m.display_name}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Right actions: mobile publish queue, WoT pill, Around Me, Search (mobile), Cart drawer, Overflow
                div { class: "flex items-center gap-1.5 shrink-0",
                    div { class: "lg:hidden",
                        PublishQueueIndicator {}
                    }

                    if let (Some(wot_active), Some(on_wot)) = (wot_only, on_toggle_wot) {
                        WotTogglePill {
                            active: wot_active,
                            compact: true,
                            on_toggle: on_wot,
                        }
                    }

                    // Around Me (Geohash + City Search) trigger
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
                                div { class: "absolute right-0 mt-2 w-80 rounded-2xl border border-border bg-popover text-popover-foreground shadow-xl p-3.5 z-50 space-y-3",
                                    div { class: "flex items-center justify-between",
                                        span { class: "text-xs font-semibold text-foreground", "Location Filter" }
                                        if around_me_label.is_some() {
                                            button {
                                                r#type: "button",
                                                class: "text-xs text-primary hover:underline cursor-pointer",
                                                onclick: move |_| {
                                                    geo_popover_open.set(false);
                                                    city_query.set(String::new());
                                                    city_results.set(Vec::new());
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
                                    // City / place search via geocoding
                                    div { class: "space-y-1.5",
                                        div { class: "relative",
                                            input {
                                                r#type: "text",
                                                class: "w-full px-2.5 py-1.5 rounded-lg border border-border bg-background text-xs",
                                                placeholder: "Search city or region (e.g. Austin, Berlin)...",
                                                value: "{city_query}",
                                                oninput: move |evt| city_query.set(evt.value()),
                                            }
                                            if *city_searching.read() {
                                                SpinnerIcon { class: "w-3.5 h-3.5 animate-spin text-muted-foreground absolute right-2.5 top-2" }
                                            }
                                        }
                                        if !city_results.read().is_empty() {
                                            div { class: "rounded-xl border border-border/70 bg-background divide-y divide-border/50 max-h-40 overflow-y-auto",
                                                for (idx, loc) in city_results.read().iter().cloned().enumerate() {
                                                    {
                                                        let label = loc
                                                            .city
                                                            .clone()
                                                            .filter(|c| !c.trim().is_empty())
                                                            .unwrap_or_else(|| loc.display_name.clone());
                                                        let subtitle = loc.display_name.clone();
                                                        let lat = loc.lat;
                                                        let lon = loc.lon;
                                                        rsx! {
                                                            button {
                                                                key: "city-{idx}-{lat}-{lon}",
                                                                r#type: "button",
                                                                class: "w-full text-left px-2.5 py-1.5 hover:bg-accent transition cursor-pointer",
                                                                onclick: move |_| {
                                                                    if let Ok(gh) = geohash::encode(geohash::Coord { x: lon, y: lat }, 6) {
                                                                        geo_popover_open.set(false);
                                                                        city_query.set(String::new());
                                                                        city_results.set(Vec::new());
                                                                        if let Some(cb) = on_select_geohash {
                                                                            cb.call(Some((gh, label.clone())));
                                                                        }
                                                                    }
                                                                },
                                                                p { class: "text-xs font-medium text-foreground truncate", "{label}" }
                                                                p { class: "text-[10px] text-muted-foreground truncate", "{subtitle}" }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    // Direct geohash prefix entry
                                    div { class: "flex gap-1.5",
                                        input {
                                            r#type: "text",
                                            class: "flex-1 px-2.5 py-1.5 rounded-lg border border-border bg-background text-xs font-mono",
                                            placeholder: "Or geohash (e.g. 9q8y)",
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
                                    if around_me_label.is_some()
                                        && let Some(on_prec) = on_select_precision
                                    {
                                        div { class: "space-y-1.5",
                                            span { class: "text-[11px] font-semibold text-muted-foreground", "Search Radius" }
                                            div { class: "grid grid-cols-3 gap-1.5",
                                                for (prec, lbl) in [(5usize, "~5 km"), (4usize, "~20 km"), (3usize, "~150 km")] {
                                                    button {
                                                        key: "hdr-prec-{prec}",
                                                        r#type: "button",
                                                        class: if geohash_precision.unwrap_or(4) == prec {
                                                            "py-1 rounded-lg text-[11px] font-semibold bg-primary text-primary-foreground cursor-pointer"
                                                        } else {
                                                            "py-1 rounded-lg text-[11px] font-medium border border-border bg-background hover:bg-accent cursor-pointer"
                                                        },
                                                        onclick: move |_| on_prec.call(prec),
                                                        "{lbl}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    Link {
                                        to: map_route.clone(),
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
                        to: crate::route_paths::shop_search(""),
                        class: "md:hidden p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition",
                        aria_label: "Search marketplace",
                        SearchIcon { class: "w-4.5 h-4.5" }
                    }

                    // Slide-over Cart button
                    button {
                        r#type: "button",
                        class: "relative inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-full bg-muted/60 hover:bg-accent text-foreground transition cursor-pointer",
                        aria_label: "{tr(\"marketplace.cart\")}",
                        title: "{tr(\"marketplace.cart\")}",
                        onclick: move |_| shop_store::open_cart_drawer(),
                        ShoppingBagIcon { class: "w-4 h-4" }
                        if cart_count > 0 {
                            span { class: "inline-flex items-center justify-center min-w-[18px] h-[18px] px-1 rounded-full bg-primary text-primary-foreground text-[10px] font-bold tabular-nums",
                                "{cart_count}"
                            }
                        }
                    }

                    ShopOverflowMenu {
                        open: overflow_open,
                        active_buyer_orders,
                        active_seller_orders,
                        map_route,
                    }
                }
            }

            // Row 2: Horizontal scrollable primary navigation strip (6 primary tabs)
            nav {
                aria_label: "Marketplace sections",
                class: "px-3 sm:px-4 pb-2 flex items-center gap-1.5 overflow-x-auto scrollbar-hide",
                ShopNavPill {
                    to: crate::route_paths::shop_home(),
                    active: active_tab == ShopHubTab::Discover,
                    label: "Discover".to_string(),
                    badge: None,
                    icon: rsx! { CompassIcon { class: "w-3.5 h-3.5" } },
                }
                ShopNavPill {
                    to: crate::route_paths::shop_merchants(),
                    active: active_tab == ShopHubTab::Merchants,
                    label: "Merchants".to_string(),
                    badge: None,
                    icon: rsx! { UsersIcon { class: "w-3.5 h-3.5" } },
                }
                ShopNavPill {
                    to: crate::route_paths::shop_events(),
                    active: active_tab == ShopHubTab::Events,
                    label: "Events".to_string(),
                    badge: None,
                    icon: rsx! { CalendarDaysIcon { class: "w-3.5 h-3.5" } },
                }
                ShopNavPill {
                    to: crate::route_paths::shop_collections(),
                    active: active_tab == ShopHubTab::Collections,
                    label: "Collections".to_string(),
                    badge: None,
                    icon: rsx! { GlobeIcon { class: "w-3.5 h-3.5" } },
                }
                ShopNavPill {
                    to: crate::route_paths::shop_orders(),
                    active: active_tab == ShopHubTab::Orders,
                    label: tr("marketplace.orders"),
                    badge: (active_buyer_orders > 0).then_some(active_buyer_orders),
                    icon: rsx! { CheckIcon { class: "w-3.5 h-3.5" } },
                }
                ShopNavPill {
                    to: crate::route_paths::shop_merchant(),
                    active: active_tab == ShopHubTab::Seller,
                    label: "Seller Studio".to_string(),
                    badge: (active_seller_orders > 0).then_some(active_seller_orders),
                    icon: rsx! { SettingsIcon { class: "w-3.5 h-3.5" } },
                }
            }
        }
    }
}

#[component]
fn ShopOverflowMenu(
    mut open: Signal<bool>,
    active_buyer_orders: usize,
    active_seller_orders: usize,
    map_route: crate::route_paths::RoutePath,
) -> Element {
    rsx! {
        div { class: "relative",
            button {
                r#type: "button",
                class: "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                aria_label: "More marketplace tools",
                onclick: move |_| open.with_mut(|o| *o = !*o),
                MoreHorizontalIcon { class: "w-4.5 h-4.5" }
            }
            if *open.read() {
                PopoverBackdrop {
                    on_close: move |_| open.set(false),
                }
                div { class: "absolute right-0 mt-2 w-60 rounded-2xl border border-border bg-popover text-popover-foreground shadow-xl py-1.5 z-50 text-sm",
                    Link {
                        to: crate::route_paths::shop_orders(),
                        onclick: move |_| open.set(false),
                        class: "flex items-center justify-between px-3.5 py-2 hover:bg-accent transition",
                        span { "My Orders" }
                        if active_buyer_orders > 0 {
                            span { class: "text-xs font-semibold px-1.5 py-0.5 rounded-full bg-primary/15 text-primary tabular-nums",
                                "{active_buyer_orders}"
                            }
                        }
                    }
                    Link {
                        to: crate::route_paths::shop_merchant(),
                        onclick: move |_| open.set(false),
                        class: "flex items-center justify-between px-3.5 py-2 hover:bg-accent transition",
                        div { class: "flex items-center gap-1.5",
                            span { "Seller Studio" }
                            span { class: "text-[10px] font-medium px-1.5 py-0.5 rounded bg-muted text-muted-foreground",
                                {tr("marketplace.sell")}
                            }
                        }
                        if active_seller_orders > 0 {
                            span { class: "text-xs font-semibold px-1.5 py-0.5 rounded-full bg-amber-500/15 text-amber-600 dark:text-amber-300 tabular-nums",
                                "{active_seller_orders}"
                            }
                        }
                    }
                    Link {
                        to: crate::route_paths::pinboards_home(),
                        onclick: move |_| open.set(false),
                        class: "flex items-center gap-2 px-3.5 py-2 hover:bg-accent transition",
                        PinIcon { class: "w-4 h-4 text-primary" }
                        span { "Wishlists & Boards" }
                    }
                    Link {
                        to: crate::route_paths::settings_payments(),
                        onclick: move |_| open.set(false),
                        class: "flex items-center gap-2 px-3.5 py-2 hover:bg-accent transition",
                        WalletIcon { class: "w-4 h-4 text-primary" }
                        span { "Payments & Wallets Portal" }
                    }
                    Link {
                        to: map_route,
                        onclick: move |_| open.set(false),
                        class: "flex items-center gap-2 px-3.5 py-2 hover:bg-accent transition",
                        MapPinIcon { class: "w-4 h-4 text-muted-foreground" }
                        span { "Marketplace Map" }
                    }
                    div { class: "my-1.5 border-t border-border/70" }
                    Link {
                        to: crate::route_paths::shop_legacy(),
                        onclick: move |_| open.set(false),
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

#[component]
fn ShopNavPill(
    to: crate::route_paths::RoutePath,
    active: bool,
    label: String,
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
                    "px-1.5 py-0.5 rounded-full text-[10px] leading-none font-bold bg-background/20 text-background tabular-nums"
                } else {
                    "px-1.5 py-0.5 rounded-full text-[10px] leading-none font-bold bg-primary/15 text-primary tabular-nums"
                },
                    "{count}"
                }
            }
        }
    }
}

/// Root-mounted slide-over Shopping Cart Drawer grouped cleanly by merchant
/// with fulfillment lane & multi-asset batch summary.
#[component]
pub fn ShopCartSheet() -> Element {
    let navigator = use_navigator();
    let items = shop_store::CART_ITEMS.read().clone();
    let item_count = *shop_store::CART_TOTAL_ITEMS.read();
    let total_sats = *shop_store::CART_TOTAL_SATS.read();
    #[cfg(feature = "scruple")]
    let total_grains = *shop_store::CART_TOTAL_GRAINS.read();
    #[cfg(not(feature = "scruple"))]
    let total_grains = 0u64;
    #[cfg(feature = "bch")]
    let total_bch_sats = *shop_store::CART_TOTAL_BCH_SATS.read();
    #[cfg(not(feature = "bch"))]
    let total_bch_sats = 0u64;

    let grouped = shop_store::group_cart_by_merchant(&items);
    let lane_items: Vec<CartLaneItem> = items
        .iter()
        .map(|item| {
            let lane = if item.product.format.is_digital() {
                FulfillmentLane::Digital
            } else if item.fulfillment_mode.as_deref() == Some("pickup") {
                FulfillmentLane::EventPickup {
                    market_coord: item.event_market_coord.clone().unwrap_or_default(),
                    occurrence_coord: item.event_occurrence_coord.clone().unwrap_or_default(),
                }
            } else {
                FulfillmentLane::Shipping
            };
            CartLaneItem {
                item_key: item.product.naddr.clone(),
                product_coord: item.product.coordinate.clone(),
                merchant_pubkey: item.product.pubkey.clone(),
                asset: CheckoutAssetKey::from_currency(&item.product.price.currency),
                lane,
                quantity: item.quantity,
                unit_amount_minor: item.product.price.to_sats().unwrap_or(0),
                currency: item.product.price.currency.clone(),
            }
        })
        .collect();
    let checkout_batches = partition_checkout_batches(&lane_items);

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
                            "Shopping Cart ({item_count})"
                        }
                    }
                    button {
                        r#type: "button",
                        class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                        aria_label: "{tr(\"common.close\")}",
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
                        if checkout_batches.len() > 1 {
                            div { class: "rounded-xl border border-primary/25 bg-primary/8 px-3 py-2 text-[11px] text-foreground",
                                span { class: "font-semibold",
                                    "{checkout_batches.len()} checkout lanes"
                                }
                                span { class: "text-muted-foreground",
                                    " — separated automatically by merchant, asset, and delivery mode."
                                }
                            }
                        }
                        for (merchant_pk, merchant_items) in grouped.iter() {
                            {
                                let merchant_name = profiles::get_profile_tracked(merchant_pk)
                                    .and_then(|p| p.display_name.or(p.name))
                                    .filter(|s| !s.trim().is_empty())
                                    .unwrap_or_else(|| format_npub_short(merchant_pk));
                                rsx! {
                                    div {
                                        key: "cart-merchant-{merchant_pk}",
                                        class: "rounded-xl border border-border/80 bg-background/70 p-3 space-y-2.5",
                                        div { class: "flex items-center justify-between text-xs font-semibold text-muted-foreground pb-1.5 border-b border-border/50",
                                            span { class: "truncate", "{merchant_name}" }
                                            span {
                                                {
                                                    let count = merchant_items.len();
                                                    tr_plural("marketplace.items", count as u64, &[("count", &count.to_string())])
                                                }
                                            }
                                        }
                                        for item in merchant_items.iter() {
                                            {
                                                let naddr = item.product.naddr.clone();
                                                let occ_key = item
                                                    .event_occurrence_coord
                                                    .as_deref()
                                                    .unwrap_or("")
                                                    .to_string();
                                                let naddr_dec = naddr.clone();
                                                let naddr_inc = naddr.clone();
                                                let naddr_rm = naddr.clone();
                                                let occ_dec = item.event_occurrence_coord.clone();
                                                let occ_inc = item.event_occurrence_coord.clone();
                                                let occ_rm = item.event_occurrence_coord.clone();
                                                let qty = item.quantity;
                                                let img = item.product.images.first().map(|i| i.url.clone());
                                                let is_digital = item.product.format.is_digital();
                                                rsx! {
                                                    div {
                                                        key: "cart-item-{naddr}:{occ_key}",
                                                        class: "flex items-start gap-2.5",
                                                        if let Some(ref url) = img {
                                                            ResilientImage {
                                                                url: url.clone(),
                                                                alt: item.product.title.clone(),
                                                                class: "w-12 h-12 rounded-lg object-cover shrink-0 bg-muted".to_string(),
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
                                                            p { class: "text-xs text-muted-foreground font-mono",
                                                                "{item.product.price.display_compact()}"
                                                            }
                                                            div { class: "flex flex-wrap gap-1 mt-0.5",
                                                                if item.fulfillment_mode.as_deref() == Some("pickup") {
                                                                    span { class: "inline-block text-[10px] font-semibold px-1.5 py-0.5 rounded bg-emerald-500/12 text-emerald-700 dark:text-emerald-300",
                                                                        "Event Pickup"
                                                                    }
                                                                } else if is_digital {
                                                                    span { class: "inline-block text-[10px] font-semibold px-1.5 py-0.5 rounded bg-primary/12 text-primary",
                                                                        "Digital"
                                                                    }
                                                                }
                                                            }
                                                            div { class: "flex items-center justify-between mt-1.5",
                                                                div { class: "inline-flex items-center rounded-lg border border-border bg-card",
                                                                    button {
                                                                        r#type: "button",
                                                                        class: "px-2 py-0.5 text-xs hover:bg-accent cursor-pointer",
                                                                        onclick: move |_| {
                                                                            shop_store::update_cart_quantity(&naddr_dec, occ_dec.as_deref(), qty.saturating_sub(1));
                                                                        },
                                                                        "-"
                                                                    }
                                                                    span { class: "px-2 py-0.5 text-xs font-mono tabular-nums", "{qty}" }
                                                                    button {
                                                                        r#type: "button",
                                                                        class: "px-2 py-0.5 text-xs hover:bg-accent cursor-pointer",
                                                                        onclick: move |_| {
                                                                            shop_store::update_cart_quantity(&naddr_inc, occ_inc.as_deref(), qty.saturating_add(1));
                                                                        },
                                                                        "+"
                                                                    }
                                                                }
                                                                button {
                                                                    r#type: "button",
                                                                    class: "p-1 text-muted-foreground hover:text-destructive transition cursor-pointer",
                                                                    aria_label: "Remove item",
                                                                    onclick: move |_| shop_store::remove_from_cart(&naddr_rm, occ_rm.as_deref()),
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
                            div { class: "text-right font-bold font-mono space-y-0.5 tabular-nums",
                                if total_sats > 0 {
                                    div { class: "text-foreground", "{format_sats_exact(total_sats)}" }
                                }
                                if total_grains > 0 {
                                    div { class: "text-teal-500",
                                        "{nostrblue_protocol::scruple_tips::format_scruple_auto(total_grains)}"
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
                                    navigator.push(crate::route_paths::shop_cart());
                                },
                                "View Full Cart"
                            }
                            button {
                                r#type: "button",
                                class: "py-2.5 rounded-xl text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                                onclick: move |_| {
                                    shop_store::close_cart_drawer();
                                    navigator.push(crate::route_paths::shop_checkout());
                                },
                                {tr("marketplace.checkout")}
                            }
                        }
                    }
                }
            }
        }
    }
}
