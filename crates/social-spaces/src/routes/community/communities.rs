//! Communities Directory Hub (`/communities`)
//!
//! Modernized NIP-72 Moderated Communities hub following `docs/ui-design-system.md`:
//! - Single frosted 2-row sticky header (`52px` primary row + tabs & horizontal category rail)
//! - Zero top-header `+ Create` button (creation via global `+` launcher & empty-state orb CTA)
//! - Tabs: `Discover` | `My Communities` | `Pinned` | `Moderating`
//! - Pinned tab fetches ALL NIP-51 `10004` (+ `34555` interop) communities directly by coordinate
//! - Inline search (NIP-50 + client-side), `WotTogglePill`, live `34550` `NewItemsNotice`,
//!   and infinite scroll pagination.

use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{
    AlertTriangleIcon, CloseIcon, PlusIcon, RefreshIcon, SearchIcon, UsersIcon,
};
use crate::components::wot::WotTogglePill;
use crate::components::{
    CommunityCardSkeleton, CommunityCardWithMembership, LoadMoreNotice, NewItemsNotice,
    PublishQueueIndicator,
};
use crate::hooks::{
    use_infinite_scroll_with_generation, use_new_feed_items_for_list, use_stale_guard,
    LiveSubscriptionFilter,
};
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::stores::auth_store;
use crate::stores::community_store::{self, Community, CommunityWithMembership};
use crate::stores::nostr_client::{CLIENT_INITIALIZED, HAS_SIGNER};
use crate::stores::pinned_communities::{self, get_pinned_communities_set};
use crate::stores::social::wot_store;
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CommunitiesTab {
    Discover,
    MyCommunities,
    Pinned,
    Moderating,
}

