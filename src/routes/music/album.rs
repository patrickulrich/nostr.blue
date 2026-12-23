use crate::components::icons::*;
use crate::routes::Route;
use crate::services::wavlake::get_album;
use crate::stores::music_player::{self, MusicTrack};
use dioxus::prelude::*;

#[component]
pub fn MusicAlbum(album_id: String) -> Element {
    let mut album_id_signal = use_signal(|| album_id.clone());
    if *album_id_signal.read() != album_id {
        album_id_signal.set(album_id.clone());
    }
    let album_data = use_resource(move || {
        let id = album_id_signal.read().clone();
        async move {
            match get_album(&id).await {
                Ok(album) => Ok(album),
                Err(e) => Err(format!("Failed to load album: {}", e)),
            }
        }
    });
    let tracks: Memo<Vec<MusicTrack>> = use_memo(move || match &*album_data.read() {
        Some(Ok(album)) => album.tracks.iter().map(|t| t.clone().into()).collect(),
        _ => Vec::new(),
    });
    let play_track = move |track: MusicTrack, playlist: Vec<MusicTrack>, index: usize| {
        music_player::play_track(track, Some(playlist), Some(index));
    };
    let play_album = move |tracks: Vec<MusicTrack>| {
        if let Some(first_track) = tracks.first().cloned() {
            music_player::play_track(first_track, Some(tracks), Some(0));
        }
    };
    let format_duration = |seconds: u32| -> String {
        let mins = seconds / 60;
        let secs = seconds % 60;
        format!("{}:{:02}", mins, secs)
    };
    rsx! {
        div { class: "max-w-6xl mx-auto px-4 py-6 pb-mobile-shell sm:pb-safe-player space-y-6",
            Link {
                to: Route::MusicHome {},
                class: "inline-flex items-center gap-2 text-sm text-muted-foreground hover:text-foreground transition-colors",
                ArrowLeftIcon { class: "w-4 h-4" }
                "Back to Music"
            }
            match &*album_data.read() {
                None => rsx! {
                    div { class: "bg-card rounded-2xl border border-border p-6",
                        div { class: "flex flex-col sm:flex-row items-start sm:items-center gap-6",
                            div { class: "w-44 h-44 bg-muted rounded-xl animate-pulse shrink-0" }
                            div { class: "flex-1 space-y-4 w-full",
                                div { class: "h-8 bg-muted rounded w-64 animate-pulse" }
                                div { class: "h-4 bg-muted rounded w-48 animate-pulse" }
                                div { class: "h-4 bg-muted rounded w-32 animate-pulse" }
                            }
                        }
                    }
                },
                Some(Err(err)) => rsx! {
                    div { class: "bg-card rounded-2xl border border-border p-10 text-center space-y-3",
                        MusicIcon { class: "w-12 h-12 text-muted-foreground mx-auto" }
                        h2 { class: "text-2xl font-bold nb-font-editorial", "Album Not Found" }
                        p { class: "text-sm text-muted-foreground", "{err}" }
                    }
                },
                Some(Ok(album)) => {
                    let tracks = tracks();
                    let safe_art = album
                        .album_art_url
                        .as_deref()
                        .and_then(nostrblue_protocol::css_safe_url);
                    rsx! {
                        div { class: "nb-audio-ambient-halo rounded-2xl border border-border bg-card shadow-xs",
                            if let Some(bg_url) = safe_art {
                                div {
                                    class: "nb-audio-ambient-halo-bg",
                                    style: "background-image: url('{bg_url}');",
                                }
                            }
                            div { class: "relative z-10 p-6 flex flex-col sm:flex-row items-start gap-6",
                                div { class: "w-44 h-44 sm:w-48 sm:h-48 bg-muted rounded-xl flex items-center justify-center overflow-hidden shrink-0 shadow-md border border-border/60",
                                    if let Some(art_url) = &album.album_art_url
                                        && !art_url.is_empty()
                                    {
                                        img {
                                            src: "{art_url}",
                                            alt: "{album.title}",
                                            class: "w-full h-full object-cover",
                                            referrerpolicy: "no-referrer",
                                        }
                                    } else {
                                        MusicIcon { class: "w-20 h-20 text-muted-foreground" }
                                    }
                                }
                                div { class: "flex-1 min-w-0 space-y-4",
                                    div {
                                        span { class: "inline-flex items-center px-2.5 py-0.5 rounded-full text-xs font-medium bg-orange-500/15 text-orange-600 dark:text-orange-400 mb-2",
                                            "Wavlake Album"
                                        }
                                        h1 { class: "text-2xl sm:text-3xl font-bold nb-font-editorial text-foreground",
                                            "{album.title}"
                                        }
                                        p { class: "text-base sm:text-lg text-muted-foreground mt-1",
                                            "by "
                                            if let Some(first_track) = album.tracks.first() {
                                                Link {
                                                    to: Route::MusicArtist {
                                                        artist_id: first_track.artist_id.clone(),
                                                    },
                                                    class: "text-foreground hover:text-primary transition-colors hover:underline font-medium",
                                                    "{album.artist}"
                                                }
                                            } else {
                                                span { class: "text-foreground font-medium", "{album.artist}" }
                                            }
                                        }
                                    }
                                    div { class: "flex flex-wrap items-center gap-4 text-sm text-muted-foreground",
                                        span { class: "inline-flex items-center gap-1.5",
                                            CalendarIcon { class: "w-3.5 h-3.5" }
                                            {
                                                album
                                                    .release_date
                                                    .split('T')
                                                    .next()
                                                    .unwrap_or("Unknown")
                                                    .split('-')
                                                    .next()
                                                    .unwrap_or("Unknown")
                                            }
                                        }
                                        span { class: "inline-flex items-center gap-1.5",
                                            MusicIcon { class: "w-3.5 h-3.5" }
                                            "{album.tracks.len()} "
                                            if album.tracks.len() == 1 { "track" } else { "tracks" }
                                        }
                                        span { class: "inline-flex items-center gap-1.5",
                                            ClockIcon { class: "w-3.5 h-3.5" }
                                            {
                                                let total_duration: u32 = album.tracks.iter().map(|t| t.duration).sum();
                                                format!("{} min", total_duration / 60)
                                            }
                                        }
                                    }
                                    div { class: "flex flex-wrap items-center gap-2.5 pt-1",
                                        button {
                                            r#type: "button",
                                            class: "px-5 py-2.5 bg-gradient-to-r from-blue-500 to-blue-600 hover:from-blue-600 hover:to-blue-700 text-white rounded-full text-sm font-medium shadow-xs transition inline-flex items-center gap-2 disabled:opacity-50 disabled:cursor-not-allowed",
                                            disabled: album.tracks.is_empty(),
                                            onclick: {
                                                let tracks_clone = tracks.clone();
                                                move |_| play_album(tracks_clone.clone())
                                            },
                                            PlayIcon { class: "w-4 h-4" }
                                            "Play Album"
                                        }
                                        if !tracks.is_empty() {
                                            {
                                                let dl_tracks = tracks.clone();
                                                rsx! {
                                                    button {
                                                        r#type: "button",
                                                        class: "px-4 py-2.5 rounded-full border border-border bg-background/70 hover:bg-accent text-foreground text-sm font-medium transition inline-flex items-center gap-1.5",
                                                        onclick: move |_| {
                                                            crate::stores::downloads::store::enqueue_many_manual(&dl_tracks);
                                                        },
                                                        DownloadIcon { class: "w-4 h-4" }
                                                        "Download Album"
                                                    }
                                                }
                                            }
                                        }
                                        if let Some(first_track) = tracks.first() {
                                            {
                                                let zap_track = first_track.clone();
                                                rsx! {
                                                    button {
                                                        r#type: "button",
                                                        class: "px-4 py-2.5 rounded-full border border-amber-500/35 bg-amber-500/10 text-amber-700 dark:text-amber-300 hover:bg-amber-500/20 text-sm font-medium transition inline-flex items-center gap-1.5",
                                                        onclick: move |_| music_player::show_zap_dialog_for_track(Some(zap_track.clone())),
                                                        ZapIcon { class: "w-4 h-4" }
                                                        "Zap Artist"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        div { class: "bg-card rounded-2xl border border-border p-4 sm:p-6",
                            div { class: "flex items-center gap-2 mb-4",
                                MusicIcon { class: "w-5 h-5 text-blue-500" }
                                h2 { class: "text-xl font-bold nb-font-editorial text-foreground", "Tracks" }
                            }
                            if album.tracks.is_empty() {
                                div { class: "text-center py-8",
                                    MusicIcon { class: "w-12 h-12 text-muted-foreground mx-auto mb-3" }
                                    p { class: "text-muted-foreground text-sm", "No tracks found in this album." }
                                }
                            } else {
                                div { class: "divide-y divide-border/60",
                                    for (index , track) in tracks.iter().enumerate() {
                                        {
                                            let track_clone = track.clone();
                                            let playlist_clone = tracks.clone();
                                            let zap_track = track.clone();
                                            rsx! {
                                                div {
                                                    key: "{track.id}",
                                                    class: "flex items-center gap-3 sm:gap-4 p-2.5 sm:p-3 rounded-xl transition-colors cursor-pointer group hover:bg-accent/60",
                                                    onclick: move |_| {
                                                        play_track(track_clone.clone(), playlist_clone.clone(), index);
                                                    },
                                                    div { class: "w-7 h-7 flex items-center justify-center text-sm font-medium text-muted-foreground tabular-nums shrink-0",
                                                        span { class: "group-hover:hidden", "{index + 1}" }
                                                        div { class: "hidden group-hover:block text-blue-500",
                                                            PlayIcon { class: "w-4 h-4" }
                                                        }
                                                    }
                                                    div { class: "w-11 h-11 bg-muted rounded-lg flex items-center justify-center overflow-hidden shrink-0",
                                                        if let Some(art_url) = &track.album_art_url {
                                                            img {
                                                                src: "{art_url}",
                                                                alt: "{track.title}",
                                                                class: "w-full h-full object-cover",
                                                                loading: "lazy",
                                                                referrerpolicy: "no-referrer",
                                                            }
                                                        } else {
                                                            MusicIcon { class: "w-5 h-5 text-muted-foreground" }
                                                        }
                                                    }
                                                    div { class: "flex-1 min-w-0",
                                                        if let Some(route) = track.get_track_route() {
                                                            Link {
                                                                to: route,
                                                                class: "font-medium text-foreground truncate hover:underline hover:text-primary block text-sm sm:text-base",
                                                                onclick: move |e: Event<MouseData>| e.stop_propagation(),
                                                                "{track.title}"
                                                            }
                                                        } else {
                                                            div { class: "font-medium text-foreground truncate text-sm sm:text-base", "{track.title}" }
                                                        }
                                                        p { class: "text-xs sm:text-sm text-muted-foreground truncate", "{track.artist}" }
                                                    }
                                                    div { class: "text-xs sm:text-sm text-muted-foreground tabular-nums shrink-0",
                                                        {track.duration.map(format_duration).unwrap_or_default()}
                                                    }
                                                    crate::components::downloads::DownloadButton {
                                                        track: track.clone(),
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "p-2 text-muted-foreground hover:text-amber-500 hover:bg-muted rounded-full transition-colors shrink-0",
                                                        title: "Zap artist",
                                                        onclick: move |e| {
                                                            e.stop_propagation();
                                                            music_player::show_zap_dialog_for_track(Some(zap_track.clone()));
                                                        },
                                                        ZapIcon { class: "w-4 h-4" }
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
            }
        }
    }
}
