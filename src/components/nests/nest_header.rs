use crate::components::icons::{UsersIcon, WavesIcon};
use crate::components::wot::WotAuthorCue;
use crate::components::{ResilientImage, UserAvatar};
use crate::routes::Route;
use crate::stores::nest_room_store;
use crate::stores::profiles;
use crate::utils::format::format_npub_short;
use crate::utils::nips::nip19_urls::profile_route_id;
use crate::utils::nips::nip53::{MeetingSpace, RoomStatus};
use dioxus::prelude::*;

#[derive(Props, Clone, PartialEq)]
pub struct NestHeaderProps {
    pub space: MeetingSpace,
    #[props(default = 0)]
    pub listener_count: u32,
    #[props(default = false)]
    pub is_host: bool,
}

#[component]
pub fn NestHeader(props: NestHeaderProps) -> Element {
    let mut summary_expanded = use_signal(|| false);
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

    let status_badge_class = match props.space.status {
        RoomStatus::Open => "bg-red-500/15 text-red-600 dark:text-red-400 border-red-500/30",
        RoomStatus::Private => "bg-blue-500/15 text-blue-600 dark:text-blue-400 border-blue-500/30",
        RoomStatus::Planned => "bg-amber-500/15 text-amber-600 dark:text-amber-400 border-amber-500/30",
        RoomStatus::Closed => "bg-muted text-muted-foreground border-border",
    };
    let status_label = match props.space.status {
        RoomStatus::Open => "LIVE",
        RoomStatus::Private => "PRIVATE",
        RoomStatus::Planned => "SCHEDULED",
        RoomStatus::Closed => "ENDED",
    };

    rsx! {
        div { class: "rounded-2xl overflow-hidden border border-border/60 bg-card shadow-xs",
            if let Some(ref image) = props.space.image {
                div { class: "relative aspect-[4/1] max-h-40 w-full overflow-hidden bg-muted",
                    ResilientImage {
                        url: image.clone(),
                        alt: props.space.room_name.clone(),
                        class: "w-full h-full object-cover".to_string(),
                        container_class: "w-full h-full".to_string(),
                        author_pubkey: Some(host_pubkey.clone()),
                        reserve_aspect: false,
                    }
                    div { class: "absolute inset-0 bg-gradient-to-t from-card via-card/30 to-transparent pointer-events-none" }
                }
            }
            div { class: "p-4 space-y-2.5",
                div { class: "flex items-center gap-2 flex-wrap",
                    span { class: "inline-flex items-center gap-1.5 px-2.5 py-0.5 rounded-full text-[11px] font-bold border {status_badge_class}",
                        if props.space.status == RoomStatus::Open {
                            span { class: "w-1.5 h-1.5 rounded-full bg-red-500 animate-pulse" }
                        } else {
                            WavesIcon { class: "w-3 h-3".to_string() }
                        }
                        "{status_label}"
                    }
                    if props.listener_count > 0 {
                        span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-xs bg-muted/80 text-muted-foreground",
                            UsersIcon { class: "w-3.5 h-3.5".to_string() }
                            "{props.listener_count} in room"
                        }
                    }
                    if props.space.recording.is_some() {
                        span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-xs font-semibold bg-amber-500/15 text-amber-600 dark:text-amber-400",
                            span { class: "w-1.5 h-1.5 rounded-full bg-amber-500" }
                            "REC"
                        }
                    }
                }

                h1 {
                    class: "text-xl sm:text-2xl font-bold text-foreground leading-tight cursor-pointer select-none",
                    title: if props.space.summary.is_some() {
                        if *summary_expanded.read() {
                            "Tap to collapse description"
                        } else {
                            "Tap to expand description"
                        }
                    } else {
                        ""
                    },
                    onclick: move |_| {
                        if props.space.summary.is_some() {
                            let cur = *summary_expanded.peek();
                            summary_expanded.set(!cur);
                        }
                    },
                    "{props.space.room_name}"
                }

                div { class: "flex items-center justify-between gap-2 flex-wrap",
                    Link {
                        to: Route::AddressViewer { address: profile_route_id(&host_pubkey) },
                        onclick: move |_| nest_room_store::set_minimized(true),
                        class: "inline-flex items-center gap-2 hover:opacity-80 transition min-w-0",
                        UserAvatar {
                            picture: host_avatar,
                            name: host_name.clone(),
                            class: "w-6 h-6 rounded-full shrink-0".to_string(),
                            author_pubkey: Some(host_pubkey.clone()),
                        }
                        span { class: "text-xs font-medium text-foreground truncate", "Hosted by {host_name}" }
                        WotAuthorCue { author_pubkey: host_pubkey.clone() }
                    }

                    if !props.space.hashtags.is_empty() {
                        div { class: "flex flex-wrap gap-1",
                            for tag in props.space.hashtags.iter().take(5) {
                                span {
                                    key: "hdr-tag-{tag}",
                                    class: "px-2 py-0.5 rounded-full bg-muted/70 text-muted-foreground text-[11px]",
                                    "#{tag}"
                                }
                            }
                        }
                    }
                }

                if let Some(ref summary) = props.space.summary {
                    p {
                        class: if *summary_expanded.read() {
                            "text-sm text-muted-foreground whitespace-pre-wrap"
                        } else {
                            "text-sm text-muted-foreground line-clamp-2 cursor-pointer"
                        },
                        onclick: move |_| {
                            let cur = *summary_expanded.peek();
                            summary_expanded.set(!cur);
                        },
                        "{summary}"
                    }
                }
            }
        }
    }
}
