//! Auto Mix (`/music/radio`) — Multi-source Fisher-Yates music mix spanning
//! Wavlake and Nostr Kind 36787 tracks, with a clear cross-link to `/radio`
//! (Live Internet Radio) so the two audio surfaces never collide.

use crate::components::icons;
use crate::routes::Route;
use crate::services::wavlake::WavlakeAPI;
use crate::stores::music_player::{self, MusicPlayerStateStoreExt, MusicTrack, MUSIC_PLAYER};
use crate::stores::nostr_music;
use dioxus::prelude::*;
use rand::Rng;

#[component]
pub fn MusicRadio() -> Element {
    let mut selected_genre = use_signal(|| String::from("all"));
    let mut selected_days = use_signal(|| 7u32);
    let mut selected_source = use_signal(|| String::from("all"));
    let mut loading = use_signal(|| false);
    let mut error_msg = use_signal(|| None::<String>);
    let mut mix_count = use_signal(|| 0usize);

    let genres = [
        "all",
        "Rock",
        "Pop",
        "Hip-Hop",
        "Electronic",
        "Folk",
        "Jazz",
        "Classical",
        "Blues",
        "Country",
        "Reggae",
        "Punk",
        "Metal",
        "R&B",
        "Alternative",
        "Indie",
        "Ambient",
    ];
    let time_periods = [
        (1, "24 hours"),
        (7, "7 days"),
        (30, "30 days"),
        (90, "90 days"),
    ];

    let start_mix = move |_| {
        let genre = selected_genre.read().clone();
        let days = *selected_days.read();
        let source = selected_source.read().clone();
        loading.set(true);
        error_msg.set(None);
        spawn(async move {
            let genre_filter = if genre == "all" {
                None
            } else {
                Some(genre.as_str())
            };
            let include_wavlake = source == "all" || source == "wavlake";
            let include_nostr = source == "all" || source == "nostr";

            let mut pool: Vec<MusicTrack> = Vec::new();
            let mut last_err: Option<String> = None;

            if include_wavlake {
                let api = WavlakeAPI::new();
                match api
                    .get_rankings("sats", Some(days), None, None, genre_filter, Some(80))
                    .await
                {
                    Ok(tracks) => pool.extend(tracks.into_iter().map(MusicTrack::from)),
                    Err(e) => {
                        log::warn!("Auto Mix Wavlake fetch failed: {e}");
                        last_err = Some(e);
                    }
                }
            }
            if include_nostr {
                match nostr_music::fetch_nostr_tracks(
                    nostr_music::MusicFeedFilter::All,
                    60,
                    None,
                    None,
                )
                .await
                {
                    Ok(tracks) => {
                        let filtered = tracks.into_iter().filter(|t| {
                            genre_filter.is_none_or(|g| {
                                t.genres.iter().any(|tg| tg.eq_ignore_ascii_case(g))
                            })
                        });
                        pool.extend(filtered.map(MusicTrack::from));
                    }
                    Err(e) => {
                        log::warn!("Auto Mix Nostr fetch failed: {e}");
                        if last_err.is_none() {
                            last_err = Some(e);
                        }
                    }
                }
            }

            // Unbiased Fisher-Yates shuffle
            if pool.len() > 1 {
                let mut rng = rand::thread_rng();
                for i in (1..pool.len()).rev() {
                    let j = rng.gen_range(0..=i);
                    pool.swap(i, j);
                }
            }

            if let Some(first_track) = pool.first().cloned() {
                mix_count.set(pool.len());
                music_player::play_track(first_track, Some(pool), Some(0));
            } else {
                error_msg.set(Some(last_err.unwrap_or_else(|| {
                    "No tracks matched this mix filter — try choosing All genres or a wider timeframe."
                        .to_string()
                })));
            }
            loading.set(false);
        });
    };

    let store = MUSIC_PLAYER.resolve();
    let active_track = store.current_track().cloned();
    let is_playing = store.is_playing().cloned();

    rsx! {
        div { class: "max-w-3xl mx-auto px-4 py-6 pb-mobile-shell sm:pb-safe-player space-y-6",
            div { class: "flex flex-wrap items-center justify-between gap-3",
                div {
                    h1 { class: "text-2xl sm:text-3xl font-bold nb-font-editorial text-foreground",
                        "Auto Mix"
                    }
                    p { class: "text-sm text-muted-foreground mt-0.5",
                        "Endless shuffled queue blending Wavlake and Nostr tracks"
                    }
                }
                Link {
                    to: Route::MusicHome {},
                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 bg-muted text-muted-foreground hover:text-foreground rounded-full hover:bg-accent transition text-xs font-medium",
                    icons::ArrowLeftIcon { class: "w-3.5 h-3.5" }
                    "Back to Music"
                }
            }

            // Clear cross-link to Live Internet Radio (/radio)
            Link {
                to: Route::RadioHome {},
                class: "flex items-center justify-between gap-3 p-4 rounded-2xl border border-border bg-card hover:border-blue-500/40 transition shadow-xs",
                div { class: "flex items-center gap-3 min-w-0",
                    div { class: "w-10 h-10 rounded-full nb-orb-surface flex items-center justify-center text-red-500 shrink-0",
                        icons::RadioIcon { class: "w-5 h-5" }
                    }
                    div { class: "min-w-0",
                        div { class: "text-sm font-semibold text-foreground", "Looking for Live Internet Radio?" }
                        div { class: "text-xs text-muted-foreground truncate",
                            "Tune into 24/7 live Nostr Kind 31237 radio stations"
                        }
                    }
                }
                icons::ChevronRightAltIcon { class: "w-5 h-5 text-muted-foreground shrink-0" }
            }

            // Live Now Playing status card when a mix is active
            if let Some(ref track) = active_track
                && *mix_count.read() > 0
            {
                div { class: "p-4 rounded-2xl border border-blue-500/25 bg-blue-500/5 flex items-center gap-4",
                    if let Some(ref art) = track.album_art_url {
                        img {
                            src: "{art}",
                            alt: "{track.title}",
                            class: "w-14 h-14 rounded-xl object-cover shrink-0 shadow-xs",
                            referrerpolicy: "no-referrer",
                        }
                    } else {
                        div { class: "w-14 h-14 rounded-xl bg-muted flex items-center justify-center shrink-0 text-muted-foreground",
                            icons::MusicIcon { class: "w-6 h-6" }
                        }
                    }
                    div { class: "flex-1 min-w-0",
                        div { class: "text-[11px] font-semibold uppercase tracking-wider text-blue-600 dark:text-blue-400",
                            if is_playing { "Now Mixing" } else { "Mix Paused" }
                            " · {mix_count} tracks queued"
                        }
                        div { class: "font-semibold text-foreground truncate", "{track.title}" }
                        div { class: "text-xs text-muted-foreground truncate", "{track.artist}" }
                    }
                    div { class: "flex items-center gap-1.5 shrink-0",
                        button {
                            r#type: "button",
                            class: "p-2.5 rounded-full bg-background border border-border hover:bg-accent transition",
                            title: if is_playing { "Pause" } else { "Play" },
                            onclick: move |_| music_player::toggle_play(),
                            if is_playing {
                                icons::PauseIcon { class: "w-4 h-4" }
                            } else {
                                icons::PlayIcon { class: "w-4 h-4" }
                            }
                        }
                        button {
                            r#type: "button",
                            class: "p-2.5 rounded-full bg-background border border-border hover:bg-accent transition",
                            title: "Skip to next track",
                            onclick: move |_| music_player::next_track(),
                            icons::ChevronRightAltIcon { class: "w-4 h-4" }
                        }
                    }
                }
            }

            if let Some(err) = error_msg.read().as_ref() {
                div { class: "p-3.5 rounded-xl bg-destructive/10 border border-destructive/20 text-destructive text-sm",
                    "{err}"
                }
            }

            div { class: "p-5 rounded-2xl border border-border bg-card space-y-5",
                div {
                    div { class: "text-xs font-semibold text-muted-foreground mb-2 uppercase tracking-wider",
                        "Sources"
                    }
                    div { class: "flex flex-wrap gap-1.5",
                        for (val, label) in [("all", "All Sources"), ("wavlake", "Wavlake"), ("nostr", "Nostr Tracks")] {
                            {
                                let active = *selected_source.read() == val;
                                let v = val.to_string();
                                rsx! {
                                    button {
                                        key: "{val}",
                                        r#type: "button",
                                        class: if active {
                                            "px-3.5 py-1.5 rounded-full text-xs font-medium transition bg-blue-500 text-white"
                                        } else {
                                            "px-3.5 py-1.5 rounded-full text-xs font-medium transition bg-muted hover:bg-accent text-muted-foreground"
                                        },
                                        onclick: move |_| selected_source.set(v.clone()),
                                        "{label}"
                                    }
                                }
                            }
                        }
                    }
                }

                div {
                    div { class: "text-xs font-semibold text-muted-foreground mb-2 uppercase tracking-wider",
                        "Genre"
                    }
                    div { class: "flex flex-wrap gap-1.5",
                        for genre in genres.iter() {
                            {
                                let is_selected = *selected_genre.read() == *genre;
                                let genre_val = genre.to_string();
                                rsx! {
                                    button {
                                        key: "{genre}",
                                        r#type: "button",
                                        class: if is_selected {
                                            "px-3 py-1.5 rounded-full text-xs font-medium transition bg-blue-500 text-white"
                                        } else {
                                            "px-3 py-1.5 rounded-full text-xs font-medium transition bg-muted/70 hover:bg-muted text-muted-foreground"
                                        },
                                        onclick: move |_| selected_genre.set(genre_val.clone()),
                                        "{genre}"
                                    }
                                }
                            }
                        }
                    }
                }

                div {
                    div { class: "text-xs font-semibold text-muted-foreground mb-2 uppercase tracking-wider",
                        "Chart Window"
                    }
                    div { class: "flex flex-wrap gap-1.5",
                        for (days , label) in time_periods.iter() {
                            {
                                let is_selected = *selected_days.read() == *days;
                                let days_val = *days;
                                rsx! {
                                    button {
                                        key: "{days}",
                                        r#type: "button",
                                        class: if is_selected {
                                            "px-3 py-1.5 rounded-full text-xs font-medium transition bg-blue-500 text-white"
                                        } else {
                                            "px-3 py-1.5 rounded-full text-xs font-medium transition bg-muted/70 hover:bg-muted text-muted-foreground"
                                        },
                                        onclick: move |_| selected_days.set(days_val),
                                        "{label}"
                                    }
                                }
                            }
                        }
                    }
                }

                button {
                    r#type: "button",
                    class: "w-full py-3 bg-gradient-to-r from-blue-500 to-blue-600 hover:from-blue-600 hover:to-blue-700 text-white font-semibold rounded-full shadow-xs transition disabled:opacity-50 disabled:cursor-not-allowed inline-flex items-center justify-center gap-2",
                    disabled: *loading.read(),
                    onclick: start_mix,
                    icons::ShuffleIcon { class: "w-4 h-4" }
                    if *loading.read() {
                        "Shuffling Mix..."
                    } else if *mix_count.read() > 0 {
                        "Reshuffle Auto Mix"
                    } else {
                        "Start Auto Mix"
                    }
                }
            }
        }
    }
}
