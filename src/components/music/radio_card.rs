use crate::components::icons;
use crate::routes::Route;
use crate::stores::music_player::{self, MusicPlayerStateStoreExt, MusicTrack, MUSIC_PLAYER};
use crate::utils::radio::{select_best_stream, RadioStation};
use dioxus::prelude::*;
use std::sync::Arc;

#[derive(Props, Clone, PartialEq)]
pub struct RadioCardProps {
    pub station: RadioStation,
    /// Show compact layout (for grids)
    #[props(default = false)]
    pub compact: bool,
    /// Optional station list for Next/Prev surfing in the global player
    #[props(default)]
    pub queue: Option<Arc<Vec<RadioStation>>>,
    /// Optional chart rank badge (`#1`, `#2`, ...)
    #[props(default)]
    pub rank: Option<u32>,
    /// Optional live observed track label (from `StationRankingEntry`)
    #[props(default)]
    pub live_track_label: Option<String>,
}

/// Heart toggle button (Kind 30078 radio favorites).
#[component]
fn FavoriteHeart(station: RadioStation) -> Element {
    let has_signer = *crate::stores::nostr_client::HAS_SIGNER.read();
    let is_fav = crate::stores::audio::radio_favorites::is_favorite(&station.coordinate);
    rsx! {
        button {
            r#type: "button",
            class: if is_fav {
                "p-2 bg-black/55 hover:bg-black/75 rounded-full transition text-red-500 disabled:opacity-50 disabled:cursor-not-allowed"
            } else {
                "p-2 bg-black/55 hover:bg-black/75 rounded-full transition text-white disabled:opacity-50 disabled:cursor-not-allowed"
            },
            disabled: !has_signer,
            title: if has_signer { "Toggle favorite" } else { "Sign in to favorite stations" },
            onclick: move |e| {
                e.stop_propagation();
                let station = station.clone();
                spawn(async move {
                    if let Err(err) =
                        crate::stores::audio::radio_favorites::toggle_favorite(&station).await
                    {
                        log::warn!("Failed to toggle station favorite: {err}");
                    }
                });
            },
            crate::components::icons::HeartIcon {
                class: "w-4 h-4".to_string(),
                filled: is_fav,
            }
        }
    }
}

