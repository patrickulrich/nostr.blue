//! Editorial Recipes Hub (`/recipes`)
//!
//! Unified 52px frosted header, `Discover | Bites | Cookbooks | Keepers` tabs,
//! dual `#nostrcooking` + `#zapcooking` live feed subscription, Dinner Dice roll,
//! Kitchen Tools drawer, §15 Cookbooks rail, Recipe Bites shelf, and `aspect-[4/5]` grid.
use crate::components::icons::{
    BookmarkIcon, BookOpenIcon, ChefHatIcon, MagnifierAlt2Icon, PlusIcon, ShoppingBagIcon,
    ShuffleIcon, SparklesIcon, TimerIcon,
};
use crate::components::recipe::{KitchenToolsModal, RecipeBitesShelf};
use crate::components::{
    CookbookCard, CookbookCardSkeleton, CreateCookbookModal, DiscoverRecipeCard,
    DiscoverRecipeCardSkeleton, DomainBoardsRail, NewItemsNotice, PublishQueueIndicator,
    RecipeTagChipExplore,
};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::hooks::{
    use_infinite_scroll_with_generation, use_new_feed_items_for_list, LiveSubscriptionFilter,
};
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::routes::Route;
use crate::stores::nostr_client::{self, HAS_SIGNER};
use crate::stores::pin_boards_store::{self, BoardDomainId, Pinboard};
use crate::stores::recipe_store::{self, CachedRecipe, TagWithCount, KITCHEN_KEEPERS};
use dioxus::prelude::*;

const PAGE_SIZE: usize = 24;

