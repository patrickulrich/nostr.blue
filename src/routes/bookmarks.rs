//! Bookmarks hub (`/bookmarks`, `Section::Bookmarks`, `600px` column).
//!
//! Covers NIP-51 `kind 10003` (Saved: All / Public / Private with atomic
//! Public↔Private moves, multi-kind card dispatch, fixed pre-filter cursor
//! pagination, and deleted/missing cleanup) and `kind 30003` (Collections /
//! Bookmark Sets).
use crate::components::icons::{
    AlertTriangleIcon, BookmarkIcon, CheckIcon, EditIcon, ListIcon, LockIcon, PlusIcon,
    RefreshIcon, SearchIcon, TrashIcon, XIcon,
};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::{
    classify_bookmark_event, BookmarkCategory, BookmarkItemCard, ClientInitializing, ConfirmModal,
    LoadMoreNotice, LoginModal, Modal, NoteCardSkeleton, PublishQueueIndicator, Sheet,
    SheetContent, SheetDescription, SheetSide, SheetTitle,
};
use crate::hooks::{use_mute_block_cache, use_stale_guard};
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::routes::Route;
use crate::stores::bookmarks::{self, BookmarkSetSummary, BookmarkVisibilityFilter};
use crate::stores::{auth_store, nostr_client, relay};
use crate::utils::slugify;
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use nostr_sdk::prelude::Event;
use std::collections::HashSet;
use std::time::Duration;

const BATCH_SIZE: usize = 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BookmarksTab {
    Saved,
    Collections,
}

