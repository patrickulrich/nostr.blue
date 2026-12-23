use crate::components::{NoteCard, NoteCardSkeleton, PhotoCard, VideoCard};
use crate::hooks::{use_mute_block_cache, use_stale_guard};
use crate::services::content_search::{
    get_contact_pubkeys, search_content_streaming_with_options, ContentSearchOptions,
    ContentSearchResult, ERR_SEARCH_RELAYS_UNREACHABLE,
};
use crate::services::profile_search::{search_profiles, ProfileSearchResult};
use crate::services::search::brainstorm_observer::{self, ObserverMode};
use crate::services::search::query_parser::{self, WotSort};
use crate::stores::{auth_store, nostr_client, relay};
use crate::stores::ui::{search_history, search_results_cache};
use dioxus::prelude::*;
use nostr_sdk::prelude::*;
use std::collections::HashSet;

#[derive(Clone, Copy, PartialEq, Debug)]
enum SearchTab {
    TextNotes,
    Articles,
    Events,
    Photos,
    Videos,
    People,
}
impl SearchTab {
    fn label(&self) -> &'static str {
        match self {
            SearchTab::TextNotes => "Posts",
            SearchTab::Articles => "Articles",
            SearchTab::Events => "Events",
            SearchTab::Photos => "Photos",
            SearchTab::Videos => "Videos",
            SearchTab::People => "People",
        }
    }
    fn cache_key(&self) -> &'static str {
        match self {
            SearchTab::TextNotes => "posts",
            SearchTab::Articles => "articles",
            SearchTab::Events => "events",
            SearchTab::Photos => "photos",
            SearchTab::Videos => "videos",
            SearchTab::People => "people",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum SortOrder {
    WebOfTrust,
    FollowingFirst,
    Newest,
    Oldest,
}
impl SortOrder {
    fn label(&self) -> &'static str {
        match self {
            SortOrder::WebOfTrust => "Web of Trust",
            SortOrder::FollowingFirst => "Following first",
            SortOrder::Newest => "Newest",
            SortOrder::Oldest => "Oldest",
        }
    }

    fn wot_sort(&self) -> WotSort {
        match self {
            SortOrder::Newest => WotSort::Recent,
            _ => WotSort::Rank,
        }
    }
}

/// Result page size; "Load more" raises the limit in these steps.
const BASE_LIMIT: usize = 50;
const MAX_LIMIT: usize = 150;

