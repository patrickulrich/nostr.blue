//! Topic Thread Detail Page
//! Full thread with `Chronological (>>short_id quotes, inline quote preview, backlinks)`
//! AND `Threaded` views, Reply on every node, Anon/PoW composer, and live reply subscription.
use crate::components::icons::{ArrowLeftIcon, HashIcon, MessageCircleIcon, XIcon};
use crate::components::topic::VoteColumn;
use crate::components::{
    ClientInitializing, PublishQueueIndicator, RichContent, ThreadView, TopicPostCard,
    TopicPostComposer, UserAvatar,
};
use crate::hooks::{use_mute_block_cache, use_stale_guard};
use crate::stores::auth_store;
use crate::stores::nostr_client::{self, CLIENT_INITIALIZED};
use crate::stores::profiles::{get_cached_profile_tracked, prefetch_profiles};
use crate::stores::subscription_manager;
use crate::stores::topic_store::{
    build_topic_thread_tree, build_topic_thread_tree_for_root, fetch_post_by_id,
    fetch_post_replies, fetch_topic_metadata, fetch_topic_pins, fetch_votes_batch,
    parse_topic_post, TopicPost, VoteCounts,
};
use crate::utils::format::format_relative_time_or;
use dioxus::prelude::*;
use nostr_sdk::prelude::*;
use nostrblue_protocol::topics::{
    build_backlinks_map, compute_tripcode_badge, extract_quote_refs, short_post_id,
    DEFAULT_ANON_POW_BITS,
};
use std::collections::HashMap;
use std::rc::Rc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum ThreadDisplayMode {
    #[default]
    Chronological,
    Threaded,
}

fn decode_post_id(post_id: &str) -> String {
    crate::utils::nips::nip19::parse_event_id(post_id)
        .map(|parsed| parsed.event_id.to_hex())
        .unwrap_or_else(|| post_id.to_string())
}

