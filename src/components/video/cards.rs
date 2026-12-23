//! Shared discovery cards and NIP-51 Kind 30005 Save-to-List modal for `/videos`,
//! `/videos/verts` handoffs, `VideoListViewer`, and `/profile` Media → Verts.
//!
//! Design System invariants:
//! - Crisp SVG icons from `crates/icons` (zero raw emoji / Unicode chrome)
//! - `ResilientImage` with BlurHash/ThumbHash placeholders + `SensitiveGuard`
//! - Hover-only `<video>` previews strictly for progressive non-HLS URLs (zero
//!   idle `<video preload="metadata">` elements and zero mount-time `document::eval`)
//! - `ActionMenuTrigger` / `ActionMenuPanel` + `Modal` from `crates/ui`
//! - Full WoT micro-cue (`WotAuthorCue`) and follow-report banner (`NoteFollowReportBanner`)

use crate::components::action_menu::MENU_ITEM_CLASS;
use crate::components::icons::{
    BookmarkIcon, CheckIcon, CommentIcon, CopyIcon, ExternalLinkIcon, EyeOffIcon, FilmIcon,
    FlagIcon, HeartIcon, ListIcon, PlayIcon, PlusIcon, ShareIcon, SpinnerIcon, VideoIcon,
    ZapOutlineIcon,
};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::{
    ActionMenuPanel, ActionMenuTrigger, Modal, NoteFollowReportBanner, ReportModal, ResilientImage,
    SensitiveGuard, ShareModal, ShareTarget, UserAvatar, WotAuthorCue,
};
use crate::hooks::{get_global_interaction, use_author_metadata, UseGlobalInteraction};
use crate::platform::clipboard::copy_to_clipboard;
use crate::routes::Route;
use crate::stores::social::live_store;
use crate::stores::video_store::{
    add_video_to_curation_set, create_video_curation_set, fetch_user_video_lists,
    video_identity_key, watch_fraction, VideoCurationSet,
};
use crate::stores::{bookmarks, nostr_client};
use crate::utils::format::{format_relative_time_or, format_sats_compact, truncate_pubkey};
use crate::utils::nips::nip19_urls::video_route_id;
use crate::utils::video_kinds::{parse_video_event, PlaybackPreference};
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use nostr_sdk::prelude::Event;

/// Skeleton card matching the exact `aspect-video` / `aspect-[9/16]` card geometry.
#[component]
pub fn VideoGridSkeleton(#[props(default = false)] tall: bool) -> Element {
    rsx! {
        div { class: "animate-pulse space-y-2.5",
            div {
                class: if tall {
                    "aspect-[9/16] rounded-xl bg-muted"
                } else {
                    "aspect-video rounded-xl bg-muted"
                },
            }
            div { class: "flex gap-2.5",
                if !tall {
                    div { class: "w-8 h-8 rounded-full bg-muted shrink-0" }
                }
                div { class: "flex-1 space-y-1.5",
                    div { class: "h-4 bg-muted rounded w-5/6" }
                    div { class: "h-3 bg-muted rounded w-1/2" }
                }
            }
        }
    }
}

