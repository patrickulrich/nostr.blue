//! Video detail viewer: routes vertical videos (`22` / `34236`) to
//! [`VertsPlayer`] in Mode C (`ShortDetailView`, anchor pinned at index 0 with
//! desktop 2-pane layout open by default) and horizontal videos (`21` / `34235`)
//! to [`LandscapePlayer`].

mod landscape_player;
mod loaders;
mod verts_player;

#[allow(unused_imports)]
pub(crate) use loaders::FeedType;
pub(crate) use verts_player::VertsPlayer;

use crate::components::icons::{
    AlertTriangleIcon, ArrowLeftIcon, EyeOffIcon, RefreshIcon, SpinnerIcon, VideoIcon,
};
use crate::hooks::{use_viewer_event, ViewerEventRef};
use crate::stores::{event_cache, nostr_client};
use crate::utils::video_kinds::is_vertical_video;
use dioxus::prelude::*;
use landscape_player::LandscapePlayer;
use loaders::parse_video_id_and_feed;

#[component]
pub fn VideoViewer(video_id: String) -> Element {
    let nav = navigator();
    let (clean_video_id, _legacy_feed) = parse_video_id_and_feed(&video_id);
    let target = if clean_video_id.is_empty() {
        None
    } else if clean_video_id.starts_with("naddr1") || clean_video_id.contains(':') {
        Some(ViewerEventRef::Naddr(clean_video_id.clone()))
    } else {
        Some(ViewerEventRef::EventId(clean_video_id.clone()))
    };
    let video_res = use_viewer_event(target, None);
    let event_opt = video_res.event.read().clone();
    let mut revealed_blocked = use_signal(|| false);

    let go_back = move |_| {
        if nav.can_go_back() {
            nav.go_back();
        } else {
            nav.push(crate::route_paths::videos());
        }
    };

    if !*nostr_client::CLIENT_INITIALIZED.read()
        || (*video_res.loading.read() && event_opt.is_none())
    {
        return rsx! {
            div { class: "min-h-screen bg-background flex flex-col",
                div { class: "sticky top-0 z-20 h-[52px] px-3 sm:px-5 flex items-center gap-3 border-b border-border/70 bg-background/85 backdrop-blur-md",
                    button {
                        r#type: "button",
                        aria_label: "Back",
                        class: "p-2 rounded-full hover:bg-accent transition cursor-pointer",
                        onclick: go_back,
                        ArrowLeftIcon { class: "w-5 h-5".to_string() }
                    }
                    span { class: "text-sm font-semibold", "Video" }
                }
                div { class: "flex-1 flex flex-col items-center justify-center gap-3 text-muted-foreground p-6",
                    SpinnerIcon { class: "w-7 h-7 animate-spin text-primary".to_string() }
                    p { class: "text-sm", "Loading video..." }
                }
            }
        };
    }

    if let Some(err) = video_res.error.read().as_ref() {
        return rsx! {
            div { class: "min-h-screen bg-background flex items-center justify-center p-6",
                div { class: "max-w-sm text-center space-y-4",
                    div { class: "w-14 h-14 mx-auto rounded-full bg-destructive/10 flex items-center justify-center text-destructive",
                        AlertTriangleIcon { class: "w-7 h-7".to_string() }
                    }
                    h2 { class: "text-xl font-bold", "Unable to load video" }
                    p { class: "text-sm text-muted-foreground", "{err}" }
                    div { class: "flex items-center justify-center gap-3 pt-1",
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-2 px-4 py-2 rounded-full bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition cursor-pointer",
                            onclick: move |_| video_res.refresh.call(()),
                            RefreshIcon { class: "w-4 h-4".to_string() }
                            span { "Retry" }
                        }
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-2 px-4 py-2 rounded-full border border-border hover:bg-accent text-sm font-medium transition cursor-pointer",
                            onclick: go_back,
                            ArrowLeftIcon { class: "w-4 h-4".to_string() }
                            span { "Back" }
                        }
                    }
                }
            }
        };
    }

    let Some(event) = event_opt else {
        return rsx! {
            div { class: "min-h-screen bg-background flex items-center justify-center p-6",
                div { class: "max-w-sm text-center space-y-4",
                    div { class: "w-14 h-14 mx-auto rounded-full bg-muted flex items-center justify-center text-muted-foreground",
                        VideoIcon { class: "w-7 h-7".to_string() }
                    }
                    h2 { class: "text-xl font-bold", "Video not found" }
                    p { class: "text-sm text-muted-foreground",
                        "This video may have been deleted or lives on relays not currently connected."
                    }
                    div { class: "flex items-center justify-center gap-3 pt-1",
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-2 px-4 py-2 rounded-full bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition cursor-pointer",
                            onclick: move |_| video_res.refresh.call(()),
                            RefreshIcon { class: "w-4 h-4".to_string() }
                            span { "Retry" }
                        }
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-2 px-4 py-2 rounded-full border border-border hover:bg-accent text-sm font-medium transition cursor-pointer",
                            onclick: go_back,
                            ArrowLeftIcon { class: "w-4 h-4".to_string() }
                            span { "Back to Videos" }
                        }
                    }
                }
            }
        };
    };

    // Explicit NIP-09 Deleted state
    if event_cache::is_event_deleted_tracked(&event.id, &event.pubkey) {
        return rsx! {
            div { class: "min-h-screen bg-background flex items-center justify-center p-6",
                div { class: "max-w-sm text-center space-y-4",
                    div { class: "w-14 h-14 mx-auto rounded-full bg-muted flex items-center justify-center text-muted-foreground",
                        VideoIcon { class: "w-7 h-7".to_string() }
                    }
                    h2 { class: "text-xl font-bold", "Video deleted" }
                    p { class: "text-sm text-muted-foreground", "The author removed this video." }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-2 px-4 py-2 rounded-full border border-border hover:bg-accent text-sm font-medium transition cursor-pointer",
                        onclick: go_back,
                        ArrowLeftIcon { class: "w-4 h-4".to_string() }
                        span { "Back" }
                    }
                }
            }
        };
    }

    // Explicit Blocked Author guard (with one-click reveal override)
    nostr_client::ensure_mute_list_hydrated();
    let author_pk = event.pubkey.to_hex();
    let is_blocked = crate::stores::video_store::is_author_blocked_tracked(&author_pk);
    if is_blocked && !*revealed_blocked.read() {
        return rsx! {
            div { class: "min-h-screen bg-background flex items-center justify-center p-6",
                div { class: "max-w-sm text-center space-y-4",
                    div { class: "w-14 h-14 mx-auto rounded-full bg-muted flex items-center justify-center text-muted-foreground",
                        EyeOffIcon { class: "w-7 h-7".to_string() }
                    }
                    h2 { class: "text-xl font-bold", "Video from blocked account" }
                    p { class: "text-sm text-muted-foreground",
                        "You have blocked this creator. Reveal if you still want to view this video."
                    }
                    div { class: "flex items-center justify-center gap-3 pt-1",
                        button {
                            r#type: "button",
                            class: "px-4 py-2 rounded-full bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition cursor-pointer",
                            onclick: move |_| revealed_blocked.set(true),
                            "View anyway"
                        }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 rounded-full border border-border hover:bg-accent text-sm font-medium transition cursor-pointer",
                            onclick: go_back,
                            "Back"
                        }
                    }
                }
            }
        };
    }

    if is_vertical_video(event.kind.as_u16()) {
        rsx! {
            for event in std::iter::once(event) {
                VertsPlayer {
                    key: "short-{event.id}",
                    single_event: Some(event),
                    open_panel_by_default_on_desktop: true,
                    fallback_back_route: Some(crate::route_paths::videos().into()),
                }
            }
        }
    } else {
        rsx! {
            for event in std::iter::once(event) {
                LandscapePlayer { key: "land-{event.id}", event }
            }
        }
    }
}
