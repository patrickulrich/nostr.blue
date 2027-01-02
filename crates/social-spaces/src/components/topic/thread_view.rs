//! Thread View Component
//! Recursive nested replies with indentation for topic post threads
use crate::components::topic::VoteColumn;
use crate::components::{RichContent, UserAvatar, ZapModal};
use crate::stores::nostr_client;
use crate::stores::profiles::get_cached_profile_tracked;
use crate::stores::topic_store::{TopicPost, TopicThread, VoteCounts};
use crate::utils::format::format_relative_time_or;
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// Maximum visual depth for reply indentation
const MAX_VISUAL_DEPTH: usize = 6;

/// Maximum recursion depth to prevent stack overflow on deeply nested threads
const MAX_RECURSION_DEPTH: usize = 20;

/// Display a thread tree with recursive nested replies
#[component]
pub fn ThreadView(
    thread: Vec<Rc<TopicThread>>,
    #[props(default)] vote_counts: Rc<HashMap<String, VoteCounts>>,
    #[props(default = None)] cached_muted_posts: Option<Rc<HashSet<String>>>,
    #[props(default = None)] cached_blocked_users: Option<Rc<HashSet<String>>>,
    #[props(default = None)] cached_muted_words: Option<Rc<HashSet<String>>>,
    #[props(default)] root_thread_id: String,
    #[props(default)] on_reply: Option<EventHandler<TopicPost>>,
) -> Element {
    rsx! {
        div {
            class: "flex flex-col gap-2",
            for item in &thread {
                ThreadNode {
                    key: "{item.post.id}",
                    thread: item.clone(),
                    vote_counts: vote_counts.clone(),
                    depth: 0,
                    cached_muted_posts: cached_muted_posts.clone(),
                    cached_blocked_users: cached_blocked_users.clone(),
                    cached_muted_words: cached_muted_words.clone(),
                    root_thread_id: root_thread_id.clone(),
                    on_reply,
                }
            }
        }
    }
}

/// Count all descendants (replies + their replies) for a thread node using iterative traversal
fn count_descendants(thread: &TopicThread) -> usize {
    const MAX_COUNT: usize = 1000;
    let mut count = 0usize;
    let mut stack: Vec<&TopicThread> = thread.replies.iter().map(|r| r.as_ref()).collect();
    while let Some(node) = stack.pop() {
        count += 1;
        if count >= MAX_COUNT {
            return count;
        }
        stack.extend(node.replies.iter().map(|r| r.as_ref()));
    }
    count
}

