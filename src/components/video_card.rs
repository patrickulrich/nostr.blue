//! Embedded inline NIP-71 video card used inside Home feeds, Search results,
//! Notifications, Profile media/likes tabs, and rich `nostr:` mentions.
//!
//! Powered by the canonical [`parse_video_event`] parser and [`VideoSurface`]
//! (`VideoSurfaceMode::InlineCard`, click-to-play so feeds stay fast and zero
//! decoders spin up until interacted with).

use crate::components::icons::{
    BookmarkIcon, MessageCircleIcon, PlayIcon, Repeat2Icon, VideoIcon, ZapIcon,
};
use crate::components::video::{VideoPreloadMode, VideoSurface, VideoSurfaceMode};
use crate::components::{
    NoteFollowReportBanner, PinSaveButton, ReactionButton, ResilientImage, SensitiveGuard,
    UserAvatar, WotAuthorCue, ZapModal,
};
use crate::hooks::{
    get_global_interaction, use_author_metadata, use_reaction, UseGlobalInteraction,
};
use crate::routes::Route;
use crate::stores::nostr_client::{self, HAS_SIGNER};
use crate::stores::video_store::video_identity_key;
use crate::stores::{bookmarks, profiles};
use crate::utils::event::{imeta_fields, imeta_tags, parse_dimensions};
use crate::utils::format::format_sats_compact;
use crate::utils::nip36;
use crate::utils::nips::nip19_urls::{profile_route_id, video_route_id};
use crate::utils::time::to_human_datetime;
use crate::utils::truncate_pubkey;
use crate::utils::video_kinds::{
    format_video_duration, is_vertical_video, parse_video_event, PlaybackPreference,
};
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use nostr_sdk::prelude::Event;
use nostrblue_protocol::media_placeholder::media_placeholder_data_url;

/// Skeleton loader for [`VideoCard`] - prevents layout shift during loading.
#[component]
pub fn VideoCardSkeleton() -> Element {
    rsx! {
        div { class: "border-b border-border animate-pulse",
            div { class: "p-4 flex items-center gap-3",
                div { class: "w-11 h-11 rounded-full bg-muted" }
                div { class: "flex-1 space-y-2",
                    div { class: "h-4 bg-muted rounded w-1/4" }
                    div { class: "h-3 bg-muted rounded w-1/6" }
                }
            }
            div { class: "relative bg-muted aspect-video" }
            div { class: "p-4 space-y-2",
                div { class: "h-5 bg-muted rounded w-3/4" }
                div { class: "h-4 bg-muted rounded w-full" }
            }
            div { class: "px-4 pb-4 flex items-center gap-6",
                for _ in 0..5 {
                    div { class: "w-8 h-6 bg-muted rounded" }
                }
            }
        }
    }
}

/// Legacy metadata struct kept for backward compatibility with existing callers.
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct VideoMeta {
    pub url: String,
    pub mime_type: Option<String>,
    pub duration: Option<f64>,
    pub dim: Option<(u32, u32)>,
    pub thumbnail: Option<String>,
    pub blurhash: Option<String>,
    pub fallback_urls: Vec<String>,
}

/// Parse `imeta` tags from NIP-71 video events.
#[allow(dead_code)]
pub fn parse_video_imeta_tags(event: &Event) -> Vec<VideoMeta> {
    imeta_tags(event)
        .filter_map(|tag| {
            let mut video = VideoMeta {
                url: String::new(),
                mime_type: None,
                duration: None,
                dim: None,
                thumbnail: None,
                blurhash: None,
                fallback_urls: Vec::new(),
            };
            for (key, value) in imeta_fields(tag) {
                match key {
                    "url" => video.url = value.to_string(),
                    "m" => video.mime_type = Some(value.to_string()),
                    "duration" => video.duration = value.parse().ok(),
                    "dim" => {
                        video.dim = parse_dimensions(value)
                            .and_then(|(w, h)| u32::try_from(w).ok().zip(u32::try_from(h).ok()))
                    }
                    "image" if video.thumbnail.is_none() => {
                        video.thumbnail = Some(value.to_string());
                    }
                    "blurhash" => {
                        video.blurhash = Some(value.to_string());
                    }
                    "fallback" => {
                        video.fallback_urls.push(value.to_string());
                    }
                    _ => {}
                }
            }
            (!video.url.is_empty()).then_some(video)
        })
        .collect()
}

/// Get the title from NIP-71 video events.
#[allow(dead_code)]
pub fn get_video_title(event: &Event) -> Option<String> {
    parse_video_event(event, PlaybackPreference::Adaptive).title
}

