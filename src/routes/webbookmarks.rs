use crate::components::{
    BookmarkModalMode, ClientInitializing, LoadMoreNotice, WebBookmarkCard,
    WebBookmarkCardSkeleton, WebBookmarkModal,
};
use crate::hooks::{use_paginated_feed, FeedPage, Paint};
use crate::stores::webbookmarks;
use dioxus::prelude::*;
use nostr::event::Event;
/// How many bookmarks a page holds, in both feeds.
const PAGE_SIZE: usize = 50;

#[derive(Clone, Copy, PartialEq, Debug)]
enum FeedType {
    Following,
    Global,
}
impl FeedType {
    fn label(&self) -> &'static str {
        match self {
            FeedType::Following => "Following",
            FeedType::Global => "Global",
        }
    }
}
#[derive(Clone, Copy, PartialEq, Debug)]
enum FilterTab {
    All,
    Favorites,
    Archived,
}
impl FilterTab {
    fn label(&self) -> &'static str {
        match self {
            FilterTab::All => "All",
            FilterTab::Favorites => "Favorites",
            FilterTab::Archived => "Archived",
        }
    }
}
#[derive(Clone, Copy, PartialEq, Debug)]
enum SortOrder {
    DateAdded,
    DatePublished,
    Title,
}
impl SortOrder {
    #[allow(dead_code)]
    fn label(&self) -> &'static str {
        match self {
            SortOrder::DateAdded => "Date Added",
            SortOrder::DatePublished => "Date Published",
            SortOrder::Title => "Title",
        }
    }
}
#[component]
pub fn WebBookmarks() -> Element {
    let mut feed_type = use_signal(|| FeedType::Following);
    let mut show_dropdown = use_signal(|| false);
    let mut filter_tab = use_signal(|| FilterTab::All);
    let mut sort_order = use_signal(|| SortOrder::DateAdded);
    let mut search_query = use_signal(String::new);
    let mut selected_tag = use_signal(|| Option::<String>::None);
    let mut show_add_modal = use_signal(|| false);
    let mut show_edit_modal = use_signal(|| false);
    let mut editing_event = use_signal(|| Option::<Event>::None);
    let mut quick_url = use_signal(String::new);
    let mut quick_adding = use_signal(|| false);

    // The bookmarks of the chosen feed, fifty to a page; the next page
    // starts at the last one's time.
    let current_type = *feed_type.read();
    let feed = use_paginated_feed(
        current_type,
        || true,
        |current: FeedType, until: Option<u64>, _paint: Paint<Event>| async move {
            let page = match current {
                FeedType::Following => {
                    webbookmarks::load_following_webbookmarks(until, PAGE_SIZE).await
                }
                FeedType::Global => webbookmarks::load_global_webbookmarks(until, PAGE_SIZE).await,
            };
            Ok(FeedPage::sized(
                page?,
                |bookmark: &Event| bookmark.created_at.as_secs(),
                PAGE_SIZE,
            ))
        },
        |bookmark: &Event| bookmark.id,
    );
    let list_generation = feed.list_generation;
    // The sentinel only renders inside the non-empty filtered branch; a
    // filter/tab/search/tag selection that empties the filtered view unmounts
    // it while feed-level `has_more` stays true. Bump the generation to
    // re-attach the observer when a non-empty view renders again.
    use_effect(move || {
        let _ = *filter_tab.read();
        let _ = search_query.read();
        let _ = selected_tag.read();
        list_generation.bump();
    });
    let refresh = feed.refresh;
    let retry_load_more = feed.retry_load_more;
    let bookmarks = feed.items;
    let loading = feed.loading;
    let loading_more = feed.loading_more;
    let ready = feed.ready;
    let settled = feed.settled;
    let error = feed.error;
    let load_more_error = feed.load_more_error;
    let has_more = feed.has_more;
    let sentinel_id = feed.sentinel_id.clone();

    let handle_quick_add = move |_| {
        let url = quick_url.read().trim().to_string();
        if url.is_empty() {
            return;
        }
        quick_adding.set(true);
        spawn(async move {
            match webbookmarks::add_webbookmark(url, None, None, None, None, vec![]).await {
                Ok(_) => {
                    log::info!("Quick bookmark added successfully");
                    quick_url.set(String::new());
                    quick_adding.set(false);
                    refresh.call(());
                }
                Err(e) => {
                    log::error!("Failed to quick add bookmark: {}", e);
                    quick_adding.set(false);
                }
            }
        });
    };
    let filtered_bookmarks = use_memo(move || {
        let bookmarks_list = bookmarks.read();
        let current_tab = *filter_tab.read();
        let search = search_query.read().to_lowercase();
        let tag_filter = selected_tag.read().clone();
        let sort = *sort_order.read();
        let mut filtered: Vec<Event> = bookmarks_list
            .iter()
            .filter(|event| match current_tab {
                FilterTab::All => !webbookmarks::is_archived(event),
                FilterTab::Favorites => {
                    webbookmarks::is_favorite(event) && !webbookmarks::is_archived(event)
                }
                FilterTab::Archived => webbookmarks::is_archived(event),
            })
            .filter(|event| {
                if search.is_empty() {
                    return true;
                }
                let title = webbookmarks::get_title(event)
                    .unwrap_or_default()
                    .to_lowercase();
                let url = webbookmarks::get_url(event)
                    .unwrap_or_default()
                    .to_lowercase();
                let desc = event.content.to_lowercase();
                title.contains(&search) || url.contains(&search) || desc.contains(&search)
            })
            .filter(|event| {
                if let Some(ref tag) = tag_filter {
                    webbookmarks::get_hashtags(event).contains(tag)
                } else {
                    true
                }
            })
            .cloned()
            .collect();
        match sort {
            SortOrder::DateAdded => {
                filtered.sort_by_key(|b| std::cmp::Reverse(b.created_at));
            }
            SortOrder::DatePublished => {
                filtered.sort_by(|a, b| {
                    let a_ts = webbookmarks::get_published_at(a).unwrap_or(a.created_at);
                    let b_ts = webbookmarks::get_published_at(b).unwrap_or(b.created_at);
                    b_ts.cmp(&a_ts)
                });
            }
            SortOrder::Title => {
                filtered.sort_by(|a, b| {
                    let a_title = webbookmarks::get_title(a)
                        .unwrap_or_default()
                        .to_lowercase();
                    let b_title = webbookmarks::get_title(b)
                        .unwrap_or_default()
                        .to_lowercase();
                    a_title.cmp(&b_title)
                });
            }
        }
        filtered
    });
    let all_tags = use_memo(move || {
        let bookmarks_list = bookmarks.read();
        let mut tags = std::collections::HashSet::new();
        for event in bookmarks_list.iter() {
            for tag in webbookmarks::get_display_hashtags(event) {
                tags.insert(tag);
            }
        }
        let mut tag_vec: Vec<String> = tags.into_iter().collect();
        tag_vec.sort();
        tag_vec
    });
    let bookmark_list = filtered_bookmarks.read();
    let is_loading = *loading.read();
    let error_msg = error.read();
    rsx! {
        div { class: "min-h-screen",
            div { class: "sticky top-0 z-20 bg-background/80 backdrop-blur-sm border-b border-border",
                div { class: "px-4 py-3 space-y-3",
                    div { class: "flex items-center justify-between",
                        div { class: "relative",
                            button {
                                class: "text-xl font-bold flex items-center gap-2 hover:bg-accent px-3 py-1 rounded-lg transition",
                                onclick: move |_| {
                                    let current = *show_dropdown.read();
                                    show_dropdown.set(!current);
                                },
                                "🔖 {feed_type.read().label()}"
                                span { class: "text-sm",
                                    if *show_dropdown.read() {
                                        "▲"
                                    } else {
                                        "▼"
                                    }
                                }
                            }
                            if *show_dropdown.read() {
                                div { class: "absolute top-full left-0 mt-2 bg-card border border-border rounded-lg shadow-lg min-w-[200px] overflow-hidden z-30",
                                    button {
                                        class: "w-full px-4 py-3 text-left hover:bg-accent transition flex items-center justify-between",
                                        onclick: move |_| {
                                            feed_type.set(FeedType::Following);
                                            show_dropdown.set(false);
                                        },
                                        div {
                                            div { class: "font-medium", "Following" }
                                            div { class: "text-xs text-muted-foreground",
                                                "Bookmarks from people you follow"
                                            }
                                        }
                                        if *feed_type.read() == FeedType::Following {
                                            span { "✓" }
                                        }
                                    }
                                    div { class: "border-t border-border" }
                                    button {
                                        class: "w-full px-4 py-3 text-left hover:bg-accent transition flex items-center justify-between",
                                        onclick: move |_| {
                                            feed_type.set(FeedType::Global);
                                            show_dropdown.set(false);
                                        },
                                        div {
                                            div { class: "font-medium", "Global" }
                                            div { class: "text-xs text-muted-foreground",
                                                "Bookmarks from across the network"
                                            }
                                        }
                                        if *feed_type.read() == FeedType::Global {
                                            span { "✓" }
                                        }
                                    }
                                }
                            }
                        }
                        div { class: "flex items-center gap-2",
                            button {
                                class: "text-sm px-3 py-1 rounded-lg hover:bg-accent transition",
                                onclick: move |_| {
                                    refresh.call(());
                                },
                                "↻ Refresh"
                            }
                            button {
                                class: "text-sm px-3 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition",
                                onclick: move |_| show_add_modal.set(true),
                                "+ Add"
                            }
                        }
                    }
                    div { class: "flex gap-2",
                        input {
                            class: "flex-1 px-3 py-2 text-sm bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-primary",
                            r#type: "url",
                            placeholder: "Paste URL to quickly save...",
                            value: "{quick_url}",
                            oninput: move |evt| quick_url.set(evt.value().clone()),
                            onkeypress: {
                                let mut handle_quick = handle_quick_add;
                                move |evt: dioxus::prelude::Event<KeyboardData>| {
                                    if evt.key() == Key::Enter {
                                        handle_quick(());
                                    }
                                }
                            },
                        }
                        button {
                            class: "px-4 py-2 text-sm bg-secondary text-secondary-foreground rounded-lg hover:bg-secondary/90 transition disabled:opacity-50",
                            onclick: {
                                let mut handle_quick = handle_quick_add;
                                move |_| handle_quick(())
                            },
                            disabled: *quick_adding.read() || quick_url.read().trim().is_empty(),
                            if *quick_adding.read() {
                                "Saving..."
                            } else {
                                "Quick Save"
                            }
                        }
                    }
                    div { class: "flex flex-wrap items-center gap-3",
                        div { class: "flex gap-1 bg-muted p-1 rounded-lg",
                            for tab in [FilterTab::All, FilterTab::Favorites, FilterTab::Archived] {
                                button {
                                    key: "{tab:?}",
                                    class: if *filter_tab.read() == tab { "px-3 py-1 text-sm rounded bg-background shadow-xs font-medium" } else { "px-3 py-1 text-sm rounded hover:bg-background/50 transition" },
                                    onclick: move |_| filter_tab.set(tab),
                                    "{tab.label()}"
                                }
                            }
                        }
                        input {
                            class: "flex-1 min-w-[200px] px-3 py-1 text-sm bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-primary",
                            r#type: "text",
                            placeholder: "Search bookmarks...",
                            value: "{search_query}",
                            oninput: move |evt| search_query.set(evt.value().clone()),
                        }
                        if !all_tags.read().is_empty() {
                            select {
                                class: "px-3 py-1 text-sm bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-primary",
                                onchange: move |evt| {
                                    let value = evt.value().clone();
                                    if value.is_empty() {
                                        selected_tag.set(None);
                                    } else {
                                        selected_tag.set(Some(value));
                                    }
                                },
                                option {
                                    value: "",
                                    selected: selected_tag.read().is_none(),
                                    "All Tags"
                                }
                                for tag in all_tags.read().iter() {
                                    option {
                                        key: "{tag}",
                                        value: "{tag}",
                                        selected: selected_tag.read().as_ref() == Some(tag),
                                        "#{tag}"
                                    }
                                }
                            }
                        }
                        select {
                            class: "px-3 py-1 text-sm bg-background border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-primary",
                            onchange: move |evt| {
                                let value = evt.value();
                                sort_order
                                    .set(
                                        match value.as_str() {
                                            "published" => SortOrder::DatePublished,
                                            "title" => SortOrder::Title,
                                            _ => SortOrder::DateAdded,
                                        },
                                    );
                            },
                            option {
                                value: "added",
                                selected: *sort_order.read() == SortOrder::DateAdded,
                                "Sort: Date Added"
                            }
                            option {
                                value: "published",
                                selected: *sort_order.read() == SortOrder::DatePublished,
                                "Sort: Date Published"
                            }
                            option {
                                value: "title",
                                selected: *sort_order.read() == SortOrder::Title,
                                "Sort: Title"
                            }
                        }
                    }
                }
            }
            if let Some(err) = error_msg.as_ref() {
                div { class: "p-4 bg-destructive/10 border border-destructive text-destructive",
                    p { "Failed to load bookmarks: {err}" }
                    button {
                        class: "mt-2 px-3 py-1 bg-destructive text-destructive-foreground rounded-lg",
                        onclick: move |_| {
                            refresh.call(());
                        },
                        "Try Again"
                    }
                }
            }
            div { class: "p-4",
                if !*ready.read()
                    || ((is_loading || (!*settled.read() && error_msg.is_none()))
                        && bookmark_list.is_empty())
                {
                    ClientInitializing {}
                } else if bookmark_list.is_empty() {
                    div { class: "text-center py-12",
                        div { class: "text-6xl mb-4", "🔖" }
                        h3 { class: "text-xl font-semibold mb-2", "No Bookmarks Found" }
                        p { class: "text-muted-foreground text-sm mb-4",
                            match *filter_tab.read() {
                                FilterTab::All => "Start saving web pages you want to read later.",
                                FilterTab::Favorites => "You haven't favorited any bookmarks yet.",
                                FilterTab::Archived => "No archived bookmarks.",
                            }
                        }
                        button {
                            class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90",
                            onclick: move |_| show_add_modal.set(true),
                            "+ Add Your First Bookmark"
                        }
                    }
                } else {
                    div { class: "grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-4",
                        for bookmark in bookmark_list.iter() {
                            WebBookmarkCard {
                                key: "{bookmark.id}",
                                event: bookmark.clone(),
                                on_edit: move |event: Event| {
                                    editing_event.set(Some(event));
                                    show_edit_modal.set(true);
                                },
                            }
                        }
                    }
                    if *has_more.read() {
                        if load_more_error.read().is_some() {
                            LoadMoreNotice {
                                on_retry: move |_| retry_load_more.call(()),
                            }
                        }
                        div {
                            id: "{sentinel_id}",
                            class: "h-20 flex items-center justify-center",
                            if *loading_more.read() {
                                div { class: "grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-4 w-full",
                                    for _ in 0..3 {
                                        WebBookmarkCardSkeleton {}
                                    }
                                }
                            }
                        }
                    } else {
                        div { class: "text-center py-8 text-muted-foreground text-sm",
                            "You've reached the end"
                        }
                    }
                }
            }
        }
        if *show_add_modal.read() {
            WebBookmarkModal {
                mode: BookmarkModalMode::Add,
                event: None,
                on_close: move |_| {
                    show_add_modal.set(false);
                    refresh.call(());
                },
            }
        }
        if *show_edit_modal.read() {
            WebBookmarkModal {
                mode: BookmarkModalMode::Edit,
                event: editing_event.read().clone(),
                on_close: move |_| {
                    show_edit_modal.set(false);
                    editing_event.set(None);
                    refresh.call(());
                },
            }
        }
    }
}
