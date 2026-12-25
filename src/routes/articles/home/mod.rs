//! Editorial Broadsheet & Long-Form Discovery Hub (`/articles`).
//!
//! Serves NIP-23 long-form content (Kind 30023) with four discovery lenses
//! (Following, Global, Interests, Reading List), topic filtering, inline NIP-50
//! search, Editorial vs. Stream view modes, recipe exclusion, and batched
//! verified interaction telemetry.

pub mod feed_loader;
mod front_page;
mod header;
mod reading_list;
mod topic_bar;

pub use feed_loader::{reset_articles_feed_session, ARTICLES_OPEN_FEED_WOT_ONLY};

use crate::components::icons::{BookOpenIcon, PenSquareIcon, ShieldIcon, SparklesIcon};
use crate::components::{
    ArticleCardSkeleton, ArticleFrontPageSkeleton, ArticleStreamRowSkeleton, ClientInitializing,
    NewItemsNotice,
};
use crate::feeds::cache as feed_cache;
use crate::hooks::{
    use_new_feed_items, use_paginated_feed, use_stale_guard, LiveSubscriptionFilter, Paint,
};
use crate::routes::Route;
use crate::services::aggregation::InteractionCounts;
use crate::services::search::content_search;
use crate::stores::article_progress::{list_continue_reading, progress_map};
use crate::stores::bookmarks::{BookmarkedEventsStoreStoreExt, BOOKMARKED_EVENTS};
use crate::stores::draft_store::load_drafts;
use crate::stores::relay::USER_RELAYS_APPLIED;
use crate::stores::settings_store::{
    self, AppSettingsStoreExt, ArticlesViewMode, SETTINGS,
};
use crate::stores::social::{content_policy, wot_store};
use crate::stores::{calendar_store, nostr_client};
use crate::utils::pagination::is_likely_future;
use crate::utils::recipe::is_recipe_event;
use crate::utils::FeedItem;
use dioxus::prelude::*;
use feed_loader::{
    article_address_key, articles_page, extract_trending_topics, fetch_article_counts_for_events,
    filter_and_sort_display_articles, merge_and_sort_articles, ArticleSort, ArticlesLens,
    FeedQueryKey, ReadLengthFilter,
};
use front_page::ArticlesEditorialContent;
use header::{ArticlesMasthead, ArticlesStickyControls};
use nostr_sdk::prelude::{Event, Filter, Kind, PublicKey};
use reading_list::ArticlesReadingListView;
use std::collections::HashMap;
use topic_bar::ArticlesTopicBar;

