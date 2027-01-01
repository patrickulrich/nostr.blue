//! Vertical SVG interaction rail for `/videos/verts` (Like, Comments, Repost,
//! Zap, Bookmark, Pin to Board, Share, Details).
//!
//! Renders either overlaid on the bottom-right of the video on mobile (`< 1024px`)
//! or docked cleanly beside the theatre stage on desktop (`desktop_beside = true`)
//! so zero video content is occluded on wide viewports.

use super::super::loaders::format_count;
use crate::components::icons::{
    BookmarkIcon, HeartIcon, MessageCircleIcon, MoreHorizontalIcon, Repeat2Icon, ShareIcon,
    ZapIcon,
};
use crate::components::PinSaveButton;
use crate::stores::video_store::VideoInteractionSummary;
use crate::utils::format::format_sats_compact;
use crate::utils::video_kinds::ParsedVideo;
use dioxus::prelude::*;
use std::rc::Rc;

#[derive(Props, Clone, PartialEq)]
pub(crate) struct VertsActionRailProps {
    pub interaction: VideoInteractionSummary,
    pub displayed_comments: usize,
    pub has_signer: bool,
    pub can_zap: bool,
    pub is_bookmarked: bool,
    pub active_identity: String,
    pub active_id_hex: String,
    pub parsed: Rc<ParsedVideo>,
    #[props(default = false)]
    pub desktop_beside: bool,
    pub on_like: EventHandler<()>,
    pub on_open_comments: EventHandler<()>,
    pub on_repost: EventHandler<()>,
    pub on_open_zap: EventHandler<()>,
    pub on_toggle_bookmark: EventHandler<()>,
    pub on_open_share: EventHandler<()>,
    pub on_open_details: EventHandler<()>,
}

