use crate::components::{
    icons::MessageCircleIcon, ClientInitializing, ReplyComposer, ShareModal, ThreadedComment,
};
use crate::error::NostrBlueError;
use crate::hooks::{use_mute_block_cache, use_relay_subscription};
use crate::routes::home::types::login_method_requires_signer;
use crate::stores::feed_cache::{self, FeedCacheKey};
use crate::stores::signer::SIGNER_INFO;
use crate::stores::{auth_store, nostr_client};
use crate::utils::build_thread_tree;
use crate::utils::format::{format_relative_time_or, truncate_pubkey};
use crate::utils::format_sats_compact;
use crate::utils::pagination::{is_likely_future, is_likely_future_secs, safe_cursor_from_timestamps};
use crate::utils::video_kinds::{all_video_kinds, is_vertical_video, vertical_kinds};
use crate::utils::FeedItem;
use dioxus::prelude::*;
use nostr_sdk::prelude::*;
use nostr_sdk::prelude::{Event, EventId, PublicKey};

use std::time::Duration;
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum FeedType {
    Following,
    Global,
}

/// One window of the verts feed: the kept events and the raw page's
/// timestamps (before story exclusion), from which the gap-aware cursor
/// and the "more may exist" verdict are taken.
struct VertsWindow {
    events: Vec<Event>,
    raw_timestamps: Vec<u64>,
}

enum VertsLoadResult {
    Ready(VertsWindow),
    Empty(String),
    Error(String),
}

/// Events requested per window; a full raw window may have more behind it.
const VERTS_WINDOW_LIMIT: usize = 50;
/// A full raw window keeping fewer verts than this (stories excluded) is
/// followed by the next window at once.
const VERTS_SPARSE_KEEP_MIN: usize = 10;
/// Follow-up windows per load.
const VERTS_FOLLOW_UP_ROUNDS: usize = 3;
#[component]
pub fn VideoViewer(video_id: String) -> Element {
    let (clean_video_id, feed_type) = parse_video_id_and_feed(&video_id);
    let clean_video_id_for_shorts = clean_video_id.clone();
    let mut video_event = use_signal(|| None::<Event>);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    use_effect(use_reactive!(|video_id| {
        let (id, _) = parse_video_id_and_feed(&video_id);
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            log::info!("Waiting for client initialization before loading video...");
            return;
        }
        loading.set(true);
        error.set(None);
        spawn(async move {
            match load_video_by_id(&id).await {
                Ok(event) => {
                    video_event.set(Some(event));
                    loading.set(false);
                }
                Err(e) => {
                    error.set(Some(e.to_string()));
                    loading.set(false);
                }
            }
        });
    }));
    rsx! {
        div { class: "min-h-screen bg-black",
            if !*nostr_client::CLIENT_INITIALIZED.read()
                || (*loading.read() && video_event.read().is_none())
            {
                ClientInitializing {}
            } else if let Some(err) = error.read().as_ref() {
                div { class: "flex items-center justify-center h-screen text-white",
                    div { class: "text-center",
                        div { class: "mb-4 flex justify-center",
                            crate::components::icons::AlertTriangleIcon { class: "w-24 h-24 text-red-400" }
                        }
                        p { class: "text-red-400 mb-4", "Error loading video: {err}" }
                        Link {
                            to: crate::routes::Route::Videos {},
                            class: "text-blue-400 hover:underline",
                            "← Back to Videos"
                        }
                    }
                }
            } else if let Some(event) = video_event.read().as_ref() {
                if is_vertical_video(event.kind.as_u16()) {
                    VertsPlayer {
                        initial_video_id: clean_video_id_for_shorts.clone(),
                        feed_type,
                        initial_event: Some(event.clone()),
                        fallback_to_global_on_empty: true,
                        title: "Verts",
                    }
                } else {
                    LandscapePlayer { event: event.clone() }
                }
            } else {
                div { class: "flex items-center justify-center h-screen text-white",
                    div { class: "text-center",
                        div { class: "text-6xl mb-4", "❓" }
                        p { class: "text-gray-400 mb-4", "Video not found" }
                        Link {
                            to: crate::routes::Route::Videos {},
                            class: "text-blue-400 hover:underline",
                            "← Back to Videos"
                        }
                    }
                }
            }
        }
    }
}
/// Detect native playback failures (dead URL, unsupported container, raw
/// HLS manifest) via the eval bridge — Dioxus 0.7's typed `video` element
/// has no `onerror` handler. Works on web and desktop: both wrap evaluated
/// scripts with a `dioxus` channel object exposing `dioxus.send()`.
/// Returns a signal that flips to `true` when the element's source fails.
fn use_video_error_detection(video_id: &str) -> Signal<bool> {
    let mut failed = use_signal(|| false);
    // Guards against a stale in-flight verdict (late error event or the 20s
    // timeout) from a previous video poisoning the current one: players are
    // reused across navigation (same render fn, new props), so the signal
    // survives — only the generation check makes the verdict trustworthy.
    let mut generation = use_signal(|| 0u64);
    let id = video_id.to_string();
    use_effect(use_reactive(&id, move |id| {
        // A new id means a new element and a fresh verdict.
        failed.set(false);
        generation += 1;
        let task_generation = *generation.peek();
        let mut failed_sig = failed;
        spawn(async move {
            let script = format!(
                r#"
                return await new Promise((resolve) => {{
                    const v = document.getElementById({id});
                    if (!v) {{ dioxus.send("ok"); resolve(); return; }}
                    let settled = false;
                    const settle = (val) => {{
                        if (settled) return;
                        settled = true;
                        dioxus.send(val);
                        resolve();
                    }};
                    // An element that already errored (effect ran after the
                    // error event) settles immediately; otherwise the first
                    // of error / canplay settles.
                    if (v.error) {{ settle("error"); return; }}
                    v.addEventListener('error', () => settle("error"), {{ once: true }});
                    v.addEventListener('canplay', () => settle("ok"), {{ once: true }});
                    // Neither fired within 20s (blocked autoplay, slow CDN):
                    // never flip the fallback on a merely slow video.
                    setTimeout(() => settle("ok"), 20000);
                }});
                "#,
                id = crate::platform::editor_dom::js_string_literal(&id)
            );
            let mut eval = dioxus::document::eval(&script);
            if let Ok(outcome) = eval.recv::<String>().await {
                if outcome == "error" && *generation.peek() == task_generation {
                    log::warn!("Video element {id} failed to load its source");
                    failed_sig.set(true);
                }
            }
        });
    }));
    failed
}

