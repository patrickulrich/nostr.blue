use crate::components::SensitiveGuard;
use crate::components::UserAvatar;
use crate::components::icons::{BookmarkIcon, MessageCircleIcon, Repeat2Icon};
use crate::components::{
    EditStatus, QuickZapButton, ReactionButton, ReplyComposer, RichContent, ZapModal,
};
use crate::hooks::{use_author_metadata, use_reaction};
use crate::hooks::use_global_interaction::{get_global_interaction, UseGlobalInteraction};
use crate::routes::Route;
use crate::services::aggregation::InteractionCounts;
use crate::stores::bookmarks;
use crate::stores::edit_cache;
use crate::stores::nostr_client::{self, get_client, publish_repost, HAS_SIGNER};
use crate::stores::signer::SIGNER_INFO;
use crate::stores::voice_messages_store;
use crate::utils::nip36;
use crate::utils::time::format_relative_time_ex;
use crate::utils::{event::is_voice_message, ThreadNode};
use dioxus::events::MediaData;
use dioxus::prelude::*;
#[cfg(feature = "web")]
use dioxus::web::WebEventExt;
use nostr_sdk::prelude::{Event as NostrEvent, Filter, Kind};

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
#[cfg(feature = "web")]
use wasm_bindgen::JsCast;

const MAX_DEPTH: usize = 8;

/// Total number of descendant replies under a thread node (for collapsed summaries).
fn count_descendants(node: &ThreadNode) -> usize {
    node.children
        .iter()
        .map(|child| 1 + count_descendants(child))
        .sum()
}