#[component]
pub(crate) fn VertsActionRail(props: VertsActionRailProps) -> Element {
    let interaction_snap = props.interaction;
    let base_btn_bg = if props.desktop_beside {
        "bg-white/10 hover:bg-white/20 border border-white/10 text-white"
    } else {
        "bg-black/45 hover:bg-white/20 text-white"
    };
    let rail_class = if props.desktop_beside {
        "flex flex-col items-center gap-3.5 shrink-0 pointer-events-auto"
    } else {
        "flex flex-col items-center gap-2.5 sm:gap-3.5 shrink-0 pointer-events-auto max-h-[62dvh] overflow-y-auto scrollbar-hide"
    };

    rsx! {
        div {
            class: rail_class,
            "data-verts-no-swipe": "",
            onclick: move |e| e.stop_propagation(),
            // Like / Unlike
            button {
                r#type: "button",
                aria_label: if interaction_snap.user_liked { "Unlike" } else { "Like" },
                aria_pressed: interaction_snap.user_liked,
                title: if interaction_snap.user_liked { "Unlike · L" } else { "Like · L" },
                class: "flex flex-col items-center gap-0.5 group cursor-pointer",
                onclick: move |_| props.on_like.call(()),
                div {
                    class: if interaction_snap.user_liked {
                        "w-11 h-11 rounded-full bg-red-500/25 text-red-500 flex items-center justify-center backdrop-blur-md transition"
                    } else {
                        format!("w-11 h-11 rounded-full {base_btn_bg} flex items-center justify-center backdrop-blur-md transition")
                    },
                    HeartIcon { class: "w-5 h-5".to_string(), filled: interaction_snap.user_liked }
                }
                if interaction_snap.likes > 0 {
                    span { class: "text-[11px] font-semibold tabular-nums drop-shadow",
                        "{format_count(interaction_snap.likes)}"
                    }
                }
            }
            // Comments
            button {
                r#type: "button",
                aria_label: "Comments",
                title: "Comments · C",
                class: "flex flex-col items-center gap-0.5 cursor-pointer",
                onclick: move |_| props.on_open_comments.call(()),
                div { class: format!("w-11 h-11 rounded-full {base_btn_bg} flex items-center justify-center backdrop-blur-md transition"),
                    MessageCircleIcon { class: "w-5 h-5".to_string(), filled: false }
                }
                if props.displayed_comments > 0 {
                    span { class: "text-[11px] font-semibold tabular-nums drop-shadow",
                        "{format_count(props.displayed_comments)}"
                    }
                }
            }
            // Repost / Unrepost (Kind 16)
            button {
                r#type: "button",
                aria_label: if interaction_snap.user_reposted { "Remove repost" } else { "Repost" },
                aria_pressed: interaction_snap.user_reposted,
                title: if interaction_snap.user_reposted { "Remove repost · R" } else { "Repost · R" },
                class: "flex flex-col items-center gap-0.5 cursor-pointer",
                onclick: move |_| props.on_repost.call(()),
                div {
                    class: if interaction_snap.user_reposted {
                        "w-11 h-11 rounded-full bg-emerald-500/25 text-emerald-400 flex items-center justify-center backdrop-blur-md transition"
                    } else {
                        format!("w-11 h-11 rounded-full {base_btn_bg} flex items-center justify-center backdrop-blur-md transition")
                    },
                    Repeat2Icon { class: "w-5 h-5".to_string() }
                }
                if interaction_snap.reposts > 0 {
                    span { class: "text-[11px] font-semibold tabular-nums drop-shadow",
                        "{format_count(interaction_snap.reposts)}"
                    }
                }
            }
            // Zap
            if props.can_zap {
                button {
                    r#type: "button",
                    aria_label: "Zap",
                    title: "Zap · Z",
                    class: "flex flex-col items-center gap-0.5 cursor-pointer",
                    onclick: move |_| props.on_open_zap.call(()),
                    div {
                        class: if interaction_snap.user_zapped {
                            "w-11 h-11 rounded-full bg-amber-500/25 text-amber-400 flex items-center justify-center backdrop-blur-md transition"
                        } else {
                            format!("w-11 h-11 rounded-full {base_btn_bg} hover:bg-amber-500/25 hover:text-amber-400 flex items-center justify-center backdrop-blur-md transition")
                        },
                        ZapIcon { class: "w-5 h-5".to_string(), filled: interaction_snap.user_zapped }
                    }
                    if interaction_snap.zap_sats > 0 {
                        span { class: "text-[11px] font-semibold text-amber-300 tabular-nums drop-shadow",
                            "{format_sats_compact(interaction_snap.zap_sats)}"
                        }
                    }
                }
            }
            // Bookmark & Pin to Board
            if props.has_signer {
                button {
                    r#type: "button",
                    aria_label: if props.is_bookmarked { "Remove bookmark" } else { "Bookmark" },
                    aria_pressed: props.is_bookmarked,
                    title: "Bookmark · B",
                    class: "flex flex-col items-center gap-0.5 cursor-pointer",
                    onclick: move |_| props.on_toggle_bookmark.call(()),
                    div {
                        class: if props.is_bookmarked {
                            "w-11 h-11 rounded-full bg-primary/30 text-primary flex items-center justify-center backdrop-blur-md transition"
                        } else {
                            format!("w-11 h-11 rounded-full {base_btn_bg} flex items-center justify-center backdrop-blur-md transition")
                        },
                        BookmarkIcon { class: "w-5 h-5".to_string(), filled: props.is_bookmarked }
                    }
                }
                if !props.active_identity.is_empty() {
                    {
                        let pin_ref = if props.active_identity.contains(':') {
                            crate::stores::pin_boards_store::PinReference::Coordinate {
                                address: props.active_identity.clone(),
                                relay_hint: None,
                            }
                        } else {
                            crate::stores::pin_boards_store::PinReference::Event {
                                id: props.active_id_hex.clone(),
                                relay_hint: None,
                            }
                        };
                        rsx! {
                            PinSaveButton {
                                content_type: crate::stores::pin_boards_store::PinContentType::Video,
                                reference: pin_ref,
                                title: props.parsed.title.clone(),
                                image: props.parsed.thumbnail.clone(),
                                label: Some("Save to Board".to_string()),
                                icon_only: true,
                                class: Some(format!("w-11 h-11 rounded-full {base_btn_bg} flex items-center justify-center backdrop-blur-md transition cursor-pointer")),
                            }
                        }
                    }
                }
            }
            // Share
            button {
                r#type: "button",
                aria_label: "Share",
                title: "Share · S",
                class: "flex flex-col items-center gap-0.5 cursor-pointer",
                onclick: move |_| props.on_open_share.call(()),
                div { class: format!("w-11 h-11 rounded-full {base_btn_bg} flex items-center justify-center backdrop-blur-md transition"),
                    ShareIcon { class: "w-5 h-5".to_string() }
                }
            }
            // More / Details
            button {
                r#type: "button",
                aria_label: "Details & more actions",
                title: "Details",
                class: "flex flex-col items-center gap-0.5 cursor-pointer",
                onclick: move |_| props.on_open_details.call(()),
                div { class: format!("w-11 h-11 rounded-full {base_btn_bg} flex items-center justify-center backdrop-blur-md transition"),
                    MoreHorizontalIcon { class: "w-5 h-5".to_string(), filled: false }
                }
            }
        }
    }
}