#[component]
fn LandscapePlayer(event: Event) -> Element {
    let mut is_muted = use_signal(|| false);
    let mut comments = use_signal(Vec::<Event>::new);
    let mut loading_comments = use_signal(|| false);
    let mut show_comment_composer = use_signal(|| false);
    let (cached_muted_posts, cached_blocked_users, cached_muted_words) = use_mute_block_cache();
    let event_id = event.id;
    use_effect(move || {
        spawn(async move {
            loading_comments.set(true);
            let upper_e_tag = nostr::filter::SingleLetterTag::UPPERCASE_E;
            let filter_upper = Filter::new()
                .kind(Kind::Comment)
                .custom_tag(upper_e_tag, event_id.to_hex())
                .limit(500);
            let filter_lower = Filter::new()
                .kinds(vec![Kind::TextNote, Kind::Comment])
                .event(event_id)
                .limit(500);
            let mut all_comments = Vec::new();
            if let Ok(upper_comments) =
                nostr_client::fetch_events_aggregated(filter_upper, Duration::from_secs(10)).await
            {
                all_comments.extend(upper_comments.into_iter());
            }
            if let Ok(lower_comments) =
                nostr_client::fetch_events_aggregated(filter_lower, Duration::from_secs(10)).await
            {
                all_comments.extend(lower_comments.into_iter());
            }
            let mut seen_ids = std::collections::HashSet::new();
            let unique_comments: Vec<Event> = all_comments
                .into_iter()
                .filter(|event| seen_ids.insert(event.id))
                .collect();
            let mut sorted_comments = unique_comments;
            sorted_comments.sort_by_key(|a| a.created_at);
            comments.set(sorted_comments);
            loading_comments.set(false);
        });
    });

    {
        let comment_filter = Some(
            Filter::new()
                .kinds(vec![Kind::TextNote, Kind::Comment])
                .event(event_id)
                .since(Timestamp::now())
                .limit(0),
        );
        use_relay_subscription(comment_filter, move |event: &nostr::event::Event| {
            let already_exists = comments.read().iter().any(|e| e.id == event.id);
            if !already_exists {
                log::info!(
                    "New comment received via streaming: {}",
                    event.id.to_hex()
                );
                comments.write().push(event.clone());
            }
        });
    }

    let video_meta = parse_video_meta(&event);
    // Divine hosts serve the original mp4 directly from the imeta URL (with
    // permissive CORS), so the raw URL is always a playable native source.
    // No hls.js attach cascade.
    let video_src = video_meta.url.as_ref().map(|u| {
        if video_meta.thumbnail.is_none() {
            format!("{}#t=0.1", u)
        } else {
            u.clone()
        }
    });
    let landscape_video_id = format!("landscape-{}", &event.id.to_hex()[..8]);
    let video_failed = use_video_error_detection(&landscape_video_id);
    rsx! {
        div { class: "min-h-screen bg-background",
            div { class: "sticky top-0 z-20 bg-black/80 backdrop-blur-sm border-b border-gray-800",
                div { class: "px-4 py-3 flex items-center gap-3",
                    Link {
                        to: crate::routes::Route::Videos {},
                        class: "hover:bg-white/20 p-2 rounded-full transition text-white",
                        crate::components::icons::ArrowLeftIcon { class: "w-5 h-5" }
                    }
                    h2 { class: "text-xl font-bold text-white", "Video" }
                }
            }
            div { class: "max-w-[1400px] mx-auto p-4",
                div {
                    class: "relative w-full bg-black rounded-lg overflow-hidden mb-4",
                    style: "max-height: 80vh;",
                    if video_src.is_some() && !*video_failed.read() {
                        video {
                            id: "{landscape_video_id}",
                            class: "w-full h-full object-contain",
                            src: video_src,
                            poster: video_meta.thumbnail.as_deref(),
                            controls: true,
                            muted: *is_muted.read(),
                            autoplay: true,
                            playsinline: true,
                            preload: "metadata",
                        }
                    } else {
                        div { class: "flex items-center justify-center h-96 text-white",
                            div { class: "text-center",
                                div { class: "text-6xl mb-4", "▶" }
                                p { "Video unavailable" }
                            }
                        }
                    }
                }
                div { class: "bg-card border border-border rounded-lg p-6 mb-4",
                    if let Some(title) = &video_meta.title {
                        h1 { class: "text-2xl font-bold mb-3", "{title}" }
                    }
                    AuthorInfo { pubkey: event.pubkey.to_string() }
                    if !event.content.is_empty() {
                        p { class: "text-muted-foreground mb-4 whitespace-pre-wrap",
                            "{event.content}"
                        }
                    }
                    div { class: "flex flex-wrap gap-4 text-sm text-muted-foreground mb-4",
                        if let Some(duration) = &video_meta.duration {
                            div { class: "flex items-center gap-2",
                                "⏱️"
                                span { "{duration}" }
                            }
                        }
                        if let Some(dimensions) = &video_meta.dimensions {
                            div { class: "flex items-center gap-2",
                                "📐"
                                span { "{dimensions}" }
                            }
                        }
                        div { class: "flex items-center gap-2",
                            "📅"
                            span { {format_relative_time_or(event.created_at.as_secs(), "just now")} }
                        }
                    }
                    VideoInteractions {
                        event: event.clone(),
                        is_muted: *is_muted.read(),
                        on_mute_toggle: move |_| {
                            let current = *is_muted.read();
                            is_muted.set(!current);
                        },
                    }
                }
                div { class: "bg-card border border-border rounded-lg p-6",
                    div { class: "flex items-center justify-between mb-4",
                        h3 { class: "text-xl font-bold", "Comments" }
                        button {
                            class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition flex items-center gap-2",
                            onclick: move |_| show_comment_composer.set(true),
                            MessageCircleIcon { class: "w-4 h-4".to_string(), filled: false }
                            span { "Add Comment" }
                        }
                    }
                    if *loading_comments.read() {
                        div { class: "flex items-center justify-center py-10",
                            div { class: "text-center",
                                div { class: "animate-spin text-4xl mb-2", "⚡" }
                                p { class: "text-muted-foreground", "Loading comments..." }
                            }
                        }
                    } else {{
                        let comment_vec = comments.read().clone();
                        let thread_tree = build_thread_tree(comment_vec, &event_id);
                        if thread_tree.is_empty() {
                            rsx! {
                                div { class: "flex flex-col items-center justify-center py-10 px-4 text-center text-muted-foreground",
                                    p { "No comments yet" }
                                    p { class: "text-sm", "Be the first to comment!" }
                                }
                            }
                        } else {
                            rsx! {
                                div { class: "divide-y divide-border",
                                    for node in thread_tree {
                                        ThreadedComment { key: "{node.event.id}", node: node.clone(), depth: 0, cached_muted_posts: cached_muted_posts.read().clone(), cached_blocked_users: cached_blocked_users.read().clone(), cached_muted_words: cached_muted_words.read().clone() }
                                    }
                                }
                            }
                        }
                    }}
                }
                if *show_comment_composer.read() {
                    ReplyComposer {
                        target: event.clone(),
                        root_event: None,
                        on_close: move |_| show_comment_composer.set(false),
                        on_success: move |_| {
                            show_comment_composer.set(false);
                            spawn(async move {
                                loading_comments.set(true);
                                let upper_e_tag = nostr::filter::SingleLetterTag::UPPERCASE_E;
                                let filter_upper = Filter::new()
                                    .kind(Kind::Comment)
                                    .custom_tag(upper_e_tag, event_id.to_hex())
                                    .limit(500);
                                let filter_lower = Filter::new()
                                    .kinds(vec![Kind::TextNote, Kind::Comment])
                                    .event(event_id)
                                    .limit(500);
                                let mut all_comments = Vec::new();
                                if let Ok(upper_comments) = nostr_client::fetch_events_aggregated(
                                        filter_upper,
                                        Duration::from_secs(10),
                                    )
                                    .await
                                {
                                    all_comments.extend(upper_comments.into_iter());
                                }
                                if let Ok(lower_comments) = nostr_client::fetch_events_aggregated(
                                        filter_lower,
                                        Duration::from_secs(10),
                                    )
                                    .await
                                {
                                    all_comments.extend(lower_comments.into_iter());
                                }
                                let mut seen_ids = std::collections::HashSet::new();
                                let unique_comments: Vec<Event> = all_comments
                                    .into_iter()
                                    .filter(|event| seen_ids.insert(event.id))
                                    .collect();
                                let mut sorted_comments = unique_comments;
                                sorted_comments.sort_by_key(|a| a.created_at);
                                comments.set(sorted_comments);
                                loading_comments.set(false);
                            });
                        },
                    }
                }
            }
        }
    }
}
#[component]
pub(crate) fn VertsPlayer(
    initial_video_id: String,
    feed_type: FeedType,
    initial_event: Option<Event>,
    fallback_to_global_on_empty: bool,
    title: &'static str,
) -> Element {
    let mut events = use_signal(Vec::<Event>::new);
    let mut loading = use_signal(|| true);
    let mut load_error = use_signal(|| None::<String>);
    let mut empty_message = use_signal(|| None::<String>);
    let mut current_video_index = use_signal(|| 0usize);
    let mut is_muted = use_signal(|| false);
    let mut has_more = use_signal(|| true);
    let mut oldest_timestamp = use_signal(|| None::<u64>);
    let mut touch_start_y = use_signal(|| None::<f64>);
    let mut wheel_accumulator = use_signal(|| 0.0f64);
    let mut request_generation = use_signal(|| 0u64);
    let initial_event_id = initial_event.as_ref().map(|event| event.id);

    use_effect(use_reactive(
        (&feed_type, &initial_video_id, &initial_event_id),
        move |(current_feed_type, id, _)| {
            let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
            let has_signer = *nostr_client::HAS_SIGNER.read();
            let auth_state = auth_store::AUTH_STATE.read();
            let login_method = auth_state.login_method.clone();
            drop(auth_state);

            if !client_initialized {
                return;
            }

            let requires_signer = login_method_requires_signer(login_method.as_ref());
            let cache_only = requires_signer && !has_signer;

            let initial_evt = initial_event.clone();
            let has_initial = initial_evt.is_some();
            let current_request = *request_generation.peek() + 1;
            request_generation.set(current_request);
            current_video_index.set(0);
            has_more.set(true);
            oldest_timestamp.set(None);
            empty_message.set(None);
            load_error.set(None);
            wheel_accumulator.set(0.0);
            touch_start_y.set(None);
            loading.set(true);

            let cache_key = match current_feed_type {
                FeedType::Following => auth_store::get_pubkey()
                    .map(|pk| FeedCacheKey::Verts { pubkey: pk }),
                FeedType::Global => Some(FeedCacheKey::VertsGlobal),
            };

            spawn(async move {
                if let Some(ref key) = cache_key {
                    let cached = feed_cache::load_cached_feed(key, 50)
                        .await
                        .unwrap_or_default();
                    let cached_events: Vec<Event> = cached
                        .iter()
                        .map(|i| i.event().clone())
                        .filter(|e| is_vertical_video(e.kind.as_u16()) && !crate::utils::stories::is_story_event(e))
                        .collect();
                        if !cached_events.is_empty() {
                        log::info!("Loaded {} verts from cache", cached_events.len());
                        if *request_generation.peek() != current_request {
                            return;
                        }
                        {
                            let ts: Vec<u64> = cached_events.iter().map(|e| e.created_at.as_secs()).collect();
                            oldest_timestamp.set(safe_cursor_from_timestamps(&ts));
                        }
                        has_more.set(cached_events.len() >= 50);
                        events.set(cached_events);
                        loading.set(false);
                    }
                }

                if cache_only {
                    log::info!(
                        "Phase 1 cache-only: waiting for signer restore before loading verts"
                    );
                    return;
                }

                let request_gen = request_generation;
                let mut evts_signal = events;
                let mut loading_signal = loading;

                let result = stream_verts_feed_deep(
                    current_feed_type,
                    None,
                    fallback_to_global_on_empty,
                    &mut move |batch: Vec<Event>| {
                        if *request_gen.peek() != current_request {
                            return;
                        }
                        let mut current = evts_signal.cloned();
                        let filtered: Vec<Event> = batch.into_iter().filter(|e| !is_likely_future(e.created_at)).collect();
                        current.extend(filtered);
                        current.sort_by_key(|e| std::cmp::Reverse(e.created_at));
                        let mut seen = std::collections::HashSet::new();
                        let deduped: Vec<Event> = current
                            .into_iter()
                            .filter(|e| seen.insert(e.id))
                            .collect();
                        evts_signal.set(deduped);
                        loading_signal.set(false);
                    },
                )
                .await;

                if *request_generation.peek() != current_request {
                    log::debug!(
                        "Discarding stale verts feed load {} after feed switch",
                        current_request
                    );
                    return;
                }

                match result {
                    VertsLoadResult::Ready(VertsWindow {
                        events: mut video_events,
                        raw_timestamps,
                    }) => {
                        video_events.retain(|e| !is_likely_future(e.created_at));
                        if let Some(evt) = initial_evt {
                            video_events.retain(|e| e.id != evt.id);
                            video_events.insert(0, evt);
                            log::info!(
                                "Inserted initial video at position 0, total videos: {}",
                                video_events.len()
                            );
                        }
                        // Cursor and "more" from the raw window, not from how
                        // many verts survived story exclusion.
                        let ts: Vec<u64> = raw_timestamps
                            .iter()
                            .copied()
                            .filter(|t| !is_likely_future_secs(*t))
                            .collect();
                        oldest_timestamp.set(safe_cursor_from_timestamps(&ts));
                        has_more.set(raw_timestamps.len() >= VERTS_WINDOW_LIMIT);
                        let initial_index = if has_initial {
                            0
                        } else {
                            video_events
                                .iter()
                                .position(|e| e.id.to_hex() == id)
                                .unwrap_or(0)
                        };
                        events.set(video_events.clone());
                        current_video_index.set(initial_index);
                        loading.set(false);

                        if let Some(ref key) = cache_key {
                            let feed_items: Vec<FeedItem> = video_events
                                .iter()
                                .map(|e| FeedItem::OriginalPost(e.clone()))
                                .collect();
                            let key_clone = key.clone();
                            spawn(async move {
                                let _ =
                                    feed_cache::store_feed_items(&key_clone, &feed_items).await;
                                let _ = feed_cache::run_eviction_if_needed().await;
                            });
                        }
                    }
                    VertsLoadResult::Empty(message) => {
                        has_more.set(false);
                        empty_message.set(Some(message));
                        loading.set(false);
                    }
                    VertsLoadResult::Error(message) => {
                        has_more.set(false);
                        load_error.set(Some(message));
                        loading.set(false);
                    }
                }
            });
        },
    ));
    let mut next_video = move || {
        let current = *current_video_index.read();
        let total = events.read().len();
        if current + 1 < total {
            current_video_index.set(current + 1);
        } else if *has_more.read() && !*loading.read() {
            let until = *oldest_timestamp.read();
            let current_request = *request_generation.peek() + 1;
            request_generation.set(current_request);
            loading.set(true);
            load_error.set(None);
            empty_message.set(None);
            spawn(async move {
                let result = stream_verts_feed_deep(feed_type, until, fallback_to_global_on_empty, &mut |_| {}).await;
                if *request_generation.peek() != current_request {
                    log::debug!(
                        "Discarding stale verts pagination request {} after feed switch",
                        current_request
                    );
                    return;
                }
                match result {
                    VertsLoadResult::Ready(VertsWindow {
                        events: new_events,
                        raw_timestamps,
                    }) => {
                        let existing_ids: std::collections::HashSet<_> = {
                            let current = events.read();
                            current.iter().map(|e| e.id).collect()
                        };
                        let unique_events: Vec<_> = new_events
                            .into_iter()
                            .filter(|e| !is_likely_future(e.created_at))
                            .filter(|e| !existing_ids.contains(&e.id))
                            .collect();
                        // Cursor and "more" from the raw window: a page whose
                        // events were all stories still advanced the feed.
                        let ts: Vec<u64> = raw_timestamps
                            .iter()
                            .copied()
                            .filter(|t| !is_likely_future_secs(*t))
                            .collect();
                        let cursor = safe_cursor_from_timestamps(&ts);
                        let more = raw_timestamps.len() >= VERTS_WINDOW_LIMIT && cursor.is_some();
                        if let Some(cursor) = cursor {
                            oldest_timestamp.set(Some(cursor));
                        }
                        has_more.set(more);
                        if unique_events.is_empty() {
                            if !more {
                                log::info!("No new unique verts found, stopping pagination");
                            }
                            loading.set(false);
                        } else {
                            let current_idx = *current_video_index.read();
                            let mut current = events.read().clone();
                            current.extend(unique_events);
                            events.set(current);
                            current_video_index.set(current_idx + 1);
                            loading.set(false);
                        }
                    }
                    VertsLoadResult::Empty(message) => {
                        log::info!("No more verts for current feed: {}", message);
                        has_more.set(false);
                        loading.set(false);
                    }
                    VertsLoadResult::Error(message) => {
                        log::error!("Failed to load more verts: {}", message);
                        has_more.set(false);
                        loading.set(false);
                    }
                }
            });
        }
    };
    let mut prev_video = move || {
        let current = *current_video_index.read();
        if current > 0 {
            current_video_index.set(current - 1);
        }
    };
    rsx! {
        div {
            class: "fixed inset-0 bg-black overflow-hidden touch-pan-y",
            ontouchstart: move |evt| {
                if let Some(touch) = evt.touches().first() {
                    touch_start_y.set(Some(touch.client_coordinates().y));
                }
            },
            ontouchend: move |evt| {
                let start_y = match *touch_start_y.read() {
                    Some(value) => value,
                    None => return,
                };
                touch_start_y.set(None);
                let changed_touches = evt.touches_changed();
                let Some(touch) = changed_touches.first() else {
                    return;
                };
                let delta_y = touch.client_coordinates().y - start_y;
                if delta_y <= -70.0 {
                    next_video();
                } else if delta_y >= 70.0 {
                    prev_video();
                }
            },
            onwheel: move |evt: WheelEvent| {
                evt.prevent_default();
                let accumulated = *wheel_accumulator.read() + evt.delta().strip_units().y;
                if accumulated <= -90.0 {
                    wheel_accumulator.set(0.0);
                    prev_video();
                } else if accumulated >= 90.0 {
                    wheel_accumulator.set(0.0);
                    next_video();
                } else {
                    wheel_accumulator.set(accumulated);
                }
            },
            div { class: "absolute top-0 left-0 right-0 z-50 bg-gradient-to-b from-black/60 to-transparent",
                div { class: "px-4 py-3 flex items-center justify-between",
                    Link {
                        to: crate::routes::Route::Videos {},
                        class: "w-10 h-10 bg-white/20 hover:bg-white/30 rounded-full flex items-center justify-center text-white transition",
                        crate::components::icons::ArrowLeftIcon { class: "w-5 h-5" }
                    }
                    h2 { class: "text-white font-bold", "{title}" }
                    div { class: "w-10 h-10" }
                }
            }
            if *loading.read() && events.read().is_empty() {
                div { class: "flex h-full items-center justify-center text-white",
                    div { class: "text-center",
                        div { class: "mb-4 flex justify-center" ,
                            span { class: "inline-block h-10 w-10 rounded-full border-4 border-white/30 border-t-white animate-spin" }
                        }
                        p { class: "text-sm text-white/70", "Loading videos..." }
                    }
                }
            } else if let Some(err) = load_error.read().as_ref() {
                div { class: "flex items-center justify-center h-full px-6 text-white",
                    div { class: "max-w-sm text-center",
                        div { class: "mb-4 flex justify-center",
                            crate::components::icons::AlertTriangleIcon { class: "w-24 h-24 text-red-400" }
                        }
                        h3 { class: "text-2xl font-semibold", "Unable to load this feed" }
                        p { class: "mt-2 text-sm text-white/70", "{err}" }
                    }
                }
            } else if events.read().is_empty() && !*loading.read() {
                div { class: "flex items-center justify-center h-full text-white",
                    div { class: "text-center",
                        div { class: "mb-4 flex justify-center",
                            crate::components::icons::VideoIcon { class: "w-24 h-24 text-gray-500" }
                        }
                        h3 { class: "text-2xl font-semibold", "No verts available" }
                        if let Some(message) = empty_message.read().as_ref() {
                            p { class: "mt-2 text-sm text-white/70", "{message}" }
                        }
                    }
                }
            } else if let Some(event) = events.read().get(*current_video_index.read()) {
                VerticalVideoPlayer {
                    key: "{event.id}",
                    event: event.clone(),
                    is_active: true,
                    is_muted: *is_muted.read(),
                    on_mute_toggle: move |_| {
                        let current = *is_muted.read();
                        is_muted.set(!current);
                    },
                }
            }
            div { class: "absolute right-4 top-1/2 -translate-y-1/2 flex flex-col gap-4 z-40",
                if *current_video_index.read() > 0 {
                    button {
                        class: "w-12 h-12 rounded-full bg-white/20 hover:bg-white/30 backdrop-blur-sm flex items-center justify-center text-white transition",
                        onclick: move |_| prev_video(),
                        crate::components::icons::ChevronUpIcon { class: "w-6 h-6" }
                    }
                }
                if !events.read().is_empty()
                    && (*current_video_index.read() < events.read().len() - 1 || *has_more.read())
                {
                    button {
                        class: "w-12 h-12 rounded-full bg-white/20 hover:bg-white/30 backdrop-blur-sm flex items-center justify-center text-white transition",
                        onclick: move |_| next_video(),
                        if *loading.read() {
                            span { class: "inline-block w-5 h-5 border-2 border-white border-t-transparent rounded-full animate-spin" }
                        } else {
                            crate::components::icons::ChevronDownIcon { class: "w-6 h-6" }
                        }
                    }
                }
            }
            if !events.read().is_empty() {
                div { class: "absolute bottom-4 left-4 text-white text-sm font-medium bg-black/50 px-3 py-2 rounded-full backdrop-blur-sm",
                    "{*current_video_index.read() + 1} / {events.read().len()}"
                }
            }
        }
    }
}
#[component]
fn VerticalVideoPlayer(
    event: Event,
    is_active: bool,
    is_muted: bool,
    on_mute_toggle: EventHandler<()>,
) -> Element {
    let video_id = format!("video-{}", &event.id.to_hex()[..8]);
    let video_id_for_effect = video_id.clone();
    let video_failed = use_video_error_detection(&video_id);
    let video_meta = parse_video_meta(&event);
    // Divine hosts serve the original mp4 directly from the imeta URL (with
    // permissive CORS), so the raw URL is always a playable native source —
    // identical to the hover-preview cards. No hls.js attach cascade.
    let video_src = video_meta.url.as_ref().map(|u| {
        if video_meta.thumbnail.is_none() {
            format!("{}#t=0.1", u)
        } else {
            u.clone()
        }
    });
    use_effect(use_reactive(&is_muted, move |muted| {
        let id = video_id_for_effect.clone();
        spawn(async move {
            let js = format!(
                r#"(function() {{ var v = document.getElementById({id}); if (v) {{ v.muted = {muted}; }} }})()"#,
                id = crate::platform::editor_dom::js_string_literal(&id)
            );
            let _ = document::eval(&js).await;
        });
    }));
    rsx! {
        div { class: "relative w-full h-full flex items-center justify-center bg-black",
            if video_src.is_some() && !*video_failed.read() {
                video {
                    id: "{video_id}",
                    class: "max-w-full max-h-full object-contain",
                    src: video_src,
                    poster: video_meta.thumbnail.as_deref(),
                    r#loop: true,
                    muted: is_muted,
                    autoplay: is_active,
                    playsinline: true,
                    controls: true,
                    preload: "metadata",
                }
            } else {
                div { class: "flex flex-col items-center justify-center text-white",
                    div { class: "text-6xl mb-4", "▶" }
                    p { "Video unavailable" }
                }
            }
            VideoInfo {
                event: event.clone(),
                video_meta,
                is_muted,
                on_mute_toggle,
            }
        }
    }
}
#[component]
fn VideoInfo(
    event: Event,
    video_meta: VideoMeta,
    is_muted: bool,
    on_mute_toggle: EventHandler<()>,
) -> Element {
    let author_pubkey = event.pubkey.to_string();
    let author_pubkey_for_fetch = author_pubkey.clone();
    let event_id = event.id.to_string();
    let event_id_counts = event_id.clone();
    let event_id_for_comments = event_id.clone();
    let event_id_parsed = event.id;
    let mut author_metadata = use_signal(|| None::<nostr::nips::nip01::Metadata>);
    let mut reply_count = use_signal(|| 0usize);
    let mut like_count = use_signal(|| 0usize);
    let mut zap_amount_sats = use_signal(|| 0u64);
    let mut is_liked = use_signal(|| false);
    let mut is_liking = use_signal(|| false);
    let mut show_comments_modal = use_signal(|| false);
    let mut show_comment_composer = use_signal(|| false);
    let mut comments = use_signal(Vec::<Event>::new);
    let mut loading_comments = use_signal(|| false);
    let mut show_share_modal = use_signal(|| false);
    let (cached_muted_posts, cached_blocked_users, cached_muted_words) = use_mute_block_cache();
    use_effect(use_reactive(&event_id_counts, move |event_id_for_counts| {
        spawn(async move {
            let client = match nostr_client::get_client() {
                Some(c) => c,
                None => return,
            };
            let event_id_parsed = match nostr::event::EventId::from_hex(&event_id_for_counts) {
                Ok(id) => id,
                Err(_) => return,
            };
            let combined_filter = Filter::new()
                .kinds(vec![
                    Kind::TextNote,
                    Kind::Comment,
                    Kind::Reaction,
                    Kind::ZapReceipt,
                ])
                .event(event_id_parsed)
                .limit(2000);
            if let Ok(events) = nostr_client::fetch_with_client(
                &client,
                nostr_client::FetchTarget::Auto(vec![combined_filter]),
                nostr_client::FetchProfile::Ui,
            )
            .await
            {
                let current_user_pubkey = SIGNER_INFO
                    .read()
                    .as_ref()
                    .map(|info| info.public_key.clone());
                let mut replies = 0;
                let mut likes = 0;
                let mut total_sats = 0u64;
                let mut user_has_liked = false;
                for event in events {
                    match event.kind {
                        Kind::TextNote | Kind::Comment => replies += 1,
                        Kind::Reaction => {
                            likes += 1;
                            if let Some(ref user_pk) = current_user_pubkey {
                                if event.pubkey.to_string() == *user_pk {
                                    user_has_liked = true;
                                }
                            }
                        }
                        Kind::ZapReceipt => {
                            if let Some(amount) = event.tags.iter().find_map(|tag| {
                                let tag_vec = tag.clone().to_vec();
                                if tag_vec.first()?.as_str() == "description" {
                                    let zap_request_json = tag_vec.get(1)?.as_str();
                                    if let Ok(zap_request) =
                                        serde_json::from_str::<serde_json::Value>(zap_request_json)
                                    {
                                        if let Some(tags) =
                                            zap_request.get("tags").and_then(|t| t.as_array())
                                        {
                                            for tag_array in tags {
                                                if let Some(tag_vals) = tag_array.as_array() {
                                                    if tag_vals.first().and_then(|v| v.as_str())
                                                        == Some("amount")
                                                    {
                                                        if let Some(amount_str) =
                                                            tag_vals.get(1).and_then(|v| v.as_str())
                                                        {
                                                            if let Ok(millisats) =
                                                                amount_str.parse::<u64>()
                                                            {
                                                                return Some(millisats / 1000);
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                None
                            }) {
                                total_sats += amount;
                            }
                        }
                        _ => {}
                    }
                }
                reply_count.set(replies.min(500));
                like_count.set(likes.min(500));
                zap_amount_sats.set(total_sats);
                is_liked.set(user_has_liked);
            }
        });
    }));
    // Author metadata: derived from PROFILE_CACHE, re-evaluated on either a
    // cache version bump or a pubkey change. If the profile is missing,
    // enqueue it for the app-shell batch drain (single REQ for the whole
    // batch instead of N per-card REQs). The version is read into a local
    // *before* `use_memo` so the `ReadRef` is dropped at the end of the
    // `let` line — otherwise it would still be alive when the memo polls
    // the closure synchronously, and the inner `queue_profile_request` ->
    // `bump_cache_version` -> `with_mut` would panic with `AlreadyBorrowed`.
    let author_version = *crate::stores::profiles::PROFILE_CACHE_VERSION.read();
    let _ = use_memo(use_reactive(
        (&author_version, &author_pubkey_for_fetch),
        move |(_v, pk): (u64, String)| {
            if let Some(p) = crate::stores::profiles::get_profile(&pk) {
                author_metadata.set(Some(p));
            } else {
                crate::stores::profiles::queue_profile_request(pk);
            }
        },
    ));
    use_effect(use_reactive(&event_id_for_comments, move |event_id_str| {
        let event_id_clone = event_id_str.to_string();
        spawn(async move {
            loading_comments.set(true);
            let event_id_parsed = match nostr::event::EventId::from_hex(&event_id_clone) {
                Ok(id) => id,
                Err(_) => {
                    loading_comments.set(false);
                    return;
                }
            };
            let event_id_hex = event_id_parsed.to_hex();
            let upper_e_tag = nostr::filter::SingleLetterTag::UPPERCASE_E;
            let filter_upper = Filter::new()
                .kind(Kind::Comment)
                .custom_tag(upper_e_tag, event_id_hex.clone())
                .limit(500);
            let filter_lower = Filter::new()
                .kinds(vec![Kind::TextNote, Kind::Comment])
                .event(event_id_parsed)
                .limit(500);
            let mut all_comments = Vec::new();
            if let Ok(upper_comments) =
                nostr_client::fetch_events_aggregated(filter_upper, Duration::from_secs(10)).await
            {
                all_comments.extend(upper_comments.into_iter());
            }
            if let Ok(lower_comments) =
                nostr_client::fetch_events_aggregated(filter_lower, Duration::from_secs(10)).await
            {
                all_comments.extend(lower_comments.into_iter());
            }
            let mut seen_ids = std::collections::HashSet::new();
            let unique_comments: Vec<Event> = all_comments
                .into_iter()
                .filter(|event| seen_ids.insert(event.id))
                .collect();
            let mut sorted_comments = unique_comments;
            sorted_comments.sort_by_key(|a| a.created_at);
            log::info!("VideoInfo loaded {} comments", sorted_comments.len());
            comments.set(sorted_comments);
            loading_comments.set(false);
        });
    }));
    let display_name = author_metadata
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| {
            let pk = event.pubkey.to_string();
            truncate_pubkey(&pk)
        });
    let profile_image = author_metadata
        .read()
        .as_ref()
        .and_then(|m| m.picture.clone());
    rsx! {
        div { class: "absolute bottom-0 left-0 right-0 p-6 pb-20 bg-gradient-to-t from-black/80 to-transparent",
            div { class: "flex items-end justify-between",
                div { class: "flex-1 mr-4",
                    Link {
                        to: crate::routes::Route::Profile {
                            pubkey: crate::utils::nip19_urls::profile_route_id(&event.pubkey.to_string()),
                        },
                        class: "flex items-center mb-3",
                        div { class: "w-10 h-10 rounded-full bg-gray-700 flex items-center justify-center text-white font-bold mr-3 ring-2 ring-white overflow-hidden",
                            if let Some(img_url) = profile_image {
                                img {
                                    src: "{img_url}",
                                    alt: "{display_name}",
                                    class: "w-full h-full object-cover",
                                }
                            } else {
                                "{display_name.chars().next().unwrap_or('?').to_uppercase()}"
                            }
                        }
                        span { class: "text-white font-semibold", "{display_name}" }
                    }
                    if let Some(title) = video_meta.title {
                        h3 { class: "text-white font-semibold text-lg mb-2", "{title}" }
                    }
                    if !event.content.is_empty() {
                        p { class: "text-white/90 text-sm line-clamp-2", "{event.content}" }
                    }
                    p { class: "text-white/60 text-xs mt-2",
                        {format_relative_time_or(event.created_at.as_secs(), "just now")}
                    }
                }
                div { class: "flex flex-col items-center gap-4",
                    button {
                        class: if *is_liked.read() { "text-red-500 hover:bg-white/20 p-3 rounded-full transition flex flex-col items-center" } else { "text-white hover:bg-white/20 p-3 rounded-full transition flex flex-col items-center" },
                        disabled: *is_liking.read(),
                        onclick: move |_| {
                            if *is_liking.read() {
                                return;
                            }
                            let event_id_clone = event_id.clone();
                            let author_pk_clone = event.pubkey.to_string();
                            is_liking.set(true);
                            spawn(async move {
                                match nostr_client::publish_reaction(
                                        event_id_clone,
                                        author_pk_clone,
                                        "+".to_string(),
                                        None,
                                    )
                                    .await
                                {
                                    Ok(_) => {
                                        is_liked.set(true);
                                        let current_count = *like_count.read();
                                        like_count.set(current_count.saturating_add(1));
                                        is_liking.set(false);
                                    }
                                    Err(e) => {
                                        log::error!("Failed to like video: {}", e);
                                        is_liking.set(false);
                                    }
                                }
                            });
                        },
                        crate::components::icons::HeartIcon {
                            class: "w-6 h-6".to_string(),
                            filled: *is_liked.read(),
                        }
                        if *like_count.read() > 0 {
                            span { class: if *is_liked.read() { "text-xs mt-1 font-semibold text-red-500" } else { "text-xs mt-1 font-semibold" },
                                {
                                    let count = *like_count.read();
                                    if count > 500 { "500+".to_string() } else { format_count(count) }
                                }
                            }
                        }
                    }
                    button {
                        class: "text-white hover:bg-white/20 p-3 rounded-full transition flex flex-col items-center",
                        onclick: move |_| show_comments_modal.set(true),
                        crate::components::icons::MessageCircleIcon { class: "w-6 h-6".to_string(), filled: false }
                        if *reply_count.read() > 0 {
                            span { class: "text-xs mt-1 font-semibold",
                                {
                                    let count = *reply_count.read();
                                    if count > 500 { "500+".to_string() } else { format_count(count) }
                                }
                            }
                        }
                    }
                    {
                        let has_lightning = author_metadata
                            .read()
                            .as_ref()
                            .and_then(|m| m.lud16.as_ref().or(m.lud06.as_ref()))
                            .is_some();
                        if has_lightning {
                            rsx! {
                                button { class: "text-white hover:bg-white/20 p-3 rounded-full transition flex flex-col items-center",
                                    crate::components::icons::ZapIcon { class: "w-6 h-6".to_string(), filled: false }
                                    if *zap_amount_sats.read() > 0 {
                                        span { class: "text-xs mt-1 font-semibold text-yellow-400",
                                            {format_sats_compact(*zap_amount_sats.read())}
                                        }
                                    }
                                }
                            }
                        } else {
                            rsx! {}
                        }
                    }
                    button {
                        class: "text-white hover:bg-white/20 p-3 rounded-full transition",
                        onclick: move |_| show_share_modal.set(true),
                        crate::components::icons::ShareIcon { class: "w-6 h-6" }
                    }
                    button {
                        class: "text-white hover:bg-white/20 p-3 rounded-full transition",
                        onclick: move |_| on_mute_toggle.call(()),
                        if is_muted {
                            crate::components::icons::VolumeXIcon { class: "w-6 h-6" }
                        } else {
                            crate::components::icons::VolumeIcon { class: "w-6 h-6" }
                        }
                    }
                }
            }
            if *show_comments_modal.read() {
                div {
                    class: "fixed inset-0 z-[100] flex items-center justify-center bg-black/70 backdrop-blur-sm p-4",
                    onclick: move |_| show_comments_modal.set(false),
                    div {
                        class: "bg-card border border-border rounded-lg shadow-xl max-w-2xl w-full max-h-[80vh] overflow-y-auto",
                        onclick: move |e| e.stop_propagation(),
                        div { class: "sticky top-0 bg-card border-b border-border px-6 py-4 flex items-center justify-between z-10",
                            h3 { class: "text-lg font-semibold text-white", "Comments" }
                            button {
                                class: "text-muted-foreground hover:text-foreground transition text-white",
                                onclick: move |_| show_comments_modal.set(false),
                                "✕"
                            }
                        }
                        div { class: "p-6",
                            if *loading_comments.read() {
                                div { class: "flex items-center justify-center py-10",
                                    div { class: "text-center",
                                        div { class: "animate-spin text-4xl mb-2", "⚡" }
                                        p { class: "text-muted-foreground", "Loading comments..." }
                                    }
                                }
                            } else {{
                                let comment_vec = comments.read().clone();
                                let thread_tree = build_thread_tree(comment_vec, &event_id_parsed);
                                if thread_tree.is_empty() {
                                    rsx! {
                                        div { class: "flex flex-col items-center justify-center py-10 px-4 text-center text-muted-foreground",
                                            p { "No comments yet" }
                                            p { class: "text-sm", "Be the first to comment!" }
                                        }
                                    }
                                } else {
                                    rsx! {
                                        div { class: "divide-y divide-border",
                                            for node in thread_tree {
                                                ThreadedComment { key: "{node.event.id}", node: node.clone(), depth: 0, cached_muted_posts: cached_muted_posts.read().clone(), cached_blocked_users: cached_blocked_users.read().clone(), cached_muted_words: cached_muted_words.read().clone() }
                                            }
                                        }
                                    }
                                }
                            }}
                        }
                        div { class: "sticky bottom-0 bg-card border-t border-border px-6 py-4 flex items-center justify-end gap-3 z-10",
                            button {
                                class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition flex items-center gap-2",
                                onclick: move |_| {
                                    show_comments_modal.set(false);
                                    show_comment_composer.set(true);
                                },
                                MessageCircleIcon {
                                    class: "w-4 h-4".to_string(),
                                    filled: false,
                                }
                                span { "Add Comment" }
                            }
                        }
                    }
                }
            }
            if *show_comment_composer.read() {
                ReplyComposer {
                    target: event.clone(),
                    root_event: None,
                    on_close: move |_| show_comment_composer.set(false),
                    on_success: move |_| {
                        show_comment_composer.set(false);
                        let event_id = event_id_parsed;
                        spawn(async move {
                            loading_comments.set(true);
                            let event_id_hex = event_id.to_hex();
                            let upper_e_tag = nostr::filter::SingleLetterTag::UPPERCASE_E;
                            let filter_upper = Filter::new()
                                .kind(Kind::Comment)
                                .custom_tag(upper_e_tag, event_id_hex.clone())
                                .limit(500);
                            let filter_lower = Filter::new()
                                .kinds(vec![Kind::TextNote, Kind::Comment])
                                .event(event_id)
                                .limit(500);
                            let mut all_comments = Vec::new();
                            if let Ok(upper_comments) = nostr_client::fetch_events_aggregated(
                                    filter_upper,
                                    Duration::from_secs(10),
                                )
                                .await
                            {
                                all_comments.extend(upper_comments.into_iter());
                            }
                            if let Ok(lower_comments) = nostr_client::fetch_events_aggregated(
                                    filter_lower,
                                    Duration::from_secs(10),
                                )
                                .await
                            {
                                all_comments.extend(lower_comments.into_iter());
                            }
                            let mut seen_ids = std::collections::HashSet::new();
                            let unique_comments: Vec<Event> = all_comments
                                .into_iter()
                                .filter(|event| seen_ids.insert(event.id))
                                .collect();
                            let mut sorted_comments = unique_comments;
                            sorted_comments.sort_by_key(|a| a.created_at);
                            comments.set(sorted_comments);
                            loading_comments.set(false);
                        });
                        show_comments_modal.set(true);
                    },
                }
            }
            if *show_share_modal.read() {
                ShareModal {
                    event: event.clone(),
                    on_close: move |_| show_share_modal.set(false),
                }
            }
        }
    }
}
#[component]
fn VideoInteractions(event: Event, is_muted: bool, on_mute_toggle: EventHandler<()>) -> Element {
    let event_id = event.id.to_string();
    let event_id_counts = event_id.clone();
    let mut reply_count = use_signal(|| 0usize);
    let mut like_count = use_signal(|| 0usize);
    let mut zap_amount_sats = use_signal(|| 0u64);
    let mut is_liked = use_signal(|| false);
    let mut is_liking = use_signal(|| false);
    use_effect(use_reactive(&event_id_counts, move |event_id_for_counts| {
        spawn(async move {
            let client = match nostr_client::get_client() {
                Some(c) => c,
                None => return,
            };
            let event_id_parsed = match nostr::event::EventId::from_hex(&event_id_for_counts) {
                Ok(id) => id,
                Err(_) => return,
            };
            let combined_filter = Filter::new()
                .kinds(vec![
                    Kind::TextNote,
                    Kind::Comment,
                    Kind::Reaction,
                    Kind::ZapReceipt,
                ])
                .event(event_id_parsed)
                .limit(2000);
            if let Ok(events) = nostr_client::fetch_with_client(
                &client,
                nostr_client::FetchTarget::Auto(vec![combined_filter]),
                nostr_client::FetchProfile::Ui,
            )
            .await
            {
                let current_user_pubkey = SIGNER_INFO
                    .read()
                    .as_ref()
                    .map(|info| info.public_key.clone());
                let mut replies = 0;
                let mut likes = 0;
                let mut total_sats = 0u64;
                let mut user_has_liked = false;
                for event in events {
                    match event.kind {
                        Kind::TextNote | Kind::Comment => replies += 1,
                        Kind::Reaction => {
                            likes += 1;
                            if let Some(ref user_pk) = current_user_pubkey {
                                if event.pubkey.to_string() == *user_pk {
                                    user_has_liked = true;
                                }
                            }
                        }
                        Kind::ZapReceipt => {
                            if let Some(amount) = event.tags.iter().find_map(|tag| {
                                let tag_vec = tag.clone().to_vec();
                                if tag_vec.first()?.as_str() == "description" {
                                    let zap_request_json = tag_vec.get(1)?.as_str();
                                    if let Ok(zap_request) =
                                        serde_json::from_str::<serde_json::Value>(zap_request_json)
                                    {
                                        if let Some(tags) =
                                            zap_request.get("tags").and_then(|t| t.as_array())
                                        {
                                            for tag_array in tags {
                                                if let Some(tag_vals) = tag_array.as_array() {
                                                    if tag_vals.first().and_then(|v| v.as_str())
                                                        == Some("amount")
                                                    {
                                                        if let Some(amount_str) =
                                                            tag_vals.get(1).and_then(|v| v.as_str())
                                                        {
                                                            if let Ok(millisats) =
                                                                amount_str.parse::<u64>()
                                                            {
                                                                return Some(millisats / 1000);
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                None
                            }) {
                                total_sats += amount;
                            }
                        }
                        _ => {}
                    }
                }
                reply_count.set(replies.min(500));
                like_count.set(likes.min(500));
                zap_amount_sats.set(total_sats);
                is_liked.set(user_has_liked);
            }
        });
    }));
    rsx! {
        div { class: "flex gap-3 pt-4 border-t border-border",
            button {
                class: if *is_liked.read() { "flex items-center gap-2 px-4 py-2 bg-red-500/20 text-red-500 hover:bg-red-500/30 rounded-lg transition" } else { "flex items-center gap-2 px-4 py-2 bg-accent hover:bg-accent/80 rounded-lg transition" },
                disabled: *is_liking.read(),
                onclick: move |_| {
                    if *is_liking.read() {
                        return;
                    }
                    let event_id_clone = event_id.clone();
                    let author_pk_clone = event.pubkey.to_string();
                    is_liking.set(true);
                    spawn(async move {
                        match nostr_client::publish_reaction(
                                event_id_clone,
                                author_pk_clone,
                                "+".to_string(),
                                None,
                            )
                            .await
                        {
                            Ok(_) => {
                                is_liked.set(true);
                                let current_count = *like_count.read();
                                like_count.set(current_count.saturating_add(1));
                                is_liking.set(false);
                            }
                            Err(e) => {
                                log::error!("Failed to like video: {}", e);
                                is_liking.set(false);
                            }
                        }
                    });
                },
                crate::components::icons::HeartIcon { class: "w-5 h-5".to_string(), filled: *is_liked.read() }
                span {
                    if *like_count.read() > 0 {
                        "Like ({format_count(*like_count.read())})"
                    } else {
                        "Like"
                    }
                }
            }
            button { class: "flex items-center gap-2 px-4 py-2 bg-accent hover:bg-accent/80 rounded-lg transition",
                crate::components::icons::ZapIcon { class: "w-5 h-5".to_string(), filled: false }
                span {
                    if *zap_amount_sats.read() > 0 {
                        "Zap ({format_sats_compact(*zap_amount_sats.read())})"
                    } else {
                        "Zap"
                    }
                }
            }
            button {
                class: "flex items-center gap-2 px-4 py-2 bg-accent hover:bg-accent/80 rounded-lg transition",
                onclick: move |_| on_mute_toggle.call(()),
                if is_muted {
                    crate::components::icons::VolumeXIcon { class: "w-5 h-5" }
                } else {
                    crate::components::icons::VolumeIcon { class: "w-5 h-5" }
                }
                span {
                    if is_muted {
                        "Unmute"
                    } else {
                        "Mute"
                    }
                }
            }
        }
    }
}
#[component]
fn AuthorInfo(pubkey: String) -> Element {
    let mut author_metadata = use_signal(|| None::<nostr::nips::nip01::Metadata>);
    // Author metadata: derived from PROFILE_CACHE, re-evaluated on either a
    // cache version bump or a pubkey change. If the profile is missing,
    // enqueue it for the app-shell batch drain (single REQ for the whole
    // batch instead of N per-comment REQs). The version is read into a
    // local *before* `use_memo` so the `ReadRef` is dropped at the end of
    // the `let` line — otherwise it would still be alive when the memo
    // polls the closure synchronously, and the inner
    // `queue_profile_request` -> `bump_cache_version` -> `with_mut` would
    // panic with `AlreadyBorrowed`.
    let author_version = *crate::stores::profiles::PROFILE_CACHE_VERSION.read();
    let _ = use_memo(use_reactive(
        (&author_version, &pubkey),
        move |(_v, pk): (u64, String)| {
            if let Some(p) = crate::stores::profiles::get_profile(&pk) {
                author_metadata.set(Some(p));
            } else {
                crate::stores::profiles::queue_profile_request(pk);
            }
        },
    ));
    let display_name = author_metadata
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&pubkey));
    let profile_image = author_metadata
        .read()
        .as_ref()
        .and_then(|m| m.picture.clone());
    rsx! {
        Link {
            to: crate::routes::Route::Profile {
                pubkey: crate::utils::nip19_urls::profile_route_id(&pubkey),
            },
            class: "flex items-center gap-3 mb-4 hover:opacity-80 transition",
            div { class: "w-12 h-12 rounded-full bg-gray-700 flex items-center justify-center text-white font-bold overflow-hidden",
                if let Some(img_url) = profile_image {
                    img {
                        src: "{img_url}",
                        alt: "{display_name}",
                        class: "w-full h-full object-cover",
                    }
                } else {
                    "{display_name.chars().next().unwrap_or('?').to_uppercase()}"
                }
            }
            div {
                span { class: "font-semibold", "{display_name}" }
            }
        }
    }
}
#[derive(Clone, Debug, PartialEq)]
struct VideoMeta {
    url: Option<String>,
    thumbnail: Option<String>,
    title: Option<String>,
    duration: Option<String>,
    dimensions: Option<String>,
}
fn parse_video_meta(event: &Event) -> VideoMeta {
    let mut meta = VideoMeta {
        url: None,
        thumbnail: None,
        title: None,
        duration: None,
        dimensions: None,
    };
    for tag in event.tags.iter() {
        let tag_vec = (*tag).clone().to_vec();
        if tag_vec.first().map(|s| s.as_str()) == Some("title") && tag_vec.len() > 1 {
            meta.title = Some(tag_vec[1].clone());
            break;
        }
    }
    for tag in event.tags.iter() {
        let tag_vec = (*tag).clone().to_vec();
        if tag_vec.first().map(|s| s.as_str()) == Some("imeta") {
            for field in tag_vec.iter().skip(1) {
                if let Some((key, value)) = field.split_once(' ') {
                    match key {
                        "url" => meta.url = Some(value.to_string()),
                        "image" => meta.thumbnail = Some(value.to_string()),
                        "duration" => meta.duration = Some(value.to_string()),
                        "dim" => meta.dimensions = Some(value.to_string()),
                        _ => {}
                    }
                }
            }
        }
    }
    meta
}
fn format_count(count: usize) -> String {
    if count >= 1_000_000 {
        format!("{}M", count / 1_000_000)
    } else if count >= 1_000 {
        format!("{}k", count / 1_000)
    } else {
        count.to_string()
    }
}
fn parse_video_id_and_feed(video_id: &str) -> (String, FeedType) {
    if let Some((id, query)) = video_id.split_once('?') {
        let feed_type = if query.contains("feed=following") {
            FeedType::Following
        } else {
            FeedType::Global
        };
        (id.to_string(), feed_type)
    } else {
        (video_id.to_string(), FeedType::Global)
    }
}
async fn load_video_by_id(video_id: &str) -> std::result::Result<Event, NostrBlueError> {
    log::info!("Loading video by ID: {}", video_id);

    // Handle naddr (addressable event coordinate)
    if video_id.starts_with("naddr1") {
        use nostr::nips::nip19::Nip19;
        let nip19 = Nip19::from_bech32(video_id)
            .map_err(|e| NostrBlueError::Other(format!("Invalid naddr: {}", e)))?;
        if let Nip19::Coordinate(coord) = nip19 {
            // Validate the kind is a video kind
            let kind = coord.coordinate.kind;
            if !all_video_kinds().contains(&kind) {
                return Err(NostrBlueError::Other(format!(
                    "Invalid video kind in naddr: expected one of {:?}, got {}",
                    all_video_kinds()
                        .iter()
                        .map(|k| k.as_u16())
                        .collect::<Vec<_>>(),
                    kind.as_u16()
                )));
            }
            let filter = Filter::new()
                .kind(kind)
                .author(coord.coordinate.public_key)
                .identifier(coord.coordinate.identifier)
                .limit(20);
            let events = nostr_client::fetch_events_aggregated(filter, Duration::from_secs(5))
                .await
                .map_err(|e| {
                    NostrBlueError::Other(format!("Failed to fetch addressable video: {}", e))
                })?;
            return events
                .into_iter()
                .max_by_key(|e| e.created_at)
                .ok_or_else(|| NostrBlueError::Other("Addressable video not found".into()));
        }
        return Err(NostrBlueError::Other(
            "Invalid naddr format for video".into(),
        ));
    }

    // Handle regular event ID (hex or nevent)
    let event_id = EventId::parse(video_id)
        .map_err(|e| NostrBlueError::Other(format!("Invalid video ID: {}", e)))?;
    let filter = Filter::new().id(event_id).kinds(all_video_kinds());
    let events = nostr_client::fetch_events_aggregated(filter, Duration::from_secs(5))
        .await
        .map_err(|e| NostrBlueError::Other(format!("Failed to fetch video: {}", e)))?;
    events
        .into_iter()
        .next()
        .ok_or_else(|| NostrBlueError::Other("Video not found".into()))
}
async fn stream_verts_feed<F: FnMut(Vec<Event>)>(
    feed_type: FeedType,
    until: Option<u64>,
    fallback_to_global_on_empty: bool,
    on_batch: &mut F,
) -> VertsLoadResult {
    match feed_type {
        FeedType::Following => {
            stream_verts_following(until, fallback_to_global_on_empty, on_batch).await
        }
        FeedType::Global => stream_verts_global(until, on_batch).await,
    }
}

/// One load of the verts feed: the first window plus follow-ups. Stories
/// are excluded from every window; a full raw window that keeps fewer than
/// [`VERTS_SPARSE_KEEP_MIN`] verts is followed by the next window at once,
/// at most [`VERTS_FOLLOW_UP_ROUNDS`] times, so a story-heavy author never
/// makes the feed look exhausted. The merged result carries the last
/// window's raw timestamps (the deepest cursor).
async fn stream_verts_feed_deep<F: FnMut(Vec<Event>)>(
    feed_type: FeedType,
    until: Option<u64>,
    fallback_to_global_on_empty: bool,
    on_batch: &mut F,
) -> VertsLoadResult {
    let mut kept_all: Vec<Event> = Vec::new();
    let mut last_raw_timestamps: Vec<u64> = Vec::new();
    let mut until = until;
    for round in 0..=VERTS_FOLLOW_UP_ROUNDS {
        let result = stream_verts_feed(feed_type, until, fallback_to_global_on_empty, on_batch).await;
        // Nothing kept at all: the verdict is the stream's own.
        if kept_all.is_empty() && !matches!(result, VertsLoadResult::Ready(_)) {
            return result;
        }
        match result {
            VertsLoadResult::Ready(window) => {
                let VertsWindow {
                    events,
                    raw_timestamps,
                } = window;
                let raw_len = raw_timestamps.len();
                let kept_this = events.len();
                let cursor = safe_cursor_from_timestamps(&raw_timestamps);
                kept_all.extend(events);
                last_raw_timestamps = raw_timestamps;
                let more_may_exist = raw_len >= VERTS_WINDOW_LIMIT && cursor.is_some();
                if more_may_exist && kept_this < VERTS_SPARSE_KEEP_MIN && round < VERTS_FOLLOW_UP_ROUNDS
                {
                    log::info!(
                        "Verts: a full window kept only {kept_this} non-stories; fetching the next window"
                    );
                    until = cursor;
                    continue;
                }
            }
            // A follow-up window failed after earlier ones kept verts: hand
            // back what we have; the next load_more retries from the cursor.
            VertsLoadResult::Empty(_) | VertsLoadResult::Error(_) => {}
        }
        break;
    }
    VertsLoadResult::Ready(VertsWindow {
        events: kept_all,
        raw_timestamps: last_raw_timestamps,
    })
}

async fn stream_verts_following<F: FnMut(Vec<Event>)>(
    until: Option<u64>,
    fallback_to_global_on_empty: bool,
    on_batch: &mut F,
) -> VertsLoadResult {
    let Some(pubkey_str) = auth_store::get_pubkey() else {
        return if fallback_to_global_on_empty {
            stream_verts_global(until, &mut |_| {}).await
        } else {
            VertsLoadResult::Empty(
                "Sign in to browse vertical videos from people you follow.".to_string(),
            )
        };
    };
    let contacts = match nostr_client::fetch_contacts(pubkey_str.clone()).await {
        Ok(contacts) => contacts,
        Err(e) => {
            log::warn!("Failed to fetch contacts for following verts: {}", e);
            return if fallback_to_global_on_empty {
                stream_verts_global(until, &mut |_| {}).await
            } else {
                VertsLoadResult::Error(
                    "Failed to load people you follow for vertical videos.".to_string(),
                )
            };
        }
    };
    if contacts.is_empty() {
        return if fallback_to_global_on_empty {
            stream_verts_global(until, &mut |_| {}).await
        } else {
            VertsLoadResult::Empty(
                "Follow some accounts to see their vertical videos here.".to_string(),
            )
        };
    }
    let mut authors = Vec::new();
    for contact in contacts.iter() {
        if let Ok(pk) = PublicKey::parse(contact) {
            authors.push(pk);
        }
    }
    if authors.is_empty() {
        return if fallback_to_global_on_empty {
            stream_verts_global(until, &mut |_| {}).await
        } else {
            VertsLoadResult::Empty(
                "Your follow list does not include any valid authors yet.".to_string(),
            )
        };
    }
    let mut filter = Filter::new()
        .kinds(vertical_kinds())
        .authors(authors)
        .limit(50);
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(until_ts));
    }
    let mut all_events = Vec::new();
    // The raw page's timestamps, taken before stories are excluded: the
    // cursor and the "more may exist" verdict come from them.
    let mut raw_timestamps: Vec<u64> = Vec::new();
    let count = match nostr_client::stream_video_events_from_connected_relays_batched(
        filter,
        Duration::from_secs(10),
        10,
        |batch| {
            raw_timestamps.extend(batch.iter().map(|e| e.created_at.as_secs()));
            let mut batch = batch;
            crate::utils::stories::without_stories(&mut batch);
            all_events.extend(batch.clone());
            on_batch(batch);
        },
    )
    .await
    {
        Ok(c) => c,
        Err(e) => {
            log::error!("Failed to stream following verts: {}", e);
            return if fallback_to_global_on_empty {
                stream_verts_global(until, &mut |_| {}).await
            } else {
                VertsLoadResult::Error(
                    "Failed to load vertical videos from people you follow.".to_string(),
                )
            };
        }
    };
    if all_events.is_empty() {
        return if fallback_to_global_on_empty {
            stream_verts_global(until, &mut |_| {}).await
        } else {
            VertsLoadResult::Empty(
                "No vertical videos from people you follow right now.".to_string(),
            )
        };
    }
    all_events.sort_by_key(|e| std::cmp::Reverse(e.created_at));
    log::info!(
        "Streamed {} following verts ({} total from stream)",
        all_events.len(),
        count
    );
    VertsLoadResult::Ready(VertsWindow {
        events: all_events,
        raw_timestamps,
    })
}

async fn stream_verts_global<F: FnMut(Vec<Event>)>(
    until: Option<u64>,
    on_batch: &mut F,
) -> VertsLoadResult {
    let mut filter = Filter::new().kinds(vertical_kinds()).limit(50);
    if let Some(until_ts) = until {
        filter = filter.until(Timestamp::from(until_ts));
    }
    let mut all_events = Vec::new();
    let mut raw_timestamps: Vec<u64> = Vec::new();
    let count = match nostr_client::stream_video_events_from_connected_relays_batched(
        filter,
        Duration::from_secs(10),
        10,
        |batch| {
            raw_timestamps.extend(batch.iter().map(|e| e.created_at.as_secs()));
            let mut batch = batch;
            crate::utils::stories::without_stories(&mut batch);
            all_events.extend(batch.clone());
            on_batch(batch);
        },
    )
    .await
    {
        Ok(c) => c,
        Err(e) => {
            log::error!("Failed to stream global verts: {}", e);
            return VertsLoadResult::Error(format!("Failed to load verts: {}", e));
        }
    };
    if all_events.is_empty() {
        return VertsLoadResult::Error("No verts found".to_string());
    }
    all_events.sort_by_key(|e| std::cmp::Reverse(e.created_at));
    log::info!(
        "Streamed {} global verts ({} total from stream)",
        all_events.len(),
        count
    );
    VertsLoadResult::Ready(VertsWindow {
        events: all_events,
        raw_timestamps,
    })
}