#[component]
pub fn Bookmarks() -> Element {
    let toast = consume_toast();
    let mut active_tab = use_signal(|| BookmarksTab::Saved);
    let mut visibility_filter = use_signal(|| BookmarkVisibilityFilter::All);
    let mut category_filter = use_signal(|| BookmarkCategory::All);
    let mut search_open = use_signal(|| false);
    let mut search_query = use_signal(String::new);

    // Saved (`kind 10003`) state
    let mut resolved_items = use_signal(Vec::<(String, Event)>::new);
    let mut missing_refs = use_signal(Vec::<String>::new);
    let mut next_cursor = use_signal(|| 0usize);
    let mut has_more = use_signal(|| false);
    let mut loading_saved = use_signal(|| false);
    let mut loading_more = use_signal(|| false);
    let mut saved_error = use_signal(|| None::<String>);
    let mut load_more_error = use_signal(|| None::<String>);
    let mut show_cleanup_sheet = use_signal(|| false);
    let mut cleaning_missing = use_signal(|| false);
    let refresh_trigger = use_stale_guard();
    let saved_guard = use_stale_guard();

    // Collections (`kind 30003`) state
    let mut collections = use_signal(Vec::<BookmarkSetSummary>::new);
    let mut loading_collections = use_signal(|| false);
    let mut collections_loaded = use_signal(|| false);
    let mut collections_error = use_signal(|| None::<String>);
    let collections_guard = use_stale_guard();

    // Collection editor modal (New / Edit)
    let mut show_collection_modal = use_signal(|| false);
    let mut editing_d_tag = use_signal(|| None::<String>);
    let mut col_title = use_signal(String::new);
    let mut col_desc = use_signal(String::new);
    let mut col_image = use_signal(String::new);
    let mut saving_collection = use_signal(|| false);
    let mut col_modal_error = use_signal(|| None::<String>);

    // Delete collection confirm
    let mut deleting_collection = use_signal(|| None::<BookmarkSetSummary>);

    // "Add to Collection" sheet
    let mut add_to_col_ref = use_signal(|| None::<String>);
    let mut add_to_col_private = use_signal(|| false);
    let mut adding_to_d_tag = use_signal(|| None::<String>);
    let mut show_login_modal = use_signal(|| false);

    let (cached_muted_posts, cached_blocked_users, cached_muted_words) = use_mute_block_cache();
    let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let is_authenticated = auth_store::AUTH_STATE.read().is_authenticated;
    let relays_applied = *relay::USER_RELAYS_APPLIED.read();
    let (total_count, public_count, private_count) = bookmarks::bookmark_visibility_counts_tracked();

    // Load initial Saved (`kind 10003`) bookmarks gated on CLIENT_INITIALIZED + HAS_SIGNER + USER_RELAYS_APPLIED.
    use_effect(move || {
        let _ = refresh_trigger.track();
        let vis = *visibility_filter.read();
        let init = *nostr_client::CLIENT_INITIALIZED.read();
        let signer_ready = *nostr_client::HAS_SIGNER.read();
        let relays_ready = *relay::USER_RELAYS_APPLIED.read();
        if !init || !signer_ready {
            return;
        }
        let stamp = saved_guard.bump();
        loading_saved.set(true);
        saved_error.set(None);
        load_more_error.set(None);
        spawn(async move {
            if !relays_ready {
                let _ = relay::wait_for_user_relays(Duration::from_secs(4), "bookmarks").await;
                if saved_guard.is_stale(stamp) {
                    return;
                }
            }
            if let Err(e) = bookmarks::init_bookmarks().await {
                log::warn!("Bookmarks sync error: {e}");
            }
            if saved_guard.is_stale(stamp) {
                return;
            }
            match bookmarks::fetch_bookmarked_events_page(0, BATCH_SIZE, vis).await {
                Ok(page) => {
                    if saved_guard.is_stale(stamp) {
                        return;
                    }
                    resolved_items.set(page.events);
                    missing_refs.set(page.missing_refs);
                    next_cursor.set(page.next_cursor);
                    has_more.set(page.has_more);
                    loading_saved.set(false);
                }
                Err(e) => {
                    if saved_guard.is_stale(stamp) {
                        return;
                    }
                    saved_error.set(Some(e));
                    loading_saved.set(false);
                }
            }
        });
    });

    // Load Collections (`kind 30003`) lazily when Collections tab or "Add to Collection" opens.
    use_effect(move || {
        let _ = refresh_trigger.track();
        let tab = *active_tab.read();
        let picker_open = add_to_col_ref.read().is_some();
        let init = *nostr_client::CLIENT_INITIALIZED.read();
        let signer_ready = *nostr_client::HAS_SIGNER.read();
        if !init || !signer_ready {
            return;
        }
        if tab != BookmarksTab::Collections && !picker_open {
            return;
        }
        let stamp = collections_guard.bump();
        loading_collections.set(true);
        collections_error.set(None);
        spawn(async move {
            match bookmarks::fetch_user_bookmark_sets().await {
                Ok(sets) => {
                    if !collections_guard.is_stale(stamp) {
                        collections.set(sets);
                        collections_loaded.set(true);
                        loading_collections.set(false);
                    }
                }
                Err(e) => {
                    if !collections_guard.is_stale(stamp) {
                        collections_error.set(Some(e));
                        loading_collections.set(false);
                    }
                }
            }
        });
    });

    let load_more_action = use_callback(move |_: ()| {
        if *loading_more.peek() || !*has_more.peek() {
            return;
        }
        let cursor = *next_cursor.peek();
        let vis = *visibility_filter.peek();
        let stamp = saved_guard.current();
        loading_more.set(true);
        load_more_error.set(None);
        spawn(async move {
            match bookmarks::fetch_bookmarked_events_page(cursor, BATCH_SIZE, vis).await {
                Ok(page) => {
                    if saved_guard.is_stale(stamp) {
                        return;
                    }
                    let mut current = resolved_items.peek().clone();
                    let existing_refs: HashSet<String> =
                        current.iter().map(|(r, _)| r.clone()).collect();
                    for item in page.events {
                        if !existing_refs.contains(&item.0) {
                            current.push(item);
                        }
                    }
                    resolved_items.set(current);
                    if !page.missing_refs.is_empty() {
                        let mut cur_missing = missing_refs.peek().clone();
                        for m in page.missing_refs {
                            if !cur_missing.contains(&m) {
                                cur_missing.push(m);
                            }
                        }
                        missing_refs.set(cur_missing);
                    }
                    next_cursor.set(page.next_cursor);
                    has_more.set(page.has_more);
                    loading_more.set(false);
                }
                Err(e) => {
                    if !saved_guard.is_stale(stamp) {
                        load_more_error.set(Some(e));
                        loading_more.set(false);
                    }
                }
            }
        });
    });

    let handle_toggle_visibility = use_callback(move |(reference, to_private): (String, bool)| {
        let toast_api = toast;
        spawn(async move {
            match bookmarks::move_bookmark_visibility(reference.clone(), to_private).await {
                Ok(()) => {
                    let msg = if to_private {
                        "Moved to Private bookmarks"
                    } else {
                        "Moved to Public bookmarks"
                    };
                    toast_api.success(
                        msg.to_string(),
                        ToastOptions::new().duration(Duration::from_secs(2)),
                    );
                }
                Err(e) => {
                    toast_api.error(
                        "Could not update bookmark visibility".to_string(),
                        ToastOptions::new()
                            .description(e)
                            .duration(Duration::from_secs(3)),
                    );
                }
            }
        });
    });

    let handle_remove_bookmark = use_callback(move |reference: String| {
        let was_private = bookmarks::is_privately_bookmarked_peek(&reference);
        let toast_api = toast;
        spawn(async move {
            match bookmarks::unbookmark_event(reference.clone()).await {
                Ok(()) => {
                    toast_api.success(
                        "Removed from bookmarks".to_string(),
                        ToastOptions::new()
                            .description(if was_private {
                                "Cleared from your encrypted private bookmarks"
                            } else {
                                "Cleared from your public bookmarks"
                            })
                            .duration(Duration::from_secs(3)),
                    );
                }
                Err(e) => {
                    toast_api.error(
                        "Failed to remove bookmark".to_string(),
                        ToastOptions::new()
                            .description(e)
                            .duration(Duration::from_secs(3)),
                    );
                }
            }
        });
    });

    let mut open_new_collection_modal = move || {
        editing_d_tag.set(None);
        col_title.set(String::new());
        col_desc.set(String::new());
        col_image.set(String::new());
        col_modal_error.set(None);
        show_collection_modal.set(true);
    };

    let trigger_refresh = move || {
        let _ = refresh_trigger.bump();
    };

    if !client_initialized {
        return rsx! { ClientInitializing {} };
    }

    // Reactive filtering of Saved items against live `bookmarks::is_bookmarked`,
    // visibility filter, category filter, and search query.
    let q_lower = search_query.read().trim().to_lowercase();
    let vis_now = *visibility_filter.read();
    let cat_now = *category_filter.read();
    let visible_saved: Vec<(String, Event, bool)> = resolved_items
        .read()
        .iter()
        .filter_map(|(reference, ev)| {
            if !bookmarks::is_bookmarked(reference) {
                return None;
            }
            let is_priv = bookmarks::is_privately_bookmarked(reference);
            match vis_now {
                BookmarkVisibilityFilter::All => {}
                BookmarkVisibilityFilter::Public if is_priv => return None,
                BookmarkVisibilityFilter::Private if !is_priv => return None,
                _ => {}
            }
            if cat_now != BookmarkCategory::All && classify_bookmark_event(ev) != cat_now {
                return None;
            }
            if !q_lower.is_empty() {
                let title_match = crate::utils::event::tag_value(ev, "title")
                    .map(|t| t.to_lowercase().contains(&q_lower))
                    .unwrap_or(false);
                let content_match = ev.content.to_lowercase().contains(&q_lower);
                if !title_match && !content_match {
                    return None;
                }
            }
            Some((reference.clone(), ev.clone(), is_priv))
        })
        .collect();

    let missing_list = missing_refs.read().clone();
    let tab_now = *active_tab.read();
    let is_refreshing = *loading_saved.read() || *loading_collections.read();
    let _ = relays_applied;

    rsx! {
        div { class: "min-h-screen",
            // Unified 52px frosted sticky header
            div { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "h-[52px] px-4 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2.5 min-w-0",
                        MobileMenuAvatarTrigger {}
                        h1 { class: "text-lg font-bold tracking-tight truncate", "Bookmarks" }
                        if has_signer && total_count > 0 {
                            span { class: "px-2 py-0.5 rounded-full text-xs font-medium bg-muted text-muted-foreground tabular-nums",
                                "{total_count}"
                            }
                        }
                    }
                    div { class: "flex items-center gap-1.5 shrink-0",
                        if has_signer {
                            button {
                                r#type: "button",
                                class: if *search_open.read() {
                                    "p-2 rounded-full bg-blue-500/12 text-blue-500 transition cursor-pointer"
                                } else {
                                    "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                                },
                                aria_label: "Search bookmarks",
                                title: "Search bookmarks",
                                onclick: move |_| {
                                    let next = !*search_open.peek();
                                    search_open.set(next);
                                    if !next {
                                        search_query.set(String::new());
                                    }
                                },
                                SearchIcon { class: "w-4 h-4".to_string() }
                            }
                            button {
                                r#type: "button",
                                class: "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer disabled:opacity-50",
                                aria_label: "Refresh bookmarks",
                                title: "Refresh bookmarks",
                                disabled: is_refreshing,
                                onclick: move |_| trigger_refresh(),
                                RefreshIcon {
                                    class: if is_refreshing {
                                        "w-4 h-4 animate-spin".to_string()
                                    } else {
                                        "w-4 h-4".to_string()
                                    },
                                }
                            }
                        }
                        div { class: "lg:hidden",
                            PublishQueueIndicator {}
                        }
                    }
                }

                if has_signer && *search_open.read() {
                    div { class: "px-4 pb-2.5",
                        div { class: "relative",
                            SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                            input {
                                class: "w-full pl-9 pr-8 py-1.5 rounded-full bg-muted/70 border border-border/60 text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                r#type: "search",
                                placeholder: if tab_now == BookmarksTab::Saved { "Filter saved bookmarks..." } else { "Filter collections..." },
                                value: "{search_query}",
                                oninput: move |e| search_query.set(e.value()),
                            }
                            if !search_query.read().is_empty() {
                                button {
                                    r#type: "button",
                                    class: "absolute right-2.5 top-1/2 -translate-y-1/2 p-0.5 rounded-full text-muted-foreground hover:text-foreground cursor-pointer",
                                    aria_label: "Clear search",
                                    onclick: move |_| search_query.set(String::new()),
                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                        }
                    }
                }

                if has_signer {
                    // Underline top tabs: Saved vs Collections
                    div { class: "flex border-t border-border/50 px-2",
                        button {
                            r#type: "button",
                            class: if tab_now == BookmarksTab::Saved {
                                "flex-1 py-2.5 text-sm font-semibold text-foreground border-b-2 border-blue-500 transition cursor-pointer flex items-center justify-center gap-1.5"
                            } else {
                                "flex-1 py-2.5 text-sm font-medium text-muted-foreground hover:text-foreground border-b-2 border-transparent transition cursor-pointer flex items-center justify-center gap-1.5"
                            },
                            onclick: move |_| active_tab.set(BookmarksTab::Saved),
                            BookmarkIcon { class: "w-4 h-4".to_string() }
                            "Saved"
                        }
                        button {
                            r#type: "button",
                            class: if tab_now == BookmarksTab::Collections {
                                "flex-1 py-2.5 text-sm font-semibold text-foreground border-b-2 border-blue-500 transition cursor-pointer flex items-center justify-center gap-1.5"
                            } else {
                                "flex-1 py-2.5 text-sm font-medium text-muted-foreground hover:text-foreground border-b-2 border-transparent transition cursor-pointer flex items-center justify-center gap-1.5"
                            },
                            onclick: move |_| active_tab.set(BookmarksTab::Collections),
                            ListIcon { class: "w-4 h-4".to_string() }
                            "Collections"
                            if *collections_loaded.read() && !collections.read().is_empty() {
                                span { class: "text-[11px] px-1.5 py-0.5 rounded-full bg-muted text-muted-foreground tabular-nums",
                                    "{collections.read().len()}"
                                }
                            }
                        }
                    }
                }
            }

            if !is_authenticated || !has_signer {
                div { class: "flex flex-col items-center justify-center py-20 px-6 text-center space-y-4",
                    div { class: "w-14 h-14 rounded-full nb-orb-surface flex items-center justify-center text-blue-500",
                        BookmarkIcon { class: "w-7 h-7".to_string() }
                    }
                    div { class: "space-y-1.5 max-w-sm",
                        h2 { class: "text-lg font-semibold text-foreground", "Sign in to view your bookmarks" }
                        p { class: "text-sm text-muted-foreground",
                            "Save notes, articles, polls, and media publicly or encrypted with NIP-44, and organize them into NIP-51 collections."
                        }
                    }
                    button {
                        r#type: "button",
                        class: "px-5 py-2.5 rounded-full bg-gradient-to-r from-blue-500 to-blue-600 text-white text-sm font-semibold shadow-sm shadow-blue-500/25 hover:opacity-95 transition cursor-pointer",
                        onclick: move |_| show_login_modal.set(true),
                        "Sign In"
                    }
                }
            } else if tab_now == BookmarksTab::Saved {
                // Visibility & Content-Type Filter Bar
                div { class: "px-4 py-2.5 border-b border-border/60 space-y-2 bg-card/30",
                    div { class: "flex items-center justify-between gap-2 flex-wrap",
                        div { class: "inline-flex items-center p-0.5 rounded-full bg-muted/70 border border-border/60",
                            for (filter_val, label, count) in [
                                (BookmarkVisibilityFilter::All, "All", total_count),
                                (BookmarkVisibilityFilter::Public, "Public", public_count),
                                (BookmarkVisibilityFilter::Private, "Private", private_count),
                            ] {
                                {
                                    let active = vis_now == filter_val;
                                    rsx! {
                                        button {
                                            key: "{label}",
                                            r#type: "button",
                                            class: if active {
                                                "px-3 py-1 rounded-full text-xs font-semibold bg-background text-foreground shadow-2xs transition cursor-pointer inline-flex items-center gap-1"
                                            } else {
                                                "px-3 py-1 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer inline-flex items-center gap-1"
                                            },
                                            onclick: move |_| visibility_filter.set(filter_val),
                                            if filter_val == BookmarkVisibilityFilter::Private {
                                                LockIcon { class: "w-3 h-3 text-amber-500".to_string() }
                                            }
                                            "{label}"
                                            span { class: "text-[11px] text-muted-foreground tabular-nums", "{count}" }
                                        }
                                    }
                                }
                            }
                        }
                        Link {
                            to: Route::WebBookmarks {},
                            class: "text-xs font-medium text-blue-500 hover:underline",
                            "Web Links →"
                        }
                    }
                    // Content-type pills
                    div { class: "flex items-center gap-1.5 overflow-x-auto scrollbar-hide pb-0.5",
                        for cat in BookmarkCategory::ALL_FILTERS.iter().copied() {
                            {
                                let active = cat_now == cat;
                                rsx! {
                                    button {
                                        key: "{cat.label()}",
                                        r#type: "button",
                                        class: if active {
                                            "px-3 py-1 rounded-full text-xs font-semibold bg-blue-500/12 text-blue-500 whitespace-nowrap transition cursor-pointer"
                                        } else {
                                            "px-3 py-1 rounded-full text-xs font-medium bg-muted/60 text-muted-foreground hover:text-foreground whitespace-nowrap transition cursor-pointer"
                                        },
                                        onclick: move |_| category_filter.set(cat),
                                        "{cat.label()}"
                                    }
                                }
                            }
                        }
                    }
                }

                // Deleted / Missing Items Cleanup Banner
                if !missing_list.is_empty() {
                    div { class: "mx-4 mt-3 px-3.5 py-2.5 rounded-xl bg-amber-500/10 border border-amber-500/25 flex items-center justify-between gap-3",
                        div { class: "flex items-center gap-2.5 min-w-0",
                            AlertTriangleIcon { class: "w-4 h-4 text-amber-500 shrink-0".to_string() }
                            p { class: "text-xs text-foreground",
                                "{missing_list.len()} saved item(s) could not be found on relays."
                            }
                        }
                        button {
                            r#type: "button",
                            class: "px-2.5 py-1 rounded-lg bg-amber-500/15 hover:bg-amber-500/25 text-amber-700 dark:text-amber-300 text-xs font-semibold shrink-0 transition cursor-pointer",
                            onclick: move |_| show_cleanup_sheet.set(true),
                            "Review & Clean Up"
                        }
                    }
                }

                if let Some(err) = saved_error.read().as_ref() {
                    div { class: "flex flex-col items-center justify-center py-16 px-6 text-center space-y-3",
                        div { class: "w-12 h-12 rounded-full nb-orb-surface flex items-center justify-center text-destructive",
                            AlertTriangleIcon { class: "w-6 h-6".to_string() }
                        }
                        p { class: "text-sm font-semibold text-foreground", "Could not load bookmarks" }
                        p { class: "text-xs text-muted-foreground max-w-sm", "{err}" }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 rounded-full bg-blue-500 text-white text-xs font-semibold hover:bg-blue-600 transition cursor-pointer",
                            onclick: move |_| trigger_refresh(),
                            "Try Again"
                        }
                    }
                } else if *loading_saved.read() && resolved_items.read().is_empty() {
                    div { class: "divide-y divide-border/70",
                        for i in 0..4 {
                            NoteCardSkeleton { key: "bm-skel-{i}" }
                        }
                    }
                } else if visible_saved.is_empty() {
                    div { class: "flex flex-col items-center justify-center py-20 px-6 text-center space-y-3",
                        div { class: "w-14 h-14 rounded-full nb-orb-surface flex items-center justify-center text-blue-500",
                            if vis_now == BookmarkVisibilityFilter::Private {
                                LockIcon { class: "w-7 h-7".to_string() }
                            } else {
                                BookmarkIcon { class: "w-7 h-7".to_string() }
                            }
                        }
                        h3 { class: "text-base font-semibold text-foreground",
                            if !q_lower.is_empty() || cat_now != BookmarkCategory::All {
                                "No bookmarks match your filters"
                            } else if vis_now == BookmarkVisibilityFilter::Private {
                                "No private bookmarks yet"
                            } else if vis_now == BookmarkVisibilityFilter::Public {
                                "No public bookmarks yet"
                            } else {
                                "No saved bookmarks yet"
                            }
                        }
                        p { class: "text-sm text-muted-foreground max-w-sm",
                            if !q_lower.is_empty() || cat_now != BookmarkCategory::All {
                                "Try clearing your search or switching back to All categories."
                            } else {
                                "Tap the bookmark icon on any note, article, poll, photo, or voice clip to save it here."
                            }
                        }
                        if !q_lower.is_empty() || cat_now != BookmarkCategory::All {
                            button {
                                r#type: "button",
                                class: "px-4 py-1.5 rounded-full bg-muted hover:bg-accent text-xs font-semibold transition cursor-pointer",
                                onclick: move |_| {
                                    search_query.set(String::new());
                                    category_filter.set(BookmarkCategory::All);
                                },
                                "Reset Filters"
                            }
                        }
                    }
                } else {
                    div {
                        for (reference, ev, is_priv) in visible_saved {
                            BookmarkItemCard {
                                key: "{reference}",
                                event: ev,
                                reference,
                                is_private: is_priv,
                                show_controls: true,
                                on_toggle_visibility: Some(handle_toggle_visibility),
                                on_add_to_collection: Some(EventHandler::new(move |r: String| {
                                    add_to_col_private.set(false);
                                    add_to_col_ref.set(Some(r));
                                })),
                                on_remove: Some(handle_remove_bookmark),
                                cached_muted_posts: cached_muted_posts.read().clone(),
                                cached_blocked_users: cached_blocked_users.read().clone(),
                                cached_muted_words: cached_muted_words.read().clone(),
                            }
                        }
                    }

                    if load_more_error.read().is_some() {
                        LoadMoreNotice {
                            on_retry: move |_| load_more_action.call(()),
                        }
                    } else if *has_more.read() {
                        div { class: "p-4 flex justify-center",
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
            } else {
                // Collections (`kind 30003`) tab
                div { class: "p-4 space-y-4",
                    div { class: "flex items-center justify-between gap-3",
                        p { class: "text-xs text-muted-foreground",
                            "NIP-51 Kind 30003 Bookmark Sets · Curate shareable or private topic folders."
                        }
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-full bg-gradient-to-r from-blue-500 to-blue-600 text-white text-xs font-semibold shadow-sm shadow-blue-500/25 hover:opacity-95 transition shrink-0 cursor-pointer",
                            onclick: move |_| open_new_collection_modal(),
                            PlusIcon { class: "w-3.5 h-3.5".to_string() }
                            "New Collection"
                        }
                    }

                    if let Some(err) = collections_error.read().as_ref() {
                        div { class: "p-4 rounded-xl bg-destructive/10 border border-destructive/20 text-sm text-destructive flex items-center justify-between gap-2",
                            span { "{err}" }
                            button {
                                r#type: "button",
                                class: "px-3 py-1 rounded-lg bg-destructive text-destructive-foreground text-xs font-semibold cursor-pointer",
                                onclick: move |_| trigger_refresh(),
                                "Retry"
                            }
                        }
                    } else if *loading_collections.read() && !*collections_loaded.read() {
                        div { class: "space-y-3",
                            for i in 0..3 {
                                div {
                                    key: "col-skel-{i}",
                                    class: "h-24 rounded-2xl bg-card border border-border/60 animate-pulse",
                                }
                            }
                        }
                    } else {
                        {
                            let filtered_sets: Vec<BookmarkSetSummary> = collections
                                .read()
                                .iter()
                                .filter(|s| {
                                    if q_lower.is_empty() {
                                        return true;
                                    }
                                    s.title.to_lowercase().contains(&q_lower)
                                        || s.description
                                            .as_deref()
                                            .map(|d| d.to_lowercase().contains(&q_lower))
                                            .unwrap_or(false)
                                        || s.d_tag.to_lowercase().contains(&q_lower)
                                })
                                .cloned()
                                .collect();
                            if filtered_sets.is_empty() {
                                rsx! {
                                    div { class: "flex flex-col items-center justify-center py-16 px-4 text-center space-y-3",
                                        div { class: "w-14 h-14 rounded-full nb-orb-surface flex items-center justify-center text-blue-500",
                                            ListIcon { class: "w-7 h-7".to_string() }
                                        }
                                        h3 { class: "text-base font-semibold text-foreground",
                                            if q_lower.is_empty() { "No bookmark collections yet" } else { "No matching collections" }
                                        }
                                        p { class: "text-sm text-muted-foreground max-w-sm",
                                            "Group saved notes, articles, and media into named collections you can share or keep encrypted."
                                        }
                                        if q_lower.is_empty() {
                                            button {
                                                r#type: "button",
                                                class: "px-4 py-2 rounded-full bg-blue-500 text-white text-xs font-semibold hover:bg-blue-600 transition cursor-pointer",
                                                onclick: move |_| open_new_collection_modal(),
                                                "Create Your First Collection"
                                            }
                                        }
                                    }
                                }
                            } else {
                                rsx! {
                                    div { class: "space-y-3",
                                        for set in filtered_sets {
                                            {
                                                let set_edit = set.clone();
                                                let set_del = set.clone();
                                                let naddr = set.naddr.clone();
                                                let pub_n = set.public_refs.len();
                                                let priv_n = set.private_refs.len();
                                                rsx! {
                                                    div {
                                                        key: "{set.coordinate}",
                                                        class: "rounded-2xl bg-card border border-border/60 shadow-xs hover:border-blue-500/40 transition overflow-hidden flex items-stretch",
                                                        Link {
                                                            to: Route::AddressViewer { address: naddr },
                                                            class: "flex items-center gap-3.5 p-3.5 flex-1 min-w-0",
                                                            div { class: "w-14 h-14 rounded-xl bg-muted/80 overflow-hidden shrink-0 flex items-center justify-center",
                                                                if let Some(ref img) = set.image {
                                                                    img {
                                                                        src: "{img}",
                                                                        alt: "{set.title}",
                                                                        class: "w-full h-full object-cover",
                                                                    }
                                                                } else {
                                                                    span { class: "text-lg font-bold text-blue-500",
                                                                        "{set.title.chars().next().unwrap_or('C').to_uppercase()}"
                                                                    }
                                                                }
                                                            }
                                                            div { class: "min-w-0 flex-1 space-y-1",
                                                                h3 { class: "font-semibold text-sm text-foreground truncate", "{set.title}" }
                                                                if let Some(ref desc) = set.description {
                                                                    p { class: "text-xs text-muted-foreground line-clamp-1", "{desc}" }
                                                                }
                                                                div { class: "flex items-center gap-2 text-[11px] text-muted-foreground",
                                                                    span { "{pub_n} public" }
                                                                    if priv_n > 0 {
                                                                        span { class: "inline-flex items-center gap-0.5 text-amber-600 dark:text-amber-400",
                                                                            LockIcon { class: "w-3 h-3".to_string() }
                                                                            "{priv_n} private"
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                        div { class: "flex flex-col justify-center gap-1 pr-2.5 shrink-0",
                                                            button {
                                                                r#type: "button",
                                                                class: "p-2 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                                                title: "Edit collection",
                                                                aria_label: "Edit collection",
                                                                onclick: move |_| {
                                                                    editing_d_tag.set(Some(set_edit.d_tag.clone()));
                                                                    col_title.set(set_edit.title.clone());
                                                                    col_desc.set(set_edit.description.clone().unwrap_or_default());
                                                                    col_image.set(set_edit.image.clone().unwrap_or_default());
                                                                    col_modal_error.set(None);
                                                                    show_collection_modal.set(true);
                                                                },
                                                                EditIcon { class: "w-4 h-4".to_string() }
                                                            }
                                                            button {
                                                                r#type: "button",
                                                                class: "p-2 rounded-lg text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition cursor-pointer",
                                                                title: "Delete collection",
                                                                aria_label: "Delete collection",
                                                                onclick: move |_| deleting_collection.set(Some(set_del.clone())),
                                                                TrashIcon { class: "w-4 h-4".to_string() }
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

            // Review & Clean Up Missing Bookmarks Sheet
            if *show_cleanup_sheet.read() {
                Sheet {
                    open: true,
                    on_open_change: move |open: bool| {
                        if !open {
                            show_cleanup_sheet.set(false);
                        }
                    },
                    SheetContent {
                        side: SheetSide::Bottom,
                        class: "bg-card max-h-[75vh] rounded-t-3xl border-t border-border p-5 flex flex-col gap-4".to_string(),
                        aria_label: "Clean up missing bookmarks",
                        div { class: "flex items-start justify-between gap-3",
                            div {
                                SheetTitle { class: "text-base font-bold", "Unresolved Bookmarks" }
                                SheetDescription { class: "text-xs text-muted-foreground mt-0.5",
                                    "These references were not returned by your relays (the original post may have been deleted or pruned)."
                                }
                            }
                            button {
                                r#type: "button",
                                class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground cursor-pointer",
                                onclick: move |_| show_cleanup_sheet.set(false),
                                XIcon { class: "w-4 h-4".to_string() }
                            }
                        }
                        div { class: "overflow-y-auto scrollbar-styled space-y-1.5 max-h-64",
                            for r in missing_list.iter() {
                                div {
                                    key: "miss-{r}",
                                    class: "px-3 py-2 rounded-lg bg-muted/60 text-xs font-mono text-muted-foreground truncate",
                                    "{r}"
                                }
                            }
                        }
                        div { class: "flex items-center justify-end gap-2 pt-2 border-t border-border/60",
                            button {
                                r#type: "button",
                                class: "px-4 py-2 rounded-full border border-border text-xs font-medium hover:bg-accent transition cursor-pointer",
                                onclick: move |_| show_cleanup_sheet.set(false),
                                "Keep"
                            }
                            button {
                                r#type: "button",
                                class: "px-4 py-2 rounded-full bg-destructive text-destructive-foreground text-xs font-semibold hover:opacity-90 transition disabled:opacity-50 cursor-pointer",
                                disabled: *cleaning_missing.read(),
                                onclick: move |_| {
                                    let to_remove = missing_refs.read().clone();
                                    let toast_api = toast;
                                    cleaning_missing.set(true);
                                    spawn(async move {
                                        match bookmarks::cleanup_missing_bookmarks(to_remove).await {
                                            Ok(n) => {
                                                missing_refs.set(Vec::new());
                                                show_cleanup_sheet.set(false);
                                                toast_api.success(
                                                    format!("Cleaned up {n} missing bookmark(s)"),
                                                    ToastOptions::new().duration(Duration::from_secs(3)),
                                                );
                                            }
                                            Err(e) => {
                                                toast_api.error(
                                                    "Cleanup failed".to_string(),
                                                    ToastOptions::new()
                                                        .description(e)
                                                        .duration(Duration::from_secs(3)),
                                                );
                                            }
                                        }
                                        cleaning_missing.set(false);
                                    });
                                },
                                if *cleaning_missing.read() {
                                    "Cleaning..."
                                } else {
                                    "Remove All {missing_list.len()} Missing"
                                }
                            }
                        }
                    }
                }
            }

            // Add to Collection Sheet
            if let Some(target_ref) = add_to_col_ref.read().clone() {
                Sheet {
                    open: true,
                    on_open_change: move |open: bool| {
                        if !open {
                            add_to_col_ref.set(None);
                        }
                    },
                    SheetContent {
                        side: SheetSide::Bottom,
                        class: "bg-card max-h-[75vh] rounded-t-3xl border-t border-border p-5 flex flex-col gap-4".to_string(),
                        aria_label: "Add to bookmark collection",
                        div { class: "flex items-start justify-between gap-3",
                            div {
                                SheetTitle { class: "text-base font-bold", "Add to Collection" }
                                SheetDescription { class: "text-xs text-muted-foreground mt-0.5",
                                    "Choose a NIP-51 bookmark set for this item."
                                }
                            }
                            button {
                                r#type: "button",
                                class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground cursor-pointer",
                                onclick: move |_| add_to_col_ref.set(None),
                                XIcon { class: "w-4 h-4".to_string() }
                            }
                        }
                        label { class: "flex items-center gap-2 text-xs font-medium text-foreground cursor-pointer select-none",
                            input {
                                r#type: "checkbox",
                                checked: *add_to_col_private.read(),
                                onchange: move |e| add_to_col_private.set(e.checked()),
                            }
                            LockIcon { class: "w-3.5 h-3.5 text-amber-500".to_string() }
                            "Save privately (NIP-44 encrypted inside collection)"
                        }
                        div { class: "overflow-y-auto scrollbar-styled space-y-2 max-h-64",
                            if *loading_collections.read() && collections.read().is_empty() {
                                p { class: "text-xs text-muted-foreground py-4 text-center", "Loading collections..." }
                            } else if collections.read().is_empty() {
                                div { class: "text-center py-6 space-y-2",
                                    p { class: "text-xs text-muted-foreground", "No collections yet." }
                                    button {
                                        r#type: "button",
                                        class: "px-3.5 py-1.5 rounded-full bg-blue-500 text-white text-xs font-semibold cursor-pointer",
                                        onclick: move |_| {
                                            add_to_col_ref.set(None);
                                            open_new_collection_modal();
                                        },
                                        "Create Collection"
                                    }
                                }
                            } else {
                                for set in collections.read().iter() {
                                    {
                                        let d_tag = set.d_tag.clone();
                                        let already = set.public_refs.contains(&target_ref)
                                            || set.private_refs.contains(&target_ref);
                                        let busy = adding_to_d_tag.read().as_deref() == Some(d_tag.as_str());
                                        let ref_clone = target_ref.clone();
                                        let title_clone = set.title.clone();
                                        rsx! {
                                            button {
                                                key: "pick-{set.coordinate}",
                                                r#type: "button",
                                                class: "w-full px-3.5 py-2.5 rounded-xl bg-muted/50 hover:bg-accent border border-border/60 flex items-center justify-between gap-3 text-left transition cursor-pointer disabled:opacity-60",
                                                disabled: busy || already,
                                                onclick: move |_| {
                                                    let d = d_tag.clone();
                                                    let r = ref_clone.clone();
                                                    let priv_flag = *add_to_col_private.peek();
                                                    let title_ok = title_clone.clone();
                                                    let toast_api = toast;
                                                    adding_to_d_tag.set(Some(d.clone()));
                                                    spawn(async move {
                                                        match bookmarks::add_ref_to_bookmark_set(&d, &r, priv_flag).await {
                                                            Ok(()) => {
                                                                toast_api.success(
                                                                    format!("Added to \"{title_ok}\""),
                                                                    ToastOptions::new().duration(Duration::from_secs(2)),
                                                                );
                                                                add_to_col_ref.set(None);
                                                                let _ = refresh_trigger.bump();
                                                            }
                                                            Err(e) => {
                                                                toast_api.error(
                                                                    "Failed to add to collection".to_string(),
                                                                    ToastOptions::new()
                                                                        .description(e)
                                                                        .duration(Duration::from_secs(3)),
                                                                );
                                                            }
                                                        }
                                                        adding_to_d_tag.set(None);
                                                    });
                                                },
                                                div { class: "min-w-0",
                                                    div { class: "text-sm font-medium truncate", "{set.title}" }
                                                    div { class: "text-xs text-muted-foreground", "{set.total_count()} items" }
                                                }
                                                if already {
                                                    span { class: "inline-flex items-center gap-1 text-xs font-medium text-emerald-600 dark:text-emerald-400 shrink-0",
                                                        CheckIcon { class: "w-3.5 h-3.5".to_string() }
                                                        "Added"
                                                    }
                                                } else if busy {
                                                    span { class: "text-xs text-muted-foreground shrink-0", "Adding..." }
                                                } else {
                                                    PlusIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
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

            // New / Edit Collection Modal
            if *show_collection_modal.read() {
                {
                    let is_editing = editing_d_tag.read().is_some();
                    rsx! {
                        Modal {
                            open: show_collection_modal,
                            size: ModalSize::Md,
                            on_close: Some(EventHandler::new(move |_| show_collection_modal.set(false))),
                            div { class: "p-5 space-y-4",
                                div { class: "flex items-center justify-between",
                                    DialogTitle { class: "text-lg font-bold",
                                        if is_editing { "Edit Collection" } else { "New Bookmark Collection" }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground cursor-pointer",
                                        onclick: move |_| show_collection_modal.set(false),
                                        XIcon { class: "w-4 h-4".to_string() }
                                    }
                                }
                                if let Some(err) = col_modal_error.read().as_ref() {
                                    div { class: "p-3 rounded-xl bg-destructive/10 border border-destructive/20 text-xs text-destructive",
                                        "{err}"
                                    }
                                }
                                div { class: "space-y-3",
                                    div { class: "space-y-1",
                                        label { class: "text-xs font-semibold text-foreground", "Title" }
                                        input {
                                            class: "w-full px-3.5 py-2 rounded-xl bg-background border border-border text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                            r#type: "text",
                                            placeholder: "e.g., Rust & Nostr Reads",
                                            value: "{col_title}",
                                            oninput: move |e| col_title.set(e.value()),
                                        }
                                    }
                                    div { class: "space-y-1",
                                        label { class: "text-xs font-semibold text-foreground", "Description (optional)" }
                                        textarea {
                                            class: "w-full px-3.5 py-2 rounded-xl bg-background border border-border text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/40 resize-none",
                                            rows: "2",
                                            placeholder: "What goes into this collection?",
                                            value: "{col_desc}",
                                            oninput: move |e| col_desc.set(e.value()),
                                        }
                                    }
                                    div { class: "space-y-1",
                                        label { class: "text-xs font-semibold text-foreground", "Cover Image URL (optional)" }
                                        input {
                                            class: "w-full px-3.5 py-2 rounded-xl bg-background border border-border text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                            r#type: "url",
                                            placeholder: "https://...",
                                            value: "{col_image}",
                                            oninput: move |e| col_image.set(e.value()),
                                        }
                                    }
                                }
                                div { class: "flex justify-end gap-2 pt-2",
                                    button {
                                        r#type: "button",
                                        class: "px-4 py-2 rounded-full border border-border text-xs font-medium hover:bg-accent transition cursor-pointer",
                                        onclick: move |_| show_collection_modal.set(false),
                                        "Cancel"
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-5 py-2 rounded-full bg-gradient-to-r from-blue-500 to-blue-600 text-white text-xs font-semibold hover:opacity-95 transition disabled:opacity-50 cursor-pointer",
                                        disabled: *saving_collection.read() || col_title.read().trim().is_empty(),
                                        onclick: move |_| {
                                            let title_val = col_title.read().trim().to_string();
                                            let desc_val = {
                                                let s = col_desc.read().trim().to_string();
                                                (!s.is_empty()).then_some(s)
                                            };
                                            let img_val = {
                                                let s = col_image.read().trim().to_string();
                                                (!s.is_empty()).then_some(s)
                                            };
                                            let d_tag = editing_d_tag.read().clone().unwrap_or_else(|| {
                                                let base = slugify(&title_val);
                                                if base.is_empty() {
                                                    format!("collection-{}", crate::platform::timestamp::now_secs())
                                                } else {
                                                    base
                                                }
                                            });
                                            let toast_api = toast;
                                            saving_collection.set(true);
                                            col_modal_error.set(None);
                                            spawn(async move {
                                                match bookmarks::create_or_update_bookmark_set(
                                                    d_tag,
                                                    title_val,
                                                    desc_val,
                                                    img_val,
                                                )
                                                .await
                                                {
                                                    Ok(_) => {
                                                        show_collection_modal.set(false);
                                                        toast_api.success(
                                                            "Collection saved".to_string(),
                                                            ToastOptions::new().duration(Duration::from_secs(2)),
                                                        );
                                                        let _ = refresh_trigger.bump();
                                                    }
                                                    Err(e) => {
                                                        col_modal_error.set(Some(e));
                                                    }
                                                }
                                                saving_collection.set(false);
                                            });
                                        },
                                        if *saving_collection.read() { "Saving..." } else { "Save Collection" }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Delete Collection ConfirmModal
            if let Some(target_set) = deleting_collection.read().clone() {
                ConfirmModal {
                    title: format!("Delete \"{}\"?", target_set.title),
                    message: "This publishes a NIP-09 deletion request for this collection. Your individual saved bookmarks in Kind 10003 are not affected.".to_string(),
                    confirm_text: Some("Delete".to_string()),
                    cancel_text: Some("Cancel".to_string()),
                    on_confirm: move |_| {
                        let ev = target_set.event.clone();
                        let coord = target_set.coordinate.clone();
                        let toast_api = toast;
                        deleting_collection.set(None);
                        spawn(async move {
                            match bookmarks::delete_bookmark_set(&ev).await {
                                Ok(()) => {
                                    let mut next = collections.peek().clone();
                                    next.retain(|s| s.coordinate != coord);
                                    collections.set(next);
                                    toast_api.success(
                                        "Collection deleted".to_string(),
                                        ToastOptions::new().duration(Duration::from_secs(2)),
                                    );
                                }
                                Err(e) => {
                                    toast_api.error(
                                        "Failed to delete collection".to_string(),
                                        ToastOptions::new()
                                            .description(e)
                                            .duration(Duration::from_secs(3)),
                                    );
                                }
                            }
                        });
                    },
                    on_cancel: move |_| deleting_collection.set(None),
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