/// Modal to add a video event to an existing NIP-51 Kind 30005 Video List or
/// create a new one on the fly.
#[component]
pub fn SaveToVideoListModal(event: Event, on_close: EventHandler<()>) -> Element {
    let toast = consume_toast();
    let open = use_signal(|| true);
    let mut lists: Signal<Vec<VideoCurationSet>> = use_signal(Vec::new);
    let mut loading = use_signal(|| true);
    let mut saving_id: Signal<Option<String>> = use_signal(|| None);
    let mut new_title = use_signal(String::new);
    let mut creating = use_signal(|| false);

    use_effect(move || {
        spawn(async move {
            let fetched = fetch_user_video_lists().await;
            lists.set(fetched);
            loading.set(false);
        });
    });

    let video_coord = video_identity_key(&event);
    let video_id_hex = event.id.to_hex();
    let has_signer = *nostr_client::HAS_SIGNER.read();

    rsx! {
        Modal {
            open,
            size: ModalSize::Sm,
            on_close: move |_| on_close.call(()),
            div { class: "p-5 space-y-4",
                div { class: "flex items-center gap-2",
                    FilmIcon { class: "w-5 h-5 text-primary".to_string() }
                    DialogTitle { class: "text-base font-semibold".to_string(), "Save to Video List" }
                }
                if !has_signer {
                    p { class: "text-sm text-muted-foreground",
                        "Sign in to save videos to your Nostr video lists."
                    }
                } else {
                    if *loading.read() {
                        div { class: "flex items-center justify-center py-6 gap-2 text-sm text-muted-foreground",
                            SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                            span { "Loading your lists..." }
                        }
                    } else if lists.read().is_empty() {
                        p { class: "text-sm text-muted-foreground py-2",
                            "You don't have any video lists yet. Create one below."
                        }
                    } else {
                        div { class: "max-h-56 overflow-y-auto scrollbar-styled divide-y divide-border/60 rounded-xl border border-border/70",
                            for set in lists.read().iter() {
                                {
                                    let already_saved = set.video_coords.contains(&video_coord)
                                        || set.video_event_ids.contains(&video_id_hex);
                                    let set_event = set.event.clone();
                                    let set_id = set.identifier.clone();
                                    let set_title = set.title.clone();
                                    let count = set.total_items();
                                    let is_saving = saving_id.read().as_deref() == Some(set_id.as_str());
                                    let video_ev = event.clone();
                                    rsx! {
                                        button {
                                            key: "{set.naddr}",
                                            r#type: "button",
                                            disabled: already_saved || is_saving,
                                            class: "w-full px-3.5 py-2.5 flex items-center justify-between gap-2 text-left hover:bg-accent transition disabled:opacity-60 cursor-pointer",
                                            onclick: move |_| {
                                                let list_ev = set_event.clone();
                                                let vid_ev = video_ev.clone();
                                                let id_copy = set_id.clone();
                                                let title_copy = set_title.clone();
                                                saving_id.set(Some(id_copy));
                                                spawn(async move {
                                                    match add_video_to_curation_set(&list_ev, &vid_ev).await {
                                                        Ok(()) => {
                                                            toast.success(
                                                                format!("Saved to {title_copy}"),
                                                                ToastOptions::new(),
                                                            );
                                                            let refreshed = fetch_user_video_lists().await;
                                                            lists.set(refreshed);
                                                        }
                                                        Err(e) => {
                                                            toast.error(e, ToastOptions::new());
                                                        }
                                                    }
                                                    saving_id.set(None);
                                                });
                                            },
                                            div { class: "min-w-0",
                                                p { class: "text-sm font-medium truncate", "{set.title}" }
                                                p { class: "text-xs text-muted-foreground", "{count} videos" }
                                            }
                                            if is_saving {
                                                SpinnerIcon { class: "w-4 h-4 animate-spin shrink-0".to_string() }
                                            } else if already_saved {
                                                CheckIcon { class: "w-4 h-4 text-emerald-500 shrink-0".to_string() }
                                            } else {
                                                PlusIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Inline create-new list form
                    div { class: "pt-2 border-t border-border/70 space-y-2",
                        label { class: "text-xs font-medium text-muted-foreground", "New video list" }
                        div { class: "flex items-center gap-2",
                            input {
                                r#type: "text",
                                class: "flex-1 px-3 py-2 rounded-lg bg-muted/60 border border-border text-sm focus:outline-none focus:ring-2 focus:ring-primary/40",
                                placeholder: "Watch Later, Favorite Talks...",
                                value: "{new_title}",
                                oninput: move |e| new_title.set(e.value()),
                            }
                            button {
                                r#type: "button",
                                disabled: *creating.read() || new_title.read().trim().is_empty(),
                                class: "px-3.5 py-2 rounded-lg bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition disabled:opacity-50 cursor-pointer shrink-0",
                                onclick: {
                                    let video_ev = event.clone();
                                    move |_| {
                                        let title = new_title.read().trim().to_string();
                                        if title.is_empty() {
                                            return;
                                        }
                                        let vid = video_ev.clone();
                                        creating.set(true);
                                        spawn(async move {
                                            match create_video_curation_set(title.clone(), None, Some(&vid)).await {
                                                Ok(_) => {
                                                    toast.success(
                                                        format!("Created \"{title}\" and saved video"),
                                                        ToastOptions::new(),
                                                    );
                                                    new_title.set(String::new());
                                                    let refreshed = fetch_user_video_lists().await;
                                                    lists.set(refreshed);
                                                }
                                                Err(e) => {
                                                    toast.error(e, ToastOptions::new());
                                                }
                                            }
                                            creating.set(false);
                                        });
                                    }
                                },
                                if *creating.read() {
                                    SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                                } else {
                                    span { "Create" }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Shared YouTube-style landscape video discovery card (`16:9`).
#[component]
pub fn LandscapeVideoCard(
    event: Event,
    #[props(default = false)] featured: bool,
    #[props(default = false)] show_wot_cue: bool,
) -> Element {
    let toast = consume_toast();
    let parsed = parse_video_event(&event, PlaybackPreference::Adaptive);
    let author_pk = event.pubkey.to_hex();
    let author_metadata = use_author_metadata(author_pk.clone());
    let mut is_hovering = use_signal(|| false);
    let mut menu_open = use_signal(|| false);
    let mut show_share = use_signal(|| false);
    let mut show_report = use_signal(|| false);
    let mut show_save_list = use_signal(|| false);

    let event_id_hex = event.id.to_hex();
    let identity_key = video_identity_key(&event);
    let route_id = video_route_id(&event, &[]);
    let counts = get_global_interaction(&event_id_hex);
    let host_live = live_store::live_stream_for_host_tracked(&author_pk);
    let progress = watch_fraction(&identity_key);
    let is_bookmarked = bookmarks::is_bookmarked(&identity_key)
        || bookmarks::is_bookmarked(&event_id_hex);
    let has_signer = *nostr_client::HAS_SIGNER.read();

    let display_name = author_metadata
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&author_pk));
    let avatar_url = author_metadata
        .read()
        .as_ref()
        .and_then(|m| m.picture.clone());
    let title = parsed.display_title();
    let has_captions = !parsed.captions.direct.is_empty() || !parsed.captions.pending.is_empty();

    // Only mount a hover `<video>` for progressive (non-HLS) URLs; HLS cards keep poster + smooth zoom.
    let hover_progressive_url = parsed
        .playback_candidates
        .iter()
        .find(|c| !c.is_hls)
        .map(|c| c.url.clone());

    let bookmark_ref = identity_key.clone();
    let copy_addr = route_id.clone();
    let mute_event_id = event_id_hex.clone();
    let blob_hashes: Vec<String> = parsed.sha256.clone().into_iter().collect();

    rsx! {
        article {
            class: "group relative flex flex-col",
            "data-event-id": "{event_id_hex}",
            onmouseenter: move |_| is_hovering.set(true),
            onmouseleave: move |_| is_hovering.set(false),
            UseGlobalInteraction { event_id: event_id_hex.clone() }
            NoteFollowReportBanner { event_id: event_id_hex.clone() }

            SensitiveGuard {
                reason: parsed.content_warning.clone(),
                Link {
                    to: Route::AddressViewer { address: route_id.clone() },
                    class: "block",
                    div { class: "relative aspect-video bg-muted rounded-xl overflow-hidden mb-2.5",
                        if *is_hovering.read() && hover_progressive_url.is_some() {
                            video {
                                class: "w-full h-full object-cover",
                                src: "{hover_progressive_url.as_deref().unwrap_or_default()}",
                                poster: "{parsed.thumbnail.as_deref().unwrap_or_default()}",
                                autoplay: true,
                                muted: true,
                                r#loop: true,
                                playsinline: true,
                            }
                        } else if let Some(ref thumb) = parsed.thumbnail {
                            ResilientImage {
                                url: thumb.clone(),
                                alt: title.clone(),
                                container_class: "w-full h-full".to_string(),
                                class: "w-full h-full object-cover group-hover:scale-[1.03] transition-transform duration-300".to_string(),
                                blurhash: parsed.blurhash.clone(),
                                thumbhash: parsed.thumbhash.clone(),
                                author_pubkey: Some(author_pk.clone()),
                                reserve_aspect: false,
                            }
                        } else {
                            div { class: "w-full h-full flex items-center justify-center bg-gradient-to-br from-muted to-accent/50",
                                PlayIcon { class: "w-11 h-11 text-muted-foreground/70".to_string() }
                            }
                        }

                        // Badges: CC (top-left) and duration (bottom-right)
                        if has_captions {
                            span { class: "absolute top-2 left-2 px-1.5 py-0.5 rounded bg-black/75 text-white text-[10px] font-semibold tracking-wide",
                                "CC"
                            }
                        }
                        if let Some(ref duration) = parsed.formatted_duration {
                            span { class: "absolute bottom-2 right-2 bg-black/80 text-white text-[11px] font-medium px-1.5 py-0.5 rounded tabular-nums",
                                "{duration}"
                            }
                        }

                        // Watched progress bar
                        if let Some(frac) = progress {
                            div { class: "absolute inset-x-0 bottom-0 h-1 bg-white/25",
                                div {
                                    class: "h-full bg-red-500",
                                    style: format!("width: {:.1}%;", frac * 100.0),
                                }
                            }
                        }
                    }
                }
            }

            // Footer metadata + 3-dot ActionMenu
            div { class: "flex gap-2.5 items-start",
                Link {
                    to: if let Some(ref live) = host_live {
                        Route::AddressViewer { address: live.naddr.clone() }
                    } else {
                        Route::AddressViewer {
                            address: crate::utils::nips::nip19_urls::profile_route_id(&author_pk),
                        }
                    },
                    class: "relative shrink-0 mt-0.5",
                    title: if host_live.is_some() {
                        format!("{display_name} is live now")
                    } else {
                        display_name.clone()
                    },
                    div {
                        class: if host_live.is_some() {
                            "rounded-full p-[2px] ring-2 ring-red-500"
                        } else {
                            ""
                        },
                        UserAvatar {
                            picture: avatar_url,
                            name: display_name.clone(),
                            class: "w-8 h-8 rounded-full".to_string(),
                            author_pubkey: Some(author_pk.clone()),
                        }
                    }
                    if host_live.is_some() {
                        span { class: "absolute -bottom-1 left-1/2 -translate-x-1/2 px-1 rounded bg-red-600 text-[8px] font-bold uppercase text-white leading-tight",
                            "LIVE"
                        }
                    }
                }
                div { class: "min-w-0 flex-1",
                    Link {
                        to: Route::AddressViewer { address: route_id.clone() },
                        class: "block",
                        h3 {
                            class: if featured {
                                "font-semibold text-base line-clamp-2 leading-snug group-hover:text-primary transition-colors"
                            } else {
                                "font-semibold text-sm line-clamp-2 leading-snug group-hover:text-primary transition-colors"
                            },
                            "{title}"
                        }
                    }
                    div { class: "flex items-center gap-1 mt-1 text-xs text-muted-foreground min-w-0",
                        Link {
                            to: Route::AddressViewer {
                                address: crate::utils::nips::nip19_urls::profile_route_id(&author_pk),
                            },
                            class: "truncate hover:text-foreground transition-colors",
                            "{display_name}"
                        }
                        if show_wot_cue {
                            WotAuthorCue { author_pubkey: author_pk.clone() }
                        }
                    }
                    div { class: "flex items-center flex-wrap gap-x-2 gap-y-0.5 text-xs text-muted-foreground mt-0.5",
                        span { {format_relative_time_or(parsed.published_at, "just now")} }
                        if let Some(ref c) = counts {
                            if c.likes > 0 {
                                span { class: "inline-flex items-center gap-0.5 tabular-nums",
                                    HeartIcon { class: "w-3 h-3".to_string(), filled: false }
                                    "{c.likes}"
                                }
                            }
                            if c.replies > 0 {
                                span { class: "inline-flex items-center gap-0.5 tabular-nums",
                                    CommentIcon { class: "w-3 h-3".to_string() }
                                    "{c.replies}"
                                }
                            }
                            if c.zap_amount_sats > 0 {
                                span { class: "inline-flex items-center gap-0.5 tabular-nums text-amber-600 dark:text-amber-400",
                                    ZapOutlineIcon { class: "w-3 h-3".to_string() }
                                    "{format_sats_compact(c.zap_amount_sats)}"
                                }
                            }
                        }
                    }
                }
                div { class: "relative shrink-0",
                    ActionMenuTrigger {
                        label: "Video actions".to_string(),
                        is_open: menu_open,
                        class: Some("p-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer".to_string()),
                        icon_class: "w-4 h-4".to_string(),
                    }
                    if *menu_open.read() {
                        ActionMenuPanel {
                            label: "Video actions".to_string(),
                            is_open: menu_open,
                            class: Some("absolute right-0 mt-1.5 w-52 bg-background border border-border rounded-xl shadow-xl z-50 py-1 text-sm".to_string()),
                            if has_signer {
                                button {
                                    r#type: "button",
                                    role: "menuitem",
                                    class: "{MENU_ITEM_CLASS}",
                                    onclick: move |_| {
                                        menu_open.set(false);
                                        let target = bookmark_ref.clone();
                                        let currently = is_bookmarked;
                                        spawn(async move {
                                            let res = if currently {
                                                bookmarks::unbookmark_event(target).await
                                            } else {
                                                bookmarks::bookmark_event(target).await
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
                                    },
                                    BookmarkIcon { class: "w-4 h-4".to_string(), filled: is_bookmarked }
                                    span { if is_bookmarked { "Remove Bookmark" } else { "Bookmark" } }
                                }
                                button {
                                    r#type: "button",
                                    role: "menuitem",
                                    class: "{MENU_ITEM_CLASS}",
                                    onclick: move |_| {
                                        menu_open.set(false);
                                        show_save_list.set(true);
                                    },
                                    ListIcon { class: "w-4 h-4".to_string() }
                                    span { "Save to Video List" }
                                }
                            }
                            button {
                                r#type: "button",
                                role: "menuitem",
                                class: "{MENU_ITEM_CLASS}",
                                onclick: move |_| {
                                    menu_open.set(false);
                                    let uri = format!("nostr:{copy_addr}");
                                    spawn(async move {
                                        if copy_to_clipboard(&uri).await.is_ok() {
                                            toast.success("Copied Nostr link".to_string(), ToastOptions::new());
                                        }
                                    });
                                },
                                CopyIcon { class: "w-4 h-4".to_string() }
                                span { "Copy Nostr Link" }
                            }
                            button {
                                r#type: "button",
                                role: "menuitem",
                                class: "{MENU_ITEM_CLASS}",
                                onclick: move |_| {
                                    menu_open.set(false);
                                    show_share.set(true);
                                },
                                ShareIcon { class: "w-4 h-4".to_string() }
                                span { "Share" }
                            }
                            if has_signer {
                                div { class: "my-1 border-t border-border/60" }
                                button {
                                    r#type: "button",
                                    role: "menuitem",
                                    class: "{MENU_ITEM_CLASS}",
                                    onclick: move |_| {
                                        menu_open.set(false);
                                        let eid = mute_event_id.clone();
                                        spawn(async move {
                                            match nostr_client::mute_post(eid).await {
                                                Ok(()) => toast.success("Muted video".to_string(), ToastOptions::new()),
                                                Err(e) => toast.error(e, ToastOptions::new()),
                                            }
                                        });
                                    },
                                    EyeOffIcon { class: "w-4 h-4".to_string() }
                                    span { "Mute Video" }
                                }
                                button {
                                    r#type: "button",
                                    role: "menuitem",
                                    class: "{MENU_ITEM_CLASS} text-destructive",
                                    onclick: move |_| {
                                        menu_open.set(false);
                                        show_report.set(true);
                                    },
                                    FlagIcon { class: "w-4 h-4".to_string() }
                                    span { "Report" }
                                }
                            }
                        }
                    }
                }
            }

            if *show_share.read() {
                ShareModal {
                    target: ShareTarget::event(&event, None),
                    on_close: move |_| show_share.set(false),
                }
            }
            if *show_report.read() {
                ReportModal {
                    event_id: event_id_hex.clone(),
                    author_pubkey: author_pk.clone(),
                    blob_hashes: blob_hashes.clone(),
                    on_close: move |_| show_report.set(false),
                }
            }
            if *show_save_list.read() {
                SaveToVideoListModal {
                    event: event.clone(),
                    on_close: move |_| show_save_list.set(false),
                }
            }
        }
    }
}

/// Shared `9:16` Shorts / Verts grid card reused across `/videos` Shorts strip,
/// `/videos` Shorts tab, `VideoListViewer`, and `/profile` Media → Verts.
#[component]
pub fn VertsGridCard(
    event: Event,
    #[props(default = false)] show_wot_cue: bool,
    #[props(default = true)] show_author: bool,
    /// Optional 0ms playlist handoff callback (when set, clicking the card invokes
    /// `on_open` to launch `/videos/verts` with the surrounding playlist instead
    /// of navigating to a standalone permalink).
    #[props(default)]
    on_open: Option<EventHandler<()>>,
) -> Element {
    let toast = consume_toast();
    let parsed = parse_video_event(&event, PlaybackPreference::ShortLoop);
    let author_pk = event.pubkey.to_hex();
    let author_metadata = use_author_metadata(author_pk.clone());
    let mut is_hovering = use_signal(|| false);
    let mut menu_open = use_signal(|| false);
    let mut show_share = use_signal(|| false);
    let mut show_report = use_signal(|| false);
    let mut show_save_list = use_signal(|| false);

    let event_id_hex = event.id.to_hex();
    let identity_key = video_identity_key(&event);
    let route_id = video_route_id(&event, &[]);
    let counts = get_global_interaction(&event_id_hex);
    let is_bookmarked = bookmarks::is_bookmarked(&identity_key)
        || bookmarks::is_bookmarked(&event_id_hex);
    let has_signer = *nostr_client::HAS_SIGNER.read();

    let display_name = author_metadata
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&author_pk));
    let title = parsed.display_title();
    let hover_progressive_url = parsed
        .playback_candidates
        .iter()
        .find(|c| !c.is_hls)
        .map(|c| c.url.clone());
    let bookmark_ref = identity_key.clone();
    let blob_hashes: Vec<String> = parsed.sha256.clone().into_iter().collect();
    let nav = navigator();

    let card_visual = rsx! {
        div { class: "relative aspect-[9/16] bg-muted rounded-xl overflow-hidden mb-2",
            if *is_hovering.read() && hover_progressive_url.is_some() {
                video {
                    class: "w-full h-full object-cover",
                    src: "{hover_progressive_url.as_deref().unwrap_or_default()}",
                    poster: "{parsed.thumbnail.as_deref().unwrap_or_default()}",
                    autoplay: true,
                    muted: true,
                    r#loop: true,
                    playsinline: true,
                }
            } else if let Some(ref thumb) = parsed.thumbnail {
                ResilientImage {
                    url: thumb.clone(),
                    alt: title.clone(),
                    container_class: "w-full h-full".to_string(),
                    class: "w-full h-full object-cover group-hover:scale-[1.03] transition-transform duration-300".to_string(),
                    blurhash: parsed.blurhash.clone(),
                    thumbhash: parsed.thumbhash.clone(),
                    author_pubkey: Some(author_pk.clone()),
                    reserve_aspect: false,
                }
            } else {
                div { class: "w-full h-full flex items-center justify-center bg-gradient-to-b from-muted to-accent/50",
                    VideoIcon { class: "w-9 h-9 text-muted-foreground/70".to_string() }
                }
            }

            // Bottom subtle legibility scrim + counts + duration
            div { class: "absolute inset-x-0 bottom-0 h-16 bg-gradient-to-t from-black/75 via-black/30 to-transparent pointer-events-none" }
            div { class: "absolute bottom-2 inset-x-2 flex items-center justify-between gap-1 text-[11px] text-white font-medium",
                div { class: "flex items-center gap-2 min-w-0",
                    if let Some(ref c) = counts {
                        if c.likes > 0 {
                            span { class: "inline-flex items-center gap-0.5 tabular-nums",
                                HeartIcon { class: "w-3 h-3".to_string(), filled: false }
                                "{c.likes}"
                            }
                        }
                        if c.zap_amount_sats > 0 {
                            span { class: "inline-flex items-center gap-0.5 tabular-nums text-amber-300",
                                ZapOutlineIcon { class: "w-3 h-3".to_string() }
                                "{format_sats_compact(c.zap_amount_sats)}"
                            }
                        }
                    }
                }
                if let Some(ref dur) = parsed.formatted_duration {
                    span { class: "px-1.5 py-0.5 rounded bg-black/70 text-[10px] tabular-nums shrink-0",
                        "{dur}"
                    }
                }
            }
        }
    };

    rsx! {
        article {
            class: "group relative flex flex-col",
            "data-event-id": "{event_id_hex}",
            onmouseenter: move |_| is_hovering.set(true),
            onmouseleave: move |_| is_hovering.set(false),
            UseGlobalInteraction { event_id: event_id_hex.clone() }
            NoteFollowReportBanner { event_id: event_id_hex.clone() }

            SensitiveGuard {
                reason: parsed.content_warning.clone(),
                if let Some(open_cb) = on_open {
                    div {
                        class: "cursor-pointer",
                        role: "button",
                        tabindex: "0",
                        onclick: move |_| open_cb.call(()),
                        onkeydown: move |e: KeyboardEvent| {
                            if e.key() == Key::Enter {
                                open_cb.call(());
                            }
                        },
                        {card_visual}
                    }
                } else {
                    Link {
                        to: Route::AddressViewer { address: route_id.clone() },
                        class: "block",
                        {card_visual}
                    }
                }
            }

            div { class: "flex items-start justify-between gap-1",
                div { class: "min-w-0 flex-1",
                    if let Some(open_cb) = on_open {
                        button {
                            r#type: "button",
                            class: "text-left w-full cursor-pointer",
                            onclick: move |_| open_cb.call(()),
                            p { class: "text-xs sm:text-sm font-medium line-clamp-2 leading-snug group-hover:text-primary transition-colors",
                                "{title}"
                            }
                        }
                    } else {
                        Link {
                            to: Route::AddressViewer { address: route_id.clone() },
                            class: "block",
                            p { class: "text-xs sm:text-sm font-medium line-clamp-2 leading-snug group-hover:text-primary transition-colors",
                                "{title}"
                            }
                        }
                    }
                    if show_author {
                        div { class: "flex items-center gap-1 mt-0.5 text-xs text-muted-foreground min-w-0",
                            span { class: "truncate", "{display_name}" }
                            if show_wot_cue {
                                WotAuthorCue { author_pubkey: author_pk.clone() }
                            }
                        }
                    }
                }
                div { class: "relative shrink-0",
                    ActionMenuTrigger {
                        label: "Short actions".to_string(),
                        is_open: menu_open,
                        class: Some("p-1 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer".to_string()),
                        icon_class: "w-3.5 h-3.5".to_string(),
                    }
                    if *menu_open.read() {
                        ActionMenuPanel {
                            label: "Short actions".to_string(),
                            is_open: menu_open,
                            class: Some("absolute right-0 mt-1 w-48 bg-background border border-border rounded-xl shadow-xl z-50 py-1 text-sm".to_string()),
                            button {
                                r#type: "button",
                                role: "menuitem",
                                class: "{MENU_ITEM_CLASS}",
                                onclick: {
                                    let target_addr = route_id.clone();
                                    move |_| {
                                        menu_open.set(false);
                                        nav.push(Route::AddressViewer { address: target_addr.clone() });
                                    }
                                },
                                ExternalLinkIcon { class: "w-4 h-4".to_string() }
                                span { "Open Permalink" }
                            }
                            if has_signer {
                                button {
                                    r#type: "button",
                                    role: "menuitem",
                                    class: "{MENU_ITEM_CLASS}",
                                    onclick: move |_| {
                                        menu_open.set(false);
                                        let target = bookmark_ref.clone();
                                        let currently = is_bookmarked;
                                        spawn(async move {
                                            let res = if currently {
                                                bookmarks::unbookmark_event(target).await
                                            } else {
                                                bookmarks::bookmark_event(target).await
                                            };
                                            match res {
                                                Ok(()) => toast.success(
                                                    if currently {
                                                        "Removed bookmark".to_string()
                                                    } else {
                                                        "Bookmarked short".to_string()
                                                    },
                                                    ToastOptions::new(),
                                                ),
                                                Err(e) => toast.error(e, ToastOptions::new()),
                                            }
                                        });
                                    },
                                    BookmarkIcon { class: "w-4 h-4".to_string(), filled: is_bookmarked }
                                    span { if is_bookmarked { "Remove Bookmark" } else { "Bookmark" } }
                                }
                                button {
                                    r#type: "button",
                                    role: "menuitem",
                                    class: "{MENU_ITEM_CLASS}",
                                    onclick: move |_| {
                                        menu_open.set(false);
                                        show_save_list.set(true);
                                    },
                                    ListIcon { class: "w-4 h-4".to_string() }
                                    span { "Save to Video List" }
                                }
                            }
                            button {
                                r#type: "button",
                                role: "menuitem",
                                class: "{MENU_ITEM_CLASS}",
                                onclick: move |_| {
                                    menu_open.set(false);
                                    show_share.set(true);
                                },
                                ShareIcon { class: "w-4 h-4".to_string() }
                                span { "Share" }
                            }
                            if has_signer {
                                button {
                                    r#type: "button",
                                    role: "menuitem",
                                    class: "{MENU_ITEM_CLASS} text-destructive",
                                    onclick: move |_| {
                                        menu_open.set(false);
                                        show_report.set(true);
                                    },
                                    FlagIcon { class: "w-4 h-4".to_string() }
                                    span { "Report" }
                                }
                            }
                        }
                    }
                }
            }

            if *show_share.read() {
                ShareModal {
                    target: ShareTarget::event(&event, None),
                    on_close: move |_| show_share.set(false),
                }
            }
            if *show_report.read() {
                ReportModal {
                    event_id: event_id_hex.clone(),
                    author_pubkey: author_pk.clone(),
                    blob_hashes: blob_hashes.clone(),
                    on_close: move |_| show_report.set(false),
                }
            }
            if *show_save_list.read() {
                SaveToVideoListModal {
                    event: event.clone(),
                    on_close: move |_| show_save_list.set(false),
                }
            }
        }
    }
}
