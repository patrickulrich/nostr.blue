//! Landscape / long-form video watch page (`Kind 21` / `Kind 34235`).
//!
//! Features:
//! - YouTube-style 2-column layout (`max-w-[1600px]`) with Theater Mode (`T`)
//! - Unified [`VideoSurface`] (`VideoSurfaceMode::AdaptiveVod`) with HLS adaptive
//!   quality picker, playback speed control (`0.5x`–`2x`), `CC` captions toggle,
//!   Picture-in-Picture, Fullscreen (`F`), and keyboard shortcuts (`Space`/`K`,
//!   `M`, `ArrowLeft`/`ArrowRight` ±5s, `J`/`L` ±10s, `T`, `F`)
//! - Watch-position auto-save & resume via [`video_store`]
//! - Creator bar (`UserAvatar`, `Nip05Badge`, `ProfileTrustBadge` + `ProfileTrustSheet`,
//!   `use_follow_action`) and full action strip (Like, Kind 16 Repost, Zap with
//!   verified sats, Bookmark, Save to Kind 30005 Video List, Share, 3-dot menu)
//! - Expandable description card with clickable `#hashtag` chips, NIP-71 `credits`,
//!   and crisp `crates/icons` SVG metadata badges (zero raw emoji)
//! - NIP-22 comments (`use_comment_thread_for_coordinate` + `CommentThreadSection`
//!   + `ReplyComposer`) and a right-hand Up-Next rail

use super::loaders::{format_count, load_landscape_related_videos};
use crate::components::icons::{
    ArrowLeftIcon, BookmarkIcon, CalendarIcon, ChevronDownIcon, ChevronUpIcon, ClockIcon, CopyIcon,
    EyeOffIcon, FilmIcon, FlagIcon, GaugeIcon, HeartIcon, ListIcon, MaximizeIcon,
    MessageCircleIcon, MinimizeIcon, Repeat2Icon, SettingsIcon, ShareIcon, VideoIcon,
    VolumeIcon, VolumeXIcon, ZapIcon,
};
use crate::components::video::{
    video_get_snapshot, video_seek_to, video_set_muted, video_set_playback_rate,
    video_set_quality_level, video_toggle_fullscreen, video_toggle_pip, video_toggle_play_pause,
    SaveToVideoListModal, VideoPlaybackSnapshot, VideoPreloadMode, VideoQualityLevel, VideoSurface,
    VideoSurfaceMode,
};
use crate::components::{
    CoordinateCommentsSection, Nip05Badge, NoteFollowReportBanner, PinSaveButton,
    ProfileTrustBadge, ProfileTrustSheet, PublishQueueIndicator, ReplyComposer, ReportModal,
    ResilientImage, SensitiveGuard, ShareModal, ShareTarget, UserAvatar, ZapModal,
};
use crate::hooks::{use_author_metadata, use_follow_action, use_stale_guard};
use crate::platform::clipboard::copy_to_clipboard;
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::ui::back_navigation::VIDEO_CUSTOM_HEADER_ACTIVE;
use crate::stores::ui::settings_store::{update_video_settings, SETTINGS};
use crate::stores::video_store::{
    fetch_video_interaction_summary, resume_position_secs, video_identity_key,
    VideoInteractionSummary,
};
use crate::stores::{auth_store, bookmarks, nostr_client, profiles};
use crate::utils::format::format_sats_compact;
use crate::utils::nip36;
use crate::utils::nips::nip19_urls::{profile_route_id, video_route_id};
use crate::utils::time::{format_time_ago, to_human_datetime};
use crate::utils::truncate_pubkey;
use crate::utils::video_kinds::{
    format_video_duration, parse_video_event, PlaybackPreference, VideoCreditTarget,
};
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr_sdk::prelude::Event;
use nostrblue_ui::{ActionMenuPanel, ActionMenuTrigger, MENU_ITEM_CLASS};
use std::rc::Rc;

const SPEED_OPTIONS: &[f64] = &[0.5, 0.75, 1.0, 1.25, 1.5, 2.0];

fn format_chapter_timecode(secs: f64) -> String {
    if !secs.is_finite() || secs <= 0.0 {
        "0:00".to_string()
    } else {
        format_video_duration(secs).unwrap_or_else(|| "0:00".to_string())
    }
}

