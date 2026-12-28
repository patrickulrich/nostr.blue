//! Web Bookmarks Hub (`/webbookmarks`, `Section::WebBookmarks`, wide layout).
//!
//! NIP-B0 (`kind 39701`) personal link library + community link discovery:
//! - Unified `52px` frosted header (`My Links · Following · Global`, `WotTogglePill` on Global, `+ Add Link`)
//! - Smart Quick-Save bar with bounded OG metadata enrichment (`3.5s` fallback)
//! - Library toolbar (`All · Favorites · Archived`, search, clickable tag chips, Sort, Grid / Compact List)
//! - Strict owner gating on `WebBookmarkCard`, WoT filtering + `NoteFollowReportBanner` on `Global`
use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{
    AlertTriangleIcon, BookmarkIcon, GridIcon, LinkIcon, ListIcon, RefreshIcon, SearchIcon,
    StarIcon, XIcon,
};
use crate::components::{
    BookmarkModalMode, ClientInitializing, LoginModal, PublishQueueIndicator, WebBookmarkCard,
    WebBookmarkCardSkeleton, WebBookmarkModal, WotTogglePill,
};
use crate::hooks::use_stale_guard;
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::routes::Route;
use crate::stores::social::wot_store;
use crate::stores::{auth_store, nostr_client, relay, webbookmarks};
use crate::utils::url_metadata::fetch_url_metadata;
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr_sdk::prelude::Event;
use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

