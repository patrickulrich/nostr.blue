//! Shop Home - Browse marketplace products (NIP-99)
use crate::components::shop::{CategorySelector, ProductCard, ProductCardSkeleton};
use crate::hooks::{use_infinite_scroll_with_generation, use_stale_guard};
use crate::routes::Route;
use crate::stores::nostr_client::{fetch_contacts, get_cached_pubkey, CLIENT_INITIALIZED};
use crate::stores::profiles::{get_cached_profile, PROFILE_CACHE_VERSION};
use crate::stores::shop_store::{
    fetch_all_products, fetch_trusted_merchants, filter_products, get_cart_count,
    query_products_db_cache, sort_products_with_trust, ProductSortBy, ShopFilterState,
    TrustedMerchantsSnapshot,
};
use crate::utils::format::truncate_pubkey;
use crate::utils::nip99::{Product, ProductFormat};
use dioxus::prelude::*;
use std::collections::HashMap;
/// Page size for client-side pagination (matches shopstr/conduit).
const PAGE_SIZE: usize = 42;
/// Shop browse page - displays product grid with filters
#[component]
pub fn ShopHome() -> Element {
    let mut products = use_signal(Vec::<Product>::new);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    // Client-side pagination: we load the full merged set once (DB cache + no-limit relay
    // pull) and slice it locally, rather than relay-cursor paging which is sparse/unreliable
    // for marketplace listings.
    let mut visible_count = use_signal(|| PAGE_SIZE);
    let mut has_more = use_signal(|| true);
    let mut show_filters = use_signal(|| false);
    let mut min_price = use_signal(|| None::<u64>);
    let mut max_price = use_signal(|| None::<u64>);
    let mut category_filter = use_signal(Vec::<String>::new);
    let mut digital_only = use_signal(|| false);
    let mut physical_only = use_signal(|| false);
    let mut sort_by = use_signal(|| ProductSortBy::Newest);
    let mut wot_enabled = use_signal(|| false);
    let mut wot_contacts = use_signal(Vec::<String>::new);
    let mut wot_loading = use_signal(|| false);
    let mut trusted_only = use_signal(|| false);
    let mut selected_merchant = use_signal(|| None::<String>);
    let mut trusted_merchants = use_signal(TrustedMerchantsSnapshot::default);
    let mut trusted_loading = use_signal(|| false);
    let list_generation = use_stale_guard();
    // Initial load: gate on CLIENT_INITIALIZED so a direct/deep page load waits for the
    // client instead of erroring "Client not initialized". Browse is anonymous-capable
    // (fetch_all_products does a best-effort wait_for_user_relays that's a no-op logged-out).
    //
    // Stale-while-revalidate (nests pattern, `routes/nests/home.rs`): the
    // skeleton represents a true cold start. Effect re-runs (client rebuild,
    // readiness flips) must never swap a populated grid for skeletons.
    use_effect(use_reactive(
        (&*CLIENT_INITIALIZED.read(),),
        move |(client_initialized,)| {
            if !client_initialized {
                return;
            }
            spawn(async move {
                let is_first_load = products.read().is_empty();
                if is_first_load {
                    loading.set(true);
                }
                error.set(None);
                // Phase 1 — paint the local DB cache instantly. `fetch_all_products`
                // (phase 2) merges DB + relay results but only surfaces them when the
                // whole fetch resolves; surfacing the DB half here makes every
                // refresh instant and the relay half purely additive.
                match query_products_db_cache().await {
                    Ok(cached) if !cached.is_empty() => {
                        products.set(cached);
                        list_generation.bump();
                        if is_first_load {
                            loading.set(false);
                        }
                    }
                    _ => {}
                }
                // Phase 2 — full refresh (DB ∪ pool ∪ commerce relays). Replaces the
                // phase-1 set wholesale; sequential awaits in this single task mean
                // phase 1 can never overwrite it by racing ahead.
                match fetch_all_products().await {
                    Ok(p) => {
                        products.set(p);
                        list_generation.bump();
                    }
                    Err(e) => {
                        // Cached (phase-1) products stay on screen.
                        log::error!("Failed to fetch products: {}", e);
                        if products.read().is_empty() {
                            error.set(Some(e));
                        }
                    }
                }
                loading.set(false);
            });
        },
    ));
    // Load Brainstorm trusted merchants (background-safe: respects Tor proxy & setting).
    use_effect(use_reactive(
        (&*CLIENT_INITIALIZED.read(),),
        move |(client_initialized,)| {
            if !client_initialized
                || !crate::services::search::brainstorm_observer::is_brainstorm_wot_enabled()
            {
                return;
            }
            spawn(async move {
                trusted_loading.set(true);
                if let Ok(snapshot) = fetch_trusted_merchants(None, 100, false).await {
                    trusted_merchants.set(snapshot);
                }
                trusted_loading.set(false);
            });
        },
    ));
    // Active trusted sellers that have listings in the loaded catalog (ordered by GrapeRank).
    let active_trusted_sellers = use_memo(move || {
        let _ver = *PROFILE_CACHE_VERSION.read();
        let snapshot = trusted_merchants.read();
        if snapshot.ordered_pubkeys.is_empty() {
            return Vec::<(String, usize, String, Option<String>)>::new();
        }
        let mut counts: HashMap<String, usize> = HashMap::new();
        for p in products.read().iter() {
            if p.is_visible() {
                *counts.entry(p.pubkey.to_ascii_lowercase()).or_default() += 1;
            }
        }
        snapshot
            .ordered_pubkeys
            .iter()
            .filter_map(|pk| {
                let count = counts.get(pk).copied().unwrap_or(0);
                if count == 0 {
                    return None;
                }
                let profile = get_cached_profile(pk);
                let name = profile
                    .as_ref()
                    .and_then(|p| p.display_name.clone().or_else(|| p.name.clone()))
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| truncate_pubkey(pk));
                let picture = profile.and_then(|p| p.picture);
                Some((pk.clone(), count, name, picture))
            })
            .take(15)
            .collect::<Vec<_>>()
    });
    // Filtered + sorted view (reactive memo over products + filter signals).
    let filtered_products = use_memo(move || {
        let prods = products.read();
        let cats = category_filter.read();
        let digital = *digital_only.read();
        let physical = *physical_only.read();
        let filter_state = ShopFilterState {
            min_price_sats: *min_price.read(),
            max_price_sats: *max_price.read(),
            category: if cats.is_empty() {
                None
            } else {
                cats.first().cloned()
            },
            format: if digital {
                Some(ProductFormat::Digital)
            } else if physical {
                Some(ProductFormat::Physical)
            } else {
                None
            },
            merchant_pubkey: selected_merchant.read().clone(),
            ..Default::default()
        };
        let mut filtered = filter_products(&prods, &filter_state);
        if *wot_enabled.read() {
            let contacts = wot_contacts.read();
            if !contacts.is_empty() {
                filtered.retain(|p| contacts.contains(&p.pubkey));
            }
        }
        let trusted_snapshot = trusted_merchants.read();
        if *trusted_only.read() && !trusted_snapshot.rank_by_pubkey.is_empty() {
            filtered.retain(|p| {
                trusted_snapshot
                    .rank_by_pubkey
                    .contains_key(&p.pubkey.to_ascii_lowercase())
            });
        }
        sort_products_with_trust(
            &mut filtered,
            *sort_by.read(),
            &trusted_snapshot.rank_by_pubkey,
        );
        filtered
    });
    // Recompute has_more whenever the visible window or the filtered set changes.
    use_effect(move || {
        let vc = *visible_count.read();
        let total = filtered_products.read().len();
        has_more.set(vc < total);
    });
    // Reset the visible window when any filter/sort changes so the user sees a fresh first page.
    use_effect(move || {
        let _ = category_filter.read();
        let _ = digital_only.read();
        let _ = physical_only.read();
        let _ = min_price.read();
        let _ = max_price.read();
        let _ = wot_enabled.read();
        let _ = trusted_only.read();
        let _ = selected_merchant.read();
        let _ = sort_by.read();
        visible_count.set(PAGE_SIZE);
        list_generation.bump();
    });
    let has_filters = !ShopFilterState {
        min_price_sats: *min_price.read(),
        max_price_sats: *max_price.read(),
        category: if category_filter.read().is_empty() {
            None
        } else {
            category_filter.read().first().cloned()
        },
        format: if *digital_only.read() {
            Some(ProductFormat::Digital)
        } else if *physical_only.read() {
            Some(ProductFormat::Physical)
        } else {
            None
        },
        merchant_pubkey: selected_merchant.read().clone(),
        ..Default::default()
    }
    .is_empty()
        || *wot_enabled.read()
        || *trusted_only.read();
    let cart_count = get_cart_count();
    // Client-side "load more": just widen the visible window. No relay call.
    // `peek` (non-subscribing) is load-bearing: this closure runs inside the
    // infinite-scroll trigger effect's ReactiveContext, so a `.read()` here
    // would subscribe the effect to the very signal we then write — a
    // feedback loop that rendered the entire catalog in one burst (reproduced:
    // 42 → 1,084 cards in <300ms from a single intersection event).
    let load_more = move || {
        let vc = *visible_count.peek();
        visible_count.set(vc + PAGE_SIZE);
    };
    let sentinel_id =
        use_infinite_scroll_with_generation(load_more, has_more, loading, list_generation);
    // Snapshot the visible page (owned) so no signal read-lock is held across the rsx.
    let displayed: Vec<Product> = {
        let fp = filtered_products.read();
        fp.iter().take(*visible_count.read()).cloned().collect()
    };
    let filtered_total: usize = filtered_products.read().len();
    rsx! {
        div { class: "min-h-screen",
            div { class: "sticky top-0 z-10 bg-background/80 backdrop-blur-sm border-b border-border",
                div { class: "flex items-center gap-4 p-4",
                    h1 { class: "text-xl font-bold flex-1", "Marketplace" }
                    button {
                        class: if *show_filters.read() || has_filters { "relative p-2 bg-blue-500 text-white rounded-full transition" } else { "p-2 hover:bg-accent rounded-full transition" },
                        onclick: move |_| {
                            let current = *show_filters.read();
                            show_filters.set(!current);
                        },
                        crate::components::icons::FilterIcon { class: "w-5 h-5" }
                        if has_filters {
                            span { class: "absolute -top-1 -right-1 w-3 h-3 bg-amber-500 rounded-full" }
                        }
                    }
                    Link {
                        to: Route::ShopCart {},
                        class: "relative p-2 hover:bg-accent rounded-full transition",
                        crate::components::icons::ShoppingCartIcon { class: "w-6 h-6" }
                        if cart_count > 0 {
                            span { class: "absolute -top-1 -right-1 bg-blue-500 text-white text-xs rounded-full w-5 h-5 flex items-center justify-center",
                                "{cart_count}"
                            }
                        }
                    }
                }
                div { class: "flex border-b border-border",
                    Link {
                        to: Route::ShopHome {},
                        class: "flex-1 py-3 text-center font-medium border-b-2 border-blue-500 text-blue-500",
                        "Browse"
                    }
                    Link {
                        to: Route::ShopSearch {
                            q: String::new(),
                        },
                        class: "flex-1 py-3 text-center text-muted-foreground hover:text-foreground transition",
                        "Search"
                    }
                    Link {
                        to: Route::ShopMerchant {},
                        class: "flex-1 py-3 text-center text-muted-foreground hover:text-foreground transition",
                        "My Shop"
                    }
                }
                if *show_filters.read() {
                    div { class: "px-4 py-4 border-t border-border space-y-4 bg-background",
                        div {
                            label { class: "block text-sm font-medium mb-2", "Sort By" }
                            div { class: "flex gap-2 flex-wrap",
                                for option in [
                                    ProductSortBy::Newest,
                                    ProductSortBy::TrustedSellers,
                                    ProductSortBy::Oldest,
                                    ProductSortBy::PriceLow,
                                    ProductSortBy::PriceHigh,
                                    ProductSortBy::Rating,
                                    ProductSortBy::Title,
                                ]
                                {
                                    button {
                                        key: "{option.label()}",
                                        class: if *sort_by.read() == option { "px-3 py-1 text-sm bg-blue-500 text-white rounded-full" } else { "px-3 py-1 text-sm bg-muted hover:bg-accent rounded-full transition" },
                                        onclick: move |_| sort_by.set(option),
                                        "{option.label()}"
                                    }
                                }
                            }
                        }
                        div {
                            label { class: "block text-sm font-medium mb-2", "Price Range (sats)" }
                            div { class: "flex items-center gap-2",
                                input {
                                    r#type: "number",
                                    class: "w-full px-3 py-2 bg-muted rounded-lg text-sm",
                                    placeholder: "Min",
                                    value: if let Some(v) = *min_price.read() { v.to_string() } else { String::new() },
                                    oninput: move |e| {
                                        min_price.set(e.value().parse().ok());
                                    },
                                }
                                span { class: "text-muted-foreground", "-" }
                                input {
                                    r#type: "number",
                                    class: "w-full px-3 py-2 bg-muted rounded-lg text-sm",
                                    placeholder: "Max",
                                    value: if let Some(v) = *max_price.read() { v.to_string() } else { String::new() },
                                    oninput: move |e| {
                                        max_price.set(e.value().parse().ok());
                                    },
                                }
                            }
                        }
                        div {
                            label { class: "block text-sm font-medium mb-2", "Categories" }
                            CategorySelector {
                                selected: category_filter.read().clone(),
                                on_change: move |cats: Vec<String>| category_filter.set(cats),
                                multi_select: true,
                            }
                        }
                        div {
                            label { class: "block text-sm font-medium mb-2", "Product Type" }
                            div { class: "flex gap-4",
                                label { class: "flex items-center gap-2 cursor-pointer",
                                    input {
                                        r#type: "checkbox",
                                        class: "rounded",
                                        checked: *digital_only.read(),
                                        onchange: move |e| {
                                            digital_only.set(e.checked());
                                            if e.checked() {
                                                physical_only.set(false);
                                            }
                                        },
                                    }
                                    span { class: "text-sm", "Digital only" }
                                }
                                label { class: "flex items-center gap-2 cursor-pointer",
                                    input {
                                        r#type: "checkbox",
                                        class: "rounded",
                                        checked: *physical_only.read(),
                                        onchange: move |e| {
                                            physical_only.set(e.checked());
                                            if e.checked() {
                                                digital_only.set(false);
                                            }
                                        },
                                    }
                                    span { class: "text-sm", "Physical only" }
                                }
                            }
                        }
                        div {
                            label { class: "flex items-center justify-between cursor-pointer p-2 rounded-lg hover:bg-accent transition",
                                div { class: "flex items-center gap-2",
                                    svg {
                                        "aria-hidden": "true",
                                        class: "w-5 h-5 text-blue-500",
                                        xmlns: "http://www.w3.org/2000/svg",
                                        fill: "none",
                                        view_box: "0 0 24 24",
                                        stroke: "currentColor",
                                        stroke_width: "2",
                                        path {
                                            stroke_linecap: "round",
                                            stroke_linejoin: "round",
                                            d: "M15 19.128a9.38 9.38 0 002.625.372 9.337 9.337 0 004.121-.952 4.125 4.125 0 00-7.533-2.493M15 19.128v-.003c0-1.113-.285-2.16-.786-3.07M15 19.128v.106A12.318 12.318 0 018.624 21c-2.331 0-4.512-.645-6.374-1.766l-.001-.109a6.375 6.375 0 0111.964-3.07M12 6.375a3.375 3.375 0 11-6.75 0 3.375 3.375 0 016.75 0zm8.25 2.25a2.625 2.625 0 11-5.25 0 2.625 2.625 0 015.25 0z",
                                        }
                                    }
                                    div {
                                        span { class: "text-sm font-medium", "Web of Trust" }
                                        p { class: "text-xs text-muted-foreground",
                                            "Only show products from people you follow"
                                        }
                                    }
                                }
                                div { class: "relative",
                                    input {
                                        r#type: "checkbox",
                                        class: "sr-only peer",
                                        checked: *wot_enabled.read(),
                                        onchange: move |e| {
                                            let enabled = e.checked();
                                            wot_enabled.set(enabled);
                                            if enabled {
                                                wot_loading.set(true);
                                                spawn(async move {
                                                    if let Ok(pubkey) = get_cached_pubkey() {
                                                        match fetch_contacts(pubkey.to_hex()).await {
                                                            Ok(contacts) => {
                                                                log::info!("WoT filter: loaded {} contacts", contacts.len());
                                                                wot_contacts.set(contacts);
                                                            }
                                                            Err(e) => {
                                                                log::error!("Failed to fetch contacts for WoT: {}", e);
                                                            }
                                                        }
                                                    }
                                                    wot_loading.set(false);
                                                });
                                            }
                                        },
                                    }
                                    div { class: "w-11 h-6 bg-muted rounded-full peer peer-checked:bg-blue-500 transition-colors" }
                                    div { class: "absolute left-1 top-1 w-4 h-4 bg-white rounded-full transition-transform peer-checked:translate-x-5" }
                                }
                            }
                            if *wot_loading.read() {
                                p { class: "text-xs text-muted-foreground mt-1 ml-7",
                                    "Loading your follow list..."
                                }
                            } else if *wot_enabled.read() && wot_contacts.read().is_empty() {
                                p { class: "text-xs text-yellow-600 dark:text-yellow-500 mt-1 ml-7",
                                    "You're not following anyone yet"
                                }
                            } else if *wot_enabled.read() {
                                p { class: "text-xs text-muted-foreground mt-1 ml-7",
                                    "Filtering by {wot_contacts.read().len()} followed users"
                                }
                            }
                        }
                        if has_filters {
                            button {
                                class: "w-full py-2 text-sm text-blue-500 hover:underline",
                                onclick: move |_| {
                                    min_price.set(None);
                                    max_price.set(None);
                                    category_filter.set(Vec::new());
                                    digital_only.set(false);
                                    physical_only.set(false);
                                    wot_enabled.set(false);
                                    trusted_only.set(false);
                                    selected_merchant.set(None);
                                },
                                "Clear all filters"
                            }
                        }
                    }
                }
            }
            div { class: "p-4",
                if !*CLIENT_INITIALIZED.read() || *loading.read() {
                    div { class: "grid grid-cols-2 md:grid-cols-3 lg:grid-cols-4 gap-4",
                        for i in 0..8 {
                            ProductCardSkeleton { key: "{i}" }
                        }
                    }
                } else if let Some(err) = error.read().as_ref() {
                    div { class: "text-center py-12",
                        div { class: "text-6xl mb-4", "😢" }
                        h2 { class: "text-xl font-semibold mb-2", "Failed to load products" }
                        p { class: "text-muted-foreground mb-4", "{err}" }
                        button {
                            class: "px-4 py-2 bg-blue-500 hover:bg-blue-600 text-white rounded-lg transition",
                            onclick: move |_| {
                                spawn(async move {
                                    loading.set(true);
                                    error.set(None);
                                    match fetch_all_products().await {
                                        Ok(p) => products.set(p),
                                        Err(e) => error.set(Some(e)),
                                    }
                                    loading.set(false);
                                });
                            },
                            "Try Again"
                        }
                    }
                } else if products.read().is_empty() {
                    div { class: "text-center py-12",
                        div { class: "text-6xl mb-4", "🛒" }
                        h2 { class: "text-xl font-semibold mb-2", "No Products Found" }
                        p { class: "text-muted-foreground mb-4",
                            "Be the first to list a product on the marketplace!"
                        }
                        Link {
                            to: Route::ShopProductNew {},
                            class: "inline-block px-6 py-3 bg-blue-500 hover:bg-blue-600 text-white rounded-full transition font-medium",
                            "List a Product"
                        }
                    }
                } else if filtered_total == 0 {
                    div { class: "text-center py-12",
                        div { class: "text-6xl mb-4", "🔍" }
                        h2 { class: "text-xl font-semibold mb-2", "No Matching Products" }
                        p { class: "text-muted-foreground mb-4", "Try adjusting your filters" }
                        button {
                            class: "px-4 py-2 bg-blue-500 hover:bg-blue-600 text-white rounded-lg transition",
                            onclick: move |_| {
                                min_price.set(None);
                                max_price.set(None);
                                category_filter.set(Vec::new());
                                digital_only.set(false);
                                physical_only.set(false);
                                wot_enabled.set(false);
                                trusted_only.set(false);
                                selected_merchant.set(None);
                            },
                            "Clear Filters"
                        }
                    }
                } else {
                    if crate::services::search::brainstorm_observer::is_brainstorm_wot_enabled() {
                        div { class: "mb-4 space-y-3",
                            div { class: "flex flex-wrap items-center justify-between gap-2",
                                div { class: "flex flex-wrap items-center gap-2",
                                    button {
                                        r#type: "button",
                                        class: if *trusted_only.read() {
                                            "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium bg-emerald-600 text-white transition"
                                        } else {
                                            "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium border border-border bg-card hover:bg-accent text-foreground transition"
                                        },
                                        onclick: move |_| {
                                            let next = !*trusted_only.read();
                                            trusted_only.set(next);
                                            if next && trusted_merchants.read().ordered_pubkeys.is_empty() {
                                                spawn(async move {
                                                    trusted_loading.set(true);
                                                    if let Ok(snapshot) =
                                                        fetch_trusted_merchants(None, 100, true).await
                                                    {
                                                        trusted_merchants.set(snapshot);
                                                    }
                                                    trusted_loading.set(false);
                                                });
                                            }
                                        },
                                        "✓ Trusted Sellers"
                                        if *trusted_loading.read() {
                                            span { class: "animate-pulse", "…" }
                                        }
                                    }
                                    if let Some(ref merchant_pk) = *selected_merchant.read() {
                                        {
                                            let label = get_cached_profile(merchant_pk)
                                                .and_then(|p| p.display_name.or(p.name))
                                                .filter(|s| !s.trim().is_empty())
                                                .unwrap_or_else(|| truncate_pubkey(merchant_pk));
                                            rsx! {
                                                button {
                                                    r#type: "button",
                                                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium bg-blue-500/15 text-blue-600 dark:text-blue-400 hover:bg-blue-500/25 transition",
                                                    onclick: move |_| selected_merchant.set(None),
                                                    "Seller: {label} ×"
                                                }
                                            }
                                        }
                                    }
                                }
                                p { class: "text-sm text-muted-foreground",
                                    "{filtered_total} products"
                                }
                            }
                            if !active_trusted_sellers.read().is_empty() {
                                div { class: "space-y-1.5",
                                    div { class: "flex items-center justify-between",
                                        span { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                                            "Trusted Sellers"
                                        }
                                        span { class: "text-[11px] text-muted-foreground",
                                            if trusted_merchants.read().personalized {
                                                "Your Web of Trust"
                                            } else {
                                                "Brainstorm Web of Trust"
                                            }
                                        }
                                    }
                                    div { class: "flex gap-2 overflow-x-auto pb-1 scrollbar-hide",
                                        for (pk, count, name, picture) in active_trusted_sellers.read().iter() {
                                            {
                                                let pk_click = pk.clone();
                                                let is_selected = selected_merchant.read().as_deref() == Some(pk.as_str());
                                                rsx! {
                                                    button {
                                                        key: "{pk}",
                                                        r#type: "button",
                                                        class: if is_selected {
                                                            "shrink-0 flex items-center gap-2 px-3 py-1.5 rounded-full border border-blue-500 bg-blue-500/10 text-sm transition"
                                                        } else {
                                                            "shrink-0 flex items-center gap-2 px-3 py-1.5 rounded-full border border-border bg-card hover:border-ring text-sm transition"
                                                        },
                                                        onclick: move |_| {
                                                            let currently = selected_merchant.read().clone();
                                                            if currently.as_deref() == Some(pk_click.as_str()) {
                                                                selected_merchant.set(None);
                                                            } else {
                                                                selected_merchant.set(Some(pk_click.clone()));
                                                            }
                                                        },
                                                        if let Some(pic) = picture {
                                                            img {
                                                                src: "{pic}",
                                                                alt: "{name}",
                                                                class: "w-5 h-5 rounded-full object-cover shrink-0",
                                                                loading: "lazy",
                                                            }
                                                        } else {
                                                            div { class: "w-5 h-5 rounded-full bg-emerald-500/20 text-emerald-700 dark:text-emerald-300 text-[10px] font-bold flex items-center justify-center shrink-0",
                                                                {name.chars().next().unwrap_or('S').to_string()}
                                                            }
                                                        }
                                                        span { class: "font-medium truncate max-w-28", "{name}" }
                                                        span { class: "text-xs text-muted-foreground", "({count})" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        div { class: "flex items-center justify-between mb-4",
                            p { class: "text-sm text-muted-foreground",
                                "{filtered_total} products"
                            }
                        }
                    }
                    {
                        let trusted_map = trusted_merchants.read().rank_by_pubkey.clone();
                        rsx! {
                            div { class: "grid grid-cols-2 md:grid-cols-3 lg:grid-cols-4 gap-4",
                                for product in displayed.iter() {
                                    ProductCard {
                                        key: "{product.naddr}",
                                        product: product.clone(),
                                        show_add_to_cart: true,
                                        is_trusted_seller: trusted_map.contains_key(&product.pubkey.to_ascii_lowercase()),
                                    }
                                }
                            }
                        }
                    }
                    if *has_more.read() {
                        div { id: "{sentinel_id}", class: "h-4" }
                    }
                }
            }
        }
    }
}