/// Radio station card component for displaying an internet radio station
#[component]
pub fn RadioCard(props: RadioCardProps) -> Element {
    let station = props.station.clone();
    let station_id = station.coordinate.clone();
    let station_id_for_memo = station_id.clone();
    let is_playing = use_memo(move || {
        let store = MUSIC_PLAYER.resolve();
        let current = store.current_track().cloned();
        if let Some(ref cur) = current {
            cur.id == station_id_for_memo && store.is_playing().cloned()
        } else {
            false
        }
    });
    let queue_for_play = props.queue.clone();
    let handle_play = {
        let station = station.clone();
        let station_id_clone = station_id.clone();
        move |e: Event<MouseData>| {
            e.stop_propagation();
            let player_state = MUSIC_PLAYER.read();
            if let Some(ref current) = player_state.current_track
                && current.id == station_id_clone
                && player_state.is_playing
            {
                drop(player_state);
                music_player::toggle_play();
                return;
            }
            drop(player_state);
            if let Some(ref q) = queue_for_play {
                music_player::play_radio_station_in_queue(&station, q.as_slice(), None);
            } else {
                music_player::play_radio_station(&station, None);
            }
        }
    };
    let thumbnail_url = station
        .thumbnail
        .clone()
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| nostrblue_protocol::identicon::shapes_data_url(&station.coordinate));
    let primary_genre = station.genres.first().cloned();
    let stream_info = select_best_stream(&station.streams).map(|s| {
        let format = s.format.display_name();
        if let Some(bitrate) = s.bitrate() {
            format!("{} {}kbps", format, bitrate)
        } else {
            format.to_string()
        }
    });
    let naddr = crate::utils::audio::radio::station_share_naddr(&station, &station.coordinate);
    if props.compact {
        rsx! {
            div { class: "group relative bg-card rounded-xl overflow-hidden border border-border hover:border-blue-500/45 transition shadow-xs",
                div { class: "relative aspect-square bg-muted",
                    img {
                        src: "{thumbnail_url}",
                        alt: "{station.name}",
                        class: "w-full h-full object-cover",
                        loading: "lazy",
                        referrerpolicy: "no-referrer",
                    }
                    if *is_playing.read() {
                        div { class: "absolute top-2 left-2 z-20 inline-flex items-center gap-1 px-1.5 py-0.5 rounded-full text-[10px] font-bold uppercase bg-red-500/95 text-white shadow-xs",
                            span { class: "w-1.5 h-1.5 rounded-full bg-white animate-pulse" }
                            "LIVE"
                        }
                    } else if let Some(rank_num) = props.rank {
                        div { class: "absolute top-2 left-2 z-20 px-2 py-0.5 rounded-full text-[11px] font-bold tabular-nums bg-black/70 text-white backdrop-blur-xs",
                            "#{rank_num}"
                        }
                    }
                    button {
                        r#type: "button",
                        class: "absolute inset-0 z-10 flex items-center justify-center bg-black/35 opacity-100 sm:opacity-0 sm:group-hover:opacity-100 pointer-coarse:opacity-100 transition",
                        title: if *is_playing.read() { "Pause station" } else { "Play station" },
                        onclick: handle_play.clone(),
                        div { class: "w-11 h-11 rounded-full bg-gradient-to-r from-blue-500 to-blue-600 flex items-center justify-center text-white shadow-lg",
                            if *is_playing.read() {
                                icons::PauseIcon { class: "w-5 h-5" }
                            } else {
                                icons::PlayIcon { class: "w-5 h-5" }
                            }
                        }
                    }
                    div { class: "absolute top-2 right-2 z-20",
                        FavoriteHeart { station: station.clone() }
                    }
                }
                div { class: "p-3 relative z-10 pointer-events-none",
                    h3 { class: "font-medium text-sm truncate",
                        if *is_playing.read() {
                            span { class: "text-blue-600 dark:text-blue-400", "{station.name}" }
                        } else {
                            "{station.name}"
                        }
                    }
                    if let Some(ref live_track) = props.live_track_label
                        && !live_track.trim().is_empty()
                    {
                        div { class: "flex items-center gap-1 text-[11px] text-blue-600 dark:text-blue-400 truncate mt-0.5",
                            icons::MusicIcon { class: "w-3 h-3 shrink-0" }
                            span { class: "truncate", "{live_track}" }
                        }
                    }
                    div { class: "flex items-center gap-2 mt-1 flex-wrap",
                        if let Some(location) = station.display_location() {
                            span { class: "inline-flex items-center gap-0.5 text-[10px] text-muted-foreground",
                                icons::MapPinIcon { class: "w-3 h-3 opacity-60" }
                                "{location}"
                            }
                        }
                        if let Some(genre) = &primary_genre {
                            span { class: "inline-block px-2 py-0.5 text-[10px] bg-muted rounded-full text-muted-foreground",
                                "{genre}"
                            }
                        }
                    }
                    if let Some(info) = &stream_info {
                        div { class: "text-[10px] text-muted-foreground mt-1", "{info}" }
                    }
                }
                Link {
                    to: Route::RadioStation {
                        naddr: naddr.clone(),
                    },
                    class: "absolute inset-0 z-0",
                }
            }
        }
    } else {
        rsx! {
            div { class: "flex items-center gap-3 p-3 hover:bg-muted/50 rounded-xl transition group",
                div { class: "relative shrink-0",
                    img {
                        src: "{thumbnail_url}",
                        alt: "{station.name}",
                        class: "w-14 h-14 rounded-lg object-cover",
                        loading: "lazy",
                        referrerpolicy: "no-referrer",
                    }
                    if *is_playing.read() {
                        div { class: "absolute -top-1 -right-1 inline-flex items-center gap-0.5 px-1 py-0.5 rounded-full text-[8px] font-bold uppercase bg-red-500 text-white",
                            span { class: "w-1 h-1 rounded-full bg-white animate-pulse" }
                            "LIVE"
                        }
                    }
                    button {
                        r#type: "button",
                        class: "absolute inset-0 flex items-center justify-center bg-black/40 opacity-100 sm:opacity-0 sm:group-hover:opacity-100 pointer-coarse:opacity-100 transition rounded-lg text-white",
                        onclick: handle_play.clone(),
                        if *is_playing.read() {
                            icons::PauseIcon { class: "w-5 h-5" }
                        } else {
                            icons::PlayIcon { class: "w-5 h-5" }
                        }
                    }
                }
                div { class: "flex-1 min-w-0",
                    Link {
                        to: Route::RadioStation {
                            naddr: naddr.clone(),
                        },
                        class: "block",
                        onclick: move |e: Event<MouseData>| e.stop_propagation(),
                        div { class: "font-medium text-sm truncate hover:underline",
                            if *is_playing.read() {
                                span { class: "text-blue-600 dark:text-blue-400", "{station.name}" }
                            } else {
                                "{station.name}"
                            }
                        }
                    }
                    div { class: "text-xs text-muted-foreground truncate",
                        if let Some(location) = station.location.as_ref().or(station.country_code.as_ref()) {
                            span { "{location}" }
                            if primary_genre.is_some() {
                                span { " · " }
                            }
                        }
                        if let Some(genre) = &primary_genre {
                            span { "{genre}" }
                        }
                    }
                    if let Some(info) = &stream_info {
                        div { class: "text-xs text-muted-foreground", "{info}" }
                    }
                }
                div { class: "flex items-center gap-1 shrink-0 opacity-100 sm:opacity-0 sm:group-hover:opacity-100 pointer-coarse:opacity-100 transition",
                    FavoriteHeart { station: station.clone() }
                    button {
                        r#type: "button",
                        class: "p-2 hover:bg-muted rounded-full transition text-amber-500",
                        title: "Zap this station",
                        onclick: {
                            let zap_station = station.clone();
                            move |e: Event<MouseData>| {
                                e.stop_propagation();
                                let track: MusicTrack = zap_station.clone().into();
                                music_player::show_zap_dialog_for_track(Some(track));
                            }
                        },
                        icons::ZapIcon { class: "w-4 h-4" }
                    }
                }
            }
        }
    }
}

/// Skeleton loader for radio station card
#[component]
pub fn RadioCardSkeleton() -> Element {
    rsx! {
        div { class: "bg-card rounded-xl overflow-hidden border border-border animate-pulse",
            div { class: "aspect-square bg-muted" }
            div { class: "p-3 space-y-2",
                div { class: "h-4 bg-muted rounded w-3/4" }
                div { class: "h-3 bg-muted rounded w-1/2" }
            }
        }
    }
}