#[component]
pub fn TopicPostDetail(topic: String, post_id: String) -> Element {
    let mut post = use_signal(|| None::<TopicPost>);
    let mut flat_replies = use_signal(Vec::<TopicPost>::new);
    let mut vote_counts = use_signal(HashMap::<String, VoteCounts>::new);
    let mut loading = use_signal(|| true);
    let mut display_mode = use_signal(|| ThreadDisplayMode::Chronological);
    let mut reply_target = use_signal(|| None::<TopicPost>);
    let mut quote_insert = use_signal(|| None::<String>);
    let mut previewed_short_id = use_signal(|| None::<String>);
    let mut sub_handles = use_signal(Vec::<subscription_manager::SpawnedSubscription>::new);
    let (cached_muted_posts, cached_blocked_users, cached_muted_words) = use_mute_block_cache();
    let mut creator_pubkey = use_signal(|| None::<String>);
    let mut pinned_ids = use_signal(Vec::<String>::new);
    let guard = use_stale_guard();

    use_drop(move || {
        guard.bump();
        let handles: Vec<_> = sub_handles.write().drain(..).collect();
        if !handles.is_empty() {
            crate::platform::spawn::spawn_forever_catch_unwind(
                "topic_post_detail_unmount",
                async move {
                    for s in handles {
                        s.shutdown().await;
                    }
                },
            );
        }
    });

    let topic_for_effect = topic.clone();
    use_effect(use_reactive!(|(topic_for_effect, post_id)| {
        let topic = topic_for_effect;
        let client_initialized = *CLIENT_INITIALIZED.read();
        if !client_initialized {
            loading.set(false);
            return;
        }

        let stamp = guard.bump();
        let old_subs: Vec<_> = sub_handles.write().drain(..).collect();
        if !old_subs.is_empty() {
            spawn(async move {
                for s in old_subs {
                    s.shutdown().await;
                }
            });
        }

        let hex_id = decode_post_id(&post_id);
        loading.set(true);
        post.set(None);
        flat_replies.set(Vec::new());
        reply_target.set(None);
        previewed_short_id.set(None);

        spawn(async move {
            if let Ok(Some(fetched_post)) = fetch_post_by_id(&hex_id).await {
                if guard.is_stale(stamp) {
                    return;
                }
                let reply_posts = fetch_post_replies(&hex_id, &topic, 250)
                    .await
                    .unwrap_or_default();
                if guard.is_stale(stamp) {
                    return;
                }

                let mut pubkeys: Vec<String> =
                    reply_posts.iter().map(|p| p.pubkey.clone()).collect();
                pubkeys.push(fetched_post.pubkey.clone());
                spawn(prefetch_profiles(pubkeys));

                let mut all_event_ids: Vec<EventId> = reply_posts
                    .iter()
                    .filter_map(|p| EventId::from_hex(&p.id).ok())
                    .collect();
                if let Ok(id) = EventId::from_hex(&fetched_post.id) {
                    all_event_ids.push(id);
                }
                let user_pk =
                    auth_store::get_pubkey().and_then(|pk| PublicKey::from_hex(&pk).ok());
                if let Ok(votes) = fetch_votes_batch(all_event_ids, user_pk).await
                    && !guard.is_stale(stamp)
                {
                    vote_counts.write().extend(votes);
                }

                if !guard.is_stale(stamp) {
                    flat_replies.set(reply_posts);
                    post.set(Some(fetched_post.clone()));
                }

                // Live subscription for newly arriving replies in this thread
                // (covers both lowercase `#e` direct replies and uppercase `#E` NIP-7D/NIP-22 root-scoped replies)
                if let Some(client) = nostr_client::get_client() {
                    let since = Timestamp::from_secs(crate::platform::timestamp::now_secs());
                    let sub_filter_e = Filter::new()
                        .kind(Kind::Comment)
                        .custom_tag(SingleLetterTag::LOWERCASE_E, &hex_id)
                        .since(since);
                    let sub_filter_big_e = Filter::new()
                        .kind(Kind::Comment)
                        .custom_tag(SingleLetterTag::UPPERCASE_E, &hex_id)
                        .since(since);
                    let mut replies_sig = flat_replies;
                    let g_check = guard;
                    #[allow(clippy::arc_with_non_send_sync)]
                    let on_event: subscription_manager::OnEvent = std::sync::Arc::new(
                        std::sync::Mutex::new(Box::new(move |ev: &nostr::event::Event| {
                            if let Some(parsed) = parse_topic_post(ev) {
                                let already = replies_sig.peek().iter().any(|r| r.id == parsed.id);
                                if !already {
                                    let pk = parsed.pubkey.clone();
                                    spawn(async move {
                                        let _ = crate::stores::profiles::fetch_profile(pk).await;
                                    });
                                    replies_sig.write().push(parsed);
                                }
                            }
                        })),
                    );
                    #[allow(clippy::arc_with_non_send_sync)]
                    let is_stale_cb: subscription_manager::StaleCheck = std::sync::Arc::new(
                        std::sync::Mutex::new(Box::new(move || g_check.is_stale(stamp))),
                    );
                    if let Ok(sub) = subscription_manager::spawn_subscription(
                        client,
                        subscription_manager::SubTarget::AutoMulti(vec![
                            sub_filter_e,
                            sub_filter_big_e,
                        ]),
                        None,
                        is_stale_cb,
                        on_event,
                    )
                    .await
                    {
                        if guard.is_stale(stamp) {
                            sub.shutdown().await;
                        } else {
                            sub_handles.write().push(sub);
                        }
                    }
                }
            }

            if let Some(meta) = fetch_topic_metadata(&topic).await
                && !guard.is_stale(stamp)
            {
                creator_pubkey.set(Some(meta.creator_pubkey.clone()));
                let pins = fetch_topic_pins(&topic, &meta.creator_pubkey).await;
                if !guard.is_stale(stamp) {
                    pinned_ids.set(pins);
                }
            }

            if !guard.is_stale(stamp) {
                loading.set(false);
            }
        });
    }));

    let all_replies = flat_replies.read().clone();
    let muted_posts_snap = cached_muted_posts.read().clone();
    let blocked_users_snap = cached_blocked_users.read().clone();
    let muted_words_snap = cached_muted_words.read().clone();
    let my_pubkey_for_filter = auth_store::get_pubkey().unwrap_or_default();
    let replies_list: Vec<TopicPost> = all_replies
        .iter()
        .filter(|reply| {
            if let Some(ref muted_set) = muted_posts_snap
                && nostr_client::is_post_muted_cached(&reply.id, muted_set).unwrap_or(false)
            {
                return false;
            }
            if let Some(ref blocked_set) = blocked_users_snap
                && nostr_client::is_user_blocked_cached(&reply.pubkey, blocked_set).unwrap_or(false)
            {
                return false;
            }
            if let Some(ref words_set) = muted_words_snap
                && reply.pubkey != my_pubkey_for_filter
            {
                let hashtags: Vec<String> = reply
                    .event
                    .tags
                    .iter()
                    .filter(|tag| tag.kind() == "t")
                    .filter_map(|tag| tag.content().map(|s| s.to_string()))
                    .collect();
                if crate::utils::content_filter::contains_muted_word(
                    &reply.content,
                    &hashtags,
                    words_set,
                ) {
                    return false;
                }
            }
            true
        })
        .cloned()
        .collect();
    let reply_count = replies_list.len();
    let mode = *display_mode.read();

    // Build lookup map (`short_id -> TopicPost`) & reverse backlinks map (`short_id -> Vec<quoting short_ids>`)
    let mut by_short_id: HashMap<String, TopicPost> = HashMap::new();
    let mut pair_list: Vec<(String, String)> = Vec::new();
    let main_post_id_opt = post.read().as_ref().map(|op| op.id.clone());
    if let Some(ref op) = *post.read() {
        by_short_id.insert(short_post_id(&op.id), op.clone());
        pair_list.push((op.id.clone(), op.content.clone()));
    }
    for r in &replies_list {
        by_short_id.insert(short_post_id(&r.id), r.clone());
        pair_list.push((r.id.clone(), r.content.clone()));
    }
    let backlinks = build_backlinks_map(&pair_list);
    let thread_tree = if mode == ThreadDisplayMode::Threaded {
        if let Some(ref root_id) = main_post_id_opt {
            build_topic_thread_tree_for_root(root_id, all_replies.clone())
        } else {
            build_topic_thread_tree(all_replies.clone())
        }
    } else {
        Vec::new()
    };

    let active_composer_target = reply_target
        .read()
        .clone()
        .or_else(|| post.read().clone());

    rsx! {
        div { class: "min-h-screen",
            // Unified 52px frosted sticky header
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top",
                div { class: "max-w-5xl mx-auto h-[52px] px-3 sm:px-5 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        Link {
                            to: crate::route_paths::topic_feed(&(topic.clone())),
                            class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition shrink-0",
                            title: "Back to board",
                            ArrowLeftIcon { class: "w-4 h-4".to_string() }
                        }
                        HashIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                        span { class: "text-sm sm:text-base font-bold text-foreground truncate",
                            "{topic}"
                        }
                        span { class: "text-xs text-muted-foreground font-mono shrink-0",
                            {format!("· {reply_count} {}", if reply_count == 1 { "reply" } else { "replies" })}
                        }
                    }

                    div { class: "flex items-center gap-2 shrink-0",
                        div { class: "inline-flex items-center rounded-full bg-muted/80 p-0.5 text-xs",
                            button {
                                r#type: "button",
                                class: if mode == ThreadDisplayMode::Chronological {
                                    "px-2.5 py-1 rounded-full bg-background text-foreground font-semibold shadow-xs cursor-pointer"
                                } else {
                                    "px-2.5 py-1 rounded-full text-muted-foreground hover:text-foreground cursor-pointer"
                                },
                                onclick: move |_| display_mode.set(ThreadDisplayMode::Chronological),
                                "Board"
                            }
                            button {
                                r#type: "button",
                                class: if mode == ThreadDisplayMode::Threaded {
                                    "px-2.5 py-1 rounded-full bg-background text-foreground font-semibold shadow-xs cursor-pointer"
                                } else {
                                    "px-2.5 py-1 rounded-full text-muted-foreground hover:text-foreground cursor-pointer"
                                },
                                onclick: move |_| display_mode.set(ThreadDisplayMode::Threaded),
                                "Tree"
                            }
                        }
                        PublishQueueIndicator {}
                    }
                }
            }

            div { class: "w-full max-w-5xl mx-auto px-3 sm:px-5 py-4 space-y-4",
                if !*CLIENT_INITIALIZED.read() {
                    ClientInitializing {}
                } else if *loading.read() {
                    div { class: "flex justify-center py-12",
                        span { class: "inline-block w-6 h-6 border-2 border-primary border-t-transparent rounded-full animate-spin" }
                    }
                } else if let Some(main_post) = post.read().clone() {
                    // OP root card
                    TopicPostCard {
                        post: main_post.clone(),
                        vote_counts: vote_counts.read().get(&main_post.id).cloned(),
                        show_topic_badge: true,
                        cached_muted_posts: cached_muted_posts.read().clone(),
                        cached_blocked_users: cached_blocked_users.read().clone(),
                        cached_muted_words: cached_muted_words.read().clone(),
                        is_pinned: pinned_ids.read().contains(&main_post.id),
                        creator_pubkey: creator_pubkey.read().clone(),
                        current_pins: pinned_ids.read().clone(),
                    }

                    // Quote preview strip when user clicks any `>>short_id` or backlink
                    if let Some(ref preview_id) = *previewed_short_id.read()
                        && let Some(quoted) = by_short_id.get(preview_id)
                    {
                        div { class: "rounded-2xl border border-primary/40 bg-primary/5 p-3.5 space-y-1.5",
                            div { class: "flex items-center justify-between gap-2 text-xs",
                                span { class: "font-mono font-bold text-primary",
                                    "Preview >>{preview_id}"
                                }
                                button {
                                    r#type: "button",
                                    class: "p-1 rounded-full hover:bg-accent text-muted-foreground cursor-pointer",
                                    onclick: move |_| previewed_short_id.set(None),
                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                            p { class: "text-xs text-foreground whitespace-pre-wrap line-clamp-4",
                                "{quoted.content}"
                            }
                        }
                    }

                    // Replies list (Chronological Board mode vs Nested Tree mode)
                    if !replies_list.is_empty() {
                        div { class: "space-y-2.5",
                            h3 { class: "text-xs font-bold uppercase tracking-wide text-muted-foreground flex items-center gap-1.5",
                                MessageCircleIcon { class: "w-3.5 h-3.5".to_string() }
                                "Replies ({reply_count})"
                            }
                            if mode == ThreadDisplayMode::Chronological {
                                for reply in replies_list.iter() {
                                    {
                                        let r_short = short_post_id(&reply.id);
                                        let quotes = extract_quote_refs(&reply.content);
                                        let bls = backlinks.get(&r_short).cloned().unwrap_or_default();
                                        let profile = get_cached_profile_tracked(&reply.pubkey);
                                        let has_profile = profile.as_ref().and_then(|p| p.resolved_name()).is_some();
                                        let (anon_lbl, anon_tone) = compute_tripcode_badge(&reply.pubkey, &main_post.id);
                                        let author_name = profile
                                            .as_ref()
                                            .and_then(|p| p.resolved_name())
                                            .unwrap_or_else(|| anon_lbl.clone());
                                        let author_pic = profile.as_ref().and_then(|p| p.picture.clone());
                                        let vc = vote_counts.read().get(&reply.id).cloned().unwrap_or_default();
                                        let reply_clone_for_btn = reply.clone();
                                        let short_for_btn = r_short.clone();
                                        rsx! {
                                            article {
                                                key: "chr-{reply.id}",
                                                class: "flex gap-3 rounded-2xl border border-border/80 bg-card p-3.5",
                                                VoteColumn { post: reply.clone(), vote_counts: vc }
                                                div { class: "flex-1 min-w-0 space-y-2",
                                                    div { class: "flex items-center justify-between gap-2 flex-wrap text-xs text-muted-foreground",
                                                        div { class: "flex items-center gap-2 flex-wrap",
                                                            if has_profile {
                                                                Link {
                                                                    to: crate::route_paths::address(&(crate::utils::nips::nip19_urls::profile_route_id(&reply.pubkey))),
                                                                    class: "inline-flex items-center gap-1.5 font-semibold text-foreground hover:text-primary",
                                                                    UserAvatar {
                                                                        picture: author_pic,
                                                                        name: author_name.clone(),
                                                                        class: "w-5 h-5 rounded-full".to_string(),
                                                                        alt: author_name.clone(),
                                                                    }
                                                                    "{author_name}"
                                                                }
                                                            } else {
                                                                span { class: "px-2 py-0.5 rounded-full text-[11px] font-mono font-semibold border {anon_tone}",
                                                                    "{anon_lbl}"
                                                                }
                                                            }
                                                            button {
                                                                r#type: "button",
                                                                class: "font-mono text-[11px] text-primary hover:underline cursor-pointer",
                                                                title: "Quote this post in reply box",
                                                                onclick: {
                                                                    let rc = reply_clone_for_btn.clone();
                                                                    let sc = short_for_btn.clone();
                                                                    move |_| {
                                                                        reply_target.set(Some(rc.clone()));
                                                                        quote_insert.set(Some(sc.clone()));
                                                                    }
                                                                },
                                                                ">>{r_short}"
                                                            }
                                                            if reply.pow_bits >= DEFAULT_ANON_POW_BITS {
                                                                span { class: "px-1.5 py-0.5 rounded-full bg-amber-500/10 text-amber-600 dark:text-amber-400 font-mono text-[10px]",
                                                                    "{reply.pow_bits}b PoW"
                                                                }
                                                            }
                                                            span { "· {format_relative_time_or(reply.created_at, \"now\")}" }
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            class: "px-2 py-0.5 rounded-full text-[11px] font-medium hover:bg-accent text-muted-foreground hover:text-primary cursor-pointer",
                                                            onclick: move |_| {
                                                                reply_target.set(Some(reply_clone_for_btn.clone()));
                                                                quote_insert.set(Some(short_for_btn.clone()));
                                                            },
                                                            "Quote & Reply"
                                                        }
                                                    }

                                                    // Clickable quoted post chips (`>>short_id`)
                                                    if !quotes.is_empty() {
                                                        div { class: "flex flex-wrap gap-1.5",
                                                            for q in quotes.iter() {
                                                                {
                                                                    let q_id = q.clone();
                                                                    rsx! {
                                                                        button {
                                                                            key: "q-{reply.id}-{q}",
                                                                            r#type: "button",
                                                                            class: "px-2 py-0.5 rounded-md bg-primary/10 text-primary font-mono text-[11px] hover:bg-primary/20 cursor-pointer",
                                                                            onclick: move |_| previewed_short_id.set(Some(q_id.clone())),
                                                                            ">>{q}"
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }

                                                    div { class: "text-sm text-foreground",
                                                        RichContent {
                                                            content: reply.content.clone(),
                                                            tags: reply.event.tags.clone().to_vec(),
                                                            interactive_media: true,
                                                        }
                                                    }

                                                    // Clickable backlinks (`Replies: >>deadbeef ...`)
                                                    if !bls.is_empty() {
                                                        div { class: "flex flex-wrap items-center gap-1.5 pt-1 text-[11px] font-mono text-muted-foreground",
                                                            span { "Replies:" }
                                                            for b in bls.iter() {
                                                                {
                                                                    let b_id = b.clone();
                                                                    rsx! {
                                                                        button {
                                                                            key: "bl-{reply.id}-{b}",
                                                                            r#type: "button",
                                                                            class: "text-primary hover:underline cursor-pointer",
                                                                            onclick: move |_| previewed_short_id.set(Some(b_id.clone())),
                                                                            ">>{b}"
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
                            } else {
                                ThreadView {
                                    thread: thread_tree,
                                    vote_counts: Rc::new(vote_counts.read().clone()),
                                    cached_muted_posts: cached_muted_posts.read().clone(),
                                    cached_blocked_users: cached_blocked_users.read().clone(),
                                    cached_muted_words: cached_muted_words.read().clone(),
                                    root_thread_id: main_post.id.clone(),
                                    on_reply: move |target: TopicPost| {
                                        let sid = short_post_id(&target.id);
                                        reply_target.set(Some(target));
                                        quote_insert.set(Some(sid));
                                    },
                                }
                            }
                        }
                    }

                    // Reply Composer (works both signed-in and Anon!)
                    div { class: "pt-2",
                        TopicPostComposer {
                            reply_to: active_composer_target,
                            quote_insert: Some(quote_insert),
                            on_cancel_reply: move |_| reply_target.set(None),
                            on_success: move |new_id: String| {
                                reply_target.set(None);
                                if let Some(cached) =
                                    crate::stores::topic_store::get_cached_topic_post(&new_id)
                                {
                                    let already = flat_replies.read().iter().any(|r| r.id == cached.id);
                                    if !already {
                                        flat_replies.write().push(cached);
                                    }
                                }
                            },
                        }
                    }
                } else {
                    div { class: "text-center py-14 text-muted-foreground",
                        "Thread not found."
                    }
                }
            }
        }
    }
}
