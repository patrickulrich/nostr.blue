use crate::components::topic::{
    BoardViewMode, TopicCatalogCard, TopicTrustFilter, TopicsHeader,
};
use crate::components::TopicPostCard;
use crate::hooks::{use_infinite_scroll_with_generation, use_stale_guard};
use crate::stores::auth_store;
use crate::stores::nostr_client::{self, CLIENT_INITIALIZED};
use crate::stores::profiles::prefetch_profiles;
use crate::stores::subscription_manager;
use crate::stores::topic_store::{
    fetch_recent_posts, fetch_subscribed_feed, fetch_subscriptions, fetch_votes_batch,
    get_subscribed_topic_names, is_topic_post, query_topic_posts_from_db, query_votes_from_db,
    recent_topic_posts_filter, summarize_threads, TopicPost, VoteCounts,
};
use dioxus::prelude::*;
use nostr_sdk::prelude::*;
use std::collections::{HashMap, HashSet};

#[component]
pub fn TopicsHome() -> Element {
    let mut active_tab = use_signal(|| "recent".to_string());
    let view_mode = use_signal(|| BoardViewMode::Board);
    let trust_filter = use_signal(|| TopicTrustFilter::All);
    let mut posts = use_signal(Vec::<TopicPost>::new);
    let mut vote_counts = use_signal(HashMap::<String, VoteCounts>::new);
    let mut has_more = use_signal(|| true);
    let mut pagination_loading = use_signal(|| false);
    let mut loading = use_signal(|| true);
    let mut loading_new = use_signal(|| false);
    let mut pending_posts = use_signal(Vec::<TopicPost>::new);
    let pending_count = use_memo(move || pending_posts.read().len());
    let mut subscription_ids = use_signal(Vec::<subscription_manager::SpawnedSubscription>::new);
    let stale = use_stale_guard();
    let list_generation = use_stale_guard();

    use_drop(move || {
        stale.bump();
        let ids: Vec<subscription_manager::SpawnedSubscription> =
            subscription_ids.write().drain(..).collect();
        if !ids.is_empty() {
            crate::platform::spawn::spawn_forever_catch_unwind(
                "topics_home_unmount",
                async move {
                    for sub in ids {
                        sub.shutdown().await;
                    }
                },
            );
        }
    });

    let _subscriptions = use_resource(move || async move {
        if let Some(pk) = auth_store::get_pubkey()
            && let Ok(pubkey) = PublicKey::from_hex(&pk) {
                let _ = fetch_subscriptions(pubkey).await;
            }
    });

    use_effect(move || {
        let client_initialized = *CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        let tab = active_tab.read().clone();
        let token = stale.bump();

        let ids: Vec<subscription_manager::SpawnedSubscription> =
            subscription_ids.write().drain(..).collect();
        if !ids.is_empty() {
            spawn(async move {
                for sub in ids {
                    sub.shutdown().await;
                }
            });
        }
        pending_posts.set(Vec::new());
        loading.set(true);
        loading_new.set(false);

        spawn(async move {
            if stale.is_stale(token) {
                return;
            }
            let is_stale = || stale.is_stale(token);

            let filter = if tab == "feed" {
                let subscribed = get_subscribed_topic_names();
                if subscribed.is_empty() {
                    loading.set(false);
                    posts.set(Vec::new());
                    list_generation.bump();
                    return;
                }
                let topic_hashtags: Vec<String> = subscribed
                    .iter()
                    .map(|t| format!("#{}", t))
                    .collect();
                Filter::new()
                    .kind(Kind::Comment)
                    .custom_tags(SingleLetterTag::from_char('I').unwrap(), topic_hashtags)
                    .custom_tag(SingleLetterTag::from_char('K').unwrap(), "#".to_string())
                    .limit(30)
            } else {
                recent_topic_posts_filter(30, None, None)
            };

            let db_posts = query_topic_posts_from_db(filter.clone()).await;
            if is_stale() {
                return;
            }
            if !db_posts.is_empty() {
                let pubkeys: Vec<String> = db_posts.iter().map(|p| p.pubkey.clone()).collect();
                spawn(prefetch_profiles(pubkeys));
                let event_ids: Vec<EventId> = db_posts
                    .iter()
                    .filter_map(|p| EventId::from_hex(&p.id).ok())
                    .collect();
                let user_pk =
                    auth_store::get_pubkey().and_then(|pk| PublicKey::from_hex(&pk).ok());
                let db_votes = query_votes_from_db(event_ids, user_pk).await;
                vote_counts.write().extend(db_votes);
                has_more.set(db_posts.len() >= 30);
                posts.set(db_posts);
                list_generation.bump();
                loading.set(false);
                loading_new.set(true);
            }

            if is_stale() {
                return;
            }
            let result = if tab == "feed" {
                let subscribed = get_subscribed_topic_names();
                fetch_subscribed_feed(&subscribed, 30, None).await
            } else {
                fetch_recent_posts(30, None).await
            };

            if is_stale() {
                return;
            }
            if let Ok(fetched) = result {
                let pubkeys: Vec<String> = fetched.iter().map(|p| p.pubkey.clone()).collect();
                spawn(prefetch_profiles(pubkeys));
                let event_ids: Vec<EventId> = fetched
                    .iter()
                    .filter_map(|p| EventId::from_hex(&p.id).ok())
                    .collect();
                let user_pk =
                    auth_store::get_pubkey().and_then(|pk| PublicKey::from_hex(&pk).ok());
                if let Ok(votes) = fetch_votes_batch(event_ids, user_pk).await {
                    if is_stale() {
                        return;
                    }
                    vote_counts.write().extend(votes);
                }
                if is_stale() {
                    return;
                }
                has_more.set(fetched.len() >= 30);
                posts.set(fetched);
                list_generation.bump();
            }
            loading.set(false);
            loading_new.set(false);

            if is_stale() {
                return;
            }
            if let Some(client) = nostr_client::get_client() {
                let sub_filter = if tab == "feed" {
                    let subscribed = get_subscribed_topic_names();
                    if subscribed.is_empty() {
                        return;
                    }
                    let topic_hashtags: Vec<String> = subscribed
                        .iter()
                        .map(|t| format!("#{}", t))
                        .collect();
                    Filter::new()
                        .kind(Kind::Comment)
                        .custom_tags(
                            SingleLetterTag::from_char('I').unwrap(),
                            topic_hashtags,
                        )
                        .custom_tag(
                            SingleLetterTag::from_char('K').unwrap(),
                            "#".to_string(),
                        )
                        .since(Timestamp::from_secs(crate::platform::timestamp::now_secs()))
                } else {
                    Filter::new()
                        .kind(Kind::Comment)
                        .custom_tag(
                            SingleLetterTag::from_char('K').unwrap(),
                            "#".to_string(),
                        )
                        .since(Timestamp::from_secs(crate::platform::timestamp::now_secs()))
                };

                let mut pending = pending_posts;
                let current_posts = posts;
                let stale_check = stale;
                let stale_token = token;
                #[allow(clippy::arc_with_non_send_sync)] // signals are thread-local; same contract as use_relay_subscription
                let on_event: subscription_manager::OnEvent = std::sync::Arc::new(
                    std::sync::Mutex::new(Box::new(move |event: &nostr::event::Event| {
                        if event.kind != Kind::Comment || !is_topic_post(event) {
                            return;
                        }
                        if crate::utils::event::is_thread_reply(event) {
                            return;
                        }
                        if let Some(post) = crate::stores::topic_store::parse_topic_post(event) {
                            let already_buffered =
                                pending.read().iter().any(|p| p.id == post.id);
                            let already_in_feed =
                                current_posts.read().iter().any(|p| p.id == post.id);
                            if !already_buffered && !already_in_feed {
                                let author_pk = post.pubkey.clone();
                                spawn(async move {
                                    let _ =
                                        crate::stores::profiles::fetch_profile(author_pk).await;
                                });
                                pending.write().push(post);
                            }
                        }
                    })),
                );
                #[allow(clippy::arc_with_non_send_sync)]
                let cb_is_stale: subscription_manager::StaleCheck =
                    std::sync::Arc::new(std::sync::Mutex::new(Box::new(move || {
                        stale_check.is_stale(stale_token)
                    })));
                match subscription_manager::spawn_subscription(
                    client,
                    subscription_manager::SubTarget::Auto(sub_filter),
                    None,
                    cb_is_stale,
                    on_event,
                )
                .await
                {
                    Ok(sub) => {
                        if is_stale() {
                            sub.shutdown().await;
                            return;
                        }
                        subscription_ids.write().push(sub);
                    }
                    Err(e) => {
                        log::warn!("Failed to subscribe to topics real-time: {}", e);
                    }
                }
            }
        });
    });

    let mut accept_pending_posts = move || {
        let pending: Vec<TopicPost> = pending_posts.write().drain(..).collect();
        crate::stores::social::topic_store::merge_pending_posts(posts, pending);
    };

    let load_more = move || {
        if *pagination_loading.peek() || !*has_more.peek() {
            return;
        }
        let tab = active_tab.read().clone();
        let current_posts = posts.read().clone();
        let token = stale.current();
        pagination_loading.set(true);
        spawn(async move {
            let until = current_posts.last().map(|p| p.created_at.saturating_sub(1));
            if until == Some(0) {
                if !stale.is_stale(token) {
                    has_more.set(false);
                    pagination_loading.set(false);
                }
                return;
            }
            let result = if tab == "feed" {
                let subscribed = get_subscribed_topic_names();
                fetch_subscribed_feed(&subscribed, 30, until).await
            } else {
                fetch_recent_posts(30, until).await
            };
            if stale.is_stale(token) {
                return;
            }

            if let Ok(new_posts) = result {
                let raw_len = new_posts.len();

                let new_unique: Vec<TopicPost> = {
                    let mut guard = posts.write();
                    let existing: HashSet<String> =
                        guard.iter().map(|p| p.id.clone()).collect();
                    let unique: Vec<TopicPost> = new_posts
                        .into_iter()
                        .filter(|p| !existing.contains(&p.id))
                        .collect();
                    guard.extend(unique.iter().cloned());
                    unique
                };
                has_more.set(raw_len >= 30 && !new_unique.is_empty());

                let pubkeys: Vec<String> =
                    new_unique.iter().map(|p| p.pubkey.clone()).collect();
                spawn(prefetch_profiles(pubkeys));

                let event_ids: Vec<EventId> = new_unique
                    .iter()
                    .filter_map(|p| EventId::from_hex(&p.id).ok())
                    .collect();
                let user_pk =
                    auth_store::get_pubkey().and_then(|pk| PublicKey::from_hex(&pk).ok());
                if let Ok(votes) = fetch_votes_batch(event_ids, user_pk).await
                    && !stale.is_stale(token)
                {
                    vote_counts.write().extend(votes);
                }
            }
            if !stale.is_stale(token) {
                pagination_loading.set(false);
            }
        });
    };

    let sentinel_id =
        use_infinite_scroll_with_generation(load_more, has_more, pagination_loading, list_generation);

    let _wot_v = *crate::stores::social::wot_store::WOT_VERSION.read();
    let tf = *trust_filter.read();
    let vm = *view_mode.read();
    let all_posts = posts.read().clone();
    let summaries = summarize_threads(&all_posts);
    let visible_roots: Vec<TopicPost> = all_posts
        .into_iter()
        .filter(|p| p.is_root && tf.allows(&p.pubkey, p.pow_bits))
        .collect();

    rsx! {
        div { class: "min-h-screen",
            TopicsHeader {
                view_mode: Some(view_mode),
                trust_filter: Some(trust_filter),
            }
            div { class: "w-full max-w-6xl mx-auto px-3 sm:px-5 py-4",
                {
                    let tab_val = active_tab.read().clone();
                    let feed_class = if tab_val == "feed" {
                        "px-4 py-2 text-sm font-semibold transition border-b-2 border-primary text-primary cursor-pointer"
                    } else {
                        "px-4 py-2 text-sm font-medium transition text-muted-foreground hover:text-foreground cursor-pointer"
                    };
                    let recent_class = if tab_val == "recent" {
                        "px-4 py-2 text-sm font-semibold transition border-b-2 border-primary text-primary cursor-pointer"
                    } else {
                        "px-4 py-2 text-sm font-medium transition text-muted-foreground hover:text-foreground cursor-pointer"
                    };
                    rsx! {
                        div { class: "flex gap-1 mb-4 border-b border-border",
                            button {
                                r#type: "button",
                                class: "{feed_class}",
                                onclick: move |_| active_tab.set("feed".to_string()),
                                "Your Feed"
                            }
                            button {
                                r#type: "button",
                                class: "{recent_class}",
                                onclick: move |_| active_tab.set("recent".to_string()),
                                "Recent"
                            }
                        }
                    }
                }
                if *pending_count.read() > 0 {
                    {
                        let count = *pending_count.read();
                        let post_text = if count == 1 { "post" } else { "posts" };
                        rsx! {
                            div {
                                class: "sticky top-[53px] z-10 mb-3 rounded-xl bg-primary hover:bg-primary/90 transition-colors cursor-pointer",
                                onclick: move |_| accept_pending_posts(),
                                div { class: "px-4 py-2 text-center",
                                    span { class: "text-primary-foreground text-xs font-semibold",
                                        "Show {count} new {post_text}"
                                    }
                                }
                            }
                        }
                    }
                }
                if *loading_new.read() && !posts.read().is_empty() {
                    div { class: "mb-3 rounded-xl bg-muted/80 px-4 py-2 text-center",
                        span { class: "inline-flex items-center gap-2 text-xs text-muted-foreground",
                            span { class: "inline-block w-3.5 h-3.5 border-2 border-current border-t-transparent rounded-full animate-spin" }
                            "Refreshing threads…"
                        }
                    }
                }
                if *loading.read() && posts.read().is_empty() {
                    div { class: "flex justify-center py-12",
                        span { class: "inline-block w-6 h-6 border-2 border-primary border-t-transparent rounded-full animate-spin" }
                    }
                } else if visible_roots.is_empty() {
                    div { class: "text-center py-12 text-muted-foreground space-y-1 border border-dashed border-border rounded-2xl",
                        if *active_tab.read() == "feed" {
                            p { class: "text-sm font-medium text-foreground", "No posts in your subscribed boards yet." }
                            p { class: "text-xs", "Use the Board Switcher above to explore and subscribe." }
                        } else {
                            p { class: "text-sm font-medium text-foreground", "No matching threads found." }
                        }
                    }
                } else if vm == BoardViewMode::Catalog {
                    div { class: "grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-4 gap-3.5",
                        for post in visible_roots.iter() {
                            TopicCatalogCard {
                                key: "cat-{post.id}",
                                post: post.clone(),
                                summary: summaries.get(&post.id).cloned(),
                                show_topic_badge: true,
                            }
                        }
                    }
                } else {
                    div { class: "flex flex-col gap-2.5",
                        for post in visible_roots.iter() {
                            TopicPostCard {
                                key: "{post.id}",
                                post: post.clone(),
                                vote_counts: vote_counts.read().get(&post.id).cloned(),
                                summary: summaries.get(&post.id).cloned(),
                                show_topic_badge: true,
                            }
                        }
                    }
                }
                if *has_more.read() {
                    div {
                        id: "{sentinel_id}",
                        class: "p-8 flex justify-center",
                        if *pagination_loading.read() {
                            span { class: "flex items-center gap-2 text-muted-foreground text-xs",
                                span { class: "inline-block w-4 h-4 border-2 border-current border-t-transparent rounded-full animate-spin" }
                                "Loading more…"
                            }
                        }
                    }
                }
            }
        }
    }
}
