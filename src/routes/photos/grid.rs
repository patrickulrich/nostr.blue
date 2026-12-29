//! Contact Sheet Grid view (`PhotoGrid` + `PhotoGridTile` + `MomentDetailModal`)
//! for `/photos` when `PhotosViewMode::Grid` is active.

use std::sync::Arc;

use dioxus::prelude::*;
use nostrblue_protocol::nip68::PhotoPost;
use nostrblue_ui::{Modal, ModalBody, ModalSize};

use crate::components::icons::{
    AlertTriangleIcon, ChevronLeftAltIcon, ChevronRightAltIcon, EyeOffIcon, HeartIcon, LayersIcon,
    MapPinIcon, MessageCircleIcon, StarFilledIcon,
};
use crate::components::{EncryptedMediaImage, MomentCard, ResilientImage, WotAuthorCue};
use crate::hooks::{get_global_interaction, use_author_metadata};
use crate::stores::close_friends_store::{CLOSE_FRIENDS_INTERACTIONS, CLOSE_FRIENDS_REVISION};
use crate::stores::entity_store::EntityStoreExt;
use crate::stores::social::wot_store;
use crate::utils::truncate_pubkey;

/// 3-column (mobile) / 4-column (desktop) Contact Sheet Grid skeleton.
#[component]
pub fn PhotoGridSkeleton() -> Element {
    rsx! {
        div { class: "grid grid-cols-3 md:grid-cols-4 gap-1 sm:gap-1.5 animate-pulse",
            for idx in 0..12 {
                div {
                    key: "{idx}",
                    class: "aspect-square rounded-sm bg-muted",
                }
            }
        }
    }
}

#[component]
pub fn PhotoGrid(
    posts: Vec<Arc<PhotoPost>>,
    #[props(default = false)] show_wot_cue: bool,
    on_open_comments: EventHandler<PhotoPost>,
    on_hashtag_click: EventHandler<String>,
    on_location_click: EventHandler<(String, Option<String>)>,
) -> Element {
    let mut selected_index = use_signal(|| Option::<usize>::None);
    let mut modal_open = use_signal(|| false);

    let total = posts.len();
    let active_idx = *selected_index.read();

    rsx! {
        div { class: "grid grid-cols-3 md:grid-cols-4 gap-1 sm:gap-1.5",
            for (idx, post) in posts.iter().enumerate() {
                PhotoGridTile {
                    key: "{post.id}",
                    post: post.clone(),
                    show_wot_cue,
                    on_select: move |_| {
                        selected_index.set(Some(idx));
                        modal_open.set(true);
                    },
                }
            }
        }

        if *modal_open.read()
            && let Some(idx) = active_idx
            && let Some(active_post) = posts.get(idx).cloned()
        {
            MomentDetailModal {
                open: modal_open,
                post: (*active_post).clone(),
                show_wot_cue,
                index: idx,
                total,
                on_prev: move |_| {
                    if idx > 0 {
                        selected_index.set(Some(idx - 1));
                    }
                },
                on_next: move |_| {
                    if idx + 1 < total {
                        selected_index.set(Some(idx + 1));
                    }
                },
                on_close: move |_| {
                    modal_open.set(false);
                    selected_index.set(None);
                },
                on_open_comments,
                on_hashtag_click,
                on_location_click,
            }
        }
    }
}