const PAGE_LIMIT: usize = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WebBookmarksScope {
    MyLinks,
    Following,
    Global,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LibraryBucket {
    All,
    Favorites,
    Archived,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SortOrder {
    Newest,
    TitleAsc,
    DomainAsc,
}

#[component]
pub fn WebBookmarks() -> Element {
    let toast = consume_toast();
    let initial_signed_in = *nostr_client::HAS_SIGNER.peek()
        || auth_store::AUTH_STATE.peek().is_authenticated;
    let mut scope = use_signal(move || {
        if initial_signed_in {
            WebBookmarksScope::MyLinks
        } else {
            WebBookmarksScope::Global
        }
    });
    let mut bucket = use_signal(|| LibraryBucket::All);
    let mut sort_order = use_signal(|| SortOrder::Newest);
    let mut compact_list = use_signal(|| false);
    let mut wot_only = use_signal(|| false);
    let mut search_query = use_signal(String::new);
    let mut active_tag = use_signal(|| None::<String>);

    // Quick-Save bar state
    let mut quick_url = use_signal(String::new);
    let mut quick_saving = use_signal(|| false);

    // Feed items + pagination
    let mut items = use_signal(Vec::<Event>::new);
    let mut loading = use_signal(|| true);
    let mut loading_more = use_signal(|| false);
    let mut has_more = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let refresh_trigger = use_stale_guard();
    let load_guard = use_stale_guard();

    // Add / Edit modal
    let mut show_add_modal = use_signal(|| false);
    let mut prefilled_add_modal =
        use_signal(|| None::<(String, Option<String>, Option<String>)>);
    let mut editing_event = use_signal(|| None::<Event>);
    let mut show_login_modal = use_signal(|| false);

    // Consume one-shot `+ → Web Link` launcher modal intent.
    use_effect(move || {
        use crate::stores::back_navigation::{CreateModalIntent, PENDING_CREATE_MODAL};
        if *PENDING_CREATE_MODAL.read() == Some(CreateModalIntent::WebBookmark) {
            let _ = PENDING_CREATE_MODAL.write().take();
            if *nostr_client::HAS_SIGNER.peek() {
                editing_event.set(None);
                prefilled_add_modal.set(None);
                show_add_modal.set(true);
            }
        }
    });

    // Consume one-shot incoming OS share seed into the prefilled Add modal.
    use_effect(move || {
        let signer_ready = *nostr_client::HAS_SIGNER.read();
        if !signer_ready {
            return;
        }
        if let Some((u, t, d)) = crate::stores::ui::incoming_share::take_web_bookmark_seed() {
            scope.set(WebBookmarksScope::MyLinks);
            editing_event.set(None);
            show_add_modal.set(false);
            prefilled_add_modal.set(Some((u, t, d)));
        }
    });

    let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let is_authenticated = auth_store::AUTH_STATE.read().is_authenticated;
    let cur_scope = *scope.read();

    // Fetch first page whenever scope, refresh_trigger, or readiness changes.
    use_effect(move || {
        let _ = refresh_trigger.track();
        let sc = *scope.read();
        let init = *nostr_client::CLIENT_INITIALIZED.read();
        let signer_ready = *nostr_client::HAS_SIGNER.read();
        let relays_ready = *relay::USER_RELAYS_APPLIED.read();
        if !init {
            return;
        }
        if matches!(sc, WebBookmarksScope::MyLinks | WebBookmarksScope::Following) && !signer_ready
        {
            items.set(Vec::new());
            loading.set(false);
            has_more.set(false);
            return;
        }
        let stamp = load_guard.bump();
        loading.set(true);
        error.set(None);
        spawn(async move {
            if matches!(sc, WebBookmarksScope::MyLinks | WebBookmarksScope::Following)
                && !relays_ready
            {
                let _ = relay::wait_for_user_relays(Duration::from_secs(4), "webbookmarks").await;
                if load_guard.is_stale(stamp) {
                    return;
                }
            }
            let res = match sc {
                WebBookmarksScope::MyLinks => webbookmarks::load_my_webbookmarks(None, PAGE_LIMIT).await,
                WebBookmarksScope::Following => {
                    webbookmarks::load_following_webbookmarks(None, PAGE_LIMIT).await
                }
                WebBookmarksScope::Global => {
                    webbookmarks::load_global_webbookmarks(None, PAGE_LIMIT).await
                }
            };
            if load_guard.is_stale(stamp) {
                return;
            }
            match res {
                Ok(mut fetched) => {
                    // Deduplicate addressable coordinates (keep newest per author + d-tag)
                    let mut seen_coords: HashSet<(String, String)> = HashSet::new();
                    fetched.retain(|ev| {
                        let d = webbookmarks::get_url(ev).unwrap_or_else(|| ev.id.to_hex());
                        seen_coords.insert((ev.pubkey.to_hex(), d))
                    });
                    has_more.set(fetched.len() >= PAGE_LIMIT / 2);
                    items.set(fetched);
                    loading.set(false);
                }
                Err(e) => {
                    error.set(Some(e));
                    loading.set(false);
                }
            }
        });
    });

    let trigger_refresh = move || {
        let _ = refresh_trigger.bump();
    };

    let load_more_action = use_callback(move |_: ()| {
        if *loading_more.peek() || !*has_more.peek() {
            return;
        }
        let oldest = items.peek().iter().map(|e| e.created_at.as_secs()).min();
        let Some(until) = oldest else {
            return;
        };
        let sc = *scope.peek();
        let stamp = load_guard.current();
        loading_more.set(true);
        spawn(async move {
            let res = match sc {
                WebBookmarksScope::MyLinks => {
                    webbookmarks::load_my_webbookmarks(Some(until), PAGE_LIMIT).await
                }
                WebBookmarksScope::Following => {
                    webbookmarks::load_following_webbookmarks(Some(until), PAGE_LIMIT).await
                }
                WebBookmarksScope::Global => {
                    webbookmarks::load_global_webbookmarks(Some(until), PAGE_LIMIT).await
                }
            };
            if load_guard.is_stale(stamp) {
                return;
            }
            if let Ok(fetched) = res {
                let mut current = items.peek().clone();
                let mut existing: HashSet<(String, String)> = current
                    .iter()
                    .map(|e| {
                        (
                            e.pubkey.to_hex(),
                            webbookmarks::get_url(e).unwrap_or_else(|| e.id.to_hex()),
                        )
                    })
                    .collect();
                let mut added = 0usize;
                for ev in fetched {
                    let key = (
                        ev.pubkey.to_hex(),
                        webbookmarks::get_url(&ev).unwrap_or_else(|| ev.id.to_hex()),
                    );
                    if existing.insert(key) {
                        current.push(ev);
                        added += 1;
                    }
                }
                has_more.set(added > 0);
                items.set(current);
            }
            loading_more.set(false);
        });
    });

    // Smart Quick-Save with 3.5s bounded OpenGraph enrichment fallback.
    let handle_quick_save = move |e: FormEvent| {
        e.prevent_default();
        if *quick_saving.peek() {
            return;
        }
        let raw = quick_url.read().trim().to_string();
        if raw.is_empty() {
            return;
        }
        let Some(valid_url) = webbookmarks::safe_full_url(&raw) else {
            toast.error(
                "Invalid URL".to_string(),
                ToastOptions::new()
                    .description("Please enter a valid http:// or https:// web link.")
                    .duration(Duration::from_secs(3)),
            );
            return;
        };
        quick_saving.set(true);
        let toast_api = toast;
        spawn(async move {
            // Bounded metadata enrichment: race fetch_url_metadata against a 3.5s timer.
            let meta_opt = {
                use futures::future::{select, Either};
                use std::pin::pin;
                let fetch_fut = pin!(fetch_url_metadata(valid_url.clone()));
                let timeout_fut = pin!(crate::platform::timer::sleep_ms(3_500));
                match select(fetch_fut, timeout_fut).await {
                    Either::Left((Ok(meta), _)) => Some(meta),
                    _ => None,
                }
            };
            let title = meta_opt
                .as_ref()
                .and_then(|m| m.title.clone())
                .filter(|s| !s.trim().is_empty());
            let desc = meta_opt
                .as_ref()
                .and_then(|m| m.description.clone())
                .filter(|s| !s.trim().is_empty());
            let img = meta_opt
                .as_ref()
                .and_then(|m| m.image.clone())
                .filter(|u| is_valid_http_url(u));

            match webbookmarks::add_webbookmark(valid_url, title, desc, img, None, Vec::new()).await
            {
                Ok(()) => {
                    quick_url.set(String::new());
                    toast_api.success(
                        "Link saved".to_string(),
                        ToastOptions::new().duration(Duration::from_secs(2)),
                    );
                    let _ = refresh_trigger.bump();
                }
                Err(err) => {
                    toast_api.error(
                        "Failed to save link".to_string(),
                        ToastOptions::new()
                            .description(err)
                            .duration(Duration::from_secs(3)),
                    );
                }
            }
            quick_saving.set(false);
        });
    };

    if !client_initialized {
        return rsx! { ClientInitializing {} };
    }

    let raw_items = items.read().clone();
    let total_non_archived = raw_items
        .iter()
        .filter(|e| !webbookmarks::is_archived(e))
        .count();
    let fav_count = raw_items
        .iter()
        .filter(|e| webbookmarks::is_favorite(e) && !webbookmarks::is_archived(e))
        .count();
    let archived_count = raw_items
        .iter()
        .filter(|e| webbookmarks::is_archived(e))
        .count();

    // Extract popular tag chips from loaded items.
    let top_tags: Vec<(String, usize)> = {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for ev in &raw_items {
            for t in webbookmarks::get_display_hashtags(ev) {
                let norm = t.trim().to_lowercase();
                if !norm.is_empty() {
                    *counts.entry(norm).or_insert(0) += 1;
                }
            }
        }
        let mut pairs: Vec<(String, usize)> = counts.into_iter().collect();
        pairs.sort_compact_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        pairs.truncate(18);
        pairs
    };

    let q_lower = search_query.read().trim().to_lowercase();
    let selected_tag = active_tag.read().clone();
    let cur_bucket = *bucket.read();
    let cur_sort = *sort_order.read();
    let apply_wot = cur_scope == WebBookmarksScope::Global && *wot_only.read();
    let wot_active = wot_store::is_wot_active();

    let mut filtered: Vec<Event> = raw_items
        .into_iter()
        .filter(|ev| {
            if cur_scope == WebBookmarksScope::MyLinks {
                match cur_bucket {
                    LibraryBucket::All => {
                        if webbookmarks::is_archived(ev) {
                            return false;
                        }
                    }
                    LibraryBucket::Favorites => {
                        if !webbookmarks::is_favorite(ev) || webbookmarks::is_archived(ev) {
                            return false;
                        }
                    }
                    LibraryBucket::Archived => {
                        if !webbookmarks::is_archived(ev) {
                            return false;
                        }
                    }
                }
            }
            if apply_wot && wot_active {
                let pk = ev.pubkey.to_hex();
                if !wot_store::is_known_or_trusted(&pk) {
                    return false;
                }
            }
            if let Some(ref tag_f) = selected_tag {
                let has_tag = webbookmarks::get_display_hashtags(ev)
                    .iter()
                    .any(|t| t.eq_ignore_ascii_case(tag_f));
                if !has_tag {
                    return false;
                }
            }
            if !q_lower.is_empty() {
                let url = webbookmarks::get_url(ev).unwrap_or_default().to_lowercase();
                let title = webbookmarks::get_title(ev).unwrap_or_default().to_lowercase();
                let desc = ev.content.to_lowercase();
                let tag_hit = webbookmarks::get_display_hashtags(ev)
                    .iter()
                    .any(|t| t.to_lowercase().contains(&q_lower));
                if !url.contains(&q_lower)
                    && !title.contains(&q_lower)
                    && !desc.contains(&q_lower)
                    && !tag_hit
                {
                    return false;
                }
            }
            true
        })
        .collect();

    match cur_sort {
        SortOrder::Newest => filtered.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at)),
        SortOrder::TitleAsc => filtered.sort_compact_by_key(|e| {
            webbookmarks::get_title(e)
                .or_else(|| webbookmarks::get_url(e))
                .unwrap_or_default()
                .to_lowercase()
        }),
        SortOrder::DomainAsc => filtered.sort_compact_by_key(|e| {
            webbookmarks::get_url(e)
                .map(|u| webbookmarks::get_domain(&u).to_lowercase())
                .unwrap_or_default()
        }),
    }

    let is_compact = *compact_list.read();
    let is_loading = *loading.read();

    rsx! {
        div { class: "min-h-screen",
            // Unified 52px frosted sticky header
            div { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "max-w-[1400px] mx-auto px-4",
                    div { class: "h-[52px] flex items-center justify-between gap-2",
                        div { class: "flex items-center gap-2.5 min-w-0",
                            MobileMenuAvatarTrigger {}
                            h1 { class: "text-lg font-bold tracking-tight truncate", "Web Bookmarks" }
                        }

                        // Segmented scope switch (My Links · Following · Global)
                        div { class: "hidden sm:inline-flex items-center p-0.5 rounded-full bg-muted/70 border border-border/60",
                            for (sc_val, label) in [
                                (WebBookmarksScope::MyLinks, "My Links"),
                                (WebBookmarksScope::Following, "Following"),
                                (WebBookmarksScope::Global, "Global"),
                            ] {
                                {
                                    let active = cur_scope == sc_val;
                                    rsx! {
                                        button {
                                            key: "sc-{label}",
                                            r#type: "button",
                                            class: if active {
                                                "px-3.5 py-1 rounded-full text-xs font-semibold bg-background text-foreground shadow-2xs transition cursor-pointer"
                                            } else {
                                                "px-3.5 py-1 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer"
                                            },
                                            onclick: move |_| {
                                                scope.set(sc_val);
                                                active_tag.set(None);
                                            },
                                            "{label}"
                                        }
                                    }
                                }
                            }
                        }

                        div { class: "flex items-center gap-1.5 shrink-0",
                            if cur_scope == WebBookmarksScope::Global {
                                WotTogglePill {
                                    active: *wot_only.read(),
                                    on_toggle: move |_| {
                                        let next = !*wot_only.peek();
                                        wot_only.set(next);
                                    },
                                }
                            }
                            button {
                                r#type: "button",
                                class: "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer disabled:opacity-50",
                                aria_label: "Refresh web bookmarks",
                                title: "Refresh",
                                disabled: is_loading,
                                onclick: move |_| trigger_refresh(),
                                RefreshIcon {
                                    class: if is_loading {
                                        "w-4 h-4 animate-spin".to_string()
                                    } else {
                                        "w-4 h-4".to_string()
                                    },
                                }
                            }
                            div { class: "lg:hidden",
                                PublishQueueIndicator {}
                            }
                        }
                    }

                    // Mobile scope switcher row
                    div { class: "sm:hidden pb-2.5 flex items-center justify-between gap-2",
                        div { class: "inline-flex items-center p-0.5 rounded-full bg-muted/70 border border-border/60 w-full",
                            for (sc_val, label) in [
                                (WebBookmarksScope::MyLinks, "My Links"),
                                (WebBookmarksScope::Following, "Following"),
                                (WebBookmarksScope::Global, "Global"),
                            ] {
                                {
                                    let active = cur_scope == sc_val;
                                    rsx! {
                                        button {
                                            key: "msc-{label}",
                                            r#type: "button",
                                            class: if active {
                                                "flex-1 py-1 rounded-full text-xs font-semibold bg-background text-foreground shadow-2xs transition cursor-pointer"
                                            } else {
                                                "flex-1 py-1 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer"
                                            },
                                            onclick: move |_| {
                                                scope.set(sc_val);
                                                active_tag.set(None);
                                            },
                                            "{label}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            div { class: "max-w-[1400px] mx-auto px-4 py-4 space-y-4",
                // Smart Quick-Save bar (signed in + My Links)
                if cur_scope == WebBookmarksScope::MyLinks && has_signer {
                    form {
                        class: "flex items-center gap-2 p-2 rounded-2xl bg-card border border-border/70 shadow-xs",
                        onsubmit: handle_quick_save,
                        div { class: "pl-2 text-blue-500 shrink-0",
                            LinkIcon { class: "w-4 h-4".to_string() }
                        }
                        input {
                            class: "flex-1 min-w-0 bg-transparent text-sm py-1.5 focus:outline-hidden placeholder:text-muted-foreground/70",
                            r#type: "url",
                            placeholder: "Paste a URL to quick-save with automatic title & preview...",
                            value: "{quick_url}",
                            oninput: move |e| quick_url.set(e.value()),
                        }
                        button {
                            r#type: "submit",
                            class: "px-4 py-1.5 rounded-xl bg-blue-500 hover:bg-blue-600 text-white text-xs font-semibold transition shrink-0 cursor-pointer disabled:opacity-50",
                            disabled: *quick_saving.read() || quick_url.read().trim().is_empty(),
                            if *quick_saving.read() { "Saving..." } else { "Save" }
                        }
                    }
                }

                // Auth prompt when signed out on My Links or Following
                if matches!(cur_scope, WebBookmarksScope::MyLinks | WebBookmarksScope::Following)
                    && (!is_authenticated || !has_signer)
                {
                    div { class: "flex flex-col items-center justify-center py-20 px-6 text-center space-y-4",
                        div { class: "w-14 h-14 rounded-full nb-orb-surface flex items-center justify-center text-blue-500",
                            LinkIcon { class: "w-7 h-7".to_string() }
                        }
                        div { class: "space-y-1.5 max-w-sm",
                            h2 { class: "text-lg font-semibold",
                                if cur_scope == WebBookmarksScope::MyLinks {
                                    "Sign in to save your web links"
                                } else {
                                    "Sign in to see links from people you follow"
                                }
                            }
                            p { class: "text-sm text-muted-foreground",
                                "NIP-B0 web bookmarks sync your curated articles, tools, and references across every Nostr client."
                            }
                        }
                        div { class: "flex items-center gap-2.5",
                            button {
                                r#type: "button",
                                class: "px-5 py-2.5 rounded-full bg-gradient-to-r from-blue-500 to-blue-600 text-white text-sm font-semibold shadow-sm shadow-blue-500/25 hover:opacity-95 transition cursor-pointer",
                                onclick: move |_| show_login_modal.set(true),
                                "Sign In"
                            }
                            button {
                                r#type: "button",
                                class: "px-4 py-2.5 rounded-full border border-border hover:bg-accent text-sm font-medium transition cursor-pointer",
                                onclick: move |_| scope.set(WebBookmarksScope::Global),
                                "Browse Global"
                            }
                        }
                    }
                } else {
                    // Library toolbar: Buckets + Search + Sort + Grid/List
                    div { class: "flex flex-col md:flex-row md:items-center justify-between gap-3",
                        div { class: "flex items-center gap-2 flex-wrap",
                            if cur_scope == WebBookmarksScope::MyLinks {
                                div { class: "inline-flex items-center p-0.5 rounded-full bg-muted/70 border border-border/60",
                                    for (b_val, label, count) in [
                                        (LibraryBucket::All, "All", total_non_archived),
                                        (LibraryBucket::Favorites, "Favorites", fav_count),
                                        (LibraryBucket::Archived, "Archived", archived_count),
                                    ] {
                                        {
                                            let active = cur_bucket == b_val;
                                            rsx! {
                                                button {
                                                    key: "bk-{label}",
                                                    r#type: "button",
                                                    class: if active {
                                                        "px-3 py-1 rounded-full text-xs font-semibold bg-background text-foreground shadow-2xs transition cursor-pointer inline-flex items-center gap-1"
                                                    } else {
                                                        "px-3 py-1 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer inline-flex items-center gap-1"
                                                    },
                                                    onclick: move |_| bucket.set(b_val),
                                                    if b_val == LibraryBucket::Favorites {
                                                        StarIcon { class: "w-3 h-3 text-amber-500".to_string() }
                                                    }
                                                    "{label}"
                                                    span { class: "text-[11px] text-muted-foreground tabular-nums", "{count}" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            Link {
                                to: Route::Bookmarks {},
                                class: "text-xs font-medium text-blue-500 hover:underline inline-flex items-center gap-1",
                                BookmarkIcon { class: "w-3.5 h-3.5".to_string() }
                                "Nostr Bookmarks"
                            }
                        }

                        div { class: "flex items-center gap-2 flex-wrap sm:flex-nowrap",
                            div { class: "relative flex-1 sm:w-56",
                                SearchIcon { class: "w-3.5 h-3.5 text-muted-foreground absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                                input {
                                    class: "w-full pl-8 pr-7 py-1.5 rounded-full bg-muted/60 border border-border/60 text-xs focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                    r#type: "search",
                                    placeholder: "Filter links, domains, tags...",
                                    value: "{search_query}",
                                    oninput: move |e| search_query.set(e.value()),
                                }
                                if !search_query.read().is_empty() {
                                    button {
                                        r#type: "button",
                                        class: "absolute right-2 top-1/2 -translate-y-1/2 text-muted-foreground hover:text-foreground cursor-pointer",
                                        onclick: move |_| search_query.set(String::new()),
                                        XIcon { class: "w-3.5 h-3.5".to_string() }
                                    }
                                }
                            }

                            select {
                                class: "px-3 py-1.5 rounded-full bg-muted/60 border border-border/60 text-xs font-medium text-foreground focus:outline-hidden cursor-pointer",
                                value: match cur_sort {
                                    SortOrder::Newest => "newest",
                                    SortOrder::TitleAsc => "title",
                                    SortOrder::DomainAsc => "domain",
                                },
                                onchange: move |e| {
                                    sort_order.set(match e.value().as_str() {
                                        "title" => SortOrder::TitleAsc,
                                        "domain" => SortOrder::DomainAsc,
                                        _ => SortOrder::Newest,
                                    });
                                },
                                option { value: "newest", "Newest" }
                                option { value: "title", "Title A–Z" }
                                option { value: "domain", "Domain" }
                            }

                            div { class: "inline-flex items-center p-0.5 rounded-full bg-muted/70 border border-border/60 shrink-0",
                                button {
                                    r#type: "button",
                                    class: if !is_compact {
                                        "p-1.5 rounded-full bg-background text-foreground shadow-2xs transition cursor-pointer"
                                    } else {
                                        "p-1.5 rounded-full text-muted-foreground hover:text-foreground transition cursor-pointer"
                                    },
                                    title: "Grid view",
                                    aria_label: "Grid view",
                                    onclick: move |_| compact_list.set(false),
                                    GridIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                                button {
                                    r#type: "button",
                                    class: if is_compact {
                                        "p-1.5 rounded-full bg-background text-foreground shadow-2xs transition cursor-pointer"
                                    } else {
                                        "p-1.5 rounded-full text-muted-foreground hover:text-foreground transition cursor-pointer"
                                    },
                                    title: "Compact list view",
                                    aria_label: "Compact list view",
                                    onclick: move |_| compact_list.set(true),
                                    ListIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                        }
                    }

                    // Clickable horizontal Tag Chips rail
                    if !top_tags.is_empty() || selected_tag.is_some() {
                        div { class: "flex items-center gap-1.5 overflow-x-auto scrollbar-hide pb-0.5",
                            if let Some(ref active) = selected_tag {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full bg-blue-500 text-white text-xs font-semibold whitespace-nowrap shrink-0 cursor-pointer",
                                    onclick: move |_| active_tag.set(None),
                                    "#{active}"
                                    XIcon { class: "w-3 h-3".to_string() }
                                }
                            }
                            for (tag, count) in top_tags {
                                if selected_tag.as_deref() != Some(tag.as_str()) {
                                    {
                                        let t = tag.clone();
                                        rsx! {
                                            button {
                                                key: "chip-{tag}",
                                                r#type: "button",
                                                class: "px-2.5 py-1 rounded-full bg-muted/60 hover:bg-accent text-muted-foreground hover:text-foreground text-xs font-medium whitespace-nowrap shrink-0 transition cursor-pointer",
                                                onclick: move |_| active_tag.set(Some(t.clone())),
                                                "#{tag} "
                                                span { class: "opacity-60 text-[10px]", "{count}" }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if let Some(err) = error.read().as_ref() {
                        div { class: "flex flex-col items-center justify-center py-16 text-center space-y-3",
                            div { class: "w-12 h-12 rounded-full nb-orb-surface flex items-center justify-center text-destructive",
                                AlertTriangleIcon { class: "w-6 h-6".to_string() }
                            }
                            p { class: "text-sm font-semibold", "Failed to load web bookmarks" }
                            p { class: "text-xs text-muted-foreground max-w-sm", "{err}" }
                            button {
                                r#type: "button",
                                class: "px-4 py-2 rounded-full bg-blue-500 text-white text-xs font-semibold hover:bg-blue-600 transition cursor-pointer",
                                onclick: move |_| trigger_refresh(),
                                "Try Again"
                            }
                        }
                    } else if is_loading && items.read().is_empty() {
                        div {
                            class: if is_compact {
                                "space-y-2.5"
                            } else {
                                "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4"
                            },
                            for i in 0..6 {
                                WebBookmarkCardSkeleton {
                                    key: "wbm-skel-{i}",
                                    compact_list: is_compact,
                                }
                            }
                        }
                    } else if filtered.is_empty() {
                        div { class: "flex flex-col items-center justify-center py-16 px-6 text-center space-y-3",
                            div { class: "w-14 h-14 rounded-full nb-orb-surface flex items-center justify-center text-blue-500",
                                LinkIcon { class: "w-7 h-7".to_string() }
                            }
                            h3 { class: "text-base font-semibold",
                                if apply_wot {
                                    "No web bookmarks from your Web of Trust"
                                } else if !q_lower.is_empty() || selected_tag.is_some() {
                                    "No web bookmarks match your filter"
                                } else if cur_scope == WebBookmarksScope::MyLinks && cur_bucket == LibraryBucket::Archived {
                                    "No archived web bookmarks"
                                } else if cur_scope == WebBookmarksScope::MyLinks && cur_bucket == LibraryBucket::Favorites {
                                    "No favorite web bookmarks yet"
                                } else {
                                    "No web bookmarks yet"
                                }
                            }
                            p { class: "text-sm text-muted-foreground max-w-sm",
                                if apply_wot {
                                    "No links in this page matched your trust network."
                                } else if cur_scope == WebBookmarksScope::MyLinks {
                                    "Paste any URL above or click Add Link to build your decentralized web library."
                                } else {
                                    "Links shared via NIP-B0 (kind 39701) will appear here."
                                }
                            }
                            div { class: "flex items-center gap-2",
                                if apply_wot {
                                    button {
                                        r#type: "button",
                                        class: "px-4 py-2 rounded-full bg-blue-500 text-white text-xs font-semibold hover:bg-blue-600 transition cursor-pointer",
                                        onclick: move |_| wot_only.set(false),
                                        "Show all web bookmarks"
                                    }
                                }
                                if !q_lower.is_empty() || selected_tag.is_some() {
                                    button {
                                        r#type: "button",
                                        class: "px-4 py-2 rounded-full bg-muted hover:bg-accent text-xs font-semibold transition cursor-pointer",
                                        onclick: move |_| {
                                            search_query.set(String::new());
                                            active_tag.set(None);
                                        },
                                        "Clear Filters"
                                    }
                                }
                            }
                        }
                    } else {
                        div {
                            class: if is_compact {
                                "space-y-2.5"
                            } else {
                                "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-4"
                            },
                            for ev in filtered {
                                WebBookmarkCard {
                                    key: "{ev.id.to_hex()}",
                                    event: ev,
                                    compact_list: is_compact,
                                    show_wot_cue: cur_scope == WebBookmarksScope::Global,
                                    show_report_banner: cur_scope == WebBookmarksScope::Global,
                                    on_edit: Some(EventHandler::new(move |e: Event| {
                                        editing_event.set(Some(e));
                                    })),
                                    on_deleted: Some(EventHandler::new(move |deleted_id: String| {
                                        let mut next = items.peek().clone();
                                        next.retain(|x| x.id.to_hex() != deleted_id);
                                        items.set(next);
                                    })),
                                    on_changed: Some(EventHandler::new(move |_| {
                                        let _ = refresh_trigger.bump();
                                    })),
                                    on_tag_click: Some(EventHandler::new(move |tag: String| {
                                        active_tag.set(Some(tag.to_lowercase()));
                                    })),
                                }
                            }
                        }

                        if *has_more.read() {
                            div { class: "pt-4 flex justify-center",
                                button {
                                    r#type: "button",
                                    class: "px-5 py-2 rounded-full bg-muted hover:bg-accent text-sm font-medium transition cursor-pointer disabled:opacity-50",
                                    disabled: *loading_more.read(),
                                    onclick: move |_| load_more_action.call(()),
                                    if *loading_more.read() {
                                        "Loading more..."
                                    } else {
                                        "Load More"
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if *show_add_modal.read() {
                WebBookmarkModal {
                    mode: BookmarkModalMode::Add,
                    on_close: move |_| show_add_modal.set(false),
                    on_success: move |_| {
                        show_add_modal.set(false);
                        trigger_refresh();
                    },
                }
            }
            if let Some((u, t, d)) = prefilled_add_modal.read().clone() {
                WebBookmarkModal {
                    mode: BookmarkModalMode::AddPrefilled {
                        url: u,
                        title: t,
                        description: d,
                    },
                    on_close: move |_| prefilled_add_modal.set(None),
                    on_success: move |_| {
                        prefilled_add_modal.set(None);
                        trigger_refresh();
                    },
                }
            }
            if let Some(edit_ev) = editing_event.read().clone() {
                WebBookmarkModal {
                    mode: BookmarkModalMode::Edit(edit_ev),
                    on_close: move |_| editing_event.set(None),
                    on_success: move |_| {
                        editing_event.set(None);
                        trigger_refresh();
                    },
                }
            }
            if *show_login_modal.read() {
                LoginModal {
                    on_close: move |_| show_login_modal.set(false),
                }
            }
        }
    }
}