#[component]
pub fn Articles() -> Element {
    let mut requested_lens = use_signal(|| ArticlesLens::Following);
    let mut effective_lens = use_signal(|| ArticlesLens::Following);
    let mut selected_topic = use_signal(|| None::<String>);
    let mut sort_order = use_signal(|| ArticleSort::Newest);
    let mut length_filter = use_signal(|| ReadLengthFilter::All);
    let followed: Signal<Option<Vec<PublicKey>>> = use_signal(|| None);
    let mut optimistic_articles = use_signal(Vec::<Event>::new);
    let mut open_feed_wot_only = ARTICLES_OPEN_FEED_WOT_ONLY.signal();

    // Synced view mode preference (Editorial broadsheet vs. Stream rows).
    let article_prefs = SETTINGS.resolve().articles().cloned();
    let view_mode = article_prefs.view_mode;

    // NIP-51 kind 10015 user interests + NIP-37 drafts badge count.
    let mut user_interests = use_signal(Vec::<String>::new);
    let mut drafts_count = use_signal(|| 0usize);
    let interests_guard = use_stale_guard();
    let drafts_guard = use_stale_guard();

    use_effect(move || {
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let relays_applied = *USER_RELAYS_APPLIED.read();
        if !has_signer || !relays_applied {
            user_interests.set(Vec::new());
            drafts_count.set(0);
            return;
        }
        let i_stamp = interests_guard.bump();
        spawn(async move {
            let tags = calendar_store::fetch_user_interests().await;
            if !interests_guard.is_stale(i_stamp) {
                user_interests.set(tags);
            }
        });
        let d_stamp = drafts_guard.bump();
        spawn(async move {
            if let Ok(drafts) = load_drafts().await
                && !drafts_guard.is_stale(d_stamp)
            {
                drafts_count.set(drafts.len());
            }
        });
    });

    // Inline NIP-50 article search state.
    let mut search_query = use_signal(String::new);
    let search_open = use_signal(|| false);
    let mut committed_search = use_signal(String::new);
    let mut search_results = use_signal(|| None::<Vec<Event>>);
    let mut is_searching = use_signal(|| false);
    let search_guard = use_stale_guard();

    let run_search = use_callback(move |raw_query: String| {
        let trimmed = raw_query.trim().to_string();
        if trimmed.is_empty() {
            committed_search.set(String::new());
            search_results.set(None);
            is_searching.set(false);
            return;
        }
        committed_search.set(trimmed.clone());
        let stamp = search_guard.bump();
        is_searching.set(true);
        spawn(async move {
            let contacts = content_search::get_contact_pubkeys().await;
            match content_search::search_articles(&trimmed, 40, &contacts).await {
                Ok(hits) => {
                    if search_guard.is_stale(stamp) {
                        return;
                    }
                    let events: Vec<Event> = hits.into_iter().map(|h| h.event).collect();
                    search_results.set(Some(merge_and_sort_articles(&events, &[])));
                }
                Err(e) => {
                    log::warn!("Article NIP-50 search failed: {e}");
                    if !search_guard.is_stale(stamp) {
                        search_results.set(Some(Vec::new()));
                    }
                }
            }
            if !search_guard.is_stale(stamp) {
                is_searching.set(false);
            }
        });
    });

    // Main paginated feed query key (versioned by active WoT toggle on open surfaces).
    let interests_snapshot = user_interests.read().clone();
    let _wot_ver = *wot_store::WOT_VERSION.read();
    let wot_active = wot_store::is_wot_active();
    let wot_pref = *open_feed_wot_only.read();
    let req_lens = *requested_lens.read();
    let req_topic = selected_topic.read().clone();
    let query_wot_only =
        req_lens.is_open_surface(req_topic.is_some(), false) && wot_pref && wot_active;
    let query_key = FeedQueryKey {
        lens: req_lens,
        topic: req_topic,
        interests_key: if req_lens == ArticlesLens::Interests {
            interests_snapshot.join(",")
        } else {
            String::new()
        },
        wot_only: query_wot_only,
    };
    let interests_for_page = interests_snapshot.clone();

    let feed = use_paginated_feed(
        query_key,
        || {
            let has_signer = *nostr_client::HAS_SIGNER.read();
            let relays_applied = *USER_RELAYS_APPLIED.read();
            !(has_signer && !relays_applied)
        },
        move |q: FeedQueryKey, until: Option<u64>, paint: Paint<Event>| {
            let effective_lens = effective_lens;
            let followed = followed;
            let interests = interests_for_page.clone();
            async move {
                articles_page(q, until, paint, effective_lens, followed, interests).await
            }
        },
        |article: &Event| article.id,
    );

    // Live subscription for newly published NIP-23 essays.
    let active_lens = *effective_lens.read();
    let active_topic = selected_topic.read().clone();
    let live_filter = if active_lens == ArticlesLens::ReadingList {
        None
    } else if let Some(ref topic) = active_topic {
        Some(LiveSubscriptionFilter::Global(
            Filter::new()
                .kind(Kind::LongFormTextNote)
                .hashtag(topic.to_ascii_lowercase()),
        ))
    } else {
        match active_lens {
            ArticlesLens::Following => match followed.read().as_ref() {
                Some(authors) if !authors.is_empty() => Some(LiveSubscriptionFilter::Following {
                    base: Filter::new().kind(Kind::LongFormTextNote),
                    authors: authors.clone(),
                }),
                _ => None,
            },
            ArticlesLens::Global => Some(LiveSubscriptionFilter::Global(
                Filter::new().kind(Kind::LongFormTextNote),
            )),
            ArticlesLens::Interests => {
                let tags = user_interests.read().clone();
                if tags.is_empty() {
                    None
                } else {
                    Some(LiveSubscriptionFilter::Global(
                        Filter::new()
                            .kind(Kind::LongFormTextNote)
                            .hashtags(tags.into_iter().take(20)),
                    ))
                }
            }
            ArticlesLens::ReadingList => None,
        }
    };

    let topic_for_filter = active_topic.clone();
    let new_items = use_new_feed_items(
        &feed,
        live_filter,
        (active_lens, active_topic.clone(), query_wot_only),
        article_address_key,
        move |event: &Event| {
            if event.kind != Kind::LongFormTextNote
                || is_likely_future(event.created_at)
                || is_recipe_event(event)
            {
                return false;
            }
            if let Some(ref topic) = topic_for_filter {
                if !event.tags.hashtags().any(|t| t.eq_ignore_ascii_case(topic)) {
                    return false;
                }
                let pk_hex = event.pubkey.to_hex();
                let trusted = wot_store::is_known_or_trusted(&pk_hex);
                if *open_feed_wot_only.peek() && wot_store::is_wot_active() && !trusted {
                    return false;
                }
                return content_policy::check_broadcast_spam_readonly(event, trusted).is_clean();
            }
            if *effective_lens.peek() == ArticlesLens::Following {
                followed
                    .peek()
                    .as_ref()
                    .is_some_and(|authors| authors.contains(&event.pubkey))
            } else {
                let pk_hex = event.pubkey.to_hex();
                let trusted = wot_store::is_known_or_trusted(&pk_hex);
                if *open_feed_wot_only.peek() && wot_store::is_wot_active() && !trusted {
                    return false;
                }
                content_policy::check_broadcast_spam_readonly(event, trusted).is_clean()
            }
        },
    );

    let refresh = feed.refresh;
    let retry_load_more = feed.retry_load_more;
    let articles = feed.items;
    let loading = feed.loading;
    let loading_more = feed.loading_more;
    let ready = feed.ready;
    let settled = feed.settled;
    let error = feed.error;
    let load_more_error = feed.load_more_error;
    let has_more = feed.has_more;
    let sentinel_id = feed.sentinel_id.clone();

    // Drain optimistic kind-30023 publishes queued by ArticleNew.
    use_effect(move || {
        let queued = feed_cache::OPTIMISTIC_FEED_INSERTS.read().clone();
        if queued.is_empty() {
            return;
        }
        let drained = feed_cache::drain_optimistic_feed_items_matching(|item| {
            matches!(item, FeedItem::OriginalPost(e) if e.kind == Kind::LongFormTextNote && !is_recipe_event(e))
        });
        if drained.is_empty() {
            return;
        }
        let events: Vec<Event> = drained
            .into_iter()
            .filter_map(|item| match item {
                FeedItem::OriginalPost(e) => Some((*e).clone()),
                _ => None,
            })
            .collect();
        optimistic_articles.write().extend(events);
    });

    // Deduped, recipe-free, published_at-sorted base list.
    let base_articles = use_memo(move || {
        let loaded = articles.read();
        let optimistic = optimistic_articles.read();
        merge_and_sort_articles(&loaded, &optimistic)
    });

    // Batched interaction telemetry (verified zaps, likes, comments) for visible articles.
    let mut counts_map = use_signal(HashMap::<String, InteractionCounts>::new);
    let counts_guard = use_stale_guard();
    let counts_key = use_memo(move || {
        let list = base_articles.read();
        list.iter()
            .take(36)
            .map(|e| e.id.to_hex())
            .collect::<Vec<_>>()
            .join(",")
    });
    use_effect(move || {
        let key = counts_key.read().clone();
        if key.is_empty() {
            return;
        }
        let batch_events = base_articles.peek().clone();
        let stamp = counts_guard.bump();
        spawn(async move {
            let hydrated = fetch_article_counts_for_events(&batch_events).await;
            if !counts_guard.is_stale(stamp) && !hydrated.is_empty() {
                let mut next = counts_map.peek().clone();
                for (id, row) in hydrated {
                    next.entry(id)
                        .and_modify(|e| e.merge_max(&row))
                        .or_insert(row);
                }
                counts_map.set(next);
            }
        });
    });

    // Local reading progress map + Reading List badge count.
    let reading_progress = use_memo(progress_map);
    let reading_list_count = use_memo(move || {
        let saved_count = BOOKMARKED_EVENTS
            .resolve()
            .data()
            .read()
            .iter()
            .filter(|r| r.starts_with("30023:"))
            .count();
        let in_progress = list_continue_reading().len();
        saved_count.max(in_progress)
    });

    // Trending + interest topics derived from the base articles list.
    let trending_topics = use_memo(move || {
        extract_trending_topics(&base_articles.read(), &user_interests.read(), 14)
    });

    // Final displayed essays (search results OR filtered/sorted feed).
    let display_articles = use_memo(move || {
        let _wv = *wot_store::WOT_VERSION.read();
        let wot_search_filter = *open_feed_wot_only.read() && wot_store::is_wot_active();
        let source = if let Some(ref results) = *search_results.read() {
            if wot_search_filter {
                results
                    .iter()
                    .filter(|ev| wot_store::is_known_or_trusted(&ev.pubkey.to_hex()))
                    .cloned()
                    .collect()
            } else {
                results.clone()
            }
        } else {
            base_articles.read().clone()
        };
        filter_and_sort_display_articles(
            &source,
            selected_topic.read().as_deref(),
            *length_filter.read(),
            *sort_order.read(),
            &counts_map.read(),
        )
    });

    let search_active = !committed_search.read().is_empty();
    let is_open_surface = active_lens.is_open_surface(active_topic.is_some(), search_active);
    let show_wot_active = is_open_surface && wot_pref;
    let is_filtered = search_active
        || selected_topic.read().is_some()
        || *length_filter.read() != ReadLengthFilter::All
        || *sort_order.read() != ArticleSort::Newest;

    let on_view_mode_change = move |next_mode: ArticlesViewMode| {
        let mut next = SETTINGS.resolve().articles().peek().clone();
        next.view_mode = next_mode;
        spawn(async move {
            settings_store::update_article_reader_prefs(next).await;
        });
    };

    let on_tag_click = use_callback(move |tag: String| {
        let norm = tag.trim().trim_start_matches('#').to_ascii_lowercase();
        if norm.is_empty() {
            return;
        }
        if *effective_lens.peek() == ArticlesLens::ReadingList {
            requested_lens.set(ArticlesLens::Global);
            effective_lens.set(ArticlesLens::Global);
        }
        selected_topic.set(Some(norm));
    });

    let articles_snapshot = display_articles.read().clone();
    let is_loading = *loading.read();
    let error_msg = error.read().clone();
    let show_initial_loading = !*ready.read()
        || ((is_loading || (!*settled.read() && error_msg.is_none()))
            && base_articles.read().is_empty());

    rsx! {
        div { class: "min-h-dynamic-screen bg-background",
            ArticlesMasthead { drafts_count: *drafts_count.read() }

            ArticlesStickyControls {
                effective_lens: active_lens,
                on_select_lens: move |next: ArticlesLens| {
                    requested_lens.set(next);
                    effective_lens.set(next);
                    if next == ArticlesLens::ReadingList {
                        selected_topic.set(None);
                    }
                },
                view_mode,
                on_view_mode_change,
                sort: *sort_order.read(),
                on_sort_change: move |next| sort_order.set(next),
                length_filter: *length_filter.read(),
                on_length_change: move |next| length_filter.set(next),
                search_query,
                search_open,
                is_searching: *is_searching.read(),
                on_search_submit: run_search,
                on_search_clear: move |_| {
                    search_query.set(String::new());
                    committed_search.set(String::new());
                    search_results.set(None);
                    is_searching.set(false);
                },
                on_refresh: move |_| {
                    if search_active {
                        run_search.call(committed_search.read().clone());
                    } else {
                        refresh.call(());
                    }
                },
                reading_list_count: *reading_list_count.read(),
                show_wot_toggle: is_open_surface,
                wot_only: wot_pref,
                on_toggle_wot: move |_| {
                    let next = !*open_feed_wot_only.peek();
                    open_feed_wot_only.set(next);
                },
            }

            if active_lens != ArticlesLens::ReadingList {
                ArticlesTopicBar {
                    topics: trending_topics.read().clone(),
                    selected_topic: active_topic.clone(),
                    on_select_topic: move |next| selected_topic.set(next),
                }
            }

            div { class: "max-w-[1280px] mx-auto px-4 sm:px-6 lg:px-8 py-6",
                if active_lens == ArticlesLens::ReadingList {
                    ArticlesReadingListView {
                        counts: counts_map.read().clone(),
                        progress_map: reading_progress.read().clone(),
                        on_tag_click,
                        on_browse_global: move |_| {
                            requested_lens.set(ArticlesLens::Global);
                            effective_lens.set(ArticlesLens::Global);
                        },
                    }
                } else {
                    if search_active {
                        div { class: "mb-5 flex items-center justify-between gap-3 px-4 py-2.5 rounded-xl bg-muted/50 border border-border text-sm",
                            div { class: "text-muted-foreground",
                                if *is_searching.read() {
                                    "Searching Nostr articles for \"{committed_search}\"…"
                                } else if show_wot_active {
                                    "Found {articles_snapshot.len()} articles in your Web of Trust matching \"{committed_search}\""
                                } else {
                                    "Found {articles_snapshot.len()} articles matching \"{committed_search}\""
                                }
                            }
                            button {
                                r#type: "button",
                                class: "text-xs font-semibold text-blue-500 hover:underline cursor-pointer shrink-0",
                                onclick: move |_| {
                                    search_query.set(String::new());
                                    committed_search.set(String::new());
                                    search_results.set(None);
                                    is_searching.set(false);
                                },
                                "Clear search"
                            }
                        }
                    }

                    if let Some(ref err) = error_msg {
                        div { class: "mb-6 p-4 rounded-xl bg-destructive/10 border border-destructive/40 text-destructive flex items-center justify-between gap-4",
                            p { class: "text-sm", "Failed to load articles: {err}" }
                            button {
                                r#type: "button",
                                class: "px-3 py-1.5 text-xs font-semibold bg-destructive text-destructive-foreground rounded-lg hover:opacity-90 transition cursor-pointer shrink-0",
                                onclick: move |_| refresh.call(()),
                                "Try Again"
                            }
                        }
                    }

                    NewItemsNotice {
                        count: *new_items.count.read(),
                        singular: "article",
                        plural: "articles",
                        sticky_top_class: Some("top-[57px]"),
                        on_show: move |_| new_items.show.call(()),
                    }

                    if !*ready.read() {
                        ClientInitializing {}
                    } else if show_initial_loading || (*is_searching.read() && articles_snapshot.is_empty()) {
                        div { class: "space-y-8",
                            if view_mode == ArticlesViewMode::Stream {
                                div { class: "max-w-[820px] mx-auto",
                                    for i in 0..5 {
                                        ArticleStreamRowSkeleton { key: "init-stream-{i}" }
                                    }
                                }
                            } else {
                                ArticleFrontPageSkeleton {}
                                div { class: "grid grid-cols-1 md:grid-cols-2 xl:grid-cols-3 gap-5",
                                    for i in 0..6 {
                                        ArticleCardSkeleton { key: "init-card-{i}" }
                                    }
                                }
                            }
                        }
                    } else if articles_snapshot.is_empty() {
                        ArticlesEmptyState {
                            lens: active_lens,
                            selected_topic: active_topic.clone(),
                            search_active,
                            wot_only_active: show_wot_active,
                            has_interests: !user_interests.read().is_empty(),
                            has_length_filter: *length_filter.read() != ReadLengthFilter::All,
                            on_clear_wot: move |_| open_feed_wot_only.set(false),
                            on_clear_filters: move |_| {
                                selected_topic.set(None);
                                length_filter.set(ReadLengthFilter::All);
                                sort_order.set(ArticleSort::Newest);
                                search_query.set(String::new());
                                committed_search.set(String::new());
                                search_results.set(None);
                            },
                            on_switch_global: move |_| {
                                selected_topic.set(None);
                                requested_lens.set(ArticlesLens::Global);
                                effective_lens.set(ArticlesLens::Global);
                            },
                            on_refresh: move |_| refresh.call(()),
                        }
                    } else {
                        ArticlesEditorialContent {
                            articles: articles_snapshot,
                            view_mode,
                            is_filtered,
                            show_wot_cue: is_open_surface,
                            counts: counts_map.read().clone(),
                            progress_map: reading_progress.read().clone(),
                            on_tag_click,
                            has_more: !search_active && *has_more.read(),
                            loading_more: *loading_more.read(),
                            load_more_error: load_more_error.read().is_some(),
                            sentinel_id,
                            on_retry_load_more: move |_| retry_load_more.call(()),
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn ArticlesEmptyState(
    lens: ArticlesLens,
    selected_topic: Option<String>,
    search_active: bool,
    wot_only_active: bool,
    has_interests: bool,
    has_length_filter: bool,
    on_clear_wot: EventHandler<()>,
    on_clear_filters: EventHandler<()>,
    on_switch_global: EventHandler<()>,
    on_refresh: EventHandler<()>,
) -> Element {
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let (heading, subtitle) = if wot_only_active {
        (
            "No articles from your Web of Trust yet",
            "No recent essays in this view match your Web of Trust. Disable WoT filtering to browse all writers.",
        )
    } else if search_active {
        (
            "No matching articles",
            "Try broader keywords or clear your search filter to browse the latest essays.",
        )
    } else if selected_topic.is_some() || has_length_filter {
        (
            "No essays match these filters",
            "Clear your active topic or reading-time filter to view more long-form writing.",
        )
    } else if lens == ArticlesLens::Interests && !has_interests {
        (
            "No NIP-51 Interests configured yet",
            "Add topics to your Nostr Interest List (kind 10015), or pick a topic from the Global broadsheet.",
        )
    } else if lens == ArticlesLens::Following {
        (
            "No essays from people you follow yet",
            "Explore the Global broadsheet to discover long-form writers across Nostr.",
        )
    } else {
        (
            "No articles found yet",
            "Long-form NIP-23 essays from connected relays will appear here.",
        )
    };

    rsx! {
        div { class: "py-16 px-6 text-center rounded-2xl border border-dashed border-border bg-card/40 max-w-xl mx-auto space-y-4",
            div { class: "w-12 h-12 rounded-full nb-orb-surface text-blue-500 flex items-center justify-center mx-auto",
                if wot_only_active {
                    ShieldIcon { class: "w-6 h-6 text-emerald-500".to_string() }
                } else if lens == ArticlesLens::Interests {
                    SparklesIcon { class: "w-6 h-6".to_string() }
                } else {
                    BookOpenIcon { class: "w-6 h-6".to_string() }
                }
            }
            h2 { class: "nb-font-editorial text-2xl font-bold text-foreground", "{heading}" }
            p { class: "text-sm text-muted-foreground leading-relaxed", "{subtitle}" }
            div { class: "flex items-center justify-center flex-wrap gap-2.5 pt-2",
                if wot_only_active {
                    button {
                        r#type: "button",
                        class: "px-4 py-2 rounded-full text-sm font-semibold bg-gradient-to-r from-blue-500 to-blue-600 text-white shadow-sm hover:opacity-95 transition cursor-pointer",
                        onclick: move |_| on_clear_wot.call(()),
                        "Show all essays"
                    }
                } else if search_active || selected_topic.is_some() || has_length_filter {
                    button {
                        r#type: "button",
                        class: "px-4 py-2 rounded-full text-sm font-semibold bg-gradient-to-r from-blue-500 to-blue-600 text-white shadow-sm hover:opacity-95 transition cursor-pointer",
                        onclick: move |_| on_clear_filters.call(()),
                        "Clear Filters"
                    }
                } else if lens != ArticlesLens::Global {
                    button {
                        r#type: "button",
                        class: "px-4 py-2 rounded-full text-sm font-semibold bg-gradient-to-r from-blue-500 to-blue-600 text-white shadow-sm hover:opacity-95 transition cursor-pointer",
                        onclick: move |_| on_switch_global.call(()),
                        "Browse Global Essays"
                    }
                } else {
                    button {
                        r#type: "button",
                        class: "px-4 py-2 rounded-full text-sm font-semibold border border-border text-foreground hover:bg-accent transition cursor-pointer",
                        onclick: move |_| on_refresh.call(()),
                        "Refresh"
                    }
                }
                if has_signer {
                    Link {
                        to: Route::ArticleNew { edit: None },
                        class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-full text-sm font-medium border border-border text-foreground hover:bg-accent transition",
                        PenSquareIcon { class: "w-4 h-4".to_string() }
                        span { "Write an Article" }
                    }
                }
            }
        }
    }
}