#[component]
pub fn LandscapePlayer(event: Event) -> Element {
    let nav = navigator();
    let toast = consume_toast();

    // Suppress duplicate global mobile header while this watch page owns its 52px header.
    use_effect(|| {
        *VIDEO_CUSTOM_HEADER_ACTIVE.write() = true;
    });
    use_drop(|| {
        *VIDEO_CUSTOM_HEADER_ACTIVE.write() = false;
    });

    let parsed = parse_video_event(&event, PlaybackPreference::Adaptive);
    let identity_key = video_identity_key(&event);
    let event_id_hex = event.id.to_hex();
    let author_pk = event.pubkey.to_hex();
    let route_id = video_route_id(&event, &[]);
    let content_warning = nip36::get_content_warning(&event.tags);

    let stage_container_id = format!(
        "land-stage-{}",
        crate::utils::format::safe_slice(&event_id_hex, 10)
    );
    let video_dom_id = format!(
        "land-vid-{}",
        crate::utils::format::safe_slice(&event_id_hex, 10)
    );
    let resume_secs = resume_position_secs(&identity_key);

    let initial_captions = SETTINGS.peek().video.captions_enabled;
    let mut theater_mode = use_signal(|| false);
    let mut is_muted = use_signal(|| false);
    let mut playback_rate = use_signal(|| 1.0f64);
    let mut captions_enabled = use_signal(move || initial_captions);
    let mut captions_available = use_signal(|| {
        !parsed.captions.direct.is_empty() || !parsed.captions.pending.is_empty()
    });
    let mut quality_levels = use_signal(Vec::<VideoQualityLevel>::new);
    let mut active_quality = use_signal(|| -1i32);
    let mut show_quality_menu = use_signal(|| false);
    let mut show_speed_menu = use_signal(|| false);
    let mut desc_expanded = use_signal(|| false);
    let mut current_time_secs = use_signal(|| resume_secs.unwrap_or(0.0));
    let mut live_duration_secs = use_signal(|| parsed.duration_secs.unwrap_or(0.0));

    let mut interaction = use_signal(VideoInteractionSummary::default);
    let mut liking = use_signal(|| false);
    let mut reposting = use_signal(|| false);
    let interaction_guard = use_stale_guard();

    let mut related_videos = use_signal(Vec::<Event>::new);
    let mut loading_related = use_signal(|| true);
    let related_guard = use_stale_guard();

    let mut menu_open = use_signal(|| false);
    let mut show_comment_composer = use_signal(|| false);
    let mut show_zap_modal = use_signal(|| false);
    let mut show_share_modal = use_signal(|| false);
    let mut show_report_modal = use_signal(|| false);
    let mut show_save_list_modal = use_signal(|| false);
    let mut show_trust_sheet = use_signal(|| false);
    let ore_stats = use_signal(|| None);

    // Fetch dual-pointer (`#e` + `#a`) interactions & verified zaps.
    let ev_for_int = event.clone();
    let initial_dur = parsed.duration_secs.unwrap_or(0.0);
    use_effect(use_reactive(&event_id_hex, move |_| {
        interaction.set(VideoInteractionSummary::default());
        current_time_secs.set(resume_secs.unwrap_or(0.0));
        live_duration_secs.set(initial_dur);
        let ev = ev_for_int.clone();
        let tok = interaction_guard.bump();
        spawn(async move {
            let summary = fetch_video_interaction_summary(&ev).await;
            if !interaction_guard.is_stale(tok) {
                interaction.set(summary);
            }
        });
    }));

    // Fetch Up-Next related horizontal videos.
    let ev_for_rel = event.clone();
    use_effect(use_reactive(&event_id_hex, move |_| {
        loading_related.set(true);
        let ev = ev_for_rel.clone();
        let tok = related_guard.bump();
        spawn(async move {
            let items = load_landscape_related_videos(&ev).await;
            if !related_guard.is_stale(tok) {
                related_videos.set(items);
                loading_related.set(false);
            }
        });
    }));

    // Comments thread (both `#e` and addressable `#a` via coordinate).
    let mut pending_comment_reply = use_signal(|| None::<Event>);

    let mute_snap = nostr_client::MUTE_LIST_CACHE.read().clone();
    let cached_muted_posts = mute_snap
        .as_ref()
        .map(|m| Rc::new((*m.muted_posts).clone()));
    let cached_blocked_users = mute_snap
        .as_ref()
        .map(|m| Rc::new((*m.blocked_users).clone()));
    let cached_muted_words = mute_snap
        .as_ref()
        .map(|m| Rc::new((*m.muted_words).clone()));

    let has_signer = *HAS_SIGNER.read();
    let author_meta = use_author_metadata(author_pk.clone());
    let follow = use_follow_action(author_pk.clone());
    let is_own_video = auth_store::get_pubkey()
        .is_some_and(|me| me.eq_ignore_ascii_case(&author_pk));

    let display_name = author_meta
        .read()
        .as_ref()
        .and_then(profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&author_pk));
    let author_picture = author_meta.read().as_ref().and_then(|m| m.picture.clone());
    let author_nip05 = author_meta
        .read()
        .as_ref()
        .and_then(|m| m.nip05.clone())
        .filter(|s| !s.trim().is_empty());
    let author_lud16 = author_meta.read().as_ref().and_then(|m| m.lud16.clone());
    let author_lud06 = author_meta.read().as_ref().and_then(|m| m.lud06.clone());

    let is_bookmarked =
        bookmarks::is_bookmarked(&identity_key) || bookmarks::is_bookmarked(&event_id_hex);
    let interaction_snap = interaction.read().clone();
    let is_theater = *theater_mode.read();

    let go_back = move |_| {
        if nav.can_go_back() {
            nav.go_back();
        } else {
            nav.push(crate::route_paths::videos());
        }
    };

    let handle_like = {
        let ev = event.clone();
        move |_| {
            if !*HAS_SIGNER.peek() {
                toast.info("Sign in to like videos".to_string(), ToastOptions::new());
                return;
            }
            if *liking.peek() || interaction.peek().user_liked {
                return;
            }
            liking.set(true);
            interaction.with_mut(|s| {
                s.user_liked = true;
                s.likes = s.likes.saturating_add(1);
            });
            let ev_pub = ev.clone();
            spawn(async move {
                if let Err(e) =
                    nostr_client::publish_reaction_for_event_tracked(&ev_pub, "+".to_string(), None)
                        .await
                {
                    interaction.with_mut(|s| {
                        s.user_liked = false;
                        s.likes = s.likes.saturating_sub(1);
                    });
                    toast.error(e, ToastOptions::new());
                }
                liking.set(false);
            });
        }
    };

    let handle_repost = {
        let ev = event.clone();
        move |_| {
            if !*HAS_SIGNER.peek() {
                toast.info("Sign in to repost videos".to_string(), ToastOptions::new());
                return;
            }
            if *reposting.peek() || interaction.peek().user_reposted {
                return;
            }
            reposting.set(true);
            interaction.with_mut(|s| {
                s.user_reposted = true;
                s.reposts = s.reposts.saturating_add(1);
            });
            let ev_pub = ev.clone();
            spawn(async move {
                match nostr_client::publish_repost_for_event_tracked(&ev_pub, None).await {
                    Ok(res) => {
                        interaction.with_mut(|s| s.user_repost_id = Some(res.event_id));
                        toast.success("Reposted video".to_string(), ToastOptions::new());
                    }
                    Err(e) => {
                        interaction.with_mut(|s| {
                            s.user_reposted = false;
                            s.reposts = s.reposts.saturating_sub(1);
                        });
                        toast.error(e, ToastOptions::new());
                    }
                }
                reposting.set(false);
            });
        }
    };

    let dom_for_keys = video_dom_id.clone();
    let stage_for_keys = stage_container_id.clone();
    let dom_for_toolbar = video_dom_id.clone();
    let stage_for_toolbar = stage_container_id.clone();
    let dom_for_chapter_bar = video_dom_id.clone();
    let dom_for_chapter_list = video_dom_id.clone();

    let has_chapters = !parsed.segments.is_empty();
    let max_segment_end = parsed
        .segments
        .iter()
        .map(|s| s.end_secs)
        .fold(0.0f64, f64::max);
    let timeline_duration = (*live_duration_secs.read())
        .max(parsed.duration_secs.unwrap_or(0.0))
        .max(max_segment_end);
    let now_time_secs = *current_time_secs.read();
    let active_chapter_idx: Option<usize> = if has_chapters {
        parsed
            .segments
            .iter()
            .rposition(|s| {
                now_time_secs >= s.start_secs
                    && (s.end_secs <= s.start_secs || now_time_secs < s.end_secs)
            })
            .or_else(|| {
                parsed
                    .segments
                    .iter()
                    .rposition(|s| now_time_secs >= s.start_secs)
            })
    } else {
        None
    };

    let title_text = parsed.display_title();
    let description_text = parsed
        .summary
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| parsed.description.clone());
    let has_long_desc = description_text.len() > 260 || description_text.lines().count() > 4;
    let formatted_duration = parsed.duration_secs.and_then(format_video_duration);
    let formatted_dim = parsed.dimensions.map(|(w, h)| format!("{w}×{h}"));
    let published_ts = parsed.published_at;

    let quality_list = quality_levels.read().clone();
    let cur_quality = *active_quality.read();
    let cur_rate = *playback_rate.read();
    let captions_on = *captions_enabled.read();
    let has_cc = *captions_available.read();

    let active_quality_label = if cur_quality < 0 {
        "Auto".to_string()
    } else {
        quality_list
            .iter()
            .find(|l| l.index == cur_quality)
            .map(|l| l.name.clone())
            .unwrap_or_else(|| "Auto".to_string())
    };

    let related_list = related_videos.read().clone();

    // Shared Player + Control Strip element (moves cleanly between Theater full-width and Left column).
    let player_block = rsx! {
        div {
            id: "{stage_container_id}",
            class: if is_theater {
                "w-full bg-black border-b border-border/60"
            } else {
                "w-full rounded-xl overflow-hidden bg-black border border-border/60 shadow-sm"
            },
            SensitiveGuard {
                reason: content_warning.clone(),
                div {
                    class: if is_theater {
                        "w-full max-w-[1440px] mx-auto aspect-video max-h-[76vh] bg-black"
                    } else {
                        "w-full aspect-video bg-black"
                    },
                    VideoSurface {
                        video_dom_id: video_dom_id.clone(),
                        parsed: parsed.clone(),
                        identity_key: identity_key.clone(),
                        active: true,
                        preload_mode: VideoPreloadMode::Active,
                        mode: VideoSurfaceMode::AdaptiveVod,
                        muted: *is_muted.read(),
                        loop_video: false,
                        native_controls: true,
                        smart_aspect_fit: false,
                        captions_enabled: captions_on,
                        playback_rate: cur_rate,
                        resume_secs,
                        on_time_update: move |snap: VideoPlaybackSnapshot| {
                            current_time_secs.set(snap.current_time);
                            if snap.duration.is_finite() && snap.duration > 0.0 {
                                live_duration_secs.set(snap.duration);
                            }
                        },
                        on_quality_levels: move |levels: Vec<VideoQualityLevel>| {
                            quality_levels.set(levels);
                        },
                        on_captions_available: move |avail: bool| {
                            captions_available.set(avail);
                        },
                    }
                }
            }

            // Clickable NIP-71 Chapter Timeline Markers
            if has_chapters {
                div { class: "px-3 pt-2 pb-1.5 bg-black/95 text-white border-t border-white/10 space-y-1.5",
                    if timeline_duration > 0.0 {
                        div {
                            class: "relative h-2.5 w-full rounded-full bg-white/15 overflow-hidden",
                            role: "group",
                            aria_label: "Video chapters timeline",
                            for (idx, seg) in parsed.segments.iter().enumerate() {
                                {
                                    let start = seg.start_secs;
                                    let seg_end = if seg.end_secs > seg.start_secs {
                                        seg.end_secs
                                    } else {
                                        parsed
                                            .segments
                                            .get(idx + 1)
                                            .map(|n| n.start_secs)
                                            .unwrap_or(timeline_duration)
                                    };
                                    let left_pct = ((start / timeline_duration) * 100.0).clamp(0.0, 98.5);
                                    let raw_width = (((seg_end - start).max(0.0) / timeline_duration) * 100.0)
                                        .clamp(1.5, 100.0 - left_pct);
                                    let marker_style = format!(
                                        "left: {left_pct:.2}%; width: {raw_width:.2}%;",
                                    );
                                    let is_active = active_chapter_idx == Some(idx);
                                    let is_elapsed = now_time_secs >= seg_end && seg_end > start;
                                    let marker_class = if is_active {
                                        "absolute top-0 bottom-0 bg-primary hover:brightness-110 border-r border-black/80 transition cursor-pointer"
                                    } else if is_elapsed {
                                        "absolute top-0 bottom-0 bg-primary/55 hover:bg-primary/80 border-r border-black/80 transition cursor-pointer"
                                    } else {
                                        "absolute top-0 bottom-0 bg-white/25 hover:bg-white/50 border-r border-black/80 transition cursor-pointer"
                                    };
                                    let tc = format_chapter_timecode(start);
                                    let tooltip = format!("{tc} · {}", seg.title);
                                    let dom = dom_for_chapter_bar.clone();
                                    rsx! {
                                        button {
                                            key: "ch-mark-{idx}",
                                            r#type: "button",
                                            class: "{marker_class}",
                                            style: "{marker_style}",
                                            title: "{tooltip}",
                                            aria_label: "Jump to chapter {idx + 1}: {seg.title} at {tc}",
                                            onclick: move |_| {
                                                current_time_secs.set(start);
                                                let d = dom.clone();
                                                spawn(async move {
                                                    video_seek_to(&d, start).await;
                                                });
                                            },
                                        }
                                    }
                                }
                            }
                        }
                    }
                    div { class: "flex items-center justify-between gap-2 text-[11px] text-white/80",
                        if let Some(active_idx) = active_chapter_idx
                            && let Some(active_seg) = parsed.segments.get(active_idx)
                        {
                            span { class: "inline-flex items-center gap-1.5 min-w-0 truncate",
                                ListIcon { class: "w-3 h-3 text-primary shrink-0".to_string() }
                                span { class: "font-mono tabular-nums text-white/70 shrink-0",
                                    "{format_chapter_timecode(active_seg.start_secs)}"
                                }
                                span { class: "font-medium text-white truncate", "{active_seg.title}" }
                            }
                            span { class: "tabular-nums text-white/60 shrink-0",
                                "{active_idx + 1} / {parsed.segments.len()}"
                            }
                        } else {
                            span { class: "inline-flex items-center gap-1.5 text-white/70",
                                ListIcon { class: "w-3 h-3 shrink-0".to_string() }
                                span { "{parsed.segments.len()} chapters" }
                            }
                        }
                    }
                }
            }

            // Sleek Player Utility Bar (Quality, Speed, CC, PiP, Theater, Fullscreen)
            div { class: "px-3 py-1.5 bg-zinc-950/95 text-zinc-200 flex items-center justify-between gap-2 text-xs border-t border-white/10",
                div { class: "flex items-center gap-2 min-w-0",
                    if let Some(secs) = resume_secs {
                        span { class: "hidden sm:inline-flex items-center gap-1 text-[11px] text-zinc-400",
                            ClockIcon { class: "w-3.5 h-3.5".to_string() }
                            if let Some(lbl) = format_video_duration(secs) {
                                "Resumed at {lbl}"
                            }
                        }
                    }
                    if let Some(ref dim) = formatted_dim {
                        span { class: "px-1.5 py-0.5 rounded bg-white/10 text-[11px] font-medium tabular-nums text-zinc-300",
                            "{dim}"
                        }
                    }
                }

                div { class: "flex items-center gap-1 flex-wrap justify-end",
                    // Mute toggle
                    button {
                        r#type: "button",
                        title: if *is_muted.read() { "Unmute (M)" } else { "Mute (M)" },
                        class: "px-2 py-1 rounded-md hover:bg-white/10 transition flex items-center gap-1 cursor-pointer",
                        onclick: {
                            let dom = dom_for_toolbar.clone();
                            move |_| {
                                let next = !*is_muted.peek();
                                is_muted.set(next);
                                let d = dom.clone();
                                spawn(async move {
                                    video_set_muted(&d, next).await;
                                });
                            }
                        },
                        if *is_muted.read() {
                            VolumeXIcon { class: "w-3.5 h-3.5".to_string() }
                        } else {
                            VolumeIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                    }

                    // Captions toggle
                    if has_cc {
                        button {
                            r#type: "button",
                            aria_pressed: captions_on,
                            title: "Closed captions",
                            class: if captions_on {
                                "px-2 py-1 rounded-md bg-white text-black font-bold transition cursor-pointer"
                            } else {
                                "px-2 py-1 rounded-md hover:bg-white/10 text-zinc-300 font-semibold transition cursor-pointer"
                            },
                            onclick: move |_| {
                                let next = !*captions_enabled.peek();
                                captions_enabled.set(next);
                                spawn(async move {
                                    update_video_settings(|v| v.captions_enabled = next).await;
                                });
                            },
                            "CC"
                        }
                    }

                    // Playback Speed picker
                    div { class: "relative",
                        button {
                            r#type: "button",
                            title: "Playback speed",
                            class: "px-2 py-1 rounded-md hover:bg-white/10 transition flex items-center gap-1 tabular-nums cursor-pointer",
                            onclick: move |_| {
                                show_quality_menu.set(false);
                                show_speed_menu.with_mut(|v| *v = !*v);
                            },
                            GaugeIcon { class: "w-3.5 h-3.5".to_string() }
                            span {
                                if (cur_rate - 1.0).abs() < 0.01 { "1×" } else { "{cur_rate}×" }
                            }
                        }
                        if *show_speed_menu.read() {
                            div { class: "absolute right-0 bottom-full mb-1.5 w-24 rounded-lg bg-zinc-900 border border-white/15 shadow-xl py-1 z-30",
                                for &spd in SPEED_OPTIONS {
                                    {
                                        let selected = (cur_rate - spd).abs() < 0.01;
                                        let dom = dom_for_toolbar.clone();
                                        rsx! {
                                            button {
                                                key: "spd-{spd}",
                                                r#type: "button",
                                                class: if selected {
                                                    "w-full px-3 py-1.5 text-left text-xs font-semibold text-primary bg-white/10 cursor-pointer"
                                                } else {
                                                    "w-full px-3 py-1.5 text-left text-xs text-zinc-200 hover:bg-white/10 cursor-pointer"
                                                },
                                                onclick: move |_| {
                                                    playback_rate.set(spd);
                                                    show_speed_menu.set(false);
                                                    let d = dom.clone();
                                                    spawn(async move {
                                                        video_set_playback_rate(&d, spd).await;
                                                    });
                                                },
                                                "{spd}×"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // HLS Quality picker (when adaptive stream exposes levels)
                    if !quality_list.is_empty() {
                        div { class: "relative",
                            button {
                                r#type: "button",
                                title: "Video quality",
                                class: "px-2 py-1 rounded-md hover:bg-white/10 transition flex items-center gap-1 cursor-pointer",
                                onclick: move |_| {
                                    show_speed_menu.set(false);
                                    show_quality_menu.with_mut(|v| *v = !*v);
                                },
                                SettingsIcon { class: "w-3.5 h-3.5".to_string() }
                                span { "{active_quality_label}" }
                            }
                            if *show_quality_menu.read() {
                                div { class: "absolute right-0 bottom-full mb-1.5 w-28 rounded-lg bg-zinc-900 border border-white/15 shadow-xl py-1 z-30",
                                    button {
                                        r#type: "button",
                                        class: if cur_quality < 0 {
                                            "w-full px-3 py-1.5 text-left text-xs font-semibold text-primary bg-white/10 cursor-pointer"
                                        } else {
                                            "w-full px-3 py-1.5 text-left text-xs text-zinc-200 hover:bg-white/10 cursor-pointer"
                                        },
                                        onclick: {
                                            let dom = dom_for_toolbar.clone();
                                            move |_| {
                                                active_quality.set(-1);
                                                show_quality_menu.set(false);
                                                let d = dom.clone();
                                                spawn(async move {
                                                    video_set_quality_level(&d, -1).await;
                                                });
                                            }
                                        },
                                        "Auto"
                                    }
                                    for lvl in quality_list.iter() {
                                        {
                                            let idx = lvl.index;
                                            let selected = cur_quality == idx;
                                            let dom = dom_for_toolbar.clone();
                                            rsx! {
                                                button {
                                                    key: "q-{idx}",
                                                    r#type: "button",
                                                    class: if selected {
                                                        "w-full px-3 py-1.5 text-left text-xs font-semibold text-primary bg-white/10 cursor-pointer"
                                                    } else {
                                                        "w-full px-3 py-1.5 text-left text-xs text-zinc-200 hover:bg-white/10 cursor-pointer"
                                                    },
                                                    onclick: move |_| {
                                                        active_quality.set(idx);
                                                        show_quality_menu.set(false);
                                                        let d = dom.clone();
                                                        spawn(async move {
                                                            video_set_quality_level(&d, idx).await;
                                                        });
                                                    },
                                                    "{lvl.name}"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Picture-in-Picture
                    button {
                        r#type: "button",
                        title: "Picture-in-Picture",
                        class: "hidden sm:inline-flex px-2 py-1 rounded-md hover:bg-white/10 transition text-zinc-200 cursor-pointer",
                        onclick: {
                            let dom = dom_for_toolbar.clone();
                            move |_| {
                                let d = dom.clone();
                                spawn(async move {
                                    let _ = video_toggle_pip(&d).await;
                                });
                            }
                        },
                        "PiP"
                    }

                    // Theater Mode toggle (`T`)
                    button {
                        r#type: "button",
                        title: if is_theater { "Default view (T)" } else { "Theater mode (T)" },
                        class: "hidden lg:inline-flex items-center gap-1 px-2 py-1 rounded-md hover:bg-white/10 transition text-zinc-200 cursor-pointer",
                        onclick: move |_| theater_mode.with_mut(|v| *v = !*v),
                        if is_theater {
                            MinimizeIcon { class: "w-3.5 h-3.5".to_string() }
                        } else {
                            MaximizeIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                        span { if is_theater { "Default" } else { "Theater" } }
                    }

                    // Fullscreen (`F`)
                    button {
                        r#type: "button",
                        title: "Fullscreen (F)",
                        class: "px-2 py-1 rounded-md hover:bg-white/10 transition flex items-center gap-1 cursor-pointer",
                        onclick: {
                            let dom = dom_for_toolbar.clone();
                            let stage = stage_for_toolbar.clone();
                            move |_| {
                                let d = dom.clone();
                                let s = stage.clone();
                                spawn(async move {
                                    let _ = video_toggle_fullscreen(Some(&s), &d).await;
                                });
                            }
                        },
                        MaximizeIcon { class: "w-3.5 h-3.5".to_string() }
                    }
                }
            }
        }
    };

    rsx! {
        div {
            class: "min-h-screen bg-background text-foreground outline-none",
            tabindex: "0",
            onkeydown: move |e: KeyboardEvent| {
                if *show_comment_composer.peek()
                    || *show_zap_modal.peek()
                    || *show_share_modal.peek()
                    || *show_report_modal.peek()
                    || *show_save_list_modal.peek()
                {
                    return;
                }
                let dom = dom_for_keys.clone();
                let stage = stage_for_keys.clone();
                match e.key() {
                    Key::Character(ref s) if s == " " || s.eq_ignore_ascii_case("k") => {
                        e.prevent_default();
                        spawn(async move {
                            let _ = video_toggle_play_pause(&dom).await;
                        });
                    }
                    Key::Character(ref s) if s.eq_ignore_ascii_case("m") => {
                        let next = !*is_muted.peek();
                        is_muted.set(next);
                        spawn(async move {
                            video_set_muted(&dom, next).await;
                        });
                    }
                    Key::Character(ref s) if s.eq_ignore_ascii_case("t") => {
                        theater_mode.with_mut(|v| *v = !*v);
                    }
                    Key::Character(ref s) if s.eq_ignore_ascii_case("f") => {
                        spawn(async move {
                            let _ = video_toggle_fullscreen(Some(&stage), &dom).await;
                        });
                    }
                    Key::ArrowLeft => {
                        e.prevent_default();
                        spawn(async move {
                            if let Some(snap) = video_get_snapshot(&dom).await {
                                video_seek_to(&dom, (snap.current_time - 5.0).max(0.0)).await;
                            }
                        });
                    }
                    Key::ArrowRight => {
                        e.prevent_default();
                        spawn(async move {
                            if let Some(snap) = video_get_snapshot(&dom).await {
                                let target = if snap.duration > 0.0 {
                                    (snap.current_time + 5.0).min(snap.duration)
                                } else {
                                    snap.current_time + 5.0
                                };
                                video_seek_to(&dom, target).await;
                            }
                        });
                    }
                    Key::Character(ref s) if s.eq_ignore_ascii_case("j") => {
                        e.prevent_default();
                        spawn(async move {
                            if let Some(snap) = video_get_snapshot(&dom).await {
                                video_seek_to(&dom, (snap.current_time - 10.0).max(0.0)).await;
                            }
                        });
                    }
                    Key::Character(ref s) if s.eq_ignore_ascii_case("l") => {
                        e.prevent_default();
                        spawn(async move {
                            if let Some(snap) = video_get_snapshot(&dom).await {
                                let target = if snap.duration > 0.0 {
                                    (snap.current_time + 10.0).min(snap.duration)
                                } else {
                                    snap.current_time + 10.0
                                };
                                video_seek_to(&dom, target).await;
                            }
                        });
                    }
                    _ => {}
                }
            },

            // Unified 52px frosted top watch header
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top",
                div { class: "max-w-[1600px] mx-auto h-[52px] px-3 sm:px-5 flex items-center justify-between gap-3",
                    div { class: "flex items-center gap-2.5 min-w-0",
                        button {
                            r#type: "button",
                            aria_label: "Back",
                            class: "p-2 -ml-1 rounded-full hover:bg-accent transition cursor-pointer shrink-0",
                            onclick: go_back,
                            ArrowLeftIcon { class: "w-5 h-5".to_string() }
                        }
                        Link {
                            to: crate::route_paths::videos(),
                            class: "inline-flex items-center gap-1.5 text-sm font-semibold text-muted-foreground hover:text-foreground transition shrink-0",
                            VideoIcon { class: "w-4 h-4 text-primary".to_string() }
                            span { "Videos" }
                        }
                        span { class: "text-muted-foreground/50 hidden sm:inline", "/" }
                        span { class: "text-sm font-medium truncate hidden sm:inline text-foreground/90",
                            "{title_text}"
                        }
                    }
                    div { class: "flex items-center gap-2 shrink-0",
                        PublishQueueIndicator {}
                    }
                }
            }

            // Theater-mode full-width stage sits above the 2-column content area
            if is_theater {
                {player_block.clone()}
            }

            // Main 2-column watch container (`max-w-[1600px]`)
            div { class: "max-w-[1600px] mx-auto px-3 sm:px-5 lg:px-6 py-4 sm:py-5",
                div { class: "grid grid-cols-1 lg:grid-cols-12 gap-6 items-start",
                    // Primary Watch Column
                    div { class: "lg:col-span-8 xl:col-span-9 min-w-0 space-y-4",
                        if !is_theater {
                            {player_block}
                        }

                        // WoT follow-authored report warning (if any)
                        NoteFollowReportBanner { event_id: event_id_hex.clone() }

                        // Title
                        h1 { class: "text-lg sm:text-xl lg:text-2xl font-bold leading-snug tracking-tight",
                            "{title_text}"
                        }

                        // Creator Bar + Primary Actions
                        div { class: "flex flex-wrap items-center justify-between gap-3 pb-3 border-b border-border/70",
                            // Creator identity + Trust Badge + Follow CTA
                            div { class: "flex items-center gap-3 min-w-0 flex-wrap",
                                Link {
                                    to: crate::route_paths::address(&(profile_route_id(&author_pk))),
                                    class: "flex items-center gap-2.5 min-w-0 group",
                                    UserAvatar {
                                        picture: author_picture.clone(),
                                        name: display_name.clone(),
                                        class: "w-10 h-10 rounded-full shrink-0".to_string(),
                                        author_pubkey: Some(author_pk.clone()),
                                    }
                                    div { class: "min-w-0",
                                        div { class: "flex items-center gap-1.5 flex-wrap",
                                            span { class: "font-semibold text-sm group-hover:text-primary transition truncate max-w-[200px]",
                                                "{display_name}"
                                            }
                                            if let Some(ref nip05) = author_nip05 {
                                                Nip05Badge {
                                                    pubkey: author_pk.clone(),
                                                    nip05: nip05.clone(),
                                                    show_address: false,
                                                }
                                            }
                                        }
                                        div { class: "text-xs text-muted-foreground",
                                            "{format_time_ago(published_ts)}"
                                        }
                                    }
                                }

                                ProfileTrustBadge {
                                    pubkey_hex: author_pk.clone(),
                                    is_own_profile: is_own_video,
                                    on_open_sheet: move |_| show_trust_sheet.set(true),
                                }

                                if has_signer && !is_own_video {
                                    button {
                                        r#type: "button",
                                        disabled: *follow.is_updating.read() || *follow.is_loading.read(),
                                        class: if *follow.is_following.read() {
                                            "px-3.5 py-1.5 rounded-full text-xs font-semibold bg-accent hover:bg-accent/80 text-foreground transition disabled:opacity-50 cursor-pointer"
                                        } else {
                                            "px-3.5 py-1.5 rounded-full text-xs font-semibold bg-primary hover:bg-primary/90 text-primary-foreground transition disabled:opacity-50 cursor-pointer"
                                        },
                                        onclick: move |_| follow.toggle.call(()),
                                        if *follow.is_following.read() { "Following" } else { "Follow" }
                                    }
                                }
                            }

                            // Action Pill Strip
                            div { class: "flex items-center gap-1.5 flex-wrap",
                                // Like
                                button {
                                    r#type: "button",
                                    class: if interaction_snap.user_liked {
                                        "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-red-500/15 text-red-500 text-xs font-semibold transition cursor-pointer"
                                    } else {
                                        "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-muted hover:bg-accent text-foreground text-xs font-medium transition cursor-pointer"
                                    },
                                    onclick: handle_like,
                                    HeartIcon { class: "w-4 h-4".to_string(), filled: interaction_snap.user_liked }
                                    if interaction_snap.likes > 0 {
                                        span { class: "tabular-nums", "{format_count(interaction_snap.likes)}" }
                                    } else {
                                        span { "Like" }
                                    }
                                }

                                // Repost (Kind 16)
                                button {
                                    r#type: "button",
                                    class: if interaction_snap.user_reposted {
                                        "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 text-xs font-semibold transition cursor-pointer"
                                    } else {
                                        "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-muted hover:bg-accent text-foreground text-xs font-medium transition cursor-pointer"
                                    },
                                    onclick: handle_repost,
                                    Repeat2Icon { class: "w-4 h-4".to_string() }
                                    if interaction_snap.reposts > 0 {
                                        span { class: "tabular-nums", "{format_count(interaction_snap.reposts)}" }
                                    } else {
                                        span { "Repost" }
                                    }
                                }

                                // Zap
                                if author_lud16.is_some() || author_lud06.is_some() {
                                    button {
                                        r#type: "button",
                                        class: if interaction_snap.user_zapped {
                                            "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-amber-500/15 text-amber-600 dark:text-amber-400 text-xs font-semibold transition cursor-pointer"
                                        } else {
                                            "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-muted hover:bg-amber-500/15 hover:text-amber-500 text-foreground text-xs font-medium transition cursor-pointer"
                                        },
                                        onclick: move |_| show_zap_modal.set(true),
                                        ZapIcon { class: "w-4 h-4".to_string(), filled: interaction_snap.user_zapped }
                                        if interaction_snap.zap_sats > 0 {
                                            span { class: "tabular-nums", "{format_sats_compact(interaction_snap.zap_sats)}" }
                                        } else {
                                            span { "Zap" }
                                        }
                                    }
                                }

                                // Bookmark
                                if has_signer {
                                    button {
                                        r#type: "button",
                                        class: if is_bookmarked {
                                            "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-primary/15 text-primary text-xs font-semibold transition cursor-pointer"
                                        } else {
                                            "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-muted hover:bg-accent text-foreground text-xs font-medium transition cursor-pointer"
                                        },
                                        onclick: {
                                            let target = identity_key.clone();
                                            move |_| {
                                                let t = target.clone();
                                                let currently = is_bookmarked;
                                                spawn(async move {
                                                    let res = if currently {
                                                        bookmarks::unbookmark_event(t).await
                                                    } else {
                                                        bookmarks::bookmark_event(t).await
                                                    };
                                                    match res {
                                                        Ok(()) => toast.success(
                                                            if currently {
                                                                "Removed bookmark".to_string()
                                                            } else {
                                                                "Bookmarked video".to_string()
                                                            },
                                                            ToastOptions::new(),
                                                        ),
                                                        Err(e) => toast.error(e, ToastOptions::new()),
                                                    }
                                                });
                                            }
                                        },
                                        BookmarkIcon { class: "w-4 h-4".to_string(), filled: is_bookmarked }
                                        span { class: "hidden sm:inline", if is_bookmarked { "Saved" } else { "Save" } }
                                    }

                                    // Save to Kind 30005 Video List
                                    button {
                                        r#type: "button",
                                        title: "Save to Video List",
                                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-muted hover:bg-accent text-foreground text-xs font-medium transition cursor-pointer",
                                        onclick: move |_| show_save_list_modal.set(true),
                                        ListIcon { class: "w-4 h-4".to_string() }
                                        span { class: "hidden md:inline", "List" }
                                    }

                                    // Save to Pinboard
                                    {
                                        let pin_ref = if identity_key.contains(':') {
                                            crate::stores::pin_boards_store::PinReference::Coordinate {
                                                address: identity_key.clone(),
                                                relay_hint: None,
                                            }
                                        } else {
                                            crate::stores::pin_boards_store::PinReference::Event {
                                                id: event_id_hex.clone(),
                                                relay_hint: None,
                                            }
                                        };
                                        rsx! {
                                            PinSaveButton {
                                                content_type: crate::stores::pin_boards_store::PinContentType::Video,
                                                reference: pin_ref,
                                                title: parsed.title.clone(),
                                                image: parsed.thumbnail.clone(),
                                                label: Some("Pin".to_string()),
                                            }
                                        }
                                    }
                                }

                                // Share
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-muted hover:bg-accent text-foreground text-xs font-medium transition cursor-pointer",
                                    onclick: move |_| show_share_modal.set(true),
                                    ShareIcon { class: "w-4 h-4".to_string() }
                                    span { class: "hidden sm:inline", "Share" }
                                }

                                // 3-dot Menu
                                div { class: "relative",
                                    ActionMenuTrigger {
                                        label: "Video options".to_string(),
                                        is_open: menu_open,
                                        icon_class: "w-4 h-4".to_string(),
                                    }
                                    if *menu_open.read() {
                                        ActionMenuPanel {
                                            label: "Video options".to_string(),
                                            is_open: menu_open,
                                            button {
                                                r#type: "button",
                                                role: "menuitem",
                                                class: MENU_ITEM_CLASS,
                                                onclick: {
                                                    let addr = route_id.clone();
                                                    move |_| {
                                                        menu_open.set(false);
                                                        let uri = format!("nostr:{addr}");
                                                        spawn(async move {
                                                            if copy_to_clipboard(&uri).await.is_ok() {
                                                                toast.success(
                                                                    "Copied Nostr link".to_string(),
                                                                    ToastOptions::new(),
                                                                );
                                                            }
                                                        });
                                                    }
                                                },
                                                CopyIcon { class: "w-4 h-4".to_string() }
                                                span { "Copy Nostr Link" }
                                            }
                                            if has_signer {
                                                button {
                                                    r#type: "button",
                                                    role: "menuitem",
                                                    class: MENU_ITEM_CLASS,
                                                    onclick: {
                                                        let eid = event_id_hex.clone();
                                                        move |_| {
                                                            menu_open.set(false);
                                                            let id = eid.clone();
                                                            spawn(async move {
                                                                match nostr_client::mute_post(id).await {
                                                                    Ok(()) => toast.success(
                                                                        "Muted video".to_string(),
                                                                        ToastOptions::new(),
                                                                    ),
                                                                    Err(e) => toast.error(e, ToastOptions::new()),
                                                                }
                                                            });
                                                        }
                                                    },
                                                    EyeOffIcon { class: "w-4 h-4".to_string() }
                                                    span { "Mute Video" }
                                                }
                                                if !is_own_video {
                                                    button {
                                                        r#type: "button",
                                                        role: "menuitem",
                                                        class: "{MENU_ITEM_CLASS} text-destructive",
                                                        onclick: {
                                                            let pk = author_pk.clone();
                                                            move |_| {
                                                                menu_open.set(false);
                                                                let target = pk.clone();
                                                                spawn(async move {
                                                                    match nostr_client::block_user(target).await {
                                                                        Ok(()) => toast.success(
                                                                            "Blocked author".to_string(),
                                                                            ToastOptions::new(),
                                                                        ),
                                                                        Err(e) => toast.error(e, ToastOptions::new()),
                                                                    }
                                                                });
                                                            }
                                                        },
                                                        EyeOffIcon { class: "w-4 h-4".to_string() }
                                                        span { "Block Author" }
                                                    }
                                                }
                                                button {
                                                    r#type: "button",
                                                    role: "menuitem",
                                                    class: "{MENU_ITEM_CLASS} text-destructive",
                                                    onclick: move |_| {
                                                        menu_open.set(false);
                                                        show_report_modal.set(true);
                                                    },
                                                    FlagIcon { class: "w-4 h-4".to_string() }
                                                    span { "Report Content" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // Expandable Description + Technical Specs + Hashtags + NIP-71 Credits
                        div { class: "rounded-xl bg-muted/50 border border-border/60 p-3.5 sm:p-4 space-y-3",
                            div { class: "flex flex-wrap items-center gap-x-4 gap-y-1.5 text-xs text-muted-foreground font-medium",
                                span { class: "inline-flex items-center gap-1.5",
                                    CalendarIcon { class: "w-3.5 h-3.5".to_string() }
                                    "{to_human_datetime(nostr_sdk::prelude::Timestamp::from(published_ts))}"
                                }
                                if let Some(ref dur) = formatted_duration {
                                    span { class: "inline-flex items-center gap-1.5 tabular-nums",
                                        ClockIcon { class: "w-3.5 h-3.5".to_string() }
                                        "{dur}"
                                    }
                                }
                                if let Some(ref dim) = formatted_dim {
                                    span { class: "inline-flex items-center gap-1.5 tabular-nums",
                                        FilmIcon { class: "w-3.5 h-3.5".to_string() }
                                        "{dim}"
                                    }
                                }
                            }

                            if !description_text.is_empty() {
                                div {
                                    p {
                                        class: if *desc_expanded.read() || !has_long_desc {
                                            "text-sm leading-relaxed whitespace-pre-wrap break-words text-foreground/90"
                                        } else {
                                            "text-sm leading-relaxed whitespace-pre-wrap break-words text-foreground/90 line-clamp-3"
                                        },
                                        "{description_text}"
                                    }
                                    if has_long_desc {
                                        button {
                                            r#type: "button",
                                            class: "mt-1.5 inline-flex items-center gap-1 text-xs font-semibold text-primary hover:underline cursor-pointer",
                                            onclick: move |_| desc_expanded.with_mut(|v| *v = !*v),
                                            if *desc_expanded.read() {
                                                span { "Show less" }
                                                ChevronUpIcon { class: "w-3.5 h-3.5".to_string() }
                                            } else {
                                                span { "Show more" }
                                                ChevronDownIcon { class: "w-3.5 h-3.5".to_string() }
                                            }
                                        }
                                    }
                                }
                            }

                            if !parsed.hashtags.is_empty() {
                                div { class: "flex flex-wrap gap-1.5 pt-0.5",
                                    for tag in parsed.hashtags.iter() {
                                        Link {
                                            key: "lt-{tag}",
                                            to: crate::route_paths::hashtag(&(tag.clone())),
                                            class: "text-xs font-medium px-2.5 py-0.5 rounded-full bg-background/80 hover:bg-accent text-primary border border-border/60 transition",
                                            "#{tag}"
                                        }
                                    }
                                }
                            }

                            if !parsed.credits.is_empty() {
                                div { class: "pt-2 border-t border-border/50 space-y-1.5",
                                    h3 { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground",
                                        "Credits"
                                    }
                                    div { class: "flex flex-wrap gap-2",
                                        for (i, credit) in parsed.credits.iter().enumerate() {
                                            match &credit.target {
                                                VideoCreditTarget::Person { pubkey_hex } => rsx! {
                                                    CreditCreatorChip {
                                                        key: "cred-{i}",
                                                        pubkey: pubkey_hex.clone(),
                                                        role: (!credit.label.is_empty()).then(|| credit.label.clone()),
                                                    }
                                                },
                                                VideoCreditTarget::Video { coordinate } => rsx! {
                                                    Link {
                                                        key: "cred-{i}",
                                                        to: crate::route_paths::address(&(coordinate.clone())),
                                                        class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-background hover:bg-accent border border-border/60 text-xs font-medium transition",
                                                        "{credit.label}"
                                                    }
                                                },
                                                VideoCreditTarget::Event { event_id } => rsx! {
                                                    Link {
                                                        key: "cred-{i}",
                                                        to: crate::route_paths::address(&(event_id.clone())),
                                                        class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-background hover:bg-accent border border-border/60 text-xs font-medium transition",
                                                        "{credit.label}"
                                                    }
                                                },
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // Clickable NIP-71 Chapter List
                        if has_chapters {
                            div { class: "rounded-xl bg-card border border-border/60 p-3.5 sm:p-4 space-y-2.5",
                                div { class: "flex items-center justify-between gap-2",
                                    h2 { class: "inline-flex items-center gap-1.5 text-sm font-semibold text-foreground",
                                        ListIcon { class: "w-4 h-4 text-primary".to_string() }
                                        span { "Chapters" }
                                    }
                                    span { class: "text-xs text-muted-foreground tabular-nums",
                                        "{parsed.segments.len()}"
                                    }
                                }
                                div { class: "space-y-1 max-h-72 overflow-y-auto pr-0.5",
                                    for (idx, seg) in parsed.segments.iter().enumerate() {
                                        {
                                            let start = seg.start_secs;
                                            let start_lbl = format_chapter_timecode(start);
                                            let end_lbl = (seg.end_secs > seg.start_secs)
                                                .then(|| format_chapter_timecode(seg.end_secs));
                                            let is_active = active_chapter_idx == Some(idx);
                                            let dom = dom_for_chapter_list.clone();
                                            let row_class = if is_active {
                                                "w-full flex items-center gap-2.5 px-2.5 py-2 rounded-lg bg-primary/12 border border-primary/30 text-left transition cursor-pointer"
                                            } else {
                                                "w-full flex items-center gap-2.5 px-2.5 py-2 rounded-lg hover:bg-accent/70 border border-transparent text-left transition cursor-pointer"
                                            };
                                            rsx! {
                                                button {
                                                    key: "ch-row-{idx}",
                                                    r#type: "button",
                                                    class: "{row_class}",
                                                    onclick: move |_| {
                                                        current_time_secs.set(start);
                                                        let d = dom.clone();
                                                        spawn(async move {
                                                            video_seek_to(&d, start).await;
                                                        });
                                                    },
                                                    if let Some(ref thumb) = seg.thumbnail {
                                                        div { class: "w-14 aspect-video rounded-md overflow-hidden bg-muted shrink-0 border border-border/50",
                                                            ResilientImage {
                                                                url: thumb.clone(),
                                                                alt: seg.title.clone(),
                                                                class: "w-full h-full object-cover".to_string(),
                                                            }
                                                        }
                                                    }
                                                    span { class: "px-2 py-0.5 rounded bg-primary/15 text-primary text-xs font-mono font-semibold tabular-nums shrink-0",
                                                        "{start_lbl}"
                                                    }
                                                    span { class: "text-sm font-medium text-foreground truncate flex-1 min-w-0",
                                                        "{seg.title}"
                                                    }
                                                    if let Some(end_str) = end_lbl {
                                                        span { class: "text-[11px] text-muted-foreground font-mono tabular-nums shrink-0 hidden sm:inline",
                                                            "– {end_str}"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // NIP-22 Comments Section
                        div { class: "pt-2",
                            CoordinateCommentsSection {
                                root: event.clone(),
                                coordinate: event.coordinate(),
                                reply_root: Some(event.clone()),
                                pending_reply: Some(pending_comment_reply),
                                cached_muted_posts,
                                cached_blocked_users,
                                cached_muted_words,
                                trailing: Some(rsx! {
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition cursor-pointer",
                                        onclick: move |_| {
                                            if !*HAS_SIGNER.peek() {
                                                toast.info("Sign in to post a comment".to_string(), ToastOptions::new());
                                                return;
                                            }
                                            show_comment_composer.set(true);
                                        },
                                        MessageCircleIcon { class: "w-3.5 h-3.5".to_string(), filled: false }
                                        span { "Add comment" }
                                    }
                                }),
                            }
                        }
                    }

                    // Right Up-Next Rail
                    aside { class: "lg:col-span-4 xl:col-span-3 space-y-3",
                        div { class: "flex items-center justify-between",
                            h2 { class: "text-sm font-bold tracking-tight", "Up Next" }
                            Link {
                                to: crate::route_paths::videos(),
                                class: "text-xs font-medium text-primary hover:underline",
                                "Browse all"
                            }
                        }
                        if *loading_related.read() && related_list.is_empty() {
                            div { class: "space-y-3",
                                for i in 0..6 {
                                    div { key: "up-skel-{i}", class: "flex gap-2.5 animate-pulse",
                                        div { class: "w-40 aspect-video rounded-lg bg-muted shrink-0" }
                                        div { class: "flex-1 space-y-2 py-0.5",
                                            div { class: "h-3.5 bg-muted rounded w-full" }
                                            div { class: "h-3 bg-muted rounded w-2/3" }
                                        }
                                    }
                                }
                            }
                        } else if related_list.is_empty() {
                            div { class: "rounded-xl border border-border/60 bg-card/50 p-4 text-center text-xs text-muted-foreground space-y-2",
                                VideoIcon { class: "w-6 h-6 mx-auto opacity-50".to_string() }
                                p { "No related videos found yet." }
                            }
                        } else {
                            div { class: "space-y-2.5",
                                for rel in related_list.iter() {
                                    UpNextVideoRow { key: "up-{rel.id}", event: rel.clone() }
                                }
                            }
                        }
                    }
                }
            }

            // Modals & Trust Sheet
            ProfileTrustSheet {
                open: show_trust_sheet,
                pubkey_hex: author_pk.clone(),
                display_name: display_name.clone(),
                ore_stats,
            }

            if *show_comment_composer.read() {
                ReplyComposer {
                    target: event.clone(),
                    root_event: Some(event.clone()),
                    on_close: move |_| show_comment_composer.set(false),
                    on_success: move |new_comment: Event| {
                        show_comment_composer.set(false);
                        pending_comment_reply.set(Some(new_comment));
                        interaction.with_mut(|s| s.comments = s.comments.saturating_add(1));
                    },
                }
            }

            if *show_zap_modal.read() {
                ZapModal {
                    recipient_pubkey: author_pk.clone(),
                    recipient_name: display_name.clone(),
                    lud16: author_lud16.clone(),
                    lud06: author_lud06.clone(),
                    event_id: Some(event_id_hex.clone()),
                    zap_splits: nostrblue_protocol::zap_splits::parse_zap_splits(event.tags.as_slice()),
                    zapraiser_target_sats: nostrblue_protocol::zap_splits::parse_zapraiser_sats(event.tags.as_slice()),
                    on_close: move |_| show_zap_modal.set(false),
                }
            }

            if *show_share_modal.read() {
                ShareModal {
                    target: ShareTarget::event(&event, None),
                    on_close: move |_| show_share_modal.set(false),
                }
            }

            if *show_report_modal.read() {
                ReportModal {
                    event_id: event_id_hex.clone(),
                    author_pubkey: author_pk.clone(),
                    blob_hashes: parsed.sha256.clone().into_iter().collect(),
                    on_close: move |_| show_report_modal.set(false),
                }
            }

            if *show_save_list_modal.read() {
                SaveToVideoListModal {
                    event: event.clone(),
                    on_close: move |_| show_save_list_modal.set(false),
                }
            }
        }
    }
}

#[component]
fn CreditCreatorChip(pubkey: String, role: Option<String>) -> Element {
    let meta = use_author_metadata(pubkey.clone());
    let name = meta
        .read()
        .as_ref()
        .and_then(profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&pubkey));
    let pic = meta.read().as_ref().and_then(|m| m.picture.clone());
    rsx! {
        Link {
            to: crate::route_paths::address(&(profile_route_id(&pubkey))),
            class: "inline-flex items-center gap-1.5 pl-1 pr-2.5 py-0.5 rounded-full bg-background hover:bg-accent border border-border/60 text-xs transition",
            UserAvatar {
                picture: pic,
                name: name.clone(),
                class: "w-5 h-5 rounded-full".to_string(),
            }
            span { class: "font-medium", "{name}" }
            if let Some(ref r) = role {
                span { class: "text-muted-foreground", "· {r}" }
            }
        }
    }
}

#[component]
fn UpNextVideoRow(event: Event) -> Element {
    let parsed = parse_video_event(&event, PlaybackPreference::Adaptive);
    let author_pk = event.pubkey.to_hex();
    let author_meta = use_author_metadata(author_pk.clone());
    let author_name = author_meta
        .read()
        .as_ref()
        .and_then(profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&author_pk));
    let duration = parsed.duration_secs.and_then(format_video_duration);
    let route_addr = video_route_id(&event, &[]);
    let title = parsed.display_title();

    rsx! {
        Link {
            to: crate::route_paths::address(&(route_addr)),
            class: "flex gap-2.5 group rounded-lg p-1 -m-1 hover:bg-accent/50 transition",
            div { class: "relative w-40 aspect-video rounded-lg overflow-hidden bg-muted shrink-0 border border-border/50",
                if let Some(ref thumb) = parsed.thumbnail {
                    ResilientImage {
                        url: thumb.clone(),
                        alt: title.clone(),
                        class: "w-full h-full object-cover group-hover:scale-105 transition-transform duration-200".to_string(),
                    }
                } else {
                    div { class: "w-full h-full flex items-center justify-center bg-gradient-to-br from-zinc-900 to-zinc-800 text-zinc-500",
                        VideoIcon { class: "w-6 h-6".to_string() }
                    }
                }
                if let Some(ref dur) = duration {
                    span { class: "absolute bottom-1 right-1 px-1.5 py-0.5 rounded bg-black/80 text-white text-[10px] font-semibold tabular-nums",
                        "{dur}"
                    }
                }
            }
            div { class: "flex-1 min-w-0 py-0.5 space-y-1",
                h3 { class: "text-xs font-semibold leading-snug line-clamp-2 group-hover:text-primary transition",
                    "{title}"
                }
                div { class: "text-[11px] text-muted-foreground truncate", "{author_name}" }
                div { class: "text-[11px] text-muted-foreground/80",
                    "{format_time_ago(event.created_at.as_secs())}"
                }
            }
        }
    }
}
