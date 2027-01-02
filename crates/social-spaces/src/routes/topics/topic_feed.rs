use nostrblue_protocol::CompactSortExt;
use crate::components::topic::{
    BoardViewMode, TopicCatalogCard, TopicInfoCard, TopicTrustFilter, TopicsHeader,
};
use crate::components::{TopicPostCard, TopicPostComposer};
use crate::hooks::{
    use_infinite_scroll_with_generation, use_stale_guard, use_windowed_list_scoped, WindowConfig,
};
use crate::stores::auth_store;
use crate::stores::nostr_client::{self, CLIENT_INITIALIZED, HAS_SIGNER};
use crate::stores::profiles::prefetch_profiles;
use crate::stores::subscription_manager;
use crate::stores::topic_store::{
    compute_hot_score, fetch_topic_metadata, fetch_topic_pins, fetch_topic_posts,
    fetch_votes_batch, is_topic_post, is_topic_subscribed, nip7d_topic_posts_filter,
    parse_topic_post, query_topic_posts_from_db, query_votes_from_db, subscribe_to_topic,
    summarize_threads, topic_posts_filter, unsubscribe_from_topic, TopicMetadata, TopicPost,
    TopicThreadSummary, VoteCounts,
};
use dioxus::prelude::*;
use nostr_sdk::prelude::*;
use std::collections::{HashMap, HashSet};