#[component]
pub fn ThreadedComment(
    node: ThreadNode,
    depth: usize,
    #[props(default)] on_reply: Option<EventHandler<NostrEvent>>,
    #[props(default)] precomputed_counts: Option<InteractionCounts>,
    #[props(default = None)] counts_map: Option<Signal<HashMap<String, InteractionCounts>>>,
    #[props(default = None)] root_event: Option<NostrEvent>,
    #[props(default = None)] cached_muted_posts: Option<Rc<HashSet<String>>>,
    #[props(default = None)] cached_blocked_users: Option<Rc<HashSet<String>>>,
    #[props(default = None)] cached_muted_words: Option<Rc<HashSet<String>>>,
    #[props(default = None)] collapsed_ids: Option<Signal<HashSet<nostr::event::EventId>>>,
    #[props(default = None)] parent_created_at: Option<u64>,
) -> Element {
    let mut local_collapsed = use_signal(|| false);
    let mut fast_reply_revealed = use_signal(|| false);
    let event = &node.event;
    let children = &node.children;
    let author_pubkey = event.pubkey;

    let event_id = event.id.to_string();
    let event_id_like = event_id.clone();
    let event_id_repost = event_id.clone();
    let event_id_bookmark = event_id.clone();

    let author_pubkey_str = author_pubkey.to_string();
    let author_pubkey_like = author_pubkey_str.clone();
    let author_metadata = use_author_metadata(author_pubkey_str.clone());

    let mut is_reposting = use_signal(|| false);
    let mut is_reposted = use_signal(|| false);
    let mut is_bookmarking = use_signal(|| false);
    let is_bookmarked = use_memo(use_reactive((&event_id,), move |(event_id_memo,)| {
        bookmarks::is_bookmarked(&event_id_memo)
    }));

    let has_signer = *HAS_SIGNER.read();
    let mut show_reply_modal = use_signal(|| false);
    let mut show_zap_modal = use_signal(|| false);

    let effective_precomputed = precomputed_counts
        .clone()
        .or_else(|| counts_map.and_then(|map| map.read().get(&event_id).cloned()));

    let reaction = use_reaction(
        event_id_like.clone(),
        author_pubkey_like.clone(),
        effective_precomputed.as_ref(),
    );
    let mut reply_count = use_signal(|| 0usize);
    let mut repost_count = use_signal(|| 0usize);
    let mut zap_amount_sats = use_signal(|| 0u64);

    let mut is_muted = use_signal(|| None::<bool>);
    let mut is_author_blocked = use_signal(|| None::<bool>);
    let mut is_word_filtered = use_signal(|| None::<bool>);
    let mut show_hidden_anyway = use_signal(|| false);

    // Skip per-comment N+1 relay fetches whenever counts are supplied directly
    // or managed by an ancestor batch `counts_map` signal.
    let has_precomputed = effective_precomputed.is_some() || counts_map.is_some();
    let edit_info = edit_cache::get_latest_edit_tracked(&event_id);
    let display_content = edit_info
        .as_ref()
        .map(|e| e.edited_content.clone())
        .unwrap_or_else(|| event.content.clone());
    let display_tags: Vec<nostr::event::Tag> = if let Some(ref ei) = edit_info {
        let edit_has_cw = ei.edited_tags.iter().any(|t| t.kind() == "content-warning");
        let mut merged: Vec<nostr::event::Tag> = event
            .tags
            .iter()
            .filter(|t| !(edit_has_cw && t.kind() == "content-warning"))
            .cloned()
            .collect();
        for tag in ei.edited_tags.iter() {
            if !merged.contains(tag) {
                merged.push(tag.clone());
            }
        }
        merged
    } else {
        event.tags.iter().cloned().collect()
    };

    use_effect(use_reactive(&effective_precomputed, move |counts_opt| {
        if let Some(counts) = counts_opt {
            reply_count.set(counts.replies);
            repost_count.set(counts.reposts);
            zap_amount_sats.set(counts.zap_amount_sats);
            is_reposted.set(counts.user_reposted.unwrap_or(false));
        }
    }));

    {
        let event_id_mute_check = event_id.clone();
        let author_pubkey_block_check = author_pubkey_str.clone();
        let cached_muted_posts_reactive = cached_muted_posts.clone();
        let cached_blocked_users_reactive = cached_blocked_users.clone();
        let cached_muted_words_reactive = cached_muted_words.clone();
        let content_for_word_filter = display_content.clone();
        let hashtags_for_word_filter: Vec<String> = display_tags
            .iter()
            .filter(|tag| tag.kind() == "t")
            .filter_map(|tag| tag.content().map(|s| s.to_string()))
            .collect();
        let my_pubkey_for_filter =
            crate::stores::auth_store::get_pubkey().unwrap_or_default();
        use_effect(use_reactive!(|(
            cached_muted_posts_reactive,
            cached_blocked_users_reactive,
            cached_muted_words_reactive,
            event_id_mute_check,
            author_pubkey_block_check,
            content_for_word_filter,
            hashtags_for_word_filter,
        )| {
            let event_id = event_id_mute_check.clone();
            let author_pubkey = author_pubkey_block_check.clone();
            if let Some(ref muted_set) = cached_muted_posts_reactive
                && let Ok(muted) = nostr_client::is_post_muted_cached(&event_id, muted_set) {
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
                        match nostr_client::is_post_muted(event_id.clone()).await {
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
    }

    let is_voice = is_voice_message(event);
    let audio_url = if is_voice {
        event.content.clone()
    } else {
        String::new()
    };
    let audio_id = format!("voice-comment-{}", event_id);
    #[allow(unused_mut)]
    let mut duration = use_signal(|| 0.0f64);
    let mut current_time = use_signal(|| 0.0f64);
    let event_id_parsed = event.id;

    let imeta_duration: Option<f64> = if is_voice {
        crate::utils::event::imeta_duration(event)
    } else {
        None
    };

    {
        let event_id_counts = event_id.clone();
        let skip = has_precomputed;
        let allowed_zap_recipients_for_counts =
            crate::services::aggregation::allowed_zap_recipients(event);
        use_effect(move || {
            if skip {
                return;
            }
            if let Some(global_counts) = get_global_interaction(&event_id_counts) {
                reply_count.set(global_counts.replies);
                repost_count.set(global_counts.reposts);
                zap_amount_sats.set(global_counts.zap_amount_sats);
                is_reposted.set(global_counts.user_reposted.unwrap_or(false));
                return;
            }
            let event_id_for_counts = event_id_counts.clone();
            let allowed_recipients = allowed_zap_recipients_for_counts.clone();
            spawn(async move {
                let client = match get_client() {
                    Some(c) => c,
                    None => return,
                };
                let event_id_parsed =
                    match nostr::event::EventId::from_hex(&event_id_for_counts) {
                        Ok(id) => id,
                        Err(_) => return,
                    };
                let current_user_pubkey = SIGNER_INFO
                    .peek()
                    .as_ref()
                    .map(|info| info.public_key.clone());
                let combined_filter = Filter::new()
                    .kinds(vec![Kind::TextNote, Kind::Repost, Kind::ZapReceipt])
                    .event(event_id_parsed)
                    .limit(2000);
                if let Ok(events) = nostr_client::fetch_with_client(
                    &client,
                    nostr_client::FetchTarget::Auto(vec![combined_filter]),
                    nostr_client::FetchProfile::Ui,
                )
                .await
                {
                    let events_vec: Vec<nostr::event::Event> = events.into_iter().collect();
                    crate::services::aggregation::prime_zap_recipient_pubkeys(&allowed_recipients)
                        .await;
                    let mut replies = 0usize;
                    let mut reposts = 0usize;
                    let mut total_sats = 0u64;
                    let mut user_has_reposted = false;
                    for event in events_vec {
                        match event.kind {
                            Kind::TextNote => replies += 1,
                            Kind::Repost => {
                                reposts += 1;
                                if let Some(ref user_pk) = current_user_pubkey
                                    && event.pubkey.to_string() == *user_pk
                                {
                                    user_has_reposted = true;
                                }
                            }
                            Kind::ZapReceipt => {
                                if let Some(zap) =
                                    crate::services::aggregation::verified_zap_for_recipients(
                                        &event,
                                        Some(&event_id_parsed),
                                        &allowed_recipients,
                                    )
                                {
                                    total_sats += zap.amount_sats();
                                }
                            }
                            _ => {}
                        }
                    }
                    reply_count.set(replies);
                    repost_count.set(reposts);
                    is_reposted.set(user_has_reposted);
                    zap_amount_sats.set(total_sats);
                }
            });
        });
    }

    let repost_button_class = if *is_reposted.read() {
        "flex items-center text-green-500 hover:text-green-600 transition"
    } else {
        "flex items-center text-muted-foreground hover:text-green-500 transition"
    };
    let bookmark_button_class = if *is_bookmarked.read() {
        "flex items-center text-blue-500 hover:text-blue-600 transition"
    } else {
        "flex items-center text-muted-foreground hover:text-blue-500 transition"
    };

    let _audio_id_for_effect = audio_id.clone();
    let audio_id_for_handlers = audio_id.clone();

    #[allow(clippy::needless_return)]
    use_effect(move || {
        if !is_voice {
            return;
        }
        #[cfg(feature = "web")]
        {
            let global_state = voice_messages_store::VOICE_PLAYBACK.read();
            let is_playing = global_state.currently_playing == Some(event_id_parsed);
            let audio_id_clone = _audio_id_for_effect.clone();
            let window = match web_sys::window() {
                Some(w) => w,
                None => return,
            };
            let document = match window.document() {
                Some(d) => d,
                None => return,
            };
            let audio_element = match document.get_element_by_id(&audio_id_clone) {
                Some(el) => el,
                None => return,
            };
            let audio = match audio_element.dyn_ref::<web_sys::HtmlAudioElement>() {
                Some(a) => a,
                None => return,
            };
            if is_playing {
                let _ = audio.play().map_err(|e| {
                    log::debug!("Play failed: {:?}", e);
                });
            } else if let Err(e) = audio.pause() {
                log::debug!("Pause failed: {:?}", e);
            }
        }
    });

    let handle_timeupdate = move |_evt: Event<MediaData>| {
        #[cfg(feature = "web")]
        {
            if let Some(target) = _evt.data.try_as_web_event().and_then(|e| e.target())
                && let Some(audio) = target.dyn_ref::<web_sys::HtmlAudioElement>() {
                    let time = audio.current_time();
                    current_time.set(time);
                    if voice_messages_store::is_playing(&event_id_parsed) {
                        voice_messages_store::set_current_time(time);
                    }
                }
        }
    };

    let handle_loadedmetadata = move |_evt: Event<MediaData>| {
        #[cfg(feature = "web")]
        {
            if let Some(target) = _evt.data.try_as_web_event().and_then(|e| e.target())
                && let Some(audio) = target.dyn_ref::<web_sys::HtmlAudioElement>() {
                    let dur = audio.duration();
                    if !dur.is_nan() {
                        duration.set(dur);
                        if voice_messages_store::is_playing(&event_id_parsed) {
                            voice_messages_store::set_duration(dur);
                        }
                    }
                }
        }
    };

    let handle_ended = move |_| {
        voice_messages_store::pause_voice_message();
        current_time.set(0.0);
    };

    let toggle_play = move |_| {
        voice_messages_store::toggle_voice_message(event_id_parsed);
    };

    let duration_val = imeta_duration.unwrap_or(*duration.read());
    let current_time_str = voice_messages_store::format_time(*current_time.read());
    let duration_str = voice_messages_store::format_time(duration_val);
    let progress_percent = if duration_val > 0.0 {
        *current_time.read() / duration_val * 100.0
    } else {
        0.0
    };

    let indent_level = depth.min(MAX_DEPTH);
    let margin_left = indent_level * 4;

    let event_id_nav = event.id.to_hex();
    let nav = use_navigator();

    let author_is_trusted = crate::stores::nostr_client::is_following_cached(&author_pubkey_str)
        || crate::stores::social::wot_store::is_known_or_trusted(&author_pubkey_str);
    let spam_reason = match crate::stores::social::content_policy::check_broadcast_spam_readonly(
        event,
        author_is_trusted,
    ) {
        nostrblue_protocol::anti_spam::SpamVerdict::Clean => None,
        nostrblue_protocol::anti_spam::SpamVerdict::HashtagStuffing { .. } => {
            Some("Low-trust reply (excessive hashtags)")
        }
        nostrblue_protocol::anti_spam::SpamVerdict::ExcessiveMentions { .. } => {
            Some("Low-trust reply (excessive mentions)")
        }
        nostrblue_protocol::anti_spam::SpamVerdict::DuplicateCampaign { .. } => {
            Some("Low-trust reply (repetitive spam)")
        }
    };
    let follow_reports = crate::stores::social::wot_store::follow_reports_for_event(&event_id);
    let is_protected = event.is_protected();
    let is_hidden = (is_muted.read().unwrap_or(false)
        || is_author_blocked.read().unwrap_or(false)
        || is_word_filtered.read().unwrap_or(false)
        || spam_reason.is_some())
        && !*show_hidden_anyway.read();
    let is_collapsed = match collapsed_ids {
        Some(sig) => sig.read().contains(&event_id_parsed),
        None => *local_collapsed.read(),
    };
    let hidden_descendants = count_descendants(&node);
    let collapsed_author_name = author_metadata
        .read()
        .as_ref()
        .and_then(|m| {
            m.display_name
                .as_deref()
                .or(m.name.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| crate::utils::format::truncate_pubkey(&author_pubkey_str));
    let toggle_collapse = move |e: MouseEvent| {
        e.stop_propagation();
        if let Some(mut sig) = collapsed_ids {
            let mut set = sig.write();
            if !set.remove(&event_id_parsed) {
                set.insert(event_id_parsed);
            }
        } else {
            let cur = *local_collapsed.peek();
            local_collapsed.set(!cur);
        }
    };

    let is_deleted = crate::stores::event_cache::is_event_deleted_tracked(&event.id, &event.pubkey);
    let is_vanished = crate::stores::event_cache::is_author_vanished_tracked(
        &event.pubkey,
        event.created_at.as_secs(),
    );
    let fast_reply_threshold = {
        use crate::stores::settings_store::AppSettingsStoreExt;
        *crate::stores::settings_store::SETTINGS
            .resolve()
            .hide_replies_faster_than_secs()
            .read()
    };
    let effective_parent_ts = parent_created_at.or_else(|| {
        if depth == 0 {
            root_event.as_ref().map(|r| r.created_at.as_secs())
        } else {
            None
        }
    });
    let is_fast_reply_hidden = if let Some(parent_ts) = effective_parent_ts {
        if fast_reply_threshold > 0 && !*fast_reply_revealed.read() {
            let my_pk = crate::stores::auth_store::get_pubkey().unwrap_or_default();
            let is_root_author = root_event
                .as_ref()
                .is_some_and(|r| r.pubkey == author_pubkey);
            let is_trusted = is_root_author
                || (!my_pk.is_empty() && author_pubkey_str.eq_ignore_ascii_case(&my_pk))
                || crate::stores::nostr_client::is_following_cached(&author_pubkey_str)
                || crate::stores::social::wot_store::is_known_or_trusted(&author_pubkey_str);
            nostrblue_protocol::anti_spam::is_too_fast_reply(
                event.created_at.as_secs(),
                parent_ts,
                is_trusted,
                fast_reply_threshold,
            )
        } else {
            false
        }
    } else {
        false
    };
    if is_fast_reply_hidden {
        let reply_parent_ts = Some(event.created_at.as_secs());
        return rsx! {
            div { class: "comment-thread", style: "margin-left: {margin_left}px;",
                div { class: "border-l-2 border-border pl-3 py-1.5 flex items-center justify-between gap-2 text-xs text-muted-foreground",
                    span { class: "italic",
                        "Fast reply hidden (< {fast_reply_threshold}s after parent)"
                    }
                    button {
                        r#type: "button",
                        class: "px-2 py-0.5 rounded border border-border bg-muted/50 hover:bg-accent text-foreground font-medium transition cursor-pointer",
                        onclick: move |_| fast_reply_revealed.set(true),
                        "Show"
                    }
                }
                for child in children {
                    ThreadedComment {
                        key: "{child.event.id}",
                        node: child.clone(),
                        depth: depth + 1,
                        on_reply,
                        precomputed_counts: counts_map
                            .and_then(|map| map.read().get(&child.event.id.to_hex()).cloned()),
                        counts_map,
                        root_event: root_event.clone(),
                        cached_muted_posts: cached_muted_posts.clone(),
                        cached_blocked_users: cached_blocked_users.clone(),
                        cached_muted_words: cached_muted_words.clone(),
                        collapsed_ids,
                        parent_created_at: reply_parent_ts,
                    }
                }
            }
        };
    }
    if is_deleted || is_vanished {
        if children.is_empty() {
            return rsx! {};
        }
        return rsx! {
            div { class: "comment-thread", style: "margin-left: {margin_left}px;",
                div { class: "border-l-2 border-border pl-3 py-2 text-xs text-muted-foreground italic",
                    if is_vanished { "Reply removed (author vanished)" } else { "This reply was deleted" }
                }
                for child in children {
                    ThreadedComment {
                        key: "{child.event.id}",
                        node: child.clone(),
                        depth: depth + 1,
                        on_reply,
                        precomputed_counts: counts_map
                            .and_then(|map| map.read().get(&child.event.id.to_hex()).cloned()),
                        counts_map,
                        root_event: root_event.clone(),
                        cached_muted_posts: cached_muted_posts.clone(),
                        cached_blocked_users: cached_blocked_users.clone(),
                        cached_muted_words: cached_muted_words.clone(),
                        collapsed_ids,
                        parent_created_at: Some(event.created_at.as_secs()),
                    }
                }
            }
        };
    }

    rsx! {
        UseGlobalInteraction { event_id: event_id.clone() }
        div { class: "comment-thread", style: "margin-left: {margin_left}px;",
            if is_collapsed {
                div {
                    class: "border-l-2 border-border pl-3 py-1.5 flex items-center gap-2 text-xs text-muted-foreground hover:bg-accent/20 transition cursor-pointer",
                    onclick: toggle_collapse,
                    button {
                        r#type: "button",
                        class: "px-1.5 py-0.5 rounded border border-border bg-muted/50 font-mono text-[11px] text-foreground hover:bg-accent",
                        aria_label: "Expand thread",
                        "+"
                    }
                    span { class: "font-medium text-foreground truncate", "{collapsed_author_name}" }
                    span { "·" }
                    span { "{format_relative_time_ex(event.created_at, true, true)}" }
                    if hidden_descendants > 0 {
                        span { class: "ml-1 text-primary",
                            if hidden_descendants == 1 {
                                "(1 hidden reply)"
                            } else {
                                "({hidden_descendants} hidden replies)"
                            }
                        }
                    } else {
                        span { class: "ml-1", "(collapsed)" }
                    }
                }
            } else if is_hidden {
                div { class: "border-l-2 border-border pl-3 py-2",
                    div { class: "flex items-center gap-3 py-2",
                        div { class: "flex-1 text-muted-foreground text-sm",
                            if is_author_blocked.read().unwrap_or(false) {
                                "Post from blocked user"
                            } else if is_muted.read().unwrap_or(false) {
                                "Muted post"
                            } else if is_word_filtered.read().unwrap_or(false) {
                                "Contains muted word"
                            } else if let Some(reason) = spam_reason {
                                "{reason}"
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
                class: "border-l-2 border-border pl-3 py-2 hover:bg-accent/20 transition cursor-pointer",
                onclick: {
                    let event_id_click = event_id_nav.clone();
                    let author_pk = author_pubkey_str.clone();
                    let kind_click = event.kind;
                    let navigator = nav;
                    move |_evt: MouseEvent| {
                        #[cfg(feature = "web")]
                        {
                            if crate::platform::dom::target_matches(
                                _evt.data.as_web_event().as_ref(),
                                crate::platform::dom::INTERACTIVE_ELEMENT_SELECTOR,
                            ) {
                                return;
                            }
                        }
                        navigator.push(Route::AddressViewer {
                            address: crate::utils::nips::nip19_urls::note_route_id_with_kind(&event_id_click, Some(&author_pk), Some(kind_click)),
                        });
                    }
                },
                div { class: "flex items-start gap-2 mb-2",
                    Link {
                        to: Route::AddressViewer {
                            address: crate::utils::nips::nip19_urls::profile_route_id(&author_pubkey.to_string()),
                        },
                        onclick: move |e: MouseEvent| e.stop_propagation(),
                        if let Some(metadata) = author_metadata.read().as_ref() {
                            UserAvatar {
                                picture: metadata.picture.clone(),
                                name: metadata.name.clone().unwrap_or_default(),
                                class: "w-8 h-8 rounded-full shrink-0".to_string(),
                                disc_class: "bg-blue-500 text-white text-xs font-bold".to_string(),
                                author_pubkey: Some(author_pubkey_str.clone()),
                            }
                        } else {
                            UserAvatar {
                                name: String::new(),
                                class: "w-8 h-8 rounded-full shrink-0".to_string(),
                                disc_class: "bg-gray-400 text-white text-xs".to_string(),
                                author_pubkey: Some(author_pubkey_str.clone()),
                            }
                        }
                    }
                    div { class: "flex-1 min-w-0",
                        div { class: "flex items-baseline gap-2 flex-wrap",
                            Link {
                                to: Route::AddressViewer {
                                    address: crate::utils::nips::nip19_urls::profile_route_id(&author_pubkey.to_string()),
                                },
                                class: "font-semibold text-sm hover:underline truncate",
                                onclick: move |e: MouseEvent| e.stop_propagation(),
                                if let Some(metadata) = author_metadata.read().as_ref() {
                                    if let Some(display_name) = &metadata.display_name {
                                        "{display_name}"
                                    } else if let Some(name) = &metadata.name {
                                        "{name}"
                                    } else {
                                        span { class: "font-mono text-xs",
                                            "{author_pubkey.to_string().chars().take(16).collect::<String>()}..."
                                        }
                                    }
                                } else {
                                    span { class: "font-mono text-xs",
                                        "{author_pubkey.to_string().chars().take(16).collect::<String>()}..."
                                    }
                                }
                            }
                            crate::components::WotAuthorCue { author_pubkey: author_pubkey_str.clone() }
                            span { class: "text-xs text-muted-foreground",
                                "{format_relative_time_ex(event.created_at, true, true)}"
                            }
                            if let Some(info) = edit_info.clone() {
                                EditStatus { edit_info: info, event_id: event_id.clone() }
                            }
                            button {
                                r#type: "button",
                                class: "ml-auto px-1.5 py-0.5 rounded text-[11px] font-mono text-muted-foreground hover:text-foreground hover:bg-accent transition",
                                aria_label: "Collapse thread",
                                title: "Collapse branch",
                                onclick: toggle_collapse,
                                "−"
                            }
                        }
                        if !follow_reports.is_empty() {
                            div { class: "mt-1 px-2 py-1 rounded bg-amber-500/10 border border-amber-500/20 text-[11px] text-amber-700 dark:text-amber-300",
                                "Reported by {follow_reports.len()} account(s) you follow"
                            }
                        }
                        div { class: "text-sm mt-1",
                            if is_voice {
                                div { class: "my-2",
                                    audio {
                                        id: "{audio_id_for_handlers}",
                                        src: "{audio_url}",
                                        preload: "metadata",
                                        style: "display: none;",
                                        ontimeupdate: handle_timeupdate,
                                        onloadedmetadata: handle_loadedmetadata,
                                        onended: handle_ended,
                                        onerror: move |_| {
                                            log::warn!("Failed to load voice message audio");
                                        },
                                    }
                                    div {
                                        class: "flex items-center gap-3 bg-muted/30 rounded-lg p-2",
                                        onclick: move |e: MouseEvent| e.stop_propagation(),
                                        button {
                                            class: "shrink-0 w-8 h-8 rounded-full bg-primary text-primary-foreground hover:bg-primary/90 transition flex items-center justify-center",
                                            onclick: toggle_play,
                                            if voice_messages_store::VOICE_PLAYBACK.read().currently_playing
                                                == Some(event_id_parsed)
                                            {
                                                crate::components::icons::PauseBarsIcon { class: "w-4 h-4".to_string() }
                                            } else {
                                                crate::components::icons::PlaySolidIcon { class: "w-4 h-4 ml-0.5".to_string() }
                                            }
                                        }
                                        div { class: "flex-1",
                                            div { class: "w-full h-1 bg-muted rounded-full overflow-hidden mb-1",
                                                div {
                                                    class: "h-full bg-primary transition-all",
                                                    style: "width: {progress_percent}%",
                                                }
                                            }
                                            div { class: "flex justify-between text-xs text-muted-foreground",
                                                span { "{current_time_str}" }
                                                span { "{duration_str}" }
                                            }
                                        }
                                    }
                                }
                            } else {
                                {
                                    let display_tags_set =
                                        nostr::event::Tags::from_list(display_tags.clone());
                                    let content_warning =
                                        nip36::get_content_warning(&display_tags_set);
                                    rsx! {
                                        SensitiveGuard {
                                            reason: content_warning,

                                            RichContent {
                                                content: display_content.clone(),
                                                tags: display_tags.clone(),
                                                interactive_media: true,
                                            }

                                        }
                                    }
                                }
                            }
                        }
                        div { class: "flex items-center justify-between max-w-md mt-2 -ml-2",
                            button {
                                class: "flex items-center gap-1 hover:text-blue-500 hover:bg-blue-500/10 transition px-2 py-1.5 rounded",
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    show_reply_modal.set(true);
                                },
                                MessageCircleIcon { class: "h-4 w-4".to_string(), filled: false }
                                span { class: "text-xs",
                                    {
                                        let count = *reply_count.read();
                                        if count > 500 {
                                            "500+".to_string()
                                        } else if count > 0 {
                                            count.to_string()
                                        } else {
                                            "".to_string()
                                        }
                                    }
                                }
                            }
                            button {
                                class: "{repost_button_class} hover:bg-green-500/10 gap-1 px-2 py-1.5 rounded disabled:opacity-50 disabled:cursor-not-allowed",
                                disabled: !has_signer || *is_reposting.read() || is_protected,
                                title: if is_protected { "Protected reply (NIP-70) cannot be reposted" } else { "Repost" },
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    if !has_signer || *is_reposting.peek() || is_protected {
                                        return;
                                    }
                                    let event_id_clone = event_id_repost.clone();
                                    is_reposting.set(true);
                                    spawn(async move {
                                        match publish_repost(event_id_clone, None).await {
                                            Ok(repost_id) => {
                                                log::info!("Reposted event, repost ID: {}", repost_id);
                                                is_reposted.set(true);
                                                let current_count = *repost_count.peek();
                                                repost_count.set(current_count.saturating_add(1));
                                                is_reposting.set(false);
                                            }
                                            Err(e) => {
                                                log::error!("Failed to repost event: {}", e);
                                                is_reposting.set(false);
                                            }
                                        }
                                    });
                                },
                                Repeat2Icon { class: "h-4 w-4".to_string(), filled: false }
                                span { class: "text-xs",
                                    {
                                        let count = *repost_count.read();
                                        if count > 500 {
                                            "500+".to_string()
                                        } else if count > 0 {
                                            count.to_string()
                                        } else {
                                            "".to_string()
                                        }
                                    }
                                }
                            }
                            ReactionButton {
                                reaction: reaction.clone(),
                                has_signer,
                                icon_class: "h-4 w-4".to_string(),
                                count_class: "text-xs".to_string(),
                            }
                            {
                                let meta_ref = author_metadata.read();
                                let lud16 = meta_ref.as_ref().and_then(|m| m.lud16.clone());
                                let lud06 = meta_ref.as_ref().and_then(|m| m.lud06.clone());
                                let has_lightning = lud16.is_some() || lud06.is_some();
                                let zap_display_name = meta_ref
                                    .as_ref()
                                    .and_then(crate::stores::profiles::display_name_or_name)
                                    .unwrap_or_else(|| {
                                        crate::utils::format::truncate_pubkey(&author_pubkey_str)
                                    });
                                drop(meta_ref);
                                let zap_splits =
                                    nostrblue_protocol::zap_splits::parse_zap_splits(
                                        event.tags.as_slice(),
                                    );
                                let has_extended_splits =
                                    !nostrblue_protocol::zap_splits::parse_zap_split_recipients(
                                        event.tags.as_slice(),
                                    )
                                    .is_empty();
                                if has_lightning || !zap_splits.is_empty() || has_extended_splits {
                                    rsx! {
                                        QuickZapButton {
                                            recipient_pubkey: author_pubkey_str.clone(),
                                            recipient_name: zap_display_name,
                                            lud16,
                                            lud06,
                                            event_id: Some(event_id.clone()),
                                            target_kind: Some(event.kind.as_u16()),
                                            zap_splits,
                                            zap_amount_sats: *zap_amount_sats.read(),
                                            aria_label: "Zap comment".to_string(),
                                            on_open_modal: move |_| show_zap_modal.set(true),
                                            on_quick_zap_success: move |paid_sats: u64| {
                                                let prev = *zap_amount_sats.peek();
                                                zap_amount_sats.set(prev.saturating_add(paid_sats));
                                            },
                                        }
                                    }
                                } else {
                                    rsx! {}
                                }
                            }
                            button {
                                class: "{bookmark_button_class} hover:bg-blue-500/10 gap-1 px-2 py-1.5 rounded",
                                disabled: *is_bookmarking.read(),
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    if *is_bookmarking.peek() {
                                        return;
                                    }
                                    let event_id_clone = event_id_bookmark.clone();
                                    is_bookmarking.set(true);
                                    spawn(async move {
                                        let currently_bookmarked = bookmarks::is_bookmarked(&event_id_clone);
                                        if currently_bookmarked {
                                            if let Err(e) = bookmarks::unbookmark_event(event_id_clone).await {
                                                log::error!("Failed to unbookmark: {}", e);
                                            }
                                        } else if let Err(e) = bookmarks::bookmark_event(event_id_clone).await {
                                            log::error!("Failed to bookmark: {}", e);
                                        }
                                        is_bookmarking.set(false);
                                    });
                                },
                                BookmarkIcon {
                                    class: "h-4 w-4".to_string(),
                                    filled: *is_bookmarked.read(),
                                }
                            }

                        }
                    }
                }
            }
            }
            if !is_collapsed && !children.is_empty() && depth < MAX_DEPTH {
                div { class: "space-y-1 mt-1",
                    for child in children {
                        ThreadedComment {
                            key: "{child.event.id}",
                            node: child.clone(),
                            depth: depth + 1,
                            precomputed_counts: counts_map
                                .and_then(|map| map.read().get(&child.event.id.to_hex()).cloned()),
                            counts_map,
                            root_event: root_event.clone(),
                            on_reply,
                            cached_muted_posts: cached_muted_posts.clone(),
                            cached_blocked_users: cached_blocked_users.clone(),
                            cached_muted_words: cached_muted_words.clone(),
                            collapsed_ids,
                            parent_created_at: Some(event.created_at.as_secs()),
                        }
                    }
                }
            } else if !is_collapsed && !children.is_empty() && depth >= MAX_DEPTH {
                div { class: "ml-4 mt-2",
                    Link {
                        to: Route::AddressViewer {
                            address: crate::utils::nips::nip19_urls::note_route_id(&event.id.to_hex(), Some(&author_pubkey_str)),
                        },
                        class: "text-xs text-blue-500 hover:underline",
                        "→ Continue thread ({children.len()} more replies)"
                    }
                }
            }
        }
        if *show_reply_modal.read() {
            ReplyComposer {
                target: event.clone(),
                root_event: root_event.clone(),
                on_close: move |_| {
                    show_reply_modal.set(false);
                },
                on_success: move |reply_event: NostrEvent| {
                    // Update reply count for immediate visual feedback
                    let current = *reply_count.peek();
                    reply_count.set(current + 1);
                    // Bubble up the reply event for optimistic update BEFORE closing modal
                    if let Some(handler) = on_reply.as_ref() {
                        handler.call(reply_event);
                    }
                    // Close modal LAST to ensure state updates happen first
                    show_reply_modal.set(false);
                },
            }
        }
        if *show_zap_modal.read() {
            {
                let zap_display_name = author_metadata
                    .read()
                    .as_ref()
                    .and_then(crate::stores::profiles::display_name_or_name)
                    .unwrap_or_else(|| {
                        author_pubkey.to_string().chars().take(16).collect::<String>() + "..."
                    });
                rsx! {
                    ZapModal {
                        recipient_pubkey: author_pubkey_str.clone(),
                        recipient_name: zap_display_name,
                        lud16: author_metadata.read().as_ref().and_then(|m| m.lud16.clone()),
                        lud06: author_metadata.read().as_ref().and_then(|m| m.lud06.clone()),
                        event_id: Some(event_id.clone()),
                        target_kind: Some(event.kind.as_u16()),
                        zap_splits: nostrblue_protocol::zap_splits::parse_zap_splits(event.tags.as_slice()),
                        zap_split_recipients: nostrblue_protocol::zap_splits::parse_zap_split_recipients(event.tags.as_slice()),
                        zapraiser_target_sats: nostrblue_protocol::zap_splits::parse_zapraiser_sats(event.tags.as_slice()),
                        on_close: move |_| {
                            show_zap_modal.set(false);
                        },
                    }
                }
            }
        }
    }
}