#[component]
pub fn RecipesHome() -> Element {
    let nav = navigator();
    let mut active_tab = use_signal(|| "Discover");
    let mut cookbooks = use_signal(Vec::<Pinboard>::new);
    let mut cookbooks_loading = use_signal(|| true);
    let mut popular_tags = use_signal(Vec::<TagWithCount>::new);
    let mut tags_loading = use_signal(|| true);
    let mut discover_recipes = use_signal(Vec::<CachedRecipe>::new);
    let mut discover_loading = use_signal(|| true);
    let mut settled = use_signal(|| false);
    let list_generation = use_stale_guard();
    let mut refresh_trigger = use_signal(|| 0u32);
    let mut pagination_loading = use_signal(|| false);
    let mut has_more = use_signal(|| false);
    let mut oldest_timestamp = use_signal(|| None::<u64>);
    let mut show_create_cookbook_modal = use_signal(|| false);
    let mut show_kitchen_tools = use_signal(|| false);
    let mut search_query = use_signal(String::new);
    let mut search_results = use_signal(|| None::<Vec<CachedRecipe>>);
    let feed_reset_generation = use_stale_guard();
    let mut search_loading = use_signal(|| false);
    let search_version = use_stale_guard();
    let has_signer = *HAS_SIGNER.read();

    use_effect(move || {
        let _refresh = *refresh_trigger.read();
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        spawn(async move {
            match pin_boards_store::fetch_cookbooks(16).await {
                Ok(books) => cookbooks.set(books),
                Err(e) => log::error!("Failed to fetch cookbooks: {}", e),
            }
            cookbooks_loading.set(false);
        });
        spawn(async move {
            match recipe_store::compute_popular_tags(12).await {
                Ok(tags) => popular_tags.set(tags),
                Err(e) => log::error!("Failed to compute popular tags: {}", e),
            }
            tags_loading.set(false);
        });
        spawn(async move {
            match recipe_store::fetch_recipes(PAGE_SIZE, None).await {
                Ok(fetched_recipes) => {
                    let min_ts = fetched_recipes
                        .iter()
                        .map(|r| r.event.created_at.as_secs())
                        .min();
                    let valid: Vec<CachedRecipe> = fetched_recipes
                        .into_iter()
                        .filter(|r| r.parsed.is_some())
                        .collect();
                    if let Some(oldest_secs) = min_ts {
                        oldest_timestamp.set(Some(oldest_secs.saturating_sub(1)));
                    }
                    has_more.set(min_ts.is_some());
                    discover_recipes.set(valid);
                    list_generation.bump();
                    feed_reset_generation.bump();
                }
                Err(e) => log::error!("Failed to fetch discover recipes: {}", e),
            }
            settled.set(true);
            discover_loading.set(false);
        });
    });

    // Hydrate user Keepers list when signed in
    use_effect(use_reactive(&has_signer, move |signed_in| {
        if signed_in {
            spawn(async {
                let _ = recipe_store::load_kitchen_keepers().await;
            });
        }
    }));

    let refresh_cb = use_callback(move |_: ()| {
        refresh_trigger.with_mut(|n| *n = n.wrapping_add(1));
    });

    // Listen for BOTH `#nostrcooking` AND `#zapcooking` in live subscription!
    let new_items = use_new_feed_items_for_list(
        ReadSignal::from(discover_recipes),
        ReadSignal::from(settled),
        list_generation,
        refresh_cb,
        Some(LiveSubscriptionFilter::Global(
            nostr::filter::Filter::new()
                .kind(nostr::event::Kind::Custom(recipe_store::KIND_RECIPE))
                .hashtags(["nostrcooking", "zapcooking"]),
        )),
        (),
        |r: &CachedRecipe| r.event.id,
        |ev: &nostr::event::Event| ev.id,
        |ev: &nostr::event::Event| {
            ev.kind == nostr::event::Kind::Custom(recipe_store::KIND_RECIPE)
                && nostrblue_protocol::recipes::recipe::is_recipe_event(ev)
        },
    );

    let load_more = use_callback(move |_: ()| {
        if *pagination_loading.peek() || !*has_more.peek() {
            return;
        }
        let until = *oldest_timestamp.peek();
        if until == Some(0) {
            has_more.set(false);
            return;
        }
        spawn(async move {
            pagination_loading.set(true);
            match recipe_store::fetch_recipes(PAGE_SIZE, until).await {
                Ok(fetched_recipes) => {
                    let fetched_empty = fetched_recipes.is_empty();
                    let min_ts = fetched_recipes
                        .iter()
                        .map(|r| r.event.created_at.as_secs())
                        .min();
                    let valid: Vec<CachedRecipe> = fetched_recipes
                        .into_iter()
                        .filter(|r| r.parsed.is_some())
                        .collect();
                    if fetched_empty {
                        has_more.set(false);
                    } else {
                        let next_until = min_ts.map(|t| t.saturating_sub(1));
                        let cursor_moved = next_until != until && next_until != Some(0);
                        if let Some(ts) = next_until {
                            oldest_timestamp.set(Some(ts));
                        }
                        let mut current = discover_recipes.peek().clone();
                        let existing_ids: std::collections::HashSet<_> =
                            current.iter().map(|r| r.event.id.to_hex()).collect();
                        let before = current.len();
                        for recipe in valid {
                            if !existing_ids.contains(&recipe.event.id.to_hex()) {
                                current.push(recipe);
                            }
                        }
                        if current.len() > before {
                            discover_recipes.set(current);
                        } else if !cursor_moved {
                            has_more.set(false);
                        }
                    }
                }
                Err(e) => log::error!("Failed to load more recipes: {}", e),
            }
            pagination_loading.set(false);
        });
    });

    let sentinel_id = use_infinite_scroll_with_generation(
        move || load_more.call(()),
        has_more,
        pagination_loading,
        feed_reset_generation,
    );

    use_effect(move || {
        let _ = search_results.read();
        let _ = active_tab.read();
        feed_reset_generation.bump();
    });

    use_effect(move || {
        let query = search_query.read().clone();
        if query.len() < 2 {
            search_results.set(None);
            search_loading.set(false);
            return;
        }
        let version = search_version.bump();
        search_loading.set(true);
        spawn(async move {
            crate::platform::timer::sleep_ms(300).await;
            if search_version.current() != version {
                return;
            }
            match recipe_store::search_recipes(&query, 50).await {
                Ok(results) => {
                    if search_version.current() == version {
                        search_results.set(Some(results));
                        search_loading.set(false);
                    }
                }
                Err(e) => {
                    log::error!("Search failed: {}", e);
                    if search_version.current() == version {
                        search_loading.set(false);
                    }
                }
            }
        });
    });

    let handle_dinner_dice = move |_| {
        let pool = discover_recipes.read();
        if pool.is_empty() {
            return;
        }
        let idx = (crate::platform::timestamp::now_millis() as usize) % pool.len();
        if let Some(pick) = pool.get(idx) {
            nav.push(Route::RecipeDetail {
                naddr: pick.naddr.clone(),
            });
        }
    };

    let is_searching = search_query.read().len() >= 2;
    let keeper_coords = KITCHEN_KEEPERS.read().recipe_coords.clone();

    rsx! {
        div { class: "min-h-screen",
            // Unified 52px frosted sticky header
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top",
                div { class: "max-w-[1600px] mx-auto h-[52px] px-3 sm:px-5 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        MobileMenuAvatarTrigger {}
                        div { class: "flex items-center gap-1.5 min-w-0",
                            ChefHatIcon { class: "w-5 h-5 text-primary shrink-0".to_string() }
                            h1 { class: "text-base sm:text-lg font-bold tracking-tight text-foreground truncate",
                                "Recipes"
                            }
                        }
                        nav { class: "hidden md:flex items-center gap-1 ml-3",
                            for tab_name in ["Discover", "Bites", "Cookbooks", "Keepers"] {
                                button {
                                    key: "rdtab-{tab_name}",
                                    r#type: "button",
                                    class: if active_tab() == tab_name {
                                        "px-3 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground transition cursor-pointer whitespace-nowrap"
                                    } else {
                                        "px-3 py-1.5 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer whitespace-nowrap"
                                    },
                                    onclick: move |_| active_tab.set(tab_name),
                                    "{tab_name}"
                                }
                            }
                        }
                    }

                    div { class: "flex items-center gap-1.5 shrink-0",
                        Link {
                            to: Route::RecipeKitchen {},
                            class: "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-full text-xs font-medium border border-border hover:bg-accent text-foreground transition",
                            title: "My Kitchen — Encrypted Grocery List, Pantry, Meal Plan & Sous Chef",
                            ShoppingBagIcon { class: "w-3.5 h-3.5 text-primary".to_string() }
                            span { class: "hidden sm:inline", "My Kitchen" }
                        }
                        if !discover_recipes.read().is_empty() {
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-full text-xs font-medium border border-border hover:bg-accent text-foreground transition cursor-pointer",
                                title: "Dinner Dice — pick a random recipe",
                                onclick: handle_dinner_dice,
                                ShuffleIcon { class: "w-3.5 h-3.5 text-primary".to_string() }
                                span { class: "hidden sm:inline", "Dinner Dice" }
                            }
                        }
                        button {
                            r#type: "button",
                            class: "p-2 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                            title: "Kitchen Tools (timers, converters, swaps)",
                            onclick: move |_| show_kitchen_tools.set(true),
                            TimerIcon { class: "w-4 h-4".to_string() }
                        }
                        if has_signer {
                            Link {
                                to: Route::RecipeNew {},
                                class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 transition",
                                PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                span { class: "hidden sm:inline", "New Recipe" }
                            }
                        }
                        PublishQueueIndicator {}
                    }
                }
                // Mobile tabs + compact search bar
                div { class: "max-w-[1600px] mx-auto px-3 sm:px-5 pb-2.5 space-y-2",
                    div { class: "flex md:hidden items-center gap-1 overflow-x-auto scrollbar-none",
                        for tab_name in ["Discover", "Bites", "Cookbooks", "Keepers"] {
                            button {
                                key: "rmtab-{tab_name}",
                                r#type: "button",
                                class: if active_tab() == tab_name {
                                    "px-3 py-1 rounded-full text-xs font-semibold bg-primary text-primary-foreground whitespace-nowrap cursor-pointer"
                                } else {
                                    "px-3 py-1 rounded-full text-xs font-medium bg-muted/70 text-muted-foreground hover:text-foreground whitespace-nowrap cursor-pointer"
                                },
                                onclick: move |_| active_tab.set(tab_name),
                                "{tab_name}"
                            }
                        }
                    }
                    div { class: "relative max-w-xl",
                        MagnifierAlt2Icon { class: "absolute left-3 top-1/2 -translate-y-1/2 w-4 h-4 text-muted-foreground pointer-events-none".to_string() }
                        input {
                            class: "w-full pl-9 pr-4 py-1.5 text-sm border border-border rounded-full bg-background/80 focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                            r#type: "search",
                            placeholder: "Search recipes, ingredients, cuisines…",
                            value: "{search_query}",
                            oninput: move |evt| search_query.set(evt.value()),
                        }
                        if *search_loading.read() {
                            div { class: "absolute right-3 top-1/2 -translate-y-1/2",
                                span { class: "inline-block w-3.5 h-3.5 border-2 border-primary border-t-transparent rounded-full animate-spin" }
                            }
                        }
                    }
                }
            }

            div { class: "max-w-[1600px] mx-auto px-3 sm:px-5 py-5",
                if !*nostr_client::CLIENT_INITIALIZED.read() {
                    div { class: "space-y-8",
                        div { class: "flex gap-4 overflow-x-auto pb-2",
                            for i in 0..5 {
                                CookbookCardSkeleton { key: "cb-init-{i}" }
                            }
                        }
                        div { class: "grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 gap-4",
                            for i in 0..10 {
                                DiscoverRecipeCardSkeleton { key: "rec-init-{i}" }
                            }
                        }
                    }
                } else if is_searching {
                    if let Some(results) = search_results.read().as_ref() {
                        if results.is_empty() {
                            div { class: "flex flex-col items-center justify-center py-14 text-center space-y-2",
                                MagnifierAlt2Icon { class: "w-9 h-9 text-muted-foreground/40".to_string() }
                                h3 { class: "text-base font-semibold text-foreground", "No recipes found" }
                                p { class: "text-muted-foreground text-xs",
                                    "Try a different ingredient, dish name, or cuisine tag."
                                }
                            }
                        } else {
                            h2 { class: "text-base font-bold mb-4",
                                "Search Results ({results.len()})"
                            }
                            div { class: "grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 gap-4",
                                for recipe in results.iter() {
                                    DiscoverRecipeCard {
                                        key: "{recipe.naddr}",
                                        recipe: recipe.clone(),
                                    }
                                }
                            }
                        }
                    }
                } else if active_tab() == "Bites" {
                    RecipeBitesShelf { limit: 24 }
                } else if active_tab() == "Cookbooks" {
                    section { class: "space-y-5",
                        div { class: "flex items-center justify-between gap-2",
                            div {
                                h2 { class: "text-lg font-bold text-foreground flex items-center gap-2",
                                    BookOpenIcon { class: "w-5 h-5 text-primary".to_string() }
                                    "Community Cookbooks"
                                }
                                p { class: "text-xs text-muted-foreground",
                                    "Curated recipe Pinboards (`#cookbook`) from chefs across Nostr."
                                }
                            }
                            if has_signer {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1 px-3.5 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 cursor-pointer",
                                    onclick: move |_| show_create_cookbook_modal.set(true),
                                    PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                    "New Cookbook"
                                }
                            }
                        }
                        if *cookbooks_loading.read() {
                            div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4",
                                for i in 0..6 {
                                    CookbookCardSkeleton { key: "cb-sk-{i}" }
                                }
                            }
                        } else if cookbooks.read().is_empty() {
                            div { class: "text-center py-12 border border-dashed border-border rounded-2xl space-y-2",
                                BookOpenIcon { class: "w-8 h-8 mx-auto text-muted-foreground/40".to_string() }
                                p { class: "text-sm text-muted-foreground", "No cookbooks yet." }
                            }
                        } else {
                            div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4 gap-4",
                                for cookbook in cookbooks.read().iter() {
                                    CookbookCard {
                                        key: "{cookbook.naddr}",
                                        cookbook: cookbook.clone(),
                                    }
                                }
                            }
                        }
                    }
                } else if active_tab() == "Keepers" {
                    section { class: "space-y-4",
                        div {
                            h2 { class: "text-lg font-bold text-foreground flex items-center gap-2",
                                BookmarkIcon { class: "w-5 h-5 text-amber-500".to_string(), filled: true }
                                "My Recipe Keepers"
                            }
                            p { class: "text-xs text-muted-foreground",
                                "Your private, encrypted go-to recipes synced via NIP-44 (`kind 30078`)."
                            }
                        }
                        if !has_signer {
                            p { class: "text-sm text-muted-foreground py-8",
                                "Sign in to view and sync your encrypted Recipe Keepers."
                            }
                        } else if keeper_coords.is_empty() {
                            div { class: "text-center py-12 border border-dashed border-border rounded-2xl space-y-2",
                                BookmarkIcon { class: "w-8 h-8 mx-auto text-muted-foreground/40".to_string(), filled: false }
                                p { class: "text-sm font-medium text-foreground", "No Keepers saved yet" }
                                p { class: "text-xs text-muted-foreground",
                                    "Tap \"Keep\" on any recipe to tuck it into your private Keepers shelf."
                                }
                            }
                        } else {
                            div { class: "grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 gap-4",
                                for coord in keeper_coords.iter() {
                                    if let Some(cached) = recipe_store::get_cached_recipe(coord) {
                                        DiscoverRecipeCard {
                                            key: "kp-{coord}",
                                            recipe: cached,
                                        }
                                    } else {
                                        {
                                            let label = coord.split(':').nth(2).unwrap_or(coord).replace('-', " ");
                                            let naddr = nostr::nips::nip01::Coordinate::parse(coord)
                                                .ok()
                                                .and_then(|c| nostr::nips::nip19::ToBech32::to_bech32(&c).ok())
                                                .unwrap_or_else(|| coord.clone());
                                            rsx! {
                                                Link {
                                                    key: "kp-link-{coord}",
                                                    to: Route::RecipeDetail { naddr },
                                                    class: "aspect-[4/5] rounded-2xl border border-border bg-card p-4 flex flex-col justify-between hover:border-primary/40 transition",
                                                    ChefHatIcon { class: "w-7 h-7 text-primary/60".to_string() }
                                                    p { class: "text-sm font-semibold capitalize text-foreground line-clamp-3", "{label}" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else {
                    // Discover tab (editorial magazine layout)
                    div { class: "flex flex-col gap-8",
                        NewItemsNotice {
                            count: *new_items.count.read(),
                            singular: "recipe",
                            plural: "recipes",
                            sticky_top_class: None,
                            on_show: move |_| new_items.show.call(()),
                        }

                        // §15 Tier-3 Cookbooks horizontal rail
                        DomainBoardsRail {
                            domain: BoardDomainId::Cookbook,
                            heading: Some("Cookbooks".to_string()),
                            subtitle: Some("Curated recipe collections from Nostr chefs".to_string()),
                            limit: 12,
                        }

                        // Recipe Bites horizontal video reel
                        RecipeBitesShelf { limit: 10 }

                        // Popular tags
                        section { class: "flex flex-col gap-3",
                            div { class: "flex justify-between items-center",
                                h2 { class: "text-base font-bold flex items-center gap-2 text-foreground",
                                    SparklesIcon { class: "w-4 h-4 text-primary".to_string() }
                                    "Popular Tags"
                                }
                                Link {
                                    to: Route::RecipesByTag { tag: "all".to_string() },
                                    class: "text-xs font-medium text-primary hover:underline",
                                    "Browse all tags →"
                                }
                            }
                            if *tags_loading.read() {
                                div { class: "flex flex-wrap gap-2",
                                    for i in 0..8 {
                                        div { key: "tg-sk-{i}", class: "h-8 w-24 bg-muted rounded-full animate-pulse" }
                                    }
                                }
                            } else if !popular_tags.read().is_empty() {
                                div { class: "flex flex-wrap gap-2",
                                    for tag in popular_tags.read().iter().take(12) {
                                        RecipeTagChipExplore {
                                            key: "hot-{tag.tag}",
                                            tag: tag.tag.clone(),
                                            count: Some(tag.count),
                                            clickable: true,
                                        }
                                    }
                                }
                            }
                        }

                        // Editorial Discover grid
                        section { class: "flex flex-col gap-4",
                            div { class: "flex justify-between items-center",
                                h2 { class: "text-base font-bold flex items-center gap-2 text-foreground",
                                    ChefHatIcon { class: "w-4 h-4 text-primary".to_string() }
                                    "Fresh from the Kitchen"
                                }
                                Link {
                                    to: Route::RecipesAll {},
                                    class: "text-xs font-medium text-primary hover:underline",
                                    "View all →"
                                }
                            }
                            if *discover_loading.read() {
                                div { class: "grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 gap-4",
                                    for i in 0..10 {
                                        DiscoverRecipeCardSkeleton { key: "dsk-{i}" }
                                    }
                                }
                            } else if discover_recipes.read().is_empty() {
                                div { class: "text-center py-12 border border-dashed border-border rounded-2xl space-y-2",
                                    ChefHatIcon { class: "w-8 h-8 mx-auto text-muted-foreground/40".to_string() }
                                    p { class: "text-sm text-muted-foreground",
                                        "No recipes yet. Be the first to publish one!"
                                    }
                                }
                            } else {
                                div { class: "grid grid-cols-2 sm:grid-cols-3 md:grid-cols-4 lg:grid-cols-5 gap-4",
                                    for recipe in discover_recipes.read().iter() {
                                        DiscoverRecipeCard {
                                            key: "{recipe.event.id.to_hex()}",
                                            recipe: recipe.clone(),
                                        }
                                    }
                                    if *pagination_loading.read() {
                                        for i in 0..5 {
                                            DiscoverRecipeCardSkeleton { key: "loading-{i}" }
                                        }
                                    }
                                }
                                if *has_more.read() {
                                    div {
                                        id: "{sentinel_id}",
                                        class: "flex justify-center items-center py-6",
                                        if *pagination_loading.read() {
                                            div { class: "inline-flex items-center gap-2 text-xs text-muted-foreground",
                                                span { class: "inline-block w-4 h-4 border-2 border-primary border-t-transparent rounded-full animate-spin" }
                                                "Loading more recipes…"
                                            }
                                        } else {
                                            button {
                                                r#type: "button",
                                                class: "px-4 py-2 rounded-full text-xs font-semibold border border-border bg-card hover:bg-accent text-foreground transition cursor-pointer",
                                                onclick: move |_| load_more.call(()),
                                                "Load more recipes"
                                            }
                                        }
                                    }
                                } else {
                                    div { class: "text-center py-6 text-xs text-muted-foreground",
                                        "You've reached the end of recipes on connected relays."
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if *show_create_cookbook_modal.read() {
                CreateCookbookModal { on_close: move |_| show_create_cookbook_modal.set(false) }
            }
            if *show_kitchen_tools.read() {
                KitchenToolsModal { on_close: move |_| show_kitchen_tools.set(false) }
            }
        }
    }
}