#[component]
pub fn Communities() -> Element {
    let mut active_tab = use_signal(|| CommunitiesTab::Discover);
    let mut selected_category = use_signal(|| Option::<String>::None);
    let mut wot_only = use_signal(|| false);

    let mut discover_communities = use_signal(Vec::<Community>::new);
    let mut user_communities = use_signal(Vec::<Community>::new);
    let mut pinned_fetched = use_signal(Vec::<Community>::new);

    let mut loading_discover = use_signal(|| true);
    let mut loading_user = use_signal(|| false);
    let mut refreshing = use_signal(|| false);
    let mut error = use_signal(|| Option::<String>::None);

    let mut search_query = use_signal(String::new);
    let mut search_results = use_signal(|| Option::<Vec<Community>>::None);
    let mut search_loading = use_signal(|| false);

    let mut has_more = use_signal(|| true);
    let mut oldest_timestamp = use_signal(|| Option::<u64>::None);
    let mut pagination_loading = use_signal(|| false);
    let mut pagination_error = use_signal(|| false);
    let mut settled = use_signal(|| false);
    let refresh_nonce = use_stale_guard();

    let discover_guard = use_stale_guard();
    let user_guard = use_stale_guard();
    let search_guard = use_stale_guard();
    let list_generation = use_stale_guard();
    let feed_reset_generation = use_stale_guard();

    let client_ready = *CLIENT_INITIALIZED.read();
    let has_signer = *HAS_SIGNER.read();
    let relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
    let relays_ready = !has_signer || relays_applied;
    let current_pubkey = auth_store::get_pubkey();

    // Reset infinite scroll sentinel when switching search mode or tab
    use_effect(move || {
        let _ = search_results.read();
        let _ = active_tab.read();
        feed_reset_generation.bump();
    });

    // Load global Discover page (readiness-gated + stale-guarded)
    let nonce_val = refresh_nonce.track();
    use_effect(use_reactive(
        (&client_ready, &relays_ready, &nonce_val),
        move |(c_ready, r_ready, _nonce)| {
            if !c_ready || !r_ready {
                return;
            }
            let stamp = discover_guard.bump();
            let first_load = discover_communities.peek().is_empty();
            if first_load {
                loading_discover.set(true);
            }
            error.set(None);
            spawn(async move {
                match community_store::fetch_communities_page(60, None).await {
                    Ok(fetched) => {
                        if discover_guard.is_stale(stamp) {
                            return;
                        }
                        let oldest = fetched.iter().map(|c| c.created_at).min();
                        let more = fetched.len() >= 20;
                        oldest_timestamp.set(oldest);
                        has_more.set(more);
                        discover_communities.set(fetched);
                        settled.set(true);
                        list_generation.bump();
                    }
                    Err(e) => {
                        if discover_guard.is_stale(stamp) {
                            return;
                        }
                        if discover_communities.peek().is_empty() {
                            error.set(Some(e));
                        }
                    }
                }
                if !discover_guard.is_stale(stamp) {
                    loading_discover.set(false);
                    refreshing.set(false);
                }
            });
        },
    ));

    // Load authenticated user's communities, join requests, and ALL pinned coordinates (10004 + 34555)
    let pk_for_user = current_pubkey.clone();
    use_effect(use_reactive(
        (&client_ready, &relays_ready, &pk_for_user, &nonce_val),
        move |(c_ready, r_ready, pk_opt, _nonce)| {
            if !c_ready || !r_ready {
                return;
            }
            let Some(pk) = pk_opt else {
                user_communities.set(Vec::new());
                pinned_fetched.set(Vec::new());
                loading_user.set(false);
                return;
            };
            let stamp = user_guard.bump();
            loading_user.set(true);
            spawn(async move {
                let (pin_res, groups_34555_res, join_res, user_res) = futures::join!(
                    pinned_communities::init_pinned_communities(),
                    community_store::fetch_user_pinned_groups_34555(&pk),
                    community_store::fetch_user_join_requests(&pk),
                    community_store::fetch_user_communities(&pk),
                );
                if user_guard.is_stale(stamp) {
                    return;
                }
                if let Err(e) = pin_res {
                    log::warn!("Pinned communities load warning: {e}");
                }
                if let Err(e) = join_res {
                    log::warn!("Join requests load warning: {e}");
                }
                let user_list = user_res.unwrap_or_default();

                // Collect ALL pinned coordinates from NIP-51 10004 + read-side 34555 interop
                let mut pin_coords: Vec<String> = get_pinned_communities_set().into_iter().collect();
                if let Ok(extra_pins) = groups_34555_res {
                    for p in extra_pins {
                        if !pin_coords.contains(&p.a_tag) {
                            pin_coords.push(p.a_tag);
                        }
                    }
                }
                let resolved_pins = if pin_coords.is_empty() {
                    Vec::new()
                } else {
                    community_store::fetch_communities_by_a_tags(&pin_coords).await
                };
                if user_guard.is_stale(stamp) {
                    return;
                }

                // Preload pending join request counts for communities the user moderates
                let mod_comms: Vec<Community> = user_list
                    .iter()
                    .filter(|c| community_store::can_moderate(&pk, c))
                    .take(10)
                    .cloned()
                    .collect();
                if !mod_comms.is_empty() {
                    let mod_comms_bg = mod_comms.clone();
                    spawn(async move {
                        for comm in mod_comms_bg {
                            let _ = community_store::fetch_community_join_requests(&comm).await;
                        }
                    });
                }

                user_communities.set(user_list);
                pinned_fetched.set(resolved_pins);
                loading_user.set(false);
            });
        },
    ));

    // Real-time subscription for new kind 34550 communities
    let live_filter = Some(LiveSubscriptionFilter::Global(
        nostr::filter::Filter::new()
            .kind(nostr::event::Kind::Custom(
                community_store::KIND_COMMUNITY_DEFINITION,
            ))
            .limit(20),
    ));
    let refresh_cb = use_callback(move |_: ()| {
        refresh_nonce.bump();
    });
    let new_items = use_new_feed_items_for_list(
        ReadSignal::from(discover_communities),
        ReadSignal::from(settled),
        list_generation,
        refresh_cb,
        live_filter,
        (),
        |c: &Community| c.a_tag.clone(),
        |ev: &nostr::event::Event| {
            let d = ev.tags.identifier().unwrap_or_default();
            format!(
                "{}:{}:{}",
                community_store::KIND_COMMUNITY_DEFINITION,
                ev.pubkey.to_hex(),
                d
            )
        },
        move |ev: &nostr::event::Event| {
            ev.kind
                == nostr::event::Kind::Custom(community_store::KIND_COMMUNITY_DEFINITION)
        },
    );

    // Debounced search
    let handle_search_input = use_callback(move |query: String| {
        search_query.set(query.clone());
        let trimmed = query.trim().to_string();
        if trimmed.is_empty() {
            search_guard.bump();
            search_results.set(None);
            search_loading.set(false);
            return;
        }
        let stamp = search_guard.bump();
        search_loading.set(true);
        spawn(async move {
            crate::platform::timer::sleep_ms(300).await;
            if search_guard.is_stale(stamp) {
                return;
            }
            match community_store::search_communities(&trimmed, 60).await {
                Ok(res) => {
                    if !search_guard.is_stale(stamp) {
                        search_results.set(Some(res));
                        search_loading.set(false);
                    }
                }
                Err(e) => {
                    log::warn!("Community search failed: {e}");
                    if !search_guard.is_stale(stamp) {
                        search_results.set(Some(Vec::new()));
                        search_loading.set(false);
                    }
                }
            }
        });
    });

    // Infinite scroll pagination on Discover tab
    let load_more_cb = use_callback(move |_: ()| {
        if *pagination_loading.peek()
            || !*has_more.peek()
            || search_results.peek().is_some()
            || *active_tab.peek() != CommunitiesTab::Discover
        {
            return;
        }
        pagination_loading.set(true);
        pagination_error.set(false);
        let until = (*oldest_timestamp.peek()).map(|ts| ts.saturating_sub(1));
        spawn(async move {
            match community_store::fetch_communities_page(60, until).await {
                Ok(new_comms) => {
                    if new_comms.is_empty() {
                        has_more.set(false);
                    } else {
                        let min_ts = new_comms.iter().map(|c| c.created_at).min();
                        let existing_tags: HashSet<String> = discover_communities
                            .peek()
                            .iter()
                            .map(|c| c.a_tag.clone())
                            .collect();
                        let unique: Vec<Community> = new_comms
                            .into_iter()
                            .filter(|c| !existing_tags.contains(&c.a_tag))
                            .collect();
                        if unique.is_empty() {
                            has_more.set(false);
                        } else {
                            discover_communities.write().extend(unique);
                        }
                        if let Some(ts) = min_ts {
                            oldest_timestamp.set(Some(ts));
                        }
                    }
                }
                Err(e) => {
                    log::warn!("Load more communities failed: {e}");
                    pagination_error.set(true);
                }
            }
            pagination_loading.set(false);
        });
    });

    let sentinel_id = use_infinite_scroll_with_generation(
        move || load_more_cb.call(()),
        has_more,
        pagination_loading,
        feed_reset_generation,
    );

    // Reactive pinned set from store (updates live on every pin/unpin toggle)
    let pinned_set = get_pinned_communities_set();
    let is_wot_filtered = *wot_only.read();
    let current_tab = *active_tab.read();
    let active_cat = selected_category.read().clone();
    let is_searching = search_results.read().is_some();

    // Build category pill rail from loaded communities
    let top_categories: Vec<(String, usize)> = {
        let mut counts: HashMap<String, usize> = HashMap::new();
        for c in discover_communities
            .read()
            .iter()
            .chain(user_communities.read().iter())
        {
            for cat in &c.categories {
                *counts.entry(cat.to_ascii_lowercase()).or_insert(0) += 1;
            }
        }
        let mut list: Vec<(String, usize)> = counts.into_iter().collect();
        list.sort_compact_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        list.truncate(14);
        list
    };

    // Derive the visible list of CommunityWithMembership based on active tab / search / category / WoT
    let visible_items: Vec<CommunityWithMembership> = {
        let pk_ref = current_pubkey.as_deref();
        let raw_list: Vec<Community> = if let Some(ref results) = *search_results.read() {
            results.clone()
        } else {
            match current_tab {
                CommunitiesTab::Discover => discover_communities.read().clone(),
                CommunitiesTab::MyCommunities => user_communities.read().clone(),
                CommunitiesTab::Pinned => {
                    let mut by_tag: HashMap<String, Community> = HashMap::new();
                    for c in pinned_fetched
                        .read()
                        .iter()
                        .chain(user_communities.read().iter())
                        .chain(discover_communities.read().iter())
                    {
                        if pinned_set.contains(&c.a_tag) {
                            by_tag.entry(c.a_tag.clone()).or_insert_with(|| c.clone());
                        }
                    }
                    by_tag.into_values().collect()
                }
                CommunitiesTab::Moderating => match pk_ref {
                    Some(pk) => {
                        let mut by_tag: HashMap<String, Community> = HashMap::new();
                        for c in user_communities
                            .read()
                            .iter()
                            .chain(discover_communities.read().iter())
                        {
                            if community_store::can_moderate(pk, c) {
                                by_tag.entry(c.a_tag.clone()).or_insert_with(|| c.clone());
                            }
                        }
                        by_tag.into_values().collect()
                    }
                    None => Vec::new(),
                },
            }
        };

        let filtered: Vec<Community> = raw_list
            .into_iter()
            .filter(|c| {
                if let Some(ref cat) = active_cat {
                    let cat_hit = c
                        .categories
                        .iter()
                        .any(|t| t.eq_ignore_ascii_case(cat));
                    if !cat_hit {
                        return false;
                    }
                }
                !(is_wot_filtered
                    && current_tab == CommunitiesTab::Discover
                    && !is_searching
                    && wot_store::is_wot_active()
                    && !wot_store::is_known_or_trusted(&c.pubkey))
            })
            .collect();

        community_store::sort_communities_by_membership(filtered, pk_ref, &pinned_set)
    };

    let pinned_count = pinned_set.len();
    let mod_count = current_pubkey
        .as_deref()
        .map(|pk| {
            user_communities
                .read()
                .iter()
                .filter(|c| community_store::can_moderate(pk, c))
                .count()
        })
        .unwrap_or(0);

    let is_loading_active_tab = if is_searching {
        *search_loading.read()
    } else {
        match current_tab {
            CommunitiesTab::Discover => *loading_discover.read() && visible_items.is_empty(),
            CommunitiesTab::MyCommunities
            | CommunitiesTab::Pinned
            | CommunitiesTab::Moderating => *loading_user.read() && visible_items.is_empty(),
        }
    };

    rsx! {
        div { class: "min-h-screen w-full",
            // Unified 2-row sticky frosted header (52px primary row + tabs/category rail)
            div { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border pt-safe-top lg:pt-0",
                div { class: "max-w-[1160px] mx-auto px-4",
                    // Row 1 (52px): Avatar drawer trigger, editorial title, search, WoT, queue, refresh
                    div { class: "h-[52px] flex items-center gap-2.5",
                        MobileMenuAvatarTrigger {}
                        h1 { class: "nb-font-editorial text-xl font-bold tracking-tight shrink-0",
                            "Communities"
                        }
                        div { class: "relative flex-1 max-w-sm ml-1",
                            SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                            input {
                                r#type: "text",
                                class: "w-full pl-9 pr-8 py-1.5 rounded-full bg-muted/60 border border-transparent focus:border-primary/40 focus:bg-background text-sm focus:outline-hidden transition",
                                placeholder: "Search communities…",
                                value: "{search_query}",
                                oninput: move |e| handle_search_input.call(e.value()),
                            }
                            if !search_query.read().is_empty() {
                                button {
                                    r#type: "button",
                                    aria_label: "Clear search",
                                    class: "absolute right-2.5 top-1/2 -translate-y-1/2 p-0.5 rounded-full hover:bg-accent text-muted-foreground cursor-pointer",
                                    onclick: move |_| handle_search_input.call(String::new()),
                                    CloseIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                        }
                        div { class: "flex items-center gap-1.5 ml-auto shrink-0",
                            WotTogglePill {
                                active: is_wot_filtered,
                                compact: true,
                                on_toggle: move |_| {
                                    let cur = *wot_only.peek();
                                    wot_only.set(!cur);
                                },
                            }
                            PublishQueueIndicator {}
                            button {
                                r#type: "button",
                                aria_label: "Refresh communities",
                                title: "Refresh communities",
                                class: "p-2 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                                disabled: *refreshing.read(),
                                onclick: move |_| {
                                    refreshing.set(true);
                                    refresh_nonce.bump();
                                },
                                RefreshIcon {
                                    class: if *refreshing.read() {
                                        "w-4 h-4 animate-spin".to_string()
                                    } else {
                                        "w-4 h-4".to_string()
                                    },
                                }
                            }
                        }
                    }

                    // Row 2: Tabs + horizontal category pill rail
                    div { class: "flex items-center gap-2 pb-2 overflow-x-auto scrollbar-hide",
                        for (tab, tab_key, label, badge) in [
                            (CommunitiesTab::Discover, "discover", tr("spaces.discover"), None),
                            (
                                CommunitiesTab::MyCommunities,
                                "my",
                                "My Communities".to_string(),
                                current_pubkey.as_ref().map(|_| user_communities.read().len()).filter(|&n| n > 0),
                            ),
                            (
                                CommunitiesTab::Pinned,
                                "pinned",
                                "Pinned".to_string(),
                                (pinned_count > 0).then_some(pinned_count),
                            ),
                            (
                                CommunitiesTab::Moderating,
                                "mod",
                                "Moderating".to_string(),
                                (mod_count > 0).then_some(mod_count),
                            ),
                        ] {
                            {
                                let is_active = current_tab == tab && !is_searching;
                                rsx! {
                                    button {
                                        key: "{tab_key}",
                                        r#type: "button",
                                        class: if is_active {
                                            "inline-flex items-center gap-1.5 px-3 py-1 rounded-full text-xs font-semibold bg-foreground text-background transition shrink-0 cursor-pointer"
                                        } else {
                                            "inline-flex items-center gap-1.5 px-3 py-1 rounded-full text-xs font-medium bg-muted/60 text-muted-foreground hover:text-foreground hover:bg-accent transition shrink-0 cursor-pointer"
                                        },
                                        onclick: move |_| {
                                            active_tab.set(tab);
                                            if search_results.peek().is_some() {
                                                handle_search_input.call(String::new());
                                            }
                                        },
                                        "{label}"
                                        if let Some(count) = badge {
                                            span { class: "px-1.5 py-0.2 rounded-full bg-background/20 text-[10px]",
                                                "{count}"
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        if !top_categories.is_empty() {
                            div { class: "w-px h-4 bg-border shrink-0 mx-0.5" }
                            if active_cat.is_some() {
                                button {
                                    r#type: "button",
                                    class: "px-2.5 py-1 rounded-full text-xs font-medium bg-primary/15 text-primary hover:bg-primary/20 transition shrink-0 cursor-pointer",
                                    onclick: move |_| selected_category.set(None),
                                    "All topics"
                                }
                            }
                            for (cat, _cnt) in top_categories.iter() {
                                {
                                    let is_selected = active_cat
                                        .as_deref()
                                        .is_some_and(|c| c.eq_ignore_ascii_case(cat));
                                    let cat_val = cat.clone();
                                    rsx! {
                                        button {
                                            key: "cat-{cat}",
                                            r#type: "button",
                                            class: if is_selected {
                                                "px-2.5 py-1 rounded-full text-xs font-semibold bg-primary text-primary-foreground transition shrink-0 cursor-pointer"
                                            } else {
                                                "px-2.5 py-1 rounded-full text-xs font-medium bg-muted/50 text-muted-foreground hover:text-foreground hover:bg-accent transition shrink-0 cursor-pointer"
                                            },
                                            onclick: move |_| {
                                                if is_selected {
                                                    selected_category.set(None);
                                                } else {
                                                    selected_category.set(Some(cat_val.clone()));
                                                }
                                            },
                                            "#{cat}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Main content grid
            div { class: "max-w-[1160px] mx-auto px-4 py-5 space-y-5",
                if !is_searching && current_tab == CommunitiesTab::Discover {
                    NewItemsNotice {
                        count: *new_items.count.read(),
                        singular: "community",
                        plural: "communities",
                        on_show: move |_| new_items.show.call(()),
                    }
                }

                if let Some(ref err) = *error.read() {
                    div { class: "rounded-2xl border border-destructive/30 bg-destructive/8 p-4 flex items-center justify-between gap-3",
                        div { class: "flex items-center gap-2.5 text-sm text-destructive",
                            AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { "{err}" }
                        }
                        button {
                            r#type: "button",
                            class: "px-3 py-1.5 rounded-lg bg-background border border-border text-xs font-medium hover:bg-accent cursor-pointer",
                            onclick: move |_| {
                                refresh_nonce.bump();
                            },
                            {tr("common.retry")}
                        }
                    }
                }

                if is_loading_active_tab {
                    div { class: "grid grid-cols-1 md:grid-cols-2 xl:grid-cols-3 gap-4",
                        for idx in 0..6 {
                            CommunityCardSkeleton { key: "skel-{idx}" }
                        }
                    }
                } else if visible_items.is_empty() {
                    div { class: "nb-orb-surface rounded-2xl border border-border/80 p-10 text-center max-w-lg mx-auto my-8 space-y-4",
                        div { class: "w-14 h-14 rounded-2xl bg-primary/15 text-primary flex items-center justify-center mx-auto",
                            UsersIcon { class: "w-7 h-7".to_string() }
                        }
                        div { class: "space-y-1.5",
                            h2 { class: "text-lg font-bold",
                                if is_searching {
                                    "No matching communities"
                                } else {
                                    match current_tab {
                                        CommunitiesTab::Discover => "No communities found",
                                        CommunitiesTab::MyCommunities => "You haven't joined any communities yet",
                                        CommunitiesTab::Pinned => "No pinned communities yet",
                                        CommunitiesTab::Moderating => "You aren't moderating any communities",
                                    }
                                }
                            }
                            p { class: "text-sm text-muted-foreground",
                                if is_searching {
                                    "Try another keyword or clear your topic filter."
                                } else {
                                    match current_tab {
                                        CommunitiesTab::Discover => {
                                            if is_wot_filtered {
                                                "No communities from your Web of Trust matched this view. Try toggling WoT off."
                                            } else {
                                                "Start a moderated NIP-72 community around your favorite topic."
                                            }
                                        }
                                        CommunitiesTab::MyCommunities => {
                                            "Explore Discover to request membership or launch your own community."
                                        }
                                        CommunitiesTab::Pinned => {
                                            "Tap the pin icon on any community card to keep it handy here."
                                        }
                                        CommunitiesTab::Moderating => {
                                            "Create a community or get added as a moderator to manage queues here."
                                        }
                                    }
                                }
                            }
                        }
                        div { class: "flex items-center justify-center gap-2 pt-1",
                            if active_cat.is_some() || is_wot_filtered || is_searching {
                                button {
                                    r#type: "button",
                                    class: "px-4 py-2 rounded-xl border border-border hover:bg-accent text-sm font-medium transition cursor-pointer",
                                    onclick: move |_| {
                                        selected_category.set(None);
                                        wot_only.set(false);
                                        handle_search_input.call(String::new());
                                    },
                                    "Clear filters"
                                }
                            }
                            if has_signer {
                                Link {
                                    to: crate::route_paths::community_new(None),
                                    class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl bg-primary hover:bg-primary/90 text-primary-foreground text-sm font-semibold transition",
                                    PlusIcon { class: "w-4 h-4".to_string() }
                                    "Create Community"
                                }
                            }
                        }
                    }
                } else {
                    div { class: "grid grid-cols-1 md:grid-cols-2 xl:grid-cols-3 gap-4",
                        for item in visible_items.iter() {
                            CommunityCardWithMembership {
                                key: "{item.community.a_tag}",
                                data: item.clone(),
                            }
                        }
                    }

                    if current_tab == CommunitiesTab::Discover && !is_searching {
                        if *pagination_loading.read() {
                            div { class: "grid grid-cols-1 md:grid-cols-2 xl:grid-cols-3 gap-4 pt-2",
                                for idx in 0..3 {
                                    CommunityCardSkeleton { key: "more-skel-{idx}" }
                                }
                            }
                        } else if *pagination_error.read() {
                            LoadMoreNotice {
                                on_retry: move |_| load_more_cb.call(()),
                            }
                        }
                        if *has_more.read() {
                            div { id: "{sentinel_id}", class: "h-12" }
                        }
                    }
                }
            }
        }
    }
}