/// Single thread node with its replies
#[component]
fn ThreadNode(
    thread: Rc<TopicThread>,
    vote_counts: Rc<HashMap<String, VoteCounts>>,
    #[props(default = 0)] depth: usize,
    #[props(default = None)] cached_muted_posts: Option<Rc<HashSet<String>>>,
    #[props(default = None)] cached_blocked_users: Option<Rc<HashSet<String>>>,
    #[props(default = None)] cached_muted_words: Option<Rc<HashSet<String>>>,
    #[props(default)] root_thread_id: String,
    #[props(default)] on_reply: Option<EventHandler<TopicPost>>,
) -> Element {
    let post_id_for_check = thread.post.id.clone();
    let author_pubkey_for_check = thread.post.pubkey.clone();
    let cached_muted_posts_reactive = cached_muted_posts.clone();
    let cached_blocked_users_reactive = cached_blocked_users.clone();
    let cached_muted_words_reactive = cached_muted_words.clone();
    let mut is_muted = use_signal(|| None::<bool>);
    let mut is_author_blocked = use_signal(|| None::<bool>);
    let mut is_word_filtered = use_signal(|| None::<bool>);
    let mut show_hidden_anyway = use_signal(|| false);

    let content_for_word_filter = thread.post.content.clone();
    let hashtags_for_word_filter: Vec<String> = thread.post.event.tags.iter()
        .filter(|tag| tag.kind() == "t")
        .filter_map(|tag| tag.content().map(|s| s.to_string()))
        .collect();
    let my_pubkey_for_filter = crate::stores::auth_store::get_pubkey().unwrap_or_default();

    use_effect(use_reactive!(|(
        cached_muted_posts_reactive,
        cached_blocked_users_reactive,
        cached_muted_words_reactive,
        post_id_for_check,
        author_pubkey_for_check,
    )| {
        let post_id = post_id_for_check.clone();
        let author_pubkey = author_pubkey_for_check.clone();
        if let Some(ref muted_set) = cached_muted_posts_reactive
            && let Ok(muted) = nostr_client::is_post_muted_cached(&post_id, muted_set) {
                is_muted.set(Some(muted));
            }
        if let Some(ref blocked_set) = cached_blocked_users_reactive
            && let Ok(blocked) = nostr_client::is_user_blocked_cached(&author_pubkey, blocked_set) {
                is_author_blocked.set(Some(blocked));
            }
        if let Some(ref words_set) = cached_muted_words_reactive {
            if author_pubkey != my_pubkey_for_filter
                && crate::utils::content_filter::contains_muted_word(
                    &content_for_word_filter,
                    &hashtags_for_word_filter,
                    words_set,
                )
            {
                is_word_filtered.set(Some(true));
            } else {
                is_word_filtered.set(Some(false));
            }
        }
        if cached_muted_posts_reactive.is_none() || cached_blocked_users_reactive.is_none() {
            let need_muted = cached_muted_posts_reactive.is_none();
            let need_blocked = cached_blocked_users_reactive.is_none();
            spawn(async move {
                if need_muted {
                    match nostr_client::is_post_muted(post_id.clone()).await {
                        Ok(muted) => is_muted.set(Some(muted)),
                        Err(_) => is_muted.set(Some(false)),
                    }
                }
                if need_blocked {
                    match nostr_client::is_user_blocked(author_pubkey).await {
                        Ok(blocked) => is_author_blocked.set(Some(blocked)),
                        Err(_) => is_author_blocked.set(Some(false)),
                    }
                }
            });
        }
    }));

    let is_hidden = (is_muted.read().unwrap_or(false) || is_author_blocked.read().unwrap_or(false) || is_word_filtered.read().unwrap_or(false))
        && !*show_hidden_anyway.read();
    let mut show_zap_modal = use_signal(|| false);

    // Live O(1) NIP-09 deletion and NIP-62 global vanish enforcement.
    let is_deleted = crate::stores::event_cache::is_event_deleted_tracked(
        &thread.post.event.id,
        &thread.post.event.pubkey,
    );
    let is_vanished = crate::stores::event_cache::is_author_vanished_tracked(
        &thread.post.event.pubkey,
        thread.post.event.created_at.as_secs(),
    );
    if is_deleted || is_vanished {
        if thread.replies.is_empty() {
            return rsx! {};
        }
        let indent_class = match depth.min(MAX_VISUAL_DEPTH) {
            0 => "",
            1 => "ml-4 border-l-2 border-border/80 pl-3",
            2 => "ml-4 border-l-2 border-border/60 pl-3",
            3 => "ml-4 border-l-2 border-accent pl-3",
            4 => "ml-4 border-l-2 border-accent/80 pl-3",
            5 => "ml-4 border-l-2 border-accent/60 pl-3",
            _ => "ml-4 border-l-2 border-border/40 pl-3",
        };
        return rsx! {
            div { class: "{indent_class}",
                div { class: "py-2 px-3 text-xs text-muted-foreground italic",
                    if is_vanished { "Reply removed (author vanished)" } else { "This reply was deleted" }
                }
                for reply in &thread.replies {
                    ThreadNode {
                        key: "{reply.post.id}",
                        thread: reply.clone(),
                        vote_counts: vote_counts.clone(),
                        depth: depth + 1,
                        cached_muted_posts: cached_muted_posts.clone(),
                        cached_blocked_users: cached_blocked_users.clone(),
                        cached_muted_words: cached_muted_words.clone(),
                        root_thread_id: root_thread_id.clone(),
                        on_reply,
                    }
                }
            }
        };
    }

    // Prevent stack overflow on deeply nested threads
    if depth >= MAX_RECURSION_DEPTH {
        let count = count_descendants(&thread);
        return rsx! {
            div { class: "py-2 px-3 text-xs text-muted-foreground italic",
                if count > 0 {
                    "Thread continues ({count} more replies hidden)"
                } else {
                    "Further replies hidden"
                }
            }
        };
    }

    let profile = get_cached_profile_tracked(&thread.post.pubkey);
    let has_named_profile = profile
        .as_ref()
        .and_then(|p| p.resolved_name())
        .is_some();
    let (anon_label, anon_tone) = nostrblue_protocol::topics::compute_tripcode_badge(
        &thread.post.pubkey,
        if root_thread_id.is_empty() {
            &thread.post.topic
        } else {
            &root_thread_id
        },
    );
    let short_id = nostrblue_protocol::topics::short_post_id(&thread.post.id);
    let author_name = profile
        .as_ref()
        .and_then(|p| p.resolved_name())
        .unwrap_or_else(|| anon_label.clone());
    let author_picture = profile
        .as_ref()
        .and_then(|p| p.picture.clone())
        .filter(|u| is_valid_http_url(u));
    let has_lightning = profile
        .as_ref()
        .and_then(|p| p.lud16.as_ref().or(p.lud06.as_ref()))
        .is_some();
    let lud16 = profile.as_ref().and_then(|p| p.lud16.clone());
    let lud06 = profile.as_ref().and_then(|p| p.lud06.clone());
    let time_ago = format_relative_time_or(thread.post.created_at, "just now");
    let counts = vote_counts
        .get(&thread.post.id)
        .cloned()
        .unwrap_or_default();
    let post_for_vote = thread.post.clone();
    let author_name_for_zap = author_name.clone();
    let pubkey_for_zap = thread.post.pubkey.clone();
    let post_id_for_zap = thread.post.id.clone();

    let indent_class = match depth.min(MAX_VISUAL_DEPTH) {
        0 => "",
        1 => "ml-4 border-l-2 border-border/80 pl-3",
        2 => "ml-4 border-l-2 border-border/60 pl-3",
        3 => "ml-4 border-l-2 border-accent pl-3",
        4 => "ml-4 border-l-2 border-accent/80 pl-3",
        5 => "ml-4 border-l-2 border-accent/60 pl-3",
        _ => "ml-4 border-l-2 border-border/40 pl-3",
    };

    rsx! {
        div {
            class: "{indent_class}",
            if is_hidden {
                div { class: "py-2 px-3",
                    div { class: "flex items-center gap-3",
                        div { class: "flex-1 text-muted-foreground text-sm",
                            if is_author_blocked.read().unwrap_or(false) {
                                "Reply from blocked user"
                            } else if is_muted.read().unwrap_or(false) {
                                "Muted reply"
                            } else if is_word_filtered.read().unwrap_or(false) {
                                "Contains muted word"
                            }
                        }
                        button {
                            class: "px-3 py-1 text-sm text-primary hover:underline",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                show_hidden_anyway.set(true);
                            },
                            "Show anyway"
                        }
                    }
                }
            } else {
            div {
                class: "flex gap-2 py-2",
                VoteColumn {
                    post: post_for_vote,
                    vote_counts: counts,
                }
                div {
                    class: "flex-1 min-w-0",
                    div {
                        class: "flex items-center justify-between gap-2 text-xs text-muted-foreground mb-1",
                        div {
                            class: "flex items-center gap-2",
                            Link {
                                to: crate::route_paths::address(&(crate::utils::nips::nip19_urls::profile_route_id(&thread.post.pubkey))),
                                class: "flex items-center gap-1 hover:text-foreground transition",
                                if author_picture.is_some() {
                                    UserAvatar {
                                        picture: author_picture.clone(),
                                        name: author_name.clone(),
                                        class: "w-4 h-4 rounded-full overflow-hidden shrink-0".to_string(),
                                        alt: author_name.clone(),
                                    }
                                }
                                if has_named_profile {
                                    span { class: "font-medium", "{author_name}" }
                                } else {
                                    span { class: "px-1.5 py-0.5 rounded-full text-[10px] font-mono font-semibold border {anon_tone}",
                                        "{anon_label}"
                                    }
                                }
                            }
                            span { class: "font-mono text-[11px] text-primary/80", ">>{short_id}" }
                            if thread.post.pow_bits >= nostrblue_protocol::topics::DEFAULT_ANON_POW_BITS {
                                span { class: "px-1.5 py-0.5 rounded-full bg-amber-500/10 text-amber-600 dark:text-amber-400 font-mono text-[10px]",
                                    "{thread.post.pow_bits}b PoW"
                                }
                            }
                            span { "\u{00B7}" }
                            span { "{time_ago}" }
                        }
                        div { class: "flex items-center gap-1.5",
                            if let Some(reply_cb) = on_reply {
                                button {
                                    r#type: "button",
                                    class: "px-2 py-0.5 rounded-full text-[11px] font-medium hover:bg-accent text-muted-foreground hover:text-primary transition cursor-pointer",
                                    onclick: {
                                        let target_post = thread.post.clone();
                                        move |e: MouseEvent| {
                                            e.stop_propagation();
                                            reply_cb.call(target_post.clone());
                                        }
                                    },
                                    "Reply"
                                }
                            }
                            if has_lightning {
                                button {
                                    class: "p-0.5 rounded hover:bg-yellow-500/10 hover:text-yellow-500 transition",
                                    onclick: move |e: MouseEvent| {
                                        e.stop_propagation();
                                        show_zap_modal.set(true);
                                    },
                                    crate::components::icons::ZapFilledIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                        }
                    }
                    div {
                        class: "text-sm text-foreground",
                        RichContent {
                            content: thread.post.content.clone(),
                            tags: thread.post.event.tags.clone().to_vec(),
                            interactive_media: true,
                        }
                    }
                }
            }
            }
            if !thread.replies.is_empty() {
                for reply in &thread.replies {
                    ThreadNode {
                        key: "{reply.post.id}",
                        thread: reply.clone(),
                        vote_counts: vote_counts.clone(),
                        depth: depth + 1,
                        cached_muted_posts: cached_muted_posts.clone(),
                        cached_blocked_users: cached_blocked_users.clone(),
                        cached_muted_words: cached_muted_words.clone(),
                        root_thread_id: root_thread_id.clone(),
                        on_reply,
                    }
                }
            }
        }
        if *show_zap_modal.read() {
            ZapModal {
                recipient_pubkey: pubkey_for_zap,
                recipient_name: author_name_for_zap,
                lud16,
                lud06,
                event_id: Some(post_id_for_zap),
                on_close: move |_| show_zap_modal.set(false),
            }
        }
    }
}
