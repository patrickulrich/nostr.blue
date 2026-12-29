use crate::components::icons::{
    ClockIcon, MoreHorizontalIcon, PlayIcon, RadioIcon, UsersIcon, WavesIcon,
};
use crate::components::nests::NestQuickActionSheet;
use crate::components::note_card::NoteFollowReportBanner;
use crate::components::wot::WotAuthorCue;
use crate::components::{ResilientImage, UserAvatar};
use crate::hooks::{use_long_press, DEFAULT_LONG_PRESS_MS};
use crate::routes::Route;
use crate::stores::profiles;
use crate::utils::format::{format_npub_short, format_relative_time_or};
use crate::utils::nips::nip53::{LiveStatus, MeetingSpace};
use crate::utils::time::format_time_ago;
use dioxus::prelude::*;

#[derive(Props, Clone, PartialEq)]
pub struct NestCardProps {
    pub space: MeetingSpace,
    #[props(default = None)]
    pub presence_count: Option<u32>,
    pub display_status: LiveStatus,
}

#[component]
pub fn NestCard(props: NestCardProps) -> Element {
    let mut show_actions = use_signal(|| false);
    let host_pubkey = props.space.pubkey.clone();
    let host_meta = profiles::get_profile_tracked(&host_pubkey);
    if host_meta.is_none() {
        profiles::queue_profile_request(host_pubkey.clone());
    }
    let host_name = host_meta
        .as_ref()
        .and_then(|m| m.display_name.clone().or_else(|| m.name.clone()))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format_npub_short(&host_pubkey));
    let host_avatar = host_meta.and_then(|m| m.picture);

    // Collect up to 3 speaker pubkeys for overlapping avatar stack on live rooms.
    let mut speaker_pks: Vec<String> = Vec::new();
    speaker_pks.push(host_pubkey.clone());
    for p in &props.space.providers {
        if speaker_pks.len() >= 3 {
            break;
        }
        if matches!(
            p.role.as_deref().map(|r| r.to_ascii_lowercase()).as_deref(),
            Some("host") | Some("admin") | Some("speaker")
        ) && !speaker_pks
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(&p.pubkey))
        {
            speaker_pks.push(p.pubkey.clone());
        }
    }

    let status_badge_class = match props.display_status {
        LiveStatus::Live => "bg-red-500/90 text-white shadow-xs",
        LiveStatus::Planned => "bg-blue-500/90 text-white shadow-xs",
        LiveStatus::Ended => "bg-background/85 text-muted-foreground border border-border/60",
    };
    let status_label = match props.display_status {
        LiveStatus::Live => "LIVE",
        LiveStatus::Planned => "SCHEDULED",
        LiveStatus::Ended => "ENDED",
    };

    let listener_count = props.presence_count.unwrap_or(0);

    let (on_touch_start, on_touch_move, on_touch_end, on_touch_cancel) = use_long_press(
        use_callback(move |_: ()| show_actions.set(true)),
        DEFAULT_LONG_PRESS_MS,
    );

    rsx! {
        div {
            class: "relative flex flex-col bg-card border border-border/60 rounded-2xl overflow-hidden shadow-xs hover:border-foreground/25 hover:shadow-md transition group",
            oncontextmenu: move |e: MouseEvent| {
                if cfg!(feature = "mobile_platform") {
                    return;
                }
                e.prevent_default();
                e.stop_propagation();
                show_actions.set(true);
            },
            ontouchstart: on_touch_start,
            ontouchmove: on_touch_move,
            ontouchend: on_touch_end,
            ontouchcancel: on_touch_cancel,

            Link {
                to: Route::AddressViewer { address: props.space.naddr.clone() },
                class: "flex flex-col flex-1 min-w-0",
                // Hero cover
                div { class: "relative aspect-[16/9] bg-muted overflow-hidden",
                    if let Some(ref image) = props.space.image {
                        ResilientImage {
                            url: image.clone(),
                            alt: props.space.room_name.clone(),
                            class: "w-full h-full object-cover group-hover:scale-[1.02] transition-transform duration-300".to_string(),
                            container_class: "w-full h-full".to_string(),
                            author_pubkey: Some(host_pubkey.clone()),
                            reserve_aspect: false,
                        }
                    } else {
                        div { class: "w-full h-full flex items-center justify-center bg-gradient-to-br from-primary/15 via-violet-500/12 to-sky-500/15",
                            div { class: "w-14 h-14 rounded-2xl nb-orb-surface flex items-center justify-center text-primary",
                                WavesIcon { class: "w-7 h-7".to_string() }
                            }
                        }
                    }
                    div { class: "absolute inset-0 bg-gradient-to-t from-black/45 via-transparent to-transparent pointer-events-none" }

                    // Status badge
                    div { class: "absolute top-2.5 left-2.5 flex items-center gap-1.5 px-2.5 py-0.5 rounded-full text-[11px] font-bold tracking-wide backdrop-blur-sm {status_badge_class}",
                        if props.display_status == LiveStatus::Live {
                            span { class: "w-1.5 h-1.5 rounded-full bg-white animate-pulse" }
                        }
                        "{status_label}"
                    }

                    // Recording badge
                    if props.space.recording.is_some() {
                        div { class: "absolute top-2.5 right-10 flex items-center gap-1 px-2 py-0.5 rounded-full text-[10px] font-bold bg-amber-500/90 text-white backdrop-blur-sm",
                            span { class: "w-1.5 h-1.5 rounded-full bg-white" }
                            "REC"
                        }
                    }

                    // Listener pill on bottom-left of cover when live
                    if listener_count > 0 {
                        div { class: "absolute bottom-2.5 left-2.5 flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-semibold bg-black/65 text-white backdrop-blur-sm",
                            UsersIcon { class: "w-3 h-3".to_string() }
                            "{listener_count}"
                        }
                    }
                }

                // Body
                div { class: "p-3.5 flex flex-col flex-1 gap-2",
                    div { class: "space-y-1",
                        h3 { class: "font-semibold text-sm text-foreground line-clamp-2 leading-snug group-hover:text-primary transition",
                            "{props.space.room_name}"
                        }
                        if props.display_status == LiveStatus::Planned
                            && let Some(starts) = props.space.starts
                        {
                            p { class: "text-xs font-medium text-blue-600 dark:text-blue-400 inline-flex items-center gap-1",
                                ClockIcon { class: "w-3 h-3".to_string() }
                                "Starts {format_relative_time_or(starts, \"soon\")}"
                            }
                        }
                    }

                    // Hashtags preview (up to 3)
                    if !props.space.hashtags.is_empty() {
                        div { class: "flex flex-wrap gap-1",
                            for tag in props.space.hashtags.iter().take(3) {
                                span {
                                    key: "tag-{tag}",
                                    class: "px-2 py-0.5 rounded-full bg-muted/70 text-muted-foreground text-[11px]",
                                    "#{tag}"
                                }
                            }
                        }
                    }

                    // Host + overlapping speaker avatars footer
                    div { class: "mt-auto pt-1.5 flex items-center justify-between gap-2",
                        div { class: "flex items-center gap-1.5 min-w-0",
                            UserAvatar {
                                picture: host_avatar,
                                name: host_name.clone(),
                                class: "w-5 h-5 rounded-full shrink-0".to_string(),
                                author_pubkey: Some(host_pubkey.clone()),
                            }
                            span { class: "text-xs text-muted-foreground truncate",
                                "{host_name}"
                            }
                            WotAuthorCue { author_pubkey: host_pubkey.clone() }
                        }

                        if speaker_pks.len() > 1 {
                            div { class: "flex -space-x-1.5 shrink-0",
                                for pk in &speaker_pks {
                                    {
                                        let m = profiles::get_profile_tracked(pk);
                                        if m.is_none() {
                                            profiles::queue_profile_request(pk.clone());
                                        }
                                        let sp_name = m
                                            .as_ref()
                                            .and_then(|p| p.display_name.clone().or_else(|| p.name.clone()))
                                            .unwrap_or_else(|| format_npub_short(pk));
                                        let sp_pic = m.and_then(|p| p.picture);
                                        rsx! {
                                            UserAvatar {
                                                key: "sp-{pk}",
                                                picture: sp_pic,
                                                name: sp_name,
                                                class: "w-5 h-5 rounded-full ring-2 ring-card".to_string(),
                                                author_pubkey: Some(pk.clone()),
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    NoteFollowReportBanner { event_id: props.space.event_id.clone() }
                }
            }

            // Keyboard-accessible 3-dot quick action trigger
            button {
                r#type: "button",
                aria_label: "More actions for {props.space.room_name}",
                title: "More actions",
                class: "absolute top-2 right-2 w-7 h-7 rounded-full bg-black/50 hover:bg-black/70 text-white backdrop-blur-sm flex items-center justify-center transition cursor-pointer",
                onclick: move |e: Event<MouseData>| {
                    e.stop_propagation();
                    show_actions.set(true);
                },
                MoreHorizontalIcon { class: "w-4 h-4".to_string() }
            }
        }
        if *show_actions.read() {
            NestQuickActionSheet {
                space: props.space.clone(),
                on_close: move |_| show_actions.set(false),
            }
        }
    }
}

#[derive(Props, Clone, PartialEq)]
pub struct NestEndedCompactCardProps {
    pub space: MeetingSpace,
}

/// Compact card for the "Ended" bucket. Surfaces EGG-11 recordings with an
/// SVG PlayIcon overlay so listeners know playback is available.
#[component]
pub fn NestEndedCompactCard(props: NestEndedCompactCardProps) -> Element {
    let mut show_actions = use_signal(|| false);
    let host_pubkey = props.space.pubkey.clone();
    let host_meta = profiles::get_profile_tracked(&host_pubkey);
    if host_meta.is_none() {
        profiles::queue_profile_request(host_pubkey.clone());
    }
    let host_name = host_meta
        .as_ref()
        .and_then(|m| m.display_name.clone().or_else(|| m.name.clone()))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format_npub_short(&host_pubkey));
    let ended_ago = format_time_ago(props.space.created_at);
    let has_recording = props.space.recording.is_some();

    let (on_touch_start, on_touch_move, on_touch_end, on_touch_cancel) = use_long_press(
        use_callback(move |_: ()| show_actions.set(true)),
        DEFAULT_LONG_PRESS_MS,
    );

    rsx! {
        div {
            class: "flex items-center gap-3 bg-card border border-border/60 rounded-2xl p-3 hover:border-foreground/25 transition shadow-xs",
            oncontextmenu: move |e: MouseEvent| {
                if cfg!(feature = "mobile_platform") {
                    return;
                }
                e.prevent_default();
                e.stop_propagation();
                show_actions.set(true);
            },
            ontouchstart: on_touch_start,
            ontouchmove: on_touch_move,
            ontouchend: on_touch_end,
            ontouchcancel: on_touch_cancel,

            Link {
                to: Route::AddressViewer { address: props.space.naddr.clone() },
                class: "flex items-center gap-3 flex-1 min-w-0 group",
                div { class: "relative w-12 h-12 rounded-xl overflow-hidden shrink-0 bg-muted",
                    if let Some(ref image) = props.space.image {
                        ResilientImage {
                            url: image.clone(),
                            alt: props.space.room_name.clone(),
                            class: "w-full h-full object-cover".to_string(),
                            container_class: "w-full h-full".to_string(),
                            author_pubkey: Some(host_pubkey.clone()),
                            reserve_aspect: false,
                        }
                    } else {
                        div { class: "w-full h-full flex items-center justify-center bg-gradient-to-br from-primary/15 to-violet-500/15",
                            RadioIcon { class: "w-5 h-5 text-muted-foreground".to_string() }
                        }
                    }
                    if has_recording {
                        div { class: "absolute inset-0 bg-black/45 flex items-center justify-center text-white",
                            PlayIcon { class: "w-5 h-5".to_string() }
                        }
                    }
                }
                div { class: "flex-1 min-w-0",
                    h3 { class: "font-semibold text-sm text-foreground truncate group-hover:text-primary transition",
                        "{props.space.room_name}"
                    }
                    div { class: "flex items-center gap-1 mt-0.5 text-xs text-muted-foreground",
                        span { class: "truncate", "{host_name}" }
                        WotAuthorCue { author_pubkey: host_pubkey.clone() }
                    }
                    div { class: "flex items-center gap-2 mt-1 text-[11px] text-muted-foreground",
                        span { class: "inline-flex items-center gap-1",
                            ClockIcon { class: "w-3 h-3".to_string() }
                            "Ended {ended_ago}"
                        }
                        if has_recording {
                            span { class: "px-1.5 py-0.5 rounded-full bg-amber-500/15 text-amber-600 dark:text-amber-400 font-semibold text-[10px]",
                                "Recording"
                            }
                        }
                    }
                }
            }

            button {
                r#type: "button",
                aria_label: "More actions for {props.space.room_name}",
                class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition shrink-0 cursor-pointer",
                onclick: move |_| show_actions.set(true),
                MoreHorizontalIcon { class: "w-4 h-4".to_string() }
            }
        }
        if *show_actions.read() {
            NestQuickActionSheet {
                space: props.space.clone(),
                on_close: move |_| show_actions.set(false),
            }
        }
    }
}

/// Geometry-matched loading skeleton for `NestCard`.
#[component]
pub fn NestCardSkeleton() -> Element {
    rsx! {
        div { class: "bg-card border border-border/60 rounded-2xl overflow-hidden animate-pulse",
            div { class: "aspect-[16/9] bg-muted" }
            div { class: "p-3.5 space-y-2.5",
                div { class: "h-4 bg-muted rounded-md w-4/5" }
                div { class: "flex items-center gap-2",
                    div { class: "w-5 h-5 rounded-full bg-muted" }
                    div { class: "h-3 bg-muted rounded-md w-1/3" }
                }
            }
        }
    }
}