#[component]
pub fn TopicFeed(topic: String) -> Element {
    let mut topic_sig = use_signal(|| topic.clone());
    use_effect(use_reactive!(|topic| {
        topic_sig.set(topic);
    }));

    let mut sort_mode = use_signal(|| "bump".to_string());
    let view_mode = use_signal(|| BoardViewMode::Board);
    let trust_filter = use_signal(|| TopicTrustFilter::All);
    let mut posts = use_signal(Vec::<TopicPost>::new);
    let mut vote_counts = use_signal(HashMap::<String, VoteCounts>::new);
    let mut has_more = use_signal(|| true);
    let mut pagination_loading = use_signal(|| false);
    let mut subscribing = use_signal(|| false);
    let has_signer = *HAS_SIGNER.read();
    let mut loading = use_signal(|| true);
    let mut loading_new = use_signal(|| false);
    let mut pending_posts = use_signal(Vec::<TopicPost>::new);
    let pending_count = use_memo(move || pending_posts.read().len());
    let mut subscription_ids = use_signal(Vec::<subscription_manager::SpawnedSubscription>::new);
    let stale = use_stale_guard();
    let list_generation = use_stale_guard();
    let mut topic_metadata = use_signal(|| None::<TopicMetadata>);
    let mut pinned_ids = use_signal(Vec::<String>::new);
    let pin_refresh = use_signal(|| 0u32);
    let _ = pin_refresh;

    use_drop(move || {
        stale.bump();
        let ids: Vec<subscription_manager::SpawnedSubscription> =
            subscription_ids.write().drain(..).collect();
        if !ids.is_empty() {
            crate::platform::spawn::spawn_forever_catch_unwind(
                "topic_feed_unmount",
                async move {
                    for sub in ids {
                        sub.shutdown().await;
                    }
                },
            );
        }
    });

    use_effect(move || {
        let client_initialized = *CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        let current_topic = topic_sig.read().clone();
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
        posts.set(Vec::new());
        vote_counts.write().clear();
        topic_metadata.set(None);
        pinned_ids.set(Vec::new());
        pending_posts.set(Vec::new());
        has_more.set(true);
        loading.set(true);
        loading_new.set(false);

        spawn(async move {
            if stale.is_stale(token) {
                return;
            }
            let is_stale = || stale.is_stale(token);

            let filter_1111 = topic_posts_filter(&current_topic, 30, None);
            let filter_11 = nip7d_topic_posts_filter(&current_topic, 30, None);
            let (db_1111, db_11) = futures::future::join(
                query_topic_posts_from_db(filter_1111),
                query_topic_posts_from_db(filter_11),
            )
            .await;
            let mut db_posts = Vec::new();
            let mut db_seen = HashSet::new();
            for p in db_1111.into_iter().chain(db_11.into_iter()) {
                if db_seen.insert(p.id.clone()) {
                    db_posts.push(p);
                }
            }
            db_posts.sort_compact_by_key(|p| std::cmp::Reverse(p.created_at));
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
            let result = fetch_topic_posts(&current_topic, 30, None).await;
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

            // Fetch topic metadata and pins
            if let Some(meta) = fetch_topic_metadata(&current_topic).await {
                if is_stale() {
                    return;
                }
                let creator_pk = meta.creator_pubkey.clone();
                topic_metadata.set(Some(meta));
                let pins = fetch_topic_pins(&current_topic, &creator_pk).await;
                if is_stale() {
                    return;
                }
                pinned_ids.set(pins);
            }

            if is_stale() {
                return;
            }
            if let Some(client) = nostr_client::get_client() {
                let topic_hashtag = format!("#{}", current_topic);
                let now_ts = Timestamp::from_secs(crate::platform::timestamp::now_secs());
                let sub_filter_1111 = Filter::new()
                    .kind(Kind::Comment)
                    .custom_tags(SingleLetterTag::from_char('I').unwrap(), [topic_hashtag])
                    .custom_tag(SingleLetterTag::from_char('K').unwrap(), "#".to_string())
                    .since(now_ts);
                let sub_filter_11 = Filter::new()
                    .kind(Kind::Custom(nostrblue_protocol::topics::KIND_NIP7D_THREAD))
                    .hashtag(current_topic.to_ascii_lowercase())
                    .since(now_ts);

                let mut pending = pending_posts;
                let current_posts = posts;
                let stale_check = stale;
                let stale_token = token;
                let topic_for_cb = current_topic.clone();
                #[allow(clippy::arc_with_non_send_sync)] // signals are thread-local; same contract as use_relay_subscription
                let on_event: subscription_manager::OnEvent = std::sync::Arc::new(
                    std::sync::Mutex::new(Box::new(move |event: &nostr::event::Event| {
                        if !is_topic_post(event) {
                            return;
                        }
                        let Some(post) = parse_topic_post(event) else {
                            return;
                        };
                        if !post.topic.eq_ignore_ascii_case(&topic_for_cb) {
                            return;
                        }
                        let already_buffered =
                            pending.peek().iter().any(|p| p.id == post.id);
                        let already_in_feed =
                            current_posts.peek().iter().any(|p| p.id == post.id);
                        if !already_buffered && !already_in_feed {
                            let author_pk = post.pubkey.clone();
                            spawn(async move {
                                let _ = crate::stores::profiles::fetch_profile(author_pk).await;
                            });
                            pending.write().push(post);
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
                    subscription_manager::SubTarget::AutoMulti(vec![
                        sub_filter_1111,
                        sub_filter_11,
                    ]),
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
                        log::warn!("Failed to subscribe to topic real-time: {}", e);
                    }
                }
            }
        });
    });

    let _wot_v = *crate::stores::social::wot_store::WOT_VERSION.read();
    let tf = *trust_filter.read();
    let vm = *view_mode.read();
    let all_posts_snapshot = posts.read().clone();
    let summaries = summarize_threads(&all_posts_snapshot);

    let sorted_posts: Vec<TopicPost> = {
        let current_posts: Vec<TopicPost> = all_posts_snapshot
            .into_iter()
            .filter(|p| p.is_root && tf.allows(&p.pubkey, p.pow_bits))
            .collect();
        let votes = vote_counts.read().clone();
        let mode = sort_mode.read().clone();
        match mode.as_str() {
            "bump" => {
                let mut bumped = current_posts;
                bumped.sort_compact_by_key(|p| {
                    let bump = summaries
                        .get(&p.id)
                        .map(|s| s.last_bump_at)
                        .unwrap_or(p.created_at)
                        .max(p.created_at);
                    std::cmp::Reverse(bump)
                });
                bumped
            }
            "hot" => {
                let now = crate::platform::timestamp::now_secs();
                let mut scored: Vec<(TopicPost, f64)> = current_posts
                    .into_iter()
                    .map(|p| {
                        let vc = votes.get(&p.id).cloned().unwrap_or_default();
                        let rc = summaries.get(&p.id).map(|s| s.reply_count).unwrap_or(0);
                        let score = compute_hot_score(&vc, rc, 0, p.created_at, now);
                        (p, score)
                    })
                    .collect();
                scored.sort_compact_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
                scored.into_iter().map(|(p, _)| p).collect()
            }
            "top" => {
                let mut top: Vec<(TopicPost, i64)> = current_posts
                    .into_iter()
                    .map(|p| {
                        let vc = votes.get(&p.id).cloned().unwrap_or_default();
                        let score = vc.score();
                        (p, score)
                    })
                    .collect();
                top.sort_compact_by_key(|b| std::cmp::Reverse(b.1));
                top.into_iter().map(|(p, _)| p).collect()
            }
            _ => current_posts,
        }
    };

    let mut accept_pending_posts = move || {
        let pending: Vec<TopicPost> = pending_posts.write().drain(..).collect();
        crate::stores::social::topic_store::merge_pending_posts(posts, pending);
    };

    let load_more = move || {
        if *pagination_loading.peek() || !*has_more.peek() {
            return;
        }
        let topic = topic_sig.read().clone();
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
            if let Ok(new_posts) = fetch_topic_posts(&topic, 30, until).await {
                if stale.is_stale(token) {
                    return;
                }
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
    let topic_val = topic_sig.read().clone();
    let is_subscribed = is_topic_subscribed(&topic_val);
    let my_pubkey = crate::stores::auth_store::get_pubkey();
    let is_creator = topic_metadata
        .read()
        .as_ref()
        .map(|m| my_pubkey.as_ref() == Some(&m.creator_pubkey))
        .unwrap_or(false);
    let creator_pk = topic_metadata
        .read()
        .as_ref()
        .map(|m| m.creator_pubkey.clone());

    rsx! {
        div { class: "min-h-screen",
            TopicsHeader {
                active_topic: Some(topic_val.clone()),
                view_mode: Some(view_mode),
                trust_filter: Some(trust_filter),
            }
            div {
                class: "w-full max-w-6xl mx-auto px-3 sm:px-5 py-4",
                div {
                    class: "flex items-center justify-between mb-4",
                    h1 { class: "text-2xl font-bold text-foreground", "#{topic_val}" }
                    div {
                        class: "flex items-center gap-2",
                        if has_signer {
                            button {
                                class: if is_subscribed {
                                    "px-4 py-1.5 text-xs font-semibold rounded-full border border-border text-muted-foreground hover:bg-destructive/10 hover:text-destructive transition cursor-pointer"
                                } else {
                                    "px-4 py-1.5 text-xs font-semibold rounded-full bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer"
                                },
                                disabled: *subscribing.read(),
                                onclick: move |_| {
                                    let topic = topic_sig.peek().clone();
                                    let currently = is_subscribed;
                                    subscribing.set(true);
                                    spawn(async move {
                                        let _ = if currently {
                                            unsubscribe_from_topic(&topic).await
                                        } else {
                                            subscribe_to_topic(&topic).await
                                        };
                                        subscribing.set(false);
                                    });
                                },
                                if *subscribing.read() { "…" }
                                else if is_subscribed { "Subscribed" }
                                else { "Subscribe" }
                            }
                        }
                    }
                }
                // Topic info card (metadata)
                if let Some(meta) = &*topic_metadata.read() {
                    TopicInfoCard {
                        metadata: meta.clone(),
                        is_creator,
                    }
                } else {
                    div { class: "mb-4",
                        Link {
                            to: crate::route_paths::topic_create(),
                            class: "text-xs text-primary hover:underline",
                            "+ Add board description & rules"
                        }
                    }
                }
                // Composer always available (supports signed-in Identity OR Session Anon / Fresh Burner)
                TopicPostComposer {
                    topic: Some(topic_val.clone()),
                    on_success: move |new_id: String| {
                        if let Some(cached) = crate::stores::topic_store::get_cached_topic_post(&new_id) {
                            posts.write().insert(0, cached);
                        }
                    },
                }
                div { class: "h-4" }
                div {
                    class: "flex gap-1 mb-4 border-b border-border overflow-x-auto scrollbar-none",
                    for (mode, label) in [("bump", "Bump Order"), ("new", "New"), ("hot", "Hot"), ("top", "Top")] {
                        {
                            let tab_class = if *sort_mode.read() == mode {
                                "px-4 py-2 text-sm font-semibold transition border-b-2 border-primary text-primary whitespace-nowrap cursor-pointer"
                            } else {
                                "px-4 py-2 text-sm font-medium transition text-muted-foreground hover:text-foreground whitespace-nowrap cursor-pointer"
                            };
                            rsx! {
                                button {
                                    key: "{mode}",
                                    r#type: "button",
                                    class: "{tab_class}",
                                    onclick: move |_| sort_mode.set(mode.to_string()),
                                    "{label}"
                                }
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
                            "Refreshing board…"
                        }
                    }
                }
                if *loading.read() && posts.read().is_empty() {
                    div { class: "flex justify-center py-12",
                        span { class: "inline-block w-6 h-6 border-2 border-primary border-t-transparent rounded-full animate-spin" }
                    }
                } else if sorted_posts.is_empty() {
                    div { class: "text-center py-12 text-muted-foreground border border-dashed border-border rounded-2xl",
                        "No threads on #{topic_val} yet. Start the conversation!"
                    }
                } else if vm == BoardViewMode::Catalog {
                    div { class: "grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-4 gap-3.5",
                        for post in sorted_posts.iter() {
                            TopicCatalogCard {
                                key: "tcat-{post.id}",
                                post: post.clone(),
                                summary: summaries.get(&post.id).cloned(),
                            }
                        }
                    }
                } else {
                    {
                        let pins = pinned_ids.read().clone();
                        let pinned_posts: Vec<TopicPost> = sorted_posts
                            .iter()
                            .filter(|p| pins.contains(&p.id))
                            .cloned()
                            .collect();
                        let regular_posts: Vec<TopicPost> = sorted_posts
                            .iter()
                            .filter(|p| !pins.contains(&p.id))
                            .cloned()
                            .collect();
                        let pins_for_pin = pins.clone();
                        let pins_for_regular = pins.clone();
                        let cp_pin = creator_pk.clone();
                        let cp_regular = creator_pk.clone();
                        let votes_snap = vote_counts.read().clone();
                        let pinned_cards: Vec<Element> = pinned_posts
                            .iter()
                            .map(|post| {
                                let post_id = post.id.clone();
                                let sum = summaries.get(&post_id).cloned();
                                let post = post.clone();
                                let vc = votes_snap.get(&post_id).cloned();
                                let cp = cp_pin.clone();
                                let pins = pins_for_pin.clone();
                                let topic = topic_sig.read().clone();
                                rsx! {
                                    TopicPostCard {
                                        key: "{post_id}",
                                        post,
                                        vote_counts: vc,
                                        summary: sum,
                                        is_pinned: true,
                                        creator_pubkey: cp.clone(),
                                        current_pins: pins,
                                        on_pin_toggle: move |_| {
                                            let t = topic.clone();
                                            let cp2 = cp.clone().unwrap_or_default();
                                            spawn(async move {
                                                let p = fetch_topic_pins(&t, &cp2).await;
                                                pinned_ids.set(p);
                                            });
                                        },
                                    }
                                }
                            })
                            .collect();
                        let topic_for_window = topic_val.clone();
                        rsx! {
                            if !pinned_cards.is_empty() {
                                div { class: "mb-3",
                                    p { class: "text-xs font-semibold text-muted-foreground mb-1.5 uppercase tracking-wider",
                                        "Pinned"
                                    }
                                    div { class: "flex flex-col gap-2.5",
                                        for card in pinned_cards {
                                            {card}
                                        }
                                    }
                                }
                            }
                            TopicRegularPostsWindow {
                                posts: regular_posts,
                                vote_counts: votes_snap,
                                summaries: summaries.clone(),
                                creator_pubkey: cp_regular,
                                current_pins: pins_for_regular,
                                topic: topic_for_window,
                                on_pins_updated: move |p: Vec<String>| pinned_ids.set(p),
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

/// Windowed topic post list keeping mounted DOM nodes bounded on active boards.
#[component]
fn TopicRegularPostsWindow(
    posts: Vec<TopicPost>,
    vote_counts: HashMap<String, VoteCounts>,
    summaries: HashMap<String, TopicThreadSummary>,
    creator_pubkey: Option<String>,
    current_pins: Vec<String>,
    topic: String,
    on_pins_updated: EventHandler<Vec<String>>,
) -> Element {
    let list_container_id = use_hook(|| format!("topic-posts-window-{}", uuid::Uuid::new_v4()));
    let head_key = posts.first().map(|p| p.id.clone());
    let slice = use_windowed_list_scoped(
        posts.len(),
        head_key,
        Some(list_container_id.clone()),
        WindowConfig::FEED,
    );
    let visible = &posts[slice.range()];

    rsx! {
        div { id: "{list_container_id}", class: "flex flex-col gap-2.5",
            if slice.top_spacer_px > 0.0 {
                div {
                    style: "height: {slice.top_spacer_px}px;",
                    "aria-hidden": "true",
                }
            }
            for (offset, post) in visible.iter().enumerate() {
                {
                    let post_id = post.id.clone();
                    let sum = summaries.get(&post_id).cloned();
                    let vc = vote_counts.get(&post_id).cloned();
                    let cp = creator_pubkey.clone();
                    let pins = current_pins.clone();
                    let t_for_cb = topic.clone();
                    rsx! {
                        div {
                            key: "{post_id}",
                            class: "nb-virtual-item",
                            "data-virtual-index": "{slice.start + offset}",
                            TopicPostCard {
                                post: post.clone(),
                                vote_counts: vc,
                                summary: sum,
                                creator_pubkey: cp.clone(),
                                current_pins: pins,
                                on_pin_toggle: move |_| {
                                    let t = t_for_cb.clone();
                                    let cp2 = cp.clone().unwrap_or_default();
                                    spawn(async move {
                                        let p = fetch_topic_pins(&t, &cp2).await;
                                        on_pins_updated.call(p);
                                    });
                                },
                            }
                        }
                    }
                }
            }
            if slice.bottom_spacer_px > 0.0 {
                div {
                    style: "height: {slice.bottom_spacer_px}px;",
                    "aria-hidden": "true",
                }
            }
        }
    }
}
