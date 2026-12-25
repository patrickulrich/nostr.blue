//! NIP-51 Kind 30005 Video Curation Set viewer.
//!
//! Renders a curated video playlist with cover metadata, creator attribution,
//! one-click "Play All in Verts" playlist handoff, and a responsive video grid.

use super::ViewerShell;
use crate::components::icons::{FilmIcon, PlayIcon, SpinnerIcon, VideoIcon};
use crate::components::{ResilientImage, UserAvatar};
use crate::hooks::{use_author_metadata, use_stale_guard, use_viewer_event, ViewerEventRef};
use crate::routes::Route;
use crate::stores::video_store::{
    fetch_video_curation_set_events, parse_video_curation_set, set_verts_playlist_handoff,
    VideoCurationSet, VertsPlaylistHandoff, VertsSessionSource,
};
use crate::utils::list_encryption;
use crate::utils::nips::nip19_urls::video_route_id;
use crate::utils::truncate_pubkey;
use crate::utils::video_kinds::{is_vertical_video, parse_video_event, PlaybackPreference};
use dioxus::prelude::*;
use nostr::event::Event;

#[component]
pub fn VideoListViewer(naddr: String) -> Element {
    let list_res = use_viewer_event(Some(ViewerEventRef::Naddr(naddr.clone())), None);
    let ev_opt = list_res.event.read().clone();
    let author_hex = ev_opt
        .as_ref()
        .map(|ev| ev.pubkey.to_hex())
        .unwrap_or_default();
    let author_meta = use_author_metadata(author_hex.clone());
    let author_name = author_meta
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| {
            if author_hex.is_empty() {
                "Unknown".to_string()
            } else {
                truncate_pubkey(&author_hex)
            }
        });
    let author_picture = author_meta
        .read()
        .as_ref()
        .and_then(|m| m.picture.clone());

    let mut parsed_set: Signal<Option<VideoCurationSet>> = use_signal(|| None);
    let mut videos: Signal<Vec<Event>> = use_signal(Vec::new);
    let mut loading_videos = use_signal(|| false);
    let stale = use_stale_guard();

    let ev_id_key = ev_opt.as_ref().map(|e| e.id.to_hex()).unwrap_or_default();
    let ev_for_effect = ev_opt.clone();
    use_effect(use_reactive(&ev_id_key, move |_| {
        let Some(ev) = ev_for_effect.clone() else {
            parsed_set.set(None);
            videos.set(Vec::new());
            loading_videos.set(false);
            return;
        };
        let token = stale.bump();
        loading_videos.set(true);
        spawn(async move {
            let private_tags = list_encryption::decrypt_private_tags(&ev)
                .await
                .unwrap_or_default();
            if stale.is_stale(token) {
                return;
            }
            let set = parse_video_curation_set(&ev, &private_tags);
            parsed_set.set(Some(set.clone()));
            let resolved = fetch_video_curation_set_events(&set).await;
            if stale.is_stale(token) {
                return;
            }
            videos.set(resolved);
            loading_videos.set(false);
        });
    }));

    let header_title = parsed_set
        .read()
        .as_ref()
        .map(|s| s.title.clone())
        .unwrap_or_else(|| "Video List".to_string());
    let nav = navigator();

    let content = ev_opt.map(|_| {
        let set_snapshot = parsed_set.read().clone();
        let all_videos = videos.read().clone();
        let is_loading = *loading_videos.read();
        let verts_only: Vec<Event> = all_videos
            .iter()
            .filter(|e| is_vertical_video(e.kind.as_u16()))
            .cloned()
            .collect();
        let play_pool = if !verts_only.is_empty() {
            verts_only
        } else {
            all_videos.clone()
        };
        let set_title = set_snapshot
            .as_ref()
            .map(|s| s.title.clone())
            .unwrap_or_else(|| "Video List".to_string());
        let set_desc = set_snapshot.as_ref().and_then(|s| s.description.clone());
        let set_coords = set_snapshot
            .as_ref()
            .map(|s| s.video_coords.clone())
            .unwrap_or_default();
        let set_ids = set_snapshot
            .as_ref()
            .map(|s| s.video_event_ids.clone())
            .unwrap_or_default();
        let naddr_for_play = naddr.clone();
        let back_naddr = naddr.clone();

        rsx! {
            div { class: "max-w-[1440px] mx-auto px-4 py-6 space-y-6",
                div { class: "flex flex-col sm:flex-row sm:items-end justify-between gap-4 pb-5 border-b border-border",
                    div { class: "space-y-2 min-w-0",
                        div { class: "inline-flex items-center gap-1.5 text-xs font-medium text-muted-foreground",
                            FilmIcon { class: "w-3.5 h-3.5".to_string() }
                            span { "Video List" }
                            if let Some(ref s) = set_snapshot {
                                span { "· {s.total_items()} saved" }
                            }
                        }
                        h1 { class: "text-2xl sm:text-3xl font-bold tracking-tight truncate", "{set_title}" }
                        if let Some(desc) = set_desc {
                            p { class: "text-sm text-muted-foreground max-w-2xl", "{desc}" }
                        }
                        if !author_hex.is_empty() {
                            Link {
                                to: Route::AddressViewer { address: author_hex.clone() },
                                class: "inline-flex items-center gap-2 pt-1 text-sm text-muted-foreground hover:text-foreground transition",
                                UserAvatar {
                                    picture: author_picture.clone(),
                                    name: author_name.clone(),
                                    class: "w-6 h-6 rounded-full".to_string(),
                                    author_pubkey: Some(author_hex.clone()),
                                }
                                span { class: "font-medium", "{author_name}" }
                            }
                        }
                    }
                    if !play_pool.is_empty() {
                        button {
                            r#type: "button",
                            class: "inline-flex items-center justify-center gap-2 px-5 py-2.5 rounded-full bg-primary text-primary-foreground hover:bg-primary/90 text-sm font-medium transition shrink-0 cursor-pointer",
                            onclick: {
                                let play_pool = play_pool.clone();
                                let set_title = set_title.clone();
                                let set_coords = set_coords.clone();
                                let set_ids = set_ids.clone();
                                let naddr_for_play = naddr_for_play.clone();
                                let back_naddr = back_naddr.clone();
                                move |_| {
                                    set_verts_playlist_handoff(VertsPlaylistHandoff {
                                        source: VertsSessionSource::VideoList {
                                            naddr: naddr_for_play.clone(),
                                            title: set_title.clone(),
                                            coords: set_coords.clone(),
                                            event_ids: set_ids.clone(),
                                        },
                                        events: play_pool.clone(),
                                        initial_index: 0,
                                        has_more: false,
                                        oldest_timestamp: None,
                                        back_route: Some(Route::AddressViewer {
                                            address: back_naddr.clone(),
                                        }),
                                    });
                                    nav.push(Route::VideosVerts {});
                                }
                            },
                            PlayIcon { class: "w-4 h-4".to_string() }
                            span { "Play All in Verts" }
                        }
                    }
                }

                if is_loading && all_videos.is_empty() {
                    div { class: "flex items-center justify-center py-16 text-muted-foreground gap-2",
                        SpinnerIcon { class: "w-5 h-5 animate-spin".to_string() }
                        span { class: "text-sm", "Loading videos..." }
                    }
                } else if all_videos.is_empty() {
                    div { class: "flex flex-col items-center justify-center py-16 text-center space-y-2",
                        VideoIcon { class: "w-10 h-10 text-muted-foreground/60".to_string() }
                        p { class: "font-medium text-foreground", "No playable videos resolved yet" }
                        p { class: "text-sm text-muted-foreground", "Items in this list may be on unreachable relays or awaiting sync." }
                    }
                } else {
                    div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4 gap-4",
                        for ev in all_videos.iter() {
                            {
                                let parsed = parse_video_event(ev, PlaybackPreference::Adaptive);
                                let title = parsed.display_title();
                                let route_id = video_route_id(ev, &[]);
                                let duration = parsed.formatted_duration.clone();
                                let is_vert = is_vertical_video(ev.kind.as_u16());
                                let thumb = parsed.thumbnail.clone();
                                rsx! {
                                    Link {
                                        key: "{ev.id}",
                                        to: Route::AddressViewer { address: route_id },
                                        class: "group block rounded-xl overflow-hidden bg-card border border-border/60 hover:border-border transition",
                                        div { class: "relative aspect-video bg-muted overflow-hidden",
                                            if let Some(poster) = thumb {
                                                ResilientImage {
                                                    url: poster,
                                                    alt: title.clone(),
                                                    class: "w-full h-full object-cover group-hover:scale-[1.03] transition-transform duration-300".to_string(),
                                                    container_class: "w-full h-full".to_string(),
                                                    blurhash: parsed.blurhash.clone(),
                                                    thumbhash: parsed.thumbhash.clone(),
                                                    author_pubkey: Some(ev.pubkey.to_hex()),
                                                    reserve_aspect: false,
                                                }
                                            } else {
                                                div { class: "w-full h-full flex items-center justify-center text-muted-foreground",
                                                    VideoIcon { class: "w-8 h-8".to_string() }
                                                }
                                            }
                                            if is_vert {
                                                span { class: "absolute top-2 left-2 px-1.5 py-0.5 rounded bg-black/70 text-white text-[10px] font-semibold uppercase tracking-wide",
                                                    "Short"
                                                }
                                            }
                                            if let Some(dur) = duration {
                                                span { class: "absolute bottom-2 right-2 px-1.5 py-0.5 rounded bg-black/80 text-white text-xs font-medium tabular-nums",
                                                    "{dur}"
                                                }
                                            }
                                        }
                                        div { class: "p-3",
                                            h3 { class: "text-sm font-medium line-clamp-2 group-hover:text-primary transition-colors",
                                                "{title}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    });

    rsx! {
        ViewerShell {
            title: header_title,
            what: "video list".to_string(),
            max_width: "max-w-[1440px]",
            loading: list_res.loading,
            error: list_res.error,
            on_retry: Some(list_res.refresh),
            content,
        }
    }
}
