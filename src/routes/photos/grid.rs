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
use crate::hooks::{
    get_global_interaction, use_author_metadata, use_windowed_list_scoped, WindowConfig,
};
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

/// Row-based DOM windowing config for the contact-sheet photo grid.
/// Keeps at most 14 rows (~42–56 tiles) mounted while scrolling long photo feeds.
const PHOTO_GRID_WINDOW_CONFIG: WindowConfig = WindowConfig {
    activation_threshold: 16,
    max_rendered: 14,
    overscan: 4,
    estimated_item_height_px: 240.0,
    hysteresis_items: 2,
};

/// Match Tailwind's `md:` (768px) breakpoint: 3 columns on narrow viewports,
/// 4 columns on desktop.
#[cfg(any(test, all(feature = "web", target_arch = "wasm32")))]
fn grid_columns_for_width(width_px: f64) -> usize {
    if width_px >= 768.0 {
        4
    } else {
        3
    }
}

/// Tile index bounds `[start..end)` for virtual grid row `row_idx`.
fn grid_row_bounds(row_idx: usize, cols: usize, total: usize) -> std::ops::Range<usize> {
    let safe_cols = cols.max(1);
    let start = row_idx.saturating_mul(safe_cols).min(total);
    let end = start.saturating_add(safe_cols).min(total);
    start..end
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
    let grid_id = use_hook(|| format!("nb-photo-grid-{}", uuid::Uuid::new_v4()));
    #[cfg_attr(not(all(feature = "web", target_arch = "wasm32")), allow(unused_mut))]
    let mut cols = use_signal(|| {
        #[cfg(all(feature = "web", target_arch = "wasm32"))]
        {
            web_sys::window()
                .and_then(|w| w.inner_width().ok())
                .and_then(|v| v.as_f64())
                .map(grid_columns_for_width)
                .unwrap_or(4)
        }
        #[cfg(not(all(feature = "web", target_arch = "wasm32")))]
        {
            if cfg!(feature = "mobile_platform") {
                3usize
            } else {
                4usize
            }
        }
    });

    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        use std::cell::RefCell;
        use std::rc::Rc;
        use wasm_bindgen::{closure::Closure, JsCast};

        type MqlHandle = (
            web_sys::MediaQueryList,
            Closure<dyn FnMut(web_sys::Event)>,
        );
        let mql_handle: Rc<RefCell<Option<MqlHandle>>> = use_hook(|| Rc::new(RefCell::new(None)));
        let mql_for_effect = Rc::clone(&mql_handle);
        use_effect(move || {
            if mql_for_effect.borrow().is_some() {
                return;
            }
            if let Some(mql) = web_sys::window()
                .and_then(|w| w.match_media("(min-width: 768px)").ok().flatten())
            {
                let initial_cols = if mql.matches() { 4 } else { 3 };
                if *cols.peek() != initial_cols {
                    cols.set(initial_cols);
                }
                let mql_cb = mql.clone();
                let cb = Closure::<dyn FnMut(web_sys::Event)>::new(move |_evt: web_sys::Event| {
                    let next = if mql_cb.matches() { 4 } else { 3 };
                    if *cols.peek() != next {
                        cols.set(next);
                    }
                });
                let _ = mql.add_event_listener_with_callback("change", cb.as_ref().unchecked_ref());
                *mql_for_effect.borrow_mut() = Some((mql, cb));
            }
        });
        let mql_for_drop = Rc::clone(&mql_handle);
        use_drop(move || {
            if let Some((mql, cb)) = mql_for_drop.borrow_mut().take() {
                let _ =
                    mql.remove_event_listener_with_callback("change", cb.as_ref().unchecked_ref());
            }
        });
    }

    let total = posts.len();
    let cols_now = (*cols.read()).max(1);
    let row_count = total.div_ceil(cols_now);
    let head_key = posts.first().map(|p| format!("{cols_now}:{}", p.id));
    let grid_window = use_windowed_list_scoped(
        row_count,
        head_key,
        Some(grid_id.clone()),
        PHOTO_GRID_WINDOW_CONFIG,
    );
    let row_range = grid_window.range();
    let row_grid_class = if cols_now == 4 {
        "grid grid-cols-4 gap-1 sm:gap-1.5"
    } else {
        "grid grid-cols-3 gap-1 sm:gap-1.5"
    };
    let active_idx = *selected_index.read();

    rsx! {
        div {
            id: "{grid_id}",
            class: "flex flex-col gap-1 sm:gap-1.5",
            if grid_window.top_spacer_px > 0.0 {
                div {
                    aria_hidden: "true",
                    style: "height: {grid_window.top_spacer_px:.0}px;",
                }
            }
            for row_idx in row_range {
                {
                    let bounds = grid_row_bounds(row_idx, cols_now, total);
                    let row_posts = &posts[bounds.clone()];
                    let row_key = row_posts
                        .first()
                        .map(|p| format!("photo-row-{row_idx}-{}", p.id))
                        .unwrap_or_else(|| format!("photo-row-{row_idx}"));
                    rsx! {
                        div {
                            key: "{row_key}",
                            class: "nb-virtual-item {row_grid_class}",
                            "data-virtual-index": "{row_idx}",
                            for (offset, post) in row_posts.iter().enumerate() {
                                {
                                    let global_idx = bounds.start + offset;
                                    rsx! {
                                        PhotoGridTile {
                                            key: "{post.id}",
                                            post: post.clone(),
                                            show_wot_cue,
                                            on_select: move |_| {
                                                selected_index.set(Some(global_idx));
                                                modal_open.set(true);
                                            },
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if grid_window.bottom_spacer_px > 0.0 {
                div {
                    aria_hidden: "true",
                    style: "height: {grid_window.bottom_spacer_px:.0}px;",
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
    let first_opt = post.images.first();
    let meta = use_author_metadata(if first_opt.is_some() {
        post.author.clone()
    } else {
        String::new()
    });
    let Some(first) = first_opt else {
        return rsx! {};
    };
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_columns_and_row_bounds_handle_breakpoints_and_partial_rows() {
        assert_eq!(grid_columns_for_width(375.0), 3);
        assert_eq!(grid_columns_for_width(767.9), 3);
        assert_eq!(grid_columns_for_width(768.0), 4);
        assert_eq!(grid_columns_for_width(1440.0), 4);

        assert_eq!(grid_row_bounds(0, 4, 0), 0..0);
        assert_eq!(grid_row_bounds(0, 4, 10), 0..4);
        assert_eq!(grid_row_bounds(1, 4, 10), 4..8);
        assert_eq!(grid_row_bounds(2, 4, 10), 8..10);
        assert_eq!(grid_row_bounds(3, 4, 10), 10..10);
        assert_eq!(grid_row_bounds(0, 0, 5), 0..1);
    }
}