#[component]
pub fn Search(q: String) -> Element {
    let mut active_tab = use_signal(|| SearchTab::TextNotes);
    let mut results = use_signal(Vec::<ContentSearchResult>::new);
    let mut profile_results = use_signal(Vec::<ProfileSearchResult>::new);
    let mut loading = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut search_relays_unreachable = use_signal(|| false);
    let mut contact_pubkeys = use_signal(Vec::<PublicKey>::new);
    let mut query = use_signal(|| q.clone());
    let mut current_limit = use_signal(|| BASE_LIMIT);
    let mut sort_order = use_signal(|| SortOrder::WebOfTrust);
    let mut include_spam = use_signal(|| false);
    let mut show_sort_dropdown = use_signal(|| false);
    let observer_mode = use_signal(brainstorm_observer::current_observer_cached);
    let mut dismiss_pov_hint = use_signal(|| false);
    let mut observer_refresh_tick = use_signal(|| 0u64);
    let mut search_task: Signal<Option<dioxus_core::Task>> = use_signal(|| None);
    let stale_guard = use_stale_guard();
    let (cached_muted_posts, cached_blocked_users, cached_muted_words) = use_mute_block_cache();

    let detected_type = use_memo(move || query_parser::detect_search_type(&query.read()));
    let unknown_authors = use_memo(move || {
        if let query_parser::SearchType::FullText(parsed) = &*detected_type.read() {
            let (_, unresolved) =
                crate::services::content_search::resolve_author_names(&parsed.author_names);
            unresolved
        } else {
            Vec::new()
        }
    });

    use_effect(use_reactive!(|q| {
        query.set(q);
        current_limit.set(BASE_LIMIT);
    }));

    // NIP-19 / hex lookups typed into the search box go straight to their
    // viewers instead of full-text-searching the bech32 string.
    {
        let query_for_redirect = query;
        let mut last_redirected = use_signal(String::new);
        use_effect(move || {
            let q = query_for_redirect.read().clone();
            if q.is_empty() || *last_redirected.read() == q {
                return;
            }
            let navigator = navigator();
            match query_parser::detect_search_type(&q) {
                query_parser::SearchType::ProfileLookup { pubkey, .. } => {
                    last_redirected.set(q.clone());
                    navigator.push(crate::routes::Route::AddressViewer {
                        address: crate::utils::nips::nip19_urls::profile_route_id(&pubkey.to_hex()),
                    });
                }
                query_parser::SearchType::NoteLookup { event_id, author, .. } => {
                    last_redirected.set(q.clone());
                    navigator.push(crate::routes::Route::Note {
                        note_id: crate::utils::nips::nip19_urls::note_route_id(
                            &event_id.to_hex(),
                            author.map(|pk| pk.to_hex()).as_deref(),
                        ),
                        from_voice: None,
                    });
                }
                query_parser::SearchType::AddressLookup { .. } => {
                    // The query itself is the naddr — the handler decodes and
                    // routes it (keeping any embedded relay hints).
                    last_redirected.set(q.clone());
                    navigator.push(crate::routes::Route::Nip19Handler { identifier: q });
                }
                query_parser::SearchType::HexLookup { event_id, pubkey } => {
                    last_redirected.set(q.clone());
                    let id_hex = event_id.to_hex();
                    let nav = navigator;
                    spawn(async move {
                        let event_found = matches!(
                            nostr_client::fetch_event_by_id(
                                &id_hex,
                                nostr_client::FetchProfile::Fast,
                            )
                            .await,
                            Ok(Some(_))
                        );
                        if event_found {
                            nav.push(crate::routes::Route::Note {
                                note_id: crate::utils::nips::nip19_urls::note_route_id(
                                    &id_hex, None,
                                ),
                                from_voice: None,
                            });
                        } else if let Some(pk) = pubkey {
                            nav.push(crate::routes::Route::AddressViewer {
                                address: crate::utils::nips::nip19_urls::profile_route_id(
                                    &pk.to_hex(),
                                ),
                            });
                        } else {
                            nav.push(crate::routes::Route::Note {
                                note_id: crate::utils::nips::nip19_urls::note_route_id(
                                    &id_hex, None,
                                ),
                                from_voice: None,
                            });
                        }
                    });
                }
                _ => {}
            }
        });
    }

    use_effect(move || {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        spawn(async move {
            let contacts = get_contact_pubkeys().await;
            contact_pubkeys.set(contacts);
        });
    });

    // Search effect: cache-first render, then streaming refresh.
    use_effect(move || {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        let q = query.read().clone();
        let tab = *active_tab.read();
        let limit = *current_limit.read();
        let wot_sort = sort_order.read().wot_sort();
        let spam = *include_spam.read();
        let _refresh_tick = *observer_refresh_tick.read();
        let contacts = contact_pubkeys.peek().clone();
        if !client_initialized || q.is_empty() {
            return;
        }

        let cache_bucket = format!(
            "{}:{}:{}",
            tab.cache_key(),
            match wot_sort {
                WotSort::Rank => "rank",
                WotSort::Recent => "recent",
            },
            if spam { "all" } else { "wot" }
        );

        // Instant cache render (tab switches don't refetch-block).
        if let Some(cached) = search_results_cache::get_cached(&q, &cache_bucket) {
            results.set(cached.content);
            profile_results.set(cached.profiles);
            loading.set(false);
        }

        // Cancel any in-flight search and invalidate its result tokens.
        if let Some(task) = search_task.write().take() {
            task.cancel();
        }
        let token = stale_guard.bump();

        loading.set(true);
        error.set(None);
        search_relays_unreachable.set(false);

        if tab == SearchTab::People {
            let mut results_sig = results;
            let mut profile_results_sig = profile_results;
            let mut loading_sig = loading;
            let mut error_sig = error;
            let mut observer_sig = observer_mode;
            let guard = stale_guard;
            let task = spawn(async move {
                let search_result = search_profiles(&q, limit, true).await;
                if guard.is_stale(token) {
                    return;
                }
                observer_sig.set(brainstorm_observer::current_observer_cached());
                match search_result {
                    Ok(profiles) => {
                        profile_results_sig.set(profiles.clone());
                        results_sig.set(Vec::new());
                        search_results_cache::store(&q, &cache_bucket, Vec::new(), profiles);
                        loading_sig.set(false);
                    }
                    Err(e) => {
                        error_sig.set(Some(format!("Search failed: {e}")));
                        loading_sig.set(false);
                    }
                }
            });
            search_task.set(Some(task));
            return;
        }

        let mut results_sig = results;
        let mut loading_sig = loading;
        let mut error_sig = error;
        let mut unreachable_sig = search_relays_unreachable;
        let mut observer_sig = observer_mode;
        let guard = stale_guard;
        let tab_name = tab.cache_key().to_string();
        let mut batch_results = results_sig;
        let batch_guard = stale_guard;
        let batch_guard_token = token;
        let options = ContentSearchOptions {
            sort: wot_sort,
            include_spam: spam,
        };
        let task = spawn(async move {
            let outcome = search_content_streaming_with_options(
                &q,
                limit,
                &tab_name,
                &contacts,
                options,
                move |batch| {
                    if batch_guard.is_stale(batch_guard_token) {
                        return;
                    }
                    // Progressive fill: append deduped new items.
                    batch_results.write().extend(batch);
                },
            )
            .await;
            if guard.is_stale(token) {
                return;
            }
            observer_sig.set(brainstorm_observer::current_observer_cached());
            match outcome {
                Ok((final_results, _)) => {
                    // Authoritative replace: includes engagement enrichment,
                    // upgraded WoT ranks, and client-side `-exclude` filtering.
                    results_sig.set(final_results.clone());
                    search_results_cache::store(&q, &cache_bucket, final_results, Vec::new());
                    loading_sig.set(false);
                }
                Err(e) if e == ERR_SEARCH_RELAYS_UNREACHABLE => {
                    unreachable_sig.set(true);
                    loading_sig.set(false);
                }
                Err(e) => {
                    error_sig.set(Some(format!("Search failed: {e}")));
                    loading_sig.set(false);
                }
            }
        });
        search_task.set(Some(task));
    });

    let tabs = [
        SearchTab::TextNotes,
        SearchTab::Articles,
        SearchTab::Events,
        SearchTab::Photos,
        SearchTab::Videos,
        SearchTab::People,
    ];

    let sorted_results = use_memo(move || {
        let contacts: HashSet<PublicKey> = contact_pubkeys.read().iter().copied().collect();
        let mut sorted = results.read().clone();
        for result in &mut sorted {
            result.is_from_contact = contacts.contains(&result.event.pubkey);
        }
        let order = *sort_order.read();
        match order {
            SortOrder::WebOfTrust => {
                sorted.sort_by(|a, b| match (a.server_rank, b.server_rank) {
                    (Some(ra), Some(rb)) => ra.cmp(&rb),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => b
                        .relevance
                        .cmp(&a.relevance)
                        .then_with(|| b.event.created_at.cmp(&a.event.created_at)),
                });
            }
            SortOrder::Newest => {
                sorted.sort_by_key(|b| std::cmp::Reverse(b.event.created_at));
            }
            SortOrder::Oldest => {
                sorted.sort_by_key(|a| a.event.created_at);
            }
            SortOrder::FollowingFirst => {
                sorted.sort_by(|a, b| match (a.is_from_contact, b.is_from_contact) {
                    (true, false) => std::cmp::Ordering::Less,
                    (false, true) => std::cmp::Ordering::Greater,
                    _ => match (a.server_rank, b.server_rank) {
                        (Some(ra), Some(rb)) => ra.cmp(&rb),
                        _ => b.event.created_at.cmp(&a.event.created_at),
                    },
                });
            }
        }
        sorted
    });

    let has_more = *current_limit.read() < MAX_LIMIT
        && results.read().len() >= *current_limit.read();

    rsx! {
        div { class: "min-h-screen",
            div { class: "sticky top-0 z-20 bg-background/80 backdrop-blur-sm border-b border-border",
                div { class: "px-4 py-3",
                    h2 { class: "text-xl font-bold flex items-center gap-2",
                        span { "🔍" }
                        "Search Results"
                    }
                    p { class: "text-sm text-muted-foreground mt-1",
                        "Searching for: \"{query.read()}\""
                    }
                    {render_query_chips(&detected_type.read(), &unknown_authors.read())}
                }
                div { class: "flex border-b border-border overflow-x-auto scrollbar-hide",
                    for tab in tabs.iter() {
                        {
                            let tab_value = *tab;
                            let is_active = *active_tab.read() == tab_value;
                            rsx! {
                                button {
                                    key: "{tab.label()}",
                                    class: if is_active { "px-6 py-3 text-sm font-medium border-b-2 border-primary text-primary transition" } else { "px-6 py-3 text-sm font-medium border-b-2 border-transparent text-muted-foreground hover:text-foreground hover:border-border transition" },
                                    onclick: move |_| {
                                        active_tab.set(tab_value);
                                    },
                                    "{tab.label()}"
                                }
                            }
                        }
                    }
                }
            }
            if !query.read().is_empty() && brainstorm_observer::is_brainstorm_wot_enabled() {
                {
                    let has_wot_relay = {
                        let list = relay::SEARCH_RELAYS.read();
                        if list.is_empty() {
                            true
                        } else {
                            list.iter()
                                .any(|u| relay::nip11_info::supports_wot_observer(u))
                        }
                    };
                    let mode = observer_mode.read().clone();
                    let dismissed = *dismiss_pov_hint.read();
                    let signed_in = auth_store::get_pubkey().is_some();
                    rsx! {
                        if has_wot_relay {
                            div { class: "px-4 py-2 bg-muted/20 border-b border-border flex flex-wrap items-center justify-between gap-2 text-xs text-muted-foreground",
                                match mode {
                                    ObserverMode::Personalized { .. } => rsx! {
                                        span { class: "inline-flex items-center gap-1.5 text-emerald-700 dark:text-emerald-400 font-medium",
                                            span { class: "w-1.5 h-1.5 rounded-full bg-emerald-500" }
                                            "Ranked by your Web of Trust"
                                        }
                                    },
                                    ObserverMode::HouseDefault { user_unprovisioned: true, .. } if signed_in && !dismissed => rsx! {
                                        div { class: "flex flex-wrap items-center gap-2",
                                            span { "Using global Web of Trust —" }
                                            a {
                                                href: "https://brainstorm.world/setup/activate",
                                                target: "_blank",
                                                rel: "noopener noreferrer",
                                                class: "text-primary hover:underline font-medium",
                                                "personalize yours at brainstorm.world"
                                            }
                                            button {
                                                r#type: "button",
                                                class: "px-2 py-0.5 rounded border border-border hover:bg-accent text-foreground transition",
                                                onclick: move |_| {
                                                    if let Some(pk) = auth_store::get_pubkey() {
                                                        brainstorm_observer::invalidate_pov_status(&pk);
                                                    }
                                                    let next = *observer_refresh_tick.read() + 1;
                                                    observer_refresh_tick.set(next);
                                                },
                                                "Refresh"
                                            }
                                            button {
                                                r#type: "button",
                                                aria_label: "Dismiss Web of Trust hint",
                                                class: "px-1 hover:text-foreground transition",
                                                onclick: move |_| dismiss_pov_hint.set(true),
                                                "×"
                                            }
                                        }
                                    },
                                    _ => rsx! {
                                        span { "Ranked by Brainstorm Web of Trust" }
                                    },
                                }
                            }
                        }
                    }
                }
            }
            if *search_relays_unreachable.read() {
                div { class: "p-4",
                    div { class: "p-4 bg-yellow-500/10 border border-yellow-500/30 text-yellow-700 dark:text-yellow-300 rounded-lg text-sm flex items-center justify-between gap-3",
                        span {
                            "⚠️ No NIP-50 search relays reachable — full-text search is unavailable. "
                            "Hashtag and local results still work."
                        }
                        a {
                            class: "shrink-0 underline underline-offset-2 hover:opacity-80",
                            href: "#",
                            onclick: move |e: dioxus::prelude::Event<MouseData>| {
                                e.prevent_default();
                                let navigator = navigator();
                                navigator.push(crate::routes::Route::SettingsRelays {});
                            },
                            "Settings → Relays"
                        }
                    }
                }
            }
            if let Some(err) = error.read().as_ref() {
                div { class: "p-4",
                    div { class: "p-4 bg-red-100 dark:bg-red-900 text-red-800 dark:text-red-200 rounded-lg",
                        "❌ {err}"
                    }
                }
            }
            if *loading.read() && results.read().is_empty() && profile_results.read().is_empty() {
                div { class: "divide-y divide-border",
                    for i in 0..5 {
                        NoteCardSkeleton { key: "{i}" }
                    }
                }
            }
            if !*loading.read() && results.read().is_empty() && profile_results.read().is_empty() && !query.read().is_empty() {
                div { class: "flex flex-col items-center justify-center py-16 px-4",
                    div { class: "text-6xl mb-4", "🔍" }
                    p { class: "text-lg font-medium text-muted-foreground mb-2", "No results found" }
                    p { class: "text-sm text-muted-foreground text-center max-w-md",
                        "Try searching with different keywords or switch to another tab"
                    }
                }
            }
            if *active_tab.read() == SearchTab::People && !profile_results.read().is_empty() {
                {render_people_results(&profile_results.read())}
            }
            if *active_tab.read() != SearchTab::People && !results.read().is_empty() {
                div { class: "divide-y divide-border",
                    div { class: "px-4 py-3 bg-muted/30 flex flex-wrap items-center justify-between gap-3",
                        p { class: "text-sm text-muted-foreground",
                            "Found {results.read().len()} {active_tab.read().label().to_lowercase()}"
                            if *loading.read() {
                                span { class: "ml-2", "·" }
                                span { class: "animate-pulse", "streaming…" }
                            }
                        }
                        div { class: "flex items-center gap-2",
                            button {
                                r#type: "button",
                                class: if *include_spam.read() {
                                    "px-2.5 py-1.5 text-xs font-medium rounded-lg border border-amber-500/50 bg-amber-500/10 text-amber-700 dark:text-amber-300 transition"
                                } else {
                                    "px-2.5 py-1.5 text-xs font-medium rounded-lg border border-border bg-background text-muted-foreground hover:text-foreground hover:bg-accent/50 transition"
                                },
                                onclick: move |_| {
                                    let current = *include_spam.read();
                                    include_spam.set(!current);
                                },
                                "Include unranked / spam"
                            }
                            div { class: "relative",
                            button {
                                class: "flex items-center gap-2 px-3 py-1.5 text-sm bg-background border border-border rounded-lg hover:bg-accent/50 transition",
                                onclick: move |_| {
                                    let current = *show_sort_dropdown.read();
                                    show_sort_dropdown.set(!current);
                                },
                                svg {
                                    "aria-hidden": "true",
                                    class: "w-4 h-4 text-muted-foreground",
                                    xmlns: "http://www.w3.org/2000/svg",
                                    view_box: "0 0 24 24",
                                    fill: "none",
                                    stroke: "currentColor",
                                    stroke_width: "2",
                                    stroke_linecap: "round",
                                    stroke_linejoin: "round",
                                    path { d: "m3 16 4 4 4-4" }
                                    path { d: "M7 20V4" }
                                    path { d: "m21 8-4-4-4 4" }
                                    path { d: "M17 4v16" }
                                }
                                span { "{sort_order.read().label()}" }
                                svg {
                                    "aria-hidden": "true",
                                    class: "w-4 h-4 text-muted-foreground",
                                    xmlns: "http://www.w3.org/2000/svg",
                                    view_box: "0 0 24 24",
                                    fill: "none",
                                    stroke: "currentColor",
                                    stroke_width: "2",
                                    stroke_linecap: "round",
                                    stroke_linejoin: "round",
                                    path { d: "m6 9 6 6 6-6" }
                                }
                            }
                            if *show_sort_dropdown.read() {
                                crate::components::ActionMenuPanel {
                                    label: "Sort order".to_string(),
                                    is_open: show_sort_dropdown,
                                    class: Some("absolute right-0 top-full mt-1 w-40 bg-background border border-border rounded-lg shadow-lg z-50 overflow-hidden".to_string()),
                                    for option in [SortOrder::WebOfTrust, SortOrder::FollowingFirst, SortOrder::Newest, SortOrder::Oldest] {
                                        {
                                            let is_selected = *sort_order.read() == option;
                                            rsx! {
                                                button {
                                                    key: "{option.label()}",
                                                    class: if is_selected { "w-full px-4 py-2 text-sm text-left bg-accent/50 text-foreground" } else { "w-full px-4 py-2 text-sm text-left hover:bg-accent/30 text-foreground" },
                                                    onclick: move |_| {
                                                        sort_order.set(option);
                                                        show_sort_dropdown.set(false);
                                                    },
                                                    div { class: "flex items-center gap-2",
                                                        if is_selected {
                                                            svg {
                                                                "aria-hidden": "true",
                                                                class: "w-4 h-4 text-primary",
                                                                xmlns: "http://www.w3.org/2000/svg",
                                                                view_box: "0 0 24 24",
                                                                fill: "none",
                                                                stroke: "currentColor",
                                                                stroke_width: "2",
                                                                stroke_linecap: "round",
                                                                stroke_linejoin: "round",
                                                                path { d: "M20 6 9 17l-5-5" }
                                                            }
                                                        } else {
                                                            div { class: "w-4 h-4" }
                                                        }
                                                        "{option.label()}"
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
                    for result in sorted_results.read().iter() {
                        {
                            let event_clone = result.event.clone();
                            let is_from_contact = result.is_from_contact;
                            let tab = *active_tab.read();
                            rsx! {
                                div {
                                    key: "{result.event.id.to_hex()}",
                                    class: if is_from_contact { "relative border-l-4 border-l-blue-500" } else { "" },
                                    if is_from_contact {
                                        div { class: "absolute top-2 right-2 z-10",
                                            span { class: "text-xs px-2 py-1 bg-blue-100 dark:bg-blue-900 text-blue-700 dark:text-blue-300 rounded-full",
                                                "Following"
                                            }
                                        }
                                    }
                                    match tab {
                                        SearchTab::TextNotes | SearchTab::Articles => rsx! {
                                            NoteCard {
                                                event: event_clone,
                                                collapsible: true,
                                                cached_muted_posts: cached_muted_posts.read().clone(),
                                                cached_blocked_users: cached_blocked_users.read().clone(),
                                                cached_muted_words: cached_muted_words.read().clone(),
                                            }
                                        },
                                        SearchTab::Events => rsx! {
                                            div { class: "px-4 py-1",
                                                if event_clone.kind.as_u16() == nostrblue_protocol::nip52::KIND_CALENDAR {
                                                    if let Ok(cal) = crate::utils::nip52::parse_calendar(&event_clone) {
                                                        crate::components::calendar::CalendarCollectionCard {
                                                            calendar: cal,
                                                        }
                                                    } else {
                                                        NoteCard {
                                                            event: event_clone,
                                                            collapsible: true,
                                                            cached_muted_posts: cached_muted_posts.read().clone(),
                                                            cached_blocked_users: cached_blocked_users.read().clone(),
                                                            cached_muted_words: cached_muted_words.read().clone(),
                                                        }
                                                    }
                                                } else if let Ok(cal_ev) = crate::utils::nip52::parse_calendar_event(&event_clone) {
                                                    crate::components::calendar::CalendarEventEmbedCard {
                                                        event: cal_ev,
                                                        compact: false,
                                                        show_rsvp_row: true,
                                                        show_save: true,
                                                    }
                                                } else {
                                                    NoteCard {
                                                        event: event_clone,
                                                        collapsible: true,
                                                        cached_muted_posts: cached_muted_posts.read().clone(),
                                                        cached_blocked_users: cached_blocked_users.read().clone(),
                                                        cached_muted_words: cached_muted_words.read().clone(),
                                                    }
                                                }
                                            }
                                        },
                                        SearchTab::Photos => rsx! {
                                            PhotoCard { event: event_clone }
                                        },
                                        SearchTab::Videos => rsx! {
                                            VideoCard { event: event_clone }
                                        },
                                        SearchTab::People => rsx! {},
                                    }
                                }
                            }
                        }
                    }
                    if has_more {
                        div { class: "p-4 text-center",
                            button {
                                class: "px-6 py-2 text-sm font-medium bg-background border border-border rounded-full hover:bg-accent/50 transition disabled:opacity-50",
                                disabled: *loading.read(),
                                onclick: move |_| {
                                    let next = (*current_limit.read() + BASE_LIMIT).min(MAX_LIMIT);
                                    current_limit.set(next);
                                },
                                if *loading.read() {
                                    "Loading…"
                                } else {
                                    "Load more"
                                }
                            }
                        }
                    }
                }
            }
            if query.read().is_empty() {
                div { class: "flex flex-col items-center justify-center py-16 px-4",
                    div { class: "text-6xl mb-4", "🔍" }
                    p { class: "text-lg font-medium text-muted-foreground mb-2", "Start searching" }
                    p { class: "text-sm text-muted-foreground text-center max-w-md",
                        "Use the search bar above to find posts, articles, photos, and videos on Nostr"
                    }
                }
            }
        }
    }
}

fn render_query_chips(
    search_type: &query_parser::SearchType,
    unknown_authors: &[String],
) -> Element {
    match search_type {
        query_parser::SearchType::FullText(parsed) => {
            let mut chips = Vec::new();
            if !parsed.kinds.is_empty() {
                for kind in &parsed.kinds {
                    chips.push(format!("kind:{}", kind.as_u16()));
                }
            }
            if let Some(since) = parsed.since {
                chips.push(format!("since:{}", since.as_secs()));
            }
            if let Some(until) = parsed.until {
                chips.push(format!("until:{}", until.as_secs()));
            }
            if !parsed.hashtags.is_empty() {
                for tag in &parsed.hashtags {
                    chips.push(format!("#{}", tag));
                }
            }
            if !parsed.authors.is_empty() {
                chips.push(format!("from:{} authors", parsed.authors.len()));
            }
            for name in unknown_authors {
                chips.push(format!("unknown author: {name}"));
            }
            if let Some(lang) = &parsed.language {
                chips.push(format!("lang:{}", lang));
            }
            if let Some(domain) = &parsed.domain {
                chips.push(format!("domain:{}", domain));
            }
            if !parsed.exact_phrases.is_empty() {
                for phrase in &parsed.exact_phrases {
                    chips.push(format!("\"{}\"", phrase));
                }
            }
            if !parsed.exclude_terms.is_empty() {
                for term in &parsed.exclude_terms {
                    chips.push(format!("-{}", term));
                }
            }
            if let Some(obs) = &parsed.observer {
                let short = if obs.len() > 12 { &obs[..12] } else { obs.as_str() };
                chips.push(format!("observer:{short}…"));
            }
            if let Some(sort) = parsed.sort {
                chips.push(match sort {
                    WotSort::Rank => "sort:rank".to_string(),
                    WotSort::Recent => "sort:recent".to_string(),
                });
            }
            if let Some(min_rank) = parsed.min_rank {
                chips.push(format!("filter:rank:gte:{min_rank}"));
            }
            if parsed.include_spam {
                chips.push("include:spam".to_string());
            }
            if chips.is_empty() {
                return rsx! {};
            }
            rsx! {
                div { class: "flex flex-wrap gap-1.5 mt-2",
                    for chip in chips {
                        span {
                            key: "{chip}",
                            class: if chip.starts_with("unknown author") {
                                "text-xs px-2 py-0.5 bg-orange-500/10 text-orange-600 dark:text-orange-400 rounded-full"
                            } else {
                                "text-xs px-2 py-0.5 bg-primary/10 text-primary rounded-full"
                            },
                            "{chip}"
                        }
                    }
                }
            }
        }
        query_parser::SearchType::Hashtag(tag) => rsx! {
            div { class: "mt-1",
                span { class: "text-xs px-2 py-0.5 bg-primary/10 text-primary rounded-full",
                    "Hashtag: #{tag}"
                }
            }
        },
        _ => rsx! {},
    }
}

fn render_people_results(profiles: &[ProfileSearchResult]) -> Element {
    let navigator = navigator();
    rsx! {
        div { class: "divide-y divide-border",
            for profile in profiles {
                {
                    let profile_clone = profile.clone();
                    rsx! {
                        button {
                            key: "{profile.pubkey.to_hex()}",
                            class: "w-full px-4 py-3 flex items-center gap-3 hover:bg-muted cursor-pointer transition text-left",
                            onclick: move |_| {
                                let pubkey_hex = profile_clone.pubkey.to_hex();
                                search_history::add_profile(
                                    pubkey_hex.clone(),
                                    profile_clone.get_display_name(),
                                );
                                navigator.push(crate::routes::Route::AddressViewer {
                                    address: crate::utils::nips::nip19_urls::profile_route_id(&pubkey_hex),
                                });
                            },
                            div { class: "shrink-0",
                                if let Some(picture) = &profile.picture {
                                    img {
                                        src: "{picture}",
                                        class: "w-10 h-10 rounded-full object-cover",
                                        alt: "{profile.get_display_name()}",
                                        loading: "lazy",
                                    }
                                } else {
                                    div { class: "w-10 h-10 rounded-full bg-muted flex items-center justify-center text-sm font-bold",
                                        {profile.get_display_name().chars().next().unwrap_or('?').to_string()}
                                    }
                                }
                            }
                            div { class: "flex-1 min-w-0",
                                div { class: "font-semibold text-sm truncate",
                                    {profile.get_display_name()}
                                }
                                if let Some(username) = profile.get_username() {
                                    div { class: "text-xs text-muted-foreground truncate",
                                        "@{username}"
                                    }
                                }
                            }
                            if profile.is_contact {
                                div { class: "shrink-0 text-xs px-2 py-1 bg-primary/10 text-primary rounded-full",
                                    "Following"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