#[component]
fn PhotoGridTile(
    post: Arc<PhotoPost>,
    show_wot_cue: bool,
    on_select: EventHandler<()>,
) -> Element {
    let Some(first) = post.images.first() else {
        return rsx! {};
    };
    let meta = use_author_metadata(post.author.clone());
    let name = meta
        .read()
        .as_ref()
        .and_then(|m| m.display_name.clone().or_else(|| m.name.clone()))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| truncate_pubkey(&post.author));

    let (likes, comments) = if post.is_private {
        let _rev = *CLOSE_FRIENDS_REVISION.read();
        let bucket = CLOSE_FRIENDS_INTERACTIONS
            .resolve()
            .get_tracked(&post.id)
            .unwrap_or_default();
        (bucket.reactions.len(), bucket.comments.len())
    } else {
        get_global_interaction(&post.id)
            .map(|c| (c.likes, c.replies))
            .unwrap_or((0, 0))
    };

    let has_cw = post.content_warning.is_some();
    let has_follow_reports =
        !post.is_private && !wot_store::follow_reports_for_event(&post.id).is_empty();

    rsx! {
        button {
            r#type: "button",
            class: "relative aspect-square overflow-hidden bg-muted rounded-[3px] sm:rounded-md group focus:outline-hidden focus:ring-2 focus:ring-ring cursor-pointer text-left",
            onclick: move |_| on_select.call(()),
            if let Some(enc) = first.encryption.clone() {
                EncryptedMediaImage {
                    url: first.url.clone(),
                    mime: first.mime.clone(),
                    encryption: enc,
                    sha256: first.sha256.clone(),
                    plain_sha256: first.plain_sha256.clone(),
                    alt: first.alt.clone().unwrap_or_else(|| "Private photo".to_string()),
                    dim: first.dim,
                    blurhash: first.blurhash.clone(),
                    thumbhash: first.thumbhash.clone(),
                    container_class: "w-full h-full".to_string(),
                    class: if has_cw {
                        "w-full h-full object-cover blur-xl scale-110 transition-transform duration-300"
                    } else {
                        "w-full h-full object-cover group-hover:scale-[1.03] transition-transform duration-300"
                    },
                    reserve_aspect: false,
                }
            } else {
                ResilientImage {
                    url: first.url.clone(),
                    alt: first.alt.clone().unwrap_or_else(|| "Photo".to_string()),
                    dim: first.dim,
                    blurhash: first.blurhash.clone(),
                    thumbhash: first.thumbhash.clone(),
                    fallbacks: first.fallbacks.clone(),
                    sha256: first.sha256.clone(),
                    author_pubkey: Some(post.author.clone()),
                    container_class: "w-full h-full".to_string(),
                    class: if has_cw {
                        "w-full h-full object-cover blur-xl scale-110 transition-transform duration-300"
                    } else {
                        "w-full h-full object-cover group-hover:scale-[1.03] transition-transform duration-300"
                    },
                    reserve_aspect: false,
                }
            }

            // Sensitive badge overlay
            if has_cw {
                div { class: "absolute inset-0 flex items-center justify-center bg-black/35 text-white",
                    EyeOffIcon { class: "w-5 h-5".to_string() }
                }
            }

            // Top-left subtle follow-report warning badge
            if has_follow_reports {
                div {
                    class: "absolute top-1.5 left-1.5 w-5 h-5 rounded-full bg-destructive/90 text-destructive-foreground flex items-center justify-center shadow-sm pointer-events-none",
                    title: "Reported by someone you follow",
                    AlertTriangleIcon { class: "w-3 h-3".to_string() }
                }
            }

            // Top-right micro badges (multi-photo / Close Friends)
            div { class: "absolute top-1.5 right-1.5 flex items-center gap-1 pointer-events-none",
                if post.is_private {
                    span { class: "w-5 h-5 rounded-full bg-emerald-500 text-white flex items-center justify-center shadow-sm",
                        StarFilledIcon { class: "w-3 h-3".to_string() }
                    }
                }
                if post.images.len() > 1 {
                    span { class: "w-5 h-5 rounded-full bg-black/55 backdrop-blur-xs text-white flex items-center justify-center",
                        LayersIcon { class: "w-3 h-3".to_string() }
                    }
                }
            }

            // Bottom-left subtle location pin indicator
            if post.location.is_some() {
                div { class: "absolute bottom-1.5 left-1.5 w-5 h-5 rounded-full bg-black/45 backdrop-blur-xs text-white flex items-center justify-center sm:group-hover:opacity-0 transition pointer-events-none",
                    MapPinIcon { class: "w-3 h-3".to_string() }
                }
            }

            // Desktop hover scrim with author + engagement counts
            div { class: "hidden sm:flex absolute inset-0 bg-gradient-to-t from-black/75 via-black/15 to-transparent opacity-0 group-hover:opacity-100 transition-opacity duration-200 flex-col justify-end p-2.5 text-white",
                div { class: "flex items-center gap-1 min-w-0",
                    p { class: "text-xs font-semibold truncate", "{name}" }
                    if show_wot_cue && !post.is_private {
                        WotAuthorCue { author_pubkey: post.author.clone() }
                    }
                }
                if let Some(loc) = post.location.as_ref() {
                    p { class: "text-[11px] text-white/80 truncate inline-flex items-center gap-0.5",
                        MapPinIcon { class: "w-2.5 h-2.5 shrink-0".to_string() }
                        span { class: "truncate", "{loc}" }
                    }
                }
                if likes > 0 || comments > 0 {
                    div { class: "flex items-center gap-2.5 mt-1 text-[11px] font-medium tabular-nums",
                        if likes > 0 {
                            span { class: "inline-flex items-center gap-1",
                                HeartIcon { class: "w-3 h-3".to_string(), filled: true }
                                "{likes}"
                            }
                        }
                        if comments > 0 {
                            span { class: "inline-flex items-center gap-1",
                                MessageCircleIcon { class: "w-3 h-3".to_string(), filled: false }
                                "{comments}"
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn MomentDetailModal(
    open: Signal<bool>,
    post: PhotoPost,
    #[props(default = false)] show_wot_cue: bool,
    index: usize,
    total: usize,
    on_prev: EventHandler<()>,
    on_next: EventHandler<()>,
    on_close: EventHandler<()>,
    on_open_comments: EventHandler<PhotoPost>,
    on_hashtag_click: EventHandler<String>,
    on_location_click: EventHandler<(String, Option<String>)>,
) -> Element {
    rsx! {
        Modal {
            open,
            on_close,
            title: Some(format!("Moment {} of {}", index + 1, total)),
            size: Some(ModalSize::Xl),
            ModalBody {
                div {
                    class: "space-y-3 outline-hidden",
                    tabindex: "0",
                    onkeydown: move |e: KeyboardEvent| {
                        match e.key() {
                            Key::ArrowLeft if index > 0 => {
                                e.prevent_default();
                                on_prev.call(());
                            }
                            Key::ArrowRight if index + 1 < total => {
                                e.prevent_default();
                                on_next.call(());
                            }
                            _ => {}
                        }
                    },
                    if total > 1 {
                        div { class: "flex items-center justify-between gap-2",
                            button {
                                r#type: "button",
                                disabled: index == 0,
                                class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-full bg-muted hover:bg-accent disabled:opacity-35 text-xs font-medium transition cursor-pointer",
                                onclick: move |_| on_prev.call(()),
                                ChevronLeftAltIcon { class: "w-3.5 h-3.5".to_string() }
                                "Previous"
                            }
                            button {
                                r#type: "button",
                                disabled: index + 1 >= total,
                                class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-full bg-muted hover:bg-accent disabled:opacity-35 text-xs font-medium transition cursor-pointer",
                                onclick: move |_| on_next.call(()),
                                "Next"
                                ChevronRightAltIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                    }
                    for post in std::iter::once(post) {
                        MomentCard {
                            key: "{post.id}",
                            post,
                            is_detail_view: false,
                            show_wot_cue,
                            on_open_comments: move |p| {
                                on_close.call(());
                                on_open_comments.call(p);
                            },
                            on_hashtag_click: move |tag| {
                                on_close.call(());
                                on_hashtag_click.call(tag);
                            },
                            on_location_click: move |loc| {
                                on_close.call(());
                                on_location_click.call(loc);
                            },
                        }
                    }
                }
            }
        }
    }
}