#[component]
pub fn VideoCard(event: Event) -> Element {
    let toast = consume_toast();
    let parsed = parse_video_event(&event, PlaybackPreference::Adaptive);
    let visibility = crate::stores::social::content_policy::use_event_visibility(event.clone());

    if parsed.playback_candidates.is_empty() {
        return rsx! { div { class: "hidden" } };
    }

    let is_vertical = is_vertical_video(event.kind.as_u16());
    let title = parsed.title.clone();
    let description = parsed
        .summary
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| parsed.description.clone());
    let author_pubkey = event.pubkey.to_hex();
    let created_at = event.created_at;
    let event_id = event.id.to_hex();
    let identity_key = video_identity_key(&event);
    let watch_addr = video_route_id(&event, &[]);
    let content_warning = nip36::get_content_warning(&event.tags);

    let mut is_playing_inline = use_signal(|| false);
    let mut is_zapped = use_signal(|| false);
    let mut is_reposted = use_signal(|| false);
    let mut is_reposting = use_signal(|| false);
    let mut repost_count = use_signal(|| 0usize);
    let mut is_bookmarking = use_signal(|| false);
    let is_bookmarked =
        bookmarks::is_bookmarked(&identity_key) || bookmarks::is_bookmarked(&event_id);
    let has_signer = *HAS_SIGNER.read();
    let reaction = use_reaction(event_id.clone(), author_pubkey.clone(), None);
    let mut reply_count = use_signal(|| 0usize);
    let mut zap_amount_sats = use_signal(|| 0u64);
    let author_metadata = use_author_metadata(author_pubkey.clone());
    let mut show_zap_modal = use_signal(|| false);

    let event_id_for_global = event_id.clone();
    use_effect(use_reactive(&event_id, move |eid| {
        if let Some(counts) = get_global_interaction(&eid) {
            reply_count.set(counts.replies);
            repost_count.set(counts.reposts);
            zap_amount_sats.set(counts.zap_amount_sats);
            if let Some(v) = counts.user_zapped {
                is_zapped.set(v);
            }
            if let Some(v) = counts.user_reposted {
                is_reposted.set(v);
            }
        }
    }));

    if crate::stores::social::content_policy::is_hidden(&visibility.read()) {
        return rsx! {};
    }

    let handle_bookmark = {
        let target = identity_key.clone();
        move |_| {
            if *is_bookmarking.peek() || !has_signer {
                return;
            }
            let target_ref = target.clone();
            let currently_bookmarked = is_bookmarked;
            is_bookmarking.set(true);
            spawn(async move {
                let result = if currently_bookmarked {
                    bookmarks::unbookmark_event(target_ref).await
                } else {
                    bookmarks::bookmark_event(target_ref).await
                };
                match result {
                    Ok(_) => toast.success(
                        if currently_bookmarked {
                            "Removed bookmark".to_string()
                        } else {
                            "Bookmarked video".to_string()
                        },
                        ToastOptions::new(),
                    ),
                    Err(e) => toast.error(e, ToastOptions::new()),
                }
                is_bookmarking.set(false);
            });
        }
    };

    let handle_repost = {
        let ev = event.clone();
        move |_| {
            if !has_signer {
                toast.info("Sign in to repost videos".to_string(), ToastOptions::new());
                return;
            }
            if *is_reposting.peek() || *is_reposted.peek() {
                return;
            }
            is_reposting.set(true);
            is_reposted.set(true);
            repost_count.with_mut(|c| *c = c.saturating_add(1));
            let ev_pub = ev.clone();
            spawn(async move {
                match nostr_client::publish_repost_for_event_tracked(&ev_pub, None).await {
                    Ok(_) => toast.success("Reposted video".to_string(), ToastOptions::new()),
                    Err(e) => {
                        is_reposted.set(false);
                        repost_count.with_mut(|c| *c = c.saturating_sub(1));
                        toast.error(e, ToastOptions::new());
                    }
                }
                is_reposting.set(false);
            });
        }
    };

    let author_name = author_metadata
        .read()
        .as_ref()
        .and_then(profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&author_pubkey));
    let author_picture = author_metadata.read().as_ref().and_then(|m| m.picture.clone());
    let formatted_duration = parsed.duration_secs.and_then(format_video_duration);
    let placeholder_bg =
        media_placeholder_data_url(parsed.thumbhash.as_deref(), parsed.blurhash.as_deref(), 24, 24);
    let video_dom_id = format!("vc-{}", crate::utils::format::safe_slice(&event_id, 10));

    let media_frame_class = if is_vertical {
        "relative bg-black mx-auto max-w-[360px] aspect-[9/16] max-h-[560px] rounded-xl overflow-hidden"
    } else {
        "relative bg-black w-full aspect-video max-h-[560px] overflow-hidden"
    };

    rsx! {
        UseGlobalInteraction { event_id: event_id_for_global }
        article { class: "border-b border-border hover:bg-accent/5 transition",
            div { class: "px-4 pt-3.5 pb-2.5 flex items-center gap-3",
                Link {
                    to: Route::AddressViewer {
                        address: profile_route_id(&author_pubkey),
                    },
                    class: "flex items-center gap-2.5 flex-1 min-w-0",
                    UserAvatar {
                        picture: author_picture.clone(),
                        name: author_name.clone(),
                        class: "w-10 h-10 rounded-full shrink-0".to_string(),
                        author_pubkey: Some(author_pubkey.clone()),
                    }
                    div { class: "flex-1 min-w-0",
                        div { class: "font-semibold text-sm flex items-center gap-1.5 truncate",
                            span { class: "truncate", "{author_name}" }
                            WotAuthorCue { author_pubkey: author_pubkey.clone() }
                        }
                        div { class: "text-xs text-muted-foreground",
                            "{to_human_datetime(created_at)}"
                        }
                    }
                }
                if is_vertical {
                    Link {
                        to: Route::AddressViewer { address: watch_addr.clone() },
                        class: "text-[11px] font-semibold px-2.5 py-1 rounded-full bg-primary/10 text-primary hover:bg-primary/20 transition shrink-0",
                        "Short"
                    }
                }
            }

            div { class: "px-4",
                NoteFollowReportBanner { event_id: event_id.clone() }
            }

            SensitiveGuard {
                reason: content_warning.clone(),
                div { class: if is_vertical { "px-4" } else { "" },
                    div { class: "{media_frame_class}",
                        if *is_playing_inline.read() {
                            VideoSurface {
                                video_dom_id: video_dom_id.clone(),
                                parsed: parsed.clone(),
                                identity_key: identity_key.clone(),
                                active: true,
                                preload_mode: VideoPreloadMode::Active,
                                mode: VideoSurfaceMode::InlineCard,
                                muted: false,
                                loop_video: is_vertical,
                                native_controls: true,
                                smart_aspect_fit: is_vertical,
                            }
                        } else {
                            button {
                                r#type: "button",
                                aria_label: "Play video",
                                class: "relative w-full h-full block group cursor-pointer text-left",
                                onclick: move |_| is_playing_inline.set(true),
                                if let Some(ref bg) = placeholder_bg {
                                    img {
                                        src: "{bg}",
                                        alt: "",
                                        class: "absolute inset-0 w-full h-full object-cover scale-105 blur-md opacity-80",
                                    }
                                }
                                if let Some(ref thumb) = parsed.thumbnail {
                                    ResilientImage {
                                        url: thumb.clone(),
                                        alt: parsed.display_title(),
                                        class: "relative z-[1] w-full h-full object-cover group-hover:scale-[1.02] transition-transform duration-200".to_string(),
                                    }
                                } else {
                                    div { class: "relative z-[1] w-full h-full flex items-center justify-center bg-gradient-to-br from-zinc-900 via-zinc-800 to-zinc-900",
                                        VideoIcon { class: "w-12 h-12 text-zinc-500".to_string() }
                                    }
                                }
                                div { class: "absolute inset-0 z-[2] bg-black/20 group-hover:bg-black/30 transition flex items-center justify-center",
                                    div { class: "w-14 h-14 rounded-full bg-black/65 group-hover:bg-primary/90 text-white backdrop-blur-sm flex items-center justify-center shadow-lg transition",
                                        PlayIcon { class: "w-7 h-7 ml-0.5".to_string(), filled: true }
                                    }
                                }
                                if let Some(ref dur) = formatted_duration {
                                    span { class: "absolute bottom-2.5 right-2.5 z-[3] bg-black/80 text-white text-xs font-semibold px-2 py-0.5 rounded tabular-nums",
                                        "{dur}"
                                    }
                                }
                            }
                        }
                    }
                }
            }

            SensitiveGuard {
                reason: content_warning.clone(),
                div { class: "px-4 pt-3 pb-2",
                    if let Some(ref title_text) = title {
                        Link {
                            to: Route::AddressViewer { address: watch_addr.clone() },
                            class: "block hover:text-primary transition",
                            h3 { class: "font-bold text-base leading-snug mb-1", "{title_text}" }
                        }
                    }
                    if !description.is_empty() {
                        p { class: "text-sm text-muted-foreground whitespace-pre-wrap line-clamp-3",
                            "{description}"
                        }
                    }
                }
            }

            div { class: "px-4 pb-3.5 pt-1 flex items-center gap-5 text-muted-foreground",
                Link {
                    to: Route::AddressViewer { address: watch_addr },
                    class: "inline-flex items-center gap-1.5 hover:text-primary transition",
                    MessageCircleIcon { class: "w-5 h-5".to_string(), filled: false }
                    if *reply_count.read() > 0 {
                        span { class: "text-xs tabular-nums", "{reply_count.read()}" }
                    }
                }
                button {
                    r#type: "button",
                    aria_label: "Repost video",
                    class: if *is_reposted.read() {
                        "inline-flex items-center gap-1.5 text-emerald-500 transition cursor-pointer"
                    } else {
                        "inline-flex items-center gap-1.5 hover:text-emerald-500 transition cursor-pointer"
                    },
                    disabled: *is_reposting.read() || !has_signer,
                    onclick: handle_repost,
                    Repeat2Icon { class: "w-5 h-5".to_string() }
                    if *repost_count.read() > 0 {
                        span { class: "text-xs tabular-nums", "{repost_count.read()}" }
                    }
                }
                ReactionButton {
                    reaction: reaction.clone(),
                    has_signer,
                    icon_class: "w-5 h-5".to_string(),
                    count_class: "text-xs".to_string(),
                }
                button {
                    r#type: "button",
                    aria_label: "Zap video",
                    class: if *is_zapped.read() {
                        "inline-flex items-center gap-1.5 text-amber-500 transition cursor-pointer"
                    } else {
                        "inline-flex items-center gap-1.5 hover:text-amber-500 transition cursor-pointer"
                    },
                    disabled: !has_signer,
                    onclick: move |_| show_zap_modal.set(true),
                    ZapIcon {
                        class: "w-5 h-5".to_string(),
                        filled: *is_zapped.read(),
                    }
                    if *zap_amount_sats.read() > 0 {
                        span { class: "text-xs tabular-nums", "{format_sats_compact(*zap_amount_sats.read())}" }
                    }
                }
                div { class: "ml-auto flex items-center gap-2",
                    {
                        let pin_ref = if identity_key.contains(':') {
                            crate::stores::pin_boards_store::PinReference::Coordinate {
                                address: identity_key.clone(),
                                relay_hint: None,
                            }
                        } else {
                            crate::stores::pin_boards_store::PinReference::Event {
                                id: event_id.clone(),
                                relay_hint: None,
                            }
                        };
                        rsx! {
                            PinSaveButton {
                                content_type: crate::stores::pin_boards_store::PinContentType::Video,
                                reference: pin_ref,
                                title: title.clone(),
                                image: parsed.thumbnail.clone(),
                                label: Some("Save to Board".to_string()),
                                icon_only: true,
                            }
                        }
                    }
                    button {
                        r#type: "button",
                        aria_label: if is_bookmarked { "Remove bookmark" } else { "Bookmark video" },
                        class: if is_bookmarked {
                            "inline-flex items-center gap-1.5 text-primary transition cursor-pointer"
                        } else {
                            "inline-flex items-center gap-1.5 hover:text-primary transition cursor-pointer"
                        },
                        disabled: *is_bookmarking.read() || !has_signer,
                        onclick: handle_bookmark,
                        BookmarkIcon { class: "w-5 h-5".to_string(), filled: is_bookmarked }
                    }
                }
            }
        }

        if *show_zap_modal.read() {
            ZapModal {
                recipient_pubkey: author_pubkey.clone(),
                recipient_name: author_name.clone(),
                lud16: author_metadata.read().as_ref().and_then(|m| m.lud16.clone()),
                lud06: author_metadata.read().as_ref().and_then(|m| m.lud06.clone()),
                event_id: Some(event_id.clone()),
                zap_splits: nostrblue_protocol::zap_splits::parse_zap_splits(event.tags.as_slice()),
                zapraiser_target_sats: nostrblue_protocol::zap_splits::parse_zapraiser_sats(
                    event.tags.as_slice(),
                ),
                on_close: move |_| {
                    show_zap_modal.set(false);
                },
            }
        }
    }
}
