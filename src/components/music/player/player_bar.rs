//! Global Bottom Bar (`PlayerBar`) with isolated leaf reactivity, `2.5px`
//! always-visible top progress hairline, frosted Speed Pill popover, Sleep Timer
//! & Queue badges, and unified `PlayerProfile` capability adaptation across all
//! 8 `TrackSource` variants.

use crate::components::icons;
use crate::components::music::FALLBACK_ART_URL;
use crate::components::{PopoverBackdrop, ShareKind, ShareModal, ShareTarget};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::Route;
use crate::stores::music_player::{
    self, ActivePlayerSheet, MusicPlayerStateStoreExt, MusicTrack, PlayerViewMode,
    SleepTimerState, MUSIC_PLAYER,
};
use dioxus::prelude::*;

use super::format_time;

const BAR_SPEED_PRESETS: [f64; 7] = [0.75, 1.0, 1.25, 1.5, 1.75, 2.0, 2.5];

/// Always-visible `2.5px` top-edge progress hairline (subscribes to `current_time`
/// as an isolated leaf so 4 Hz ticks never re-render `PlayerBar`).
#[component]
fn MiniPlayerProgressBar(is_live: bool) -> Element {
    let store = MUSIC_PLAYER.resolve();
    let current_time = *store.current_time().read();
    let duration = *store.duration().read();
    let progress = if is_live {
        100.0
    } else if duration > 0.0 {
        (current_time / duration * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    };
    rsx! {
        div { class: "w-full h-[2.5px] bg-secondary/70 overflow-hidden",
            div {
                class: if is_live {
                    "h-full bg-red-500/80 transition-all duration-300"
                } else {
                    "h-full bg-primary transition-[width] duration-150"
                },
                style: "width: {progress:.2}%",
            }
        }
    }
}

/// Isolated chapter artwork leaf: swaps smoothly to active chapter image if present.
#[component]
pub(crate) fn ChapterArtwork(
    fallback_art: String,
    alt: String,
    class: String,
) -> Element {
    let store = MUSIC_PLAYER.resolve();
    let markers_sig = store.active_markers();
    let markers = markers_sig.read();
    let active_img = if markers.iter().any(|m| m.img.is_some()) {
        let t = *store.current_time().read();
        music_player::active_marker_at(&markers, t)
            .and_then(|m| m.img.clone())
            .filter(|u| !u.is_empty())
    } else {
        None
    };
    drop(markers);

    let effective_src = active_img.unwrap_or(fallback_art);
    let mut img_src = use_signal(|| effective_src.clone());
    use_effect(use_reactive((&effective_src,), move |(url,)| {
        img_src.set(url);
    }));

    rsx! {
        img {
            src: "{img_src}",
            alt: "{alt}",
            class: "{class}",
            loading: "lazy",
            referrerpolicy: "no-referrer",
            onerror: move |_| img_src.set(FALLBACK_ART_URL.to_string()),
        }
    }
}

/// Isolated context subtitle leaf (displays live chapter title, Bible `Verse N`,
/// or Quran `Ayah N` without causing the bar shell to subscribe to `current_time`).
#[component]
fn ActiveMarkerSubtitle(track: MusicTrack) -> Element {
    let store = MUSIC_PLAYER.resolve();
    let markers_sig = store.active_markers();
    let markers = markers_sig.read();
    let active_marker = if !markers.is_empty() {
        let t = *store.current_time().read();
        music_player::active_marker_at(&markers, t).cloned()
    } else {
        None
    };
    drop(markers);

    let subtitle = track.context_subtitle(active_marker.as_ref());
    if active_marker.is_some()
        || matches!(
            track.source,
            crate::stores::nostr_music::TrackSource::Bible { .. }
                | crate::stores::nostr_music::TrackSource::Quran { .. }
        )
    {
        return rsx! {
            div { class: "text-xs text-muted-foreground truncate", "{subtitle}" }
        };
    }

    rsx! {
        div { class: "text-xs text-muted-foreground truncate",
            if let Some(show_route) = track.get_show_route() {
                Link {
                    to: show_route,
                    onclick: move |evt: Event<MouseData>| { evt.stop_propagation(); },
                    class: "hover:text-foreground hover:underline",
                    "{track.artist}"
                }
            } else if let Some(artist_id) = &track.artist_id {
                Link {
                    to: Route::MusicArtist {
                        artist_id: artist_id.clone(),
                    },
                    onclick: move |evt: Event<MouseData>| { evt.stop_propagation(); },
                    class: "hover:text-foreground hover:underline",
                    "{track.artist}"
                }
            } else {
                "{track.artist}"
            }
        }
    }
}

/// Isolated desktop seek bar & timestamp readout leaf (supports tap to toggle
/// total vs speed-adjusted `-remaining`).
#[component]
fn BarScrubberRow(effective_speed: f64) -> Element {
    let store = MUSIC_PLAYER.resolve();
    let current_time = *store.current_time().read();
    let duration = *store.duration().read();
    let markers = store.active_markers().read().clone();
    let mut show_remaining = use_signal(|| false);
    #[allow(unused_mut)]
    let mut is_seeking = use_signal(|| false);
    #[allow(unused_mut)]
    let seek_gen = use_stale_guard();

    let progress = if duration > 0.0 {
        (current_time / duration * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    };
    let right_label = if *show_remaining.read() && duration > 0.0 {
        let rem = ((duration - current_time).max(0.0)) / effective_speed.max(0.5);
        format!("-{}", format_time(rem))
    } else {
        format_time(duration)
    };

    let on_seek_click = move |evt: Event<MouseData>| {
        evt.stop_propagation();
        let client_x = evt.client_coordinates().x;
        let client_y = evt.client_coordinates().y;
        let client_x_json = serde_json::to_string(&client_x).unwrap_or_else(|_| "0".to_string());
        let client_y_json = serde_json::to_string(&client_y).unwrap_or_else(|_| "0".to_string());
        let dur = duration;
        spawn(async move {
            let script = format!(
                r#"
                (function() {{
                    let el = document.elementFromPoint({cx}, {cy});
                    if (!el) return -1;
                    let bar = el.closest('[data-nb-bar-scrub]') || el;
                    let rect = bar.getBoundingClientRect();
                    if (!rect.width) return -1;
                    return Math.max(0, Math.min(1, ({cx} - rect.left) / rect.width));
                }})();
                "#,
                cx = client_x_json,
                cy = client_y_json,
            );
            if let Ok(result) = document::eval(&script).await
                && let Some(pct) = result.as_f64()
                && (0.0..=1.0).contains(&pct)
            {
                let new_time = pct * dur;
                if new_time.is_finite() && new_time >= 0.0 {
                    let generation = seek_gen.bump();
                    is_seeking.set(true);
                    music_player::seek_to(new_time);
                    crate::platform::timer::sleep_ms(350).await;
                    if seek_gen.current() == generation {
                        is_seeking.set(false);
                    }
                }
            }
        });
    };

    rsx! {
        div { class: "flex items-center gap-2 flex-1 max-w-md",
            span { class: "text-[11px] font-mono text-muted-foreground w-10 text-right shrink-0",
                "{format_time(current_time)}"
            }
            div {
                "data-nb-bar-scrub": "1",
                class: "flex-1 relative h-2 bg-secondary rounded-full overflow-hidden cursor-pointer group",
                onclick: on_seek_click,
                div {
                    class: "absolute h-full bg-primary transition-[width] duration-100",
                    style: "width: {progress:.2}%",
                }
                if duration > 0.0 && !markers.is_empty() {
                    for (idx, m) in markers.iter().enumerate() {
                        if m.start_time > 0.5 && m.start_time < duration {
                            div {
                                key: "bar-tick-{idx}",
                                class: "absolute top-0 bottom-0 w-px bg-background/70 pointer-events-none",
                                style: "left: {(m.start_time / duration * 100.0).clamp(0.0, 100.0):.2}%;",
                            }
                        }
                    }
                }
            }
            button {
                r#type: "button",
                class: "text-[11px] font-mono text-muted-foreground hover:text-foreground w-11 text-left shrink-0 transition",
                title: "Tap to toggle remaining time",
                onclick: move |evt| {
                    evt.stop_propagation();
                    let cur = *show_remaining.peek();
                    show_remaining.set(!cur);
                },
                "{right_label}"
            }
        }
    }
}

#[component]
pub fn PlayerBar() -> Element {
    let store = MUSIC_PLAYER.resolve();
    let Some(track) = store.current_track().cloned() else {
        return rsx! {};
    };
    let caps = track.capabilities();
    let is_playing = store.is_playing().cloned();
    let is_buffering = store.is_buffering().cloned();
    let volume = store.volume().cloned();
    let is_muted = store.is_muted().cloned();
    let playback_speed = store.playback_speed().cloned();
    let effective_speed = music_player::effective_playback_speed(Some(&track), playback_speed);
    let now_playing = store.now_playing().cloned();
    let playback_error = store.playback_error().cloned();
    let sleep_active = *store.sleep_timer().read() != SleepTimerState::Off;
    let queue_len = store.playlist().read().len();
    let active_sheet = *store.active_sheet().read();
    let is_downloaded =
        crate::stores::downloads::store::completed_download_id_for_track(&track).is_some();

    let mut show_share_modal = use_signal(|| false);

    let art_url = track
        .album_art_url
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| FALLBACK_ART_URL.to_string());

    let share_url = track.share_url();
    let share_content_type = match &track.source {
        crate::stores::nostr_music::TrackSource::NostrPodcast { .. }
        | crate::stores::nostr_music::TrackSource::RssPodcast { .. } => ShareKind::PodcastEpisode,
        crate::stores::nostr_music::TrackSource::Radio { .. } => ShareKind::RadioStation,
        crate::stores::nostr_music::TrackSource::Bible { .. } => ShareKind::BibleVerse,
        crate::stores::nostr_music::TrackSource::Quran { .. } => ShareKind::QuranAyah,
        _ => ShareKind::MusicTrack,
    };

    let speed_popover_open = active_sheet == ActivePlayerSheet::SpeedPopover;

    rsx! {
        if speed_popover_open {
            PopoverBackdrop {
                z_class: "z-[54]".to_string(),
                on_close: move |_| music_player::set_active_sheet(ActivePlayerSheet::None),
            }
        }
        div {
            class: "fixed bottom-0 left-0 right-0 bg-background/95 backdrop-blur-xl border-t border-border/80 shadow-lg z-50",
            onclick: move |_| music_player::set_view_mode(PlayerViewMode::Expanded),

            // Always-visible 2.5px top-edge progress hairline (mobile + desktop)
            MiniPlayerProgressBar { is_live: track.is_live_stream }

            div { class: "flex items-center justify-between w-full pt-2.5 px-4 gap-3 pb-safe-controls",
                // LEFT: Chapter-aware album art + title/status/context
                div { class: "flex items-center gap-3 min-w-0 flex-1 md:flex-initial md:w-80",
                    div { class: "w-11 h-11 rounded-xl overflow-hidden bg-muted shrink-0 shadow-xs border border-border/50",
                        ChapterArtwork {
                            fallback_art: art_url.clone(),
                            alt: track.title.clone(),
                            class: "w-full h-full object-cover".to_string(),
                        }
                    }
                    div { class: "flex flex-col min-w-0",
                        div { class: "flex items-center gap-1.5",
                            if track.is_live_stream {
                                if let Some(ref np) = now_playing {
                                    if let Some(display) = np.display_string() {
                                        div { class: "font-semibold text-sm truncate text-primary",
                                            "{display}"
                                        }
                                    } else {
                                        div { class: "font-semibold text-sm truncate", "{track.title}" }
                                    }
                                } else {
                                    div { class: "font-semibold text-sm truncate", "{track.title}" }
                                }
                            } else if let Some(episode_route) = track.get_episode_route() {
                                Link {
                                    to: episode_route,
                                    onclick: move |evt: Event<MouseData>| { evt.stop_propagation(); },
                                    class: "font-semibold text-sm truncate hover:text-primary hover:underline",
                                    "{track.title}"
                                }
                            } else if let Some(track_route) = track.get_track_route() {
                                Link {
                                    to: track_route,
                                    onclick: move |evt: Event<MouseData>| { evt.stop_propagation(); },
                                    class: "font-semibold text-sm truncate hover:text-primary hover:underline",
                                    "{track.title}"
                                }
                            } else {
                                div { class: "font-semibold text-sm truncate", "{track.title}" }
                            }
                            if track.is_live_stream {
                                span { class: "inline-flex items-center gap-1 px-1.5 py-0.5 rounded-full text-[10px] font-bold uppercase bg-red-500/15 text-red-500 shrink-0",
                                    span { class: "w-1.5 h-1.5 rounded-full bg-red-500 animate-pulse" }
                                    "LIVE"
                                }
                            } else if is_downloaded {
                                span {
                                    class: "inline-flex items-center px-1.5 py-0.5 rounded-full text-[10px] font-semibold bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 shrink-0",
                                    title: "Playing from offline storage",
                                    "Offline"
                                }
                            }
                        }
                        if let Some(ref error) = playback_error {
                            div { class: "text-xs text-destructive truncate flex items-center gap-1",
                                icons::AlertTriangleIcon { class: "w-3 h-3 shrink-0".to_string() }
                                span { class: "truncate", "{error}" }
                                if track.is_live_stream {
                                    button {
                                        r#type: "button",
                                        class: "ml-1 underline font-medium shrink-0",
                                        onclick: move |evt| {
                                            evt.stop_propagation();
                                            music_player::reconnect_live_stream();
                                        },
                                        "Go Live"
                                    }
                                }
                            }
                        } else if is_buffering {
                            div { class: "text-xs text-muted-foreground truncate flex items-center gap-1",
                                icons::RefreshIcon { class: "w-3 h-3 animate-spin shrink-0".to_string() }
                                "Buffering…"
                            }
                        } else if track.is_live_stream && now_playing.is_some() {
                            div { class: "text-xs text-muted-foreground truncate", "{track.title}" }
                        } else {
                            ActiveMarkerSubtitle { track: track.clone() }
                        }
                    }
                }

                // CENTER: Profile-adapted transport + scrubber + volume + speed pill (desktop)
                div { class: "hidden md:flex items-center gap-3 flex-1 justify-center max-w-2xl",
                    div { class: "flex items-center gap-1",
                        if track.is_live_stream {
                            if queue_len > 1 {
                                button {
                                    r#type: "button",
                                    class: "h-8 w-8 p-0 inline-flex items-center justify-center rounded-full hover:bg-accent transition-colors",
                                    title: "Previous station",
                                    onclick: move |evt| { evt.stop_propagation(); music_player::previous_track(); },
                                    icons::SkipBackIcon { class: "w-4 h-4" }
                                }
                            }
                            button {
                                r#type: "button",
                                class: "h-10 w-10 p-0 inline-flex items-center justify-center rounded-full bg-primary hover:bg-primary/90 text-primary-foreground transition-colors shadow-xs",
                                aria_label: if is_playing { "Pause" } else { "Play" },
                                onclick: move |evt| { evt.stop_propagation(); music_player::toggle_play(); },
                                if is_playing {
                                    icons::PauseIcon { class: "w-5 h-5" }
                                } else {
                                    icons::PlayIcon { class: "w-5 h-5" }
                                }
                            }
                            if queue_len > 1 {
                                button {
                                    r#type: "button",
                                    class: "h-8 w-8 p-0 inline-flex items-center justify-center rounded-full hover:bg-accent transition-colors",
                                    title: "Next station",
                                    onclick: move |evt| { evt.stop_propagation(); music_player::next_track(); },
                                    icons::SkipForwardIcon { class: "w-4 h-4" }
                                }
                            }
                        } else if caps.supports_skip_buttons {
                            button {
                                r#type: "button",
                                class: "h-8 w-8 p-0 inline-flex items-center justify-center rounded-full hover:bg-accent transition-colors",
                                title: "Rewind 15s",
                                onclick: move |evt| { evt.stop_propagation(); music_player::skip_backward(caps.skip_back_secs); },
                                icons::Rewind15Icon { class: "w-5 h-5" }
                            }
                            button {
                                r#type: "button",
                                class: "h-10 w-10 p-0 inline-flex items-center justify-center rounded-full bg-primary hover:bg-primary/90 text-primary-foreground transition-colors shadow-xs",
                                aria_label: if is_playing { "Pause" } else { "Play" },
                                onclick: move |evt| { evt.stop_propagation(); music_player::toggle_play(); },
                                if is_playing {
                                    icons::PauseIcon { class: "w-5 h-5" }
                                } else {
                                    icons::PlayIcon { class: "w-5 h-5" }
                                }
                            }
                            button {
                                r#type: "button",
                                class: "h-8 w-8 p-0 inline-flex items-center justify-center rounded-full hover:bg-accent transition-colors",
                                title: "Forward {caps.skip_forward_secs as u32}s",
                                onclick: move |evt| { evt.stop_propagation(); music_player::skip_forward(caps.skip_forward_secs); },
                                icons::Forward15Icon { class: "w-5 h-5" }
                            }
                        } else {
                            button {
                                r#type: "button",
                                class: "h-8 w-8 p-0 inline-flex items-center justify-center rounded-full hover:bg-accent transition-colors",
                                title: "Previous track",
                                onclick: move |evt| { evt.stop_propagation(); music_player::previous_track(); },
                                icons::SkipBackIcon { class: "w-4 h-4" }
                            }
                            button {
                                r#type: "button",
                                class: "h-10 w-10 p-0 inline-flex items-center justify-center rounded-full bg-primary hover:bg-primary/90 text-primary-foreground transition-colors shadow-xs",
                                aria_label: if is_playing { "Pause" } else { "Play" },
                                onclick: move |evt| { evt.stop_propagation(); music_player::toggle_play(); },
                                if is_playing {
                                    icons::PauseIcon { class: "w-5 h-5" }
                                } else {
                                    icons::PlayIcon { class: "w-5 h-5" }
                                }
                            }
                            button {
                                r#type: "button",
                                class: "h-8 w-8 p-0 inline-flex items-center justify-center rounded-full hover:bg-accent transition-colors",
                                title: "Next track",
                                onclick: move |evt| { evt.stop_propagation(); music_player::next_track(); },
                                icons::SkipForwardIcon { class: "w-4 h-4" }
                            }
                        }
                    }

                    if caps.supports_seek {
                        BarScrubberRow { effective_speed }
                    }

                    // Volume (desktop, available for all profiles including live radio)
                    div { class: "flex items-center gap-1",
                        button {
                            r#type: "button",
                            class: "h-8 w-8 p-0 inline-flex items-center justify-center rounded-full hover:bg-accent transition-colors",
                            title: if is_muted { "Unmute" } else { "Mute" },
                            onclick: move |evt| { evt.stop_propagation(); music_player::toggle_mute(); },
                            if is_muted {
                                icons::VolumeXIcon { class: "w-4 h-4" }
                            } else {
                                icons::VolumeIcon { class: "w-4 h-4" }
                            }
                        }
                        div { class: "relative w-16",
                            input {
                                r#type: "range",
                                min: "0",
                                max: "100",
                                value: "{(volume * 100.0) as u32}",
                                class: "w-full h-1.5 appearance-none bg-secondary rounded-full cursor-pointer accent-primary",
                                onclick: move |evt| { evt.stop_propagation(); },
                                oninput: move |evt| {
                                    if let Ok(value) = evt.value().parse::<f64>() {
                                        music_player::set_volume(value / 100.0);
                                    }
                                },
                            }
                        }
                    }

                    // Frosted Speed Pill popover (spoken-word profiles ONLY — replaces raw <select>)
                    if caps.supports_variable_speed {
                        div { class: "relative",
                            button {
                                r#type: "button",
                                class: "px-2.5 py-1 rounded-full text-xs font-mono font-semibold border border-border/80 bg-muted/60 hover:bg-accent transition",
                                title: "Playback speed",
                                onclick: move |evt| {
                                    evt.stop_propagation();
                                    let next = if speed_popover_open {
                                        ActivePlayerSheet::None
                                    } else {
                                        ActivePlayerSheet::SpeedPopover
                                    };
                                    music_player::set_active_sheet(next);
                                },
                                "{effective_speed:.2}x"
                            }
                            if speed_popover_open {
                                div {
                                    class: "nb-orb-surface absolute bottom-11 right-0 z-[56] p-2.5 rounded-2xl border border-border shadow-xl w-56 space-y-2",
                                    onclick: move |evt| evt.stop_propagation(),
                                    div { class: "grid grid-cols-4 gap-1",
                                        for preset in BAR_SPEED_PRESETS {
                                            {
                                                let active = (effective_speed - preset).abs() < 0.03;
                                                rsx! {
                                                    button {
                                                        key: "bar-spd-{preset}",
                                                        r#type: "button",
                                                        class: if active {
                                                            "py-1.5 rounded-lg bg-primary text-primary-foreground text-xs font-semibold"
                                                        } else {
                                                            "py-1.5 rounded-lg hover:bg-accent text-xs font-medium"
                                                        },
                                                        onclick: move |_| {
                                                            music_player::set_playback_speed(preset);
                                                            music_player::set_active_sheet(ActivePlayerSheet::None);
                                                        },
                                                        "{preset}x"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "w-full py-1.5 rounded-lg bg-muted/70 hover:bg-accent text-xs font-medium transition",
                                        onclick: move |_| {
                                            music_player::set_active_sheet(ActivePlayerSheet::AudioControls);
                                        },
                                        "Audio Controls & Voice Boost…"
                                    }
                                }
                            }
                        }
                    }
                }

                // MOBILE: Compact profile-adapted transport
                div { class: "flex items-center gap-1 md:hidden",
                    if track.is_live_stream {
                        button {
                            r#type: "button",
                            class: "h-10 w-10 p-0 inline-flex items-center justify-center rounded-full bg-primary hover:bg-primary/90 text-primary-foreground transition-colors",
                            aria_label: if is_playing { "Pause" } else { "Play" },
                            onclick: move |evt| { evt.stop_propagation(); music_player::toggle_play(); },
                            if is_playing {
                                icons::PauseIcon { class: "w-5 h-5" }
                            } else {
                                icons::PlayIcon { class: "w-5 h-5" }
                            }
                        }
                    } else if caps.supports_skip_buttons {
                        button {
                            r#type: "button",
                            class: "h-8 w-8 p-0 inline-flex items-center justify-center rounded-full hover:bg-accent transition-colors",
                            aria_label: "Rewind 15s",
                            onclick: move |evt| { evt.stop_propagation(); music_player::skip_backward(caps.skip_back_secs); },
                            icons::Rewind15Icon { class: "w-5 h-5" }
                        }
                        button {
                            r#type: "button",
                            class: "h-10 w-10 p-0 inline-flex items-center justify-center rounded-full bg-primary hover:bg-primary/90 text-primary-foreground transition-colors",
                            aria_label: if is_playing { "Pause" } else { "Play" },
                            onclick: move |evt| { evt.stop_propagation(); music_player::toggle_play(); },
                            if is_playing {
                                icons::PauseIcon { class: "w-5 h-5" }
                            } else {
                                icons::PlayIcon { class: "w-5 h-5" }
                            }
                        }
                        button {
                            r#type: "button",
                            class: "h-8 w-8 p-0 inline-flex items-center justify-center rounded-full hover:bg-accent transition-colors",
                            aria_label: "Forward",
                            onclick: move |evt| { evt.stop_propagation(); music_player::skip_forward(caps.skip_forward_secs); },
                            icons::Forward15Icon { class: "w-5 h-5" }
                        }
                    } else {
                        button {
                            r#type: "button",
                            class: "h-10 w-10 p-0 inline-flex items-center justify-center rounded-full bg-primary hover:bg-primary/90 text-primary-foreground transition-colors",
                            aria_label: if is_playing { "Pause" } else { "Play" },
                            onclick: move |evt| { evt.stop_propagation(); music_player::toggle_play(); },
                            if is_playing {
                                icons::PauseIcon { class: "w-5 h-5" }
                            } else {
                                icons::PlayIcon { class: "w-5 h-5" }
                            }
                        }
                        if queue_len > 1 {
                            button {
                                r#type: "button",
                                class: "h-8 w-8 p-0 inline-flex items-center justify-center rounded-full hover:bg-accent transition-colors",
                                aria_label: "Next track",
                                onclick: move |evt| { evt.stop_propagation(); music_player::next_track(); },
                                icons::SkipForwardIcon { class: "w-4 h-4" }
                            }
                        }
                    }
                }

                // RIGHT: Utility & Action buttons (Sleep Timer, Queue, Boost/Zap, Share, Minimize, Close)
                div { class: "flex items-center gap-0.5 shrink-0",
                    button {
                        r#type: "button",
                        class: if sleep_active {
                            "h-8 w-8 p-0 hidden md:inline-flex items-center justify-center rounded-full bg-primary/15 text-primary transition-colors"
                        } else {
                            "h-8 w-8 p-0 hidden md:inline-flex items-center justify-center rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition-colors"
                        },
                        title: "Sleep timer",
                        onclick: move |evt| {
                            evt.stop_propagation();
                            music_player::set_active_sheet(ActivePlayerSheet::SleepTimer);
                        },
                        icons::MoonIcon { class: "w-4 h-4" }
                    }
                    button {
                        r#type: "button",
                        class: "relative h-8 w-8 p-0 hidden md:inline-flex items-center justify-center rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition-colors",
                        title: "Up next queue",
                        onclick: move |evt| {
                            evt.stop_propagation();
                            music_player::set_active_sheet(ActivePlayerSheet::Queue);
                        },
                        icons::ListIcon { class: "w-4 h-4" }
                        if queue_len > 1 {
                            span { class: "absolute -top-0.5 -right-0.5 min-w-4 h-4 px-1 rounded-full bg-primary text-primary-foreground text-[9px] font-bold flex items-center justify-center",
                                "{queue_len}"
                            }
                        }
                    }
                    if caps.supports_monetization {
                        button {
                            r#type: "button",
                            class: "h-8 w-8 p-0 hidden md:inline-flex items-center justify-center rounded-full hover:bg-amber-500/15 text-amber-500 transition-colors",
                            title: "{caps.monetization_label}",
                            onclick: move |evt| { evt.stop_propagation(); music_player::show_zap_dialog(); },
                            icons::ZapIcon { class: "w-4 h-4" }
                        }
                    }
                    button {
                        r#type: "button",
                        class: "h-8 w-8 p-0 hidden lg:inline-flex items-center justify-center rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition-colors",
                        title: "Share",
                        onclick: move |evt| { evt.stop_propagation(); show_share_modal.set(true); },
                        icons::ShareIcon { class: "w-4 h-4" }
                    }
                    button {
                        r#type: "button",
                        class: "h-8 w-8 p-0 inline-flex items-center justify-center rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition-colors",
                        title: "Minimize to floating orb",
                        onclick: move |evt| { evt.stop_propagation(); music_player::minimize_to_floating(); },
                        icons::MinimizeIcon { class: "w-4 h-4" }
                    }
                    button {
                        r#type: "button",
                        class: "h-8 w-8 p-0 inline-flex items-center justify-center rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition-colors",
                        title: "Close player",
                        onclick: move |evt| { evt.stop_propagation(); music_player::close_player(); },
                        icons::XIcon { class: "w-4 h-4" }
                    }
                }
            }
        }
        if *show_share_modal.read() {
            ShareModal {
                target: ShareTarget::content(
                    format!("{} - {}", track.title, track.artist),
                    share_url.clone(),
                    share_content_type,
                    track.album_art_url.clone(),
                    None,
                ),
                on_close: move |_| show_share_modal.set(false),
            }
        }
    }
}
