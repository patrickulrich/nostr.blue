//! Path-inspired Expanded Audio Player (`PlayerExpanded`):
//! - Ambient blurred cover-art halo & swipe-down-to-collapse gesture
//! - Isolated leaf reactivity (zero 4 Hz root re-renders!)
//! - Chapter artwork swap + clickable chapter URL pill + Bible `Verse N` context
//! - Adaptive 5-slot transport driven strictly by `PlayerProfile` / `TrackCapabilities`
//! - Volume slider restored on live radio; Loop/Shuffle shown ONLY on Music
//! - Utility Row (Speed/Audio Controls, Sleep Timer, Monetization, Clip Maker,
//!   Alternate Enclosures, Offline Download, Share, Close)
//! - Lower tabbed drawer: Up Next | Chapters/Verses | Transcript | Show Notes

use crate::components::icons;
use crate::components::music::FALLBACK_ART_URL;
use crate::components::{ShareKind, ShareModal, ShareTarget};
use crate::stores::music_player::{
    self, ActivePlayerSheet, LoopMode, MusicPlayerStateStoreExt, MusicTrack, PlayerProfile,
    PlayerViewMode, SleepTimerState, MUSIC_PLAYER,
};
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;

use super::player_bar::ChapterArtwork;
use super::queue_drawer::QueueListBody;
use super::{format_time, ExpandedSeekBar};

#[derive(Clone, Copy, PartialEq, Eq)]
enum DrawerTab {
    Queue,
    Chapters,
    Transcript,
    Notes,
}

/// Isolated active chapter / verse pill & link leaf.
#[component]
fn ActiveMarkerBanner(track: MusicTrack) -> Element {
    let store = MUSIC_PLAYER.resolve();
    let markers_sig = store.active_markers();
    let markers = markers_sig.read();
    let active = if !markers.is_empty() {
        let t = *store.current_time().read();
        music_player::active_marker_at(&markers, t).cloned()
    } else {
        None
    };
    drop(markers);

    let Some(marker) = active else {
        return rsx! {};
    };

    rsx! {
        div { class: "mt-2 flex items-center justify-center gap-2 flex-wrap",
            span { class: "px-2.5 py-0.5 rounded-full text-xs font-medium bg-primary/12 text-primary border border-primary/20 max-w-xs truncate",
                "{marker.title}"
            }
            if let Some(ref link_url) = marker.url
                && (link_url.starts_with("https://") || link_url.starts_with("http://"))
            {
                a {
                    href: "{link_url}",
                    target: "_blank",
                    rel: "noopener noreferrer",
                    class: "px-2.5 py-0.5 rounded-full text-xs font-medium bg-muted hover:bg-accent text-foreground border border-border transition",
                    "Open Chapter Link"
                }
            }
        }
    }
}

/// Isolated chapters / Bible verses list tab subscribing to `current_time` only when visible.
#[component]
fn ExpandedMarkersList() -> Element {
    let store = MUSIC_PLAYER.resolve();
    let markers: Vec<_> = store
        .active_markers()
        .read()
        .iter()
        .filter(|m| m.toc)
        .cloned()
        .collect();
    let current_time = *store.current_time().read();
    let active_idx = if !markers.is_empty() {
        let idx = markers
            .partition_point(|m| m.start_time <= current_time + 0.05)
            .saturating_sub(1);
        Some(idx)
    } else {
        None
    };

    if markers.is_empty() {
        return rsx! {
            p { class: "text-sm text-muted-foreground text-center py-6",
                "No chapters or verse markers available for this item."
            }
        };
    }

    rsx! {
        div { class: "space-y-1.5",
            for (idx, m) in markers.iter().enumerate() {
                {
                    let is_active = active_idx == Some(idx);
                    let start = m.start_time;
                    rsx! {
                        button {
                            key: "exp-m-{idx}",
                            r#type: "button",
                            class: if is_active {
                                "w-full flex items-center justify-between gap-3 px-3 py-2.5 rounded-xl bg-primary/12 border border-primary/30 text-left transition"
                            } else {
                                "w-full flex items-center justify-between gap-3 px-3 py-2.5 rounded-xl hover:bg-muted/60 text-left transition"
                            },
                            onclick: move |_| music_player::seek_to(start),
                            div { class: "flex items-center gap-2.5 min-w-0",
                                if let Some(ref img) = m.img {
                                    img {
                                        src: "{img}",
                                        alt: "{m.title}",
                                        class: "w-8 h-8 rounded-lg object-cover shrink-0",
                                        referrerpolicy: "no-referrer",
                                    }
                                }
                                span { class: if is_active { "text-xs font-semibold text-primary truncate" } else { "text-xs font-medium truncate" },
                                    "{m.title}"
                                }
                            }
                            span { class: "text-[11px] font-mono text-muted-foreground shrink-0",
                                "{format_time(start)}"
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(feature = "podcasts")]
#[component]
fn ExpandedTranscriptTab(transcripts: Vec<crate::utils::podcast::TranscriptRef>) -> Element {
    let store = MUSIC_PLAYER.resolve();
    let current_time = *store.current_time().read();
    rsx! {
        crate::components::PodcastTranscript {
            transcripts,
            current_time,
        }
    }
}

#[component]
pub fn PlayerExpanded() -> Element {
    let overlay = crate::components::overlay::use_overlay(60);
    crate::components::overlay::use_focus_return(overlay);
    let mut show_share_modal = use_signal(|| false);
    let mut drawer_tab = use_signal(|| DrawerTab::Queue);
    let mut swipe_start_y = use_signal(|| None::<f64>);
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
    let queue_len = store.playlist().read().len();
    let has_markers = store.active_markers().read().iter().any(|m| m.toc);
    let sleep_active = *store.sleep_timer().read() != SleepTimerState::Off;
    let active_sheet = *store.active_sheet().read();

    let art_url = track
        .album_art_url
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| FALLBACK_ART_URL.to_string());
    let safe_bg = nostrblue_protocol::css_safe_url(&art_url);

    let share_url = track.share_url();
    let share_content_type = match &track.source {
        crate::stores::nostr_music::TrackSource::NostrPodcast { .. }
        | crate::stores::nostr_music::TrackSource::RssPodcast { .. } => ShareKind::PodcastEpisode,
        crate::stores::nostr_music::TrackSource::Radio { .. } => ShareKind::RadioStation,
        crate::stores::nostr_music::TrackSource::Bible { .. } => ShareKind::BibleVerse,
        crate::stores::nostr_music::TrackSource::Quran { .. } => ShareKind::QuranAyah,
        _ => ShareKind::MusicTrack,
    };

    let header_eyebrow = match caps.profile {
        PlayerProfile::Podcast => "Podcast Episode",
        PlayerProfile::LivePodcast => "Live Podcast",
        PlayerProfile::Music => "Now Playing",
        PlayerProfile::LiveRadio => "Live Radio",
        PlayerProfile::ScriptureBible => "Bible Audio",
        PlayerProfile::ScriptureQuran => "Quran Recitation",
    };

    let has_transcripts = cfg!(feature = "podcasts") && !track.transcripts.is_empty();
    let has_notes = track
        .description
        .as_deref()
        .is_some_and(|d| !d.trim().is_empty());
    let show_enclosure_picker = active_sheet == ActivePlayerSheet::AlternateEnclosures;

    rsx! {
        div {
            class: "fixed inset-0 bg-background flex flex-col overflow-hidden",
            style: "z-index: {overlay.z_index()}",
            role: "dialog",
            aria_modal: "true",
            aria_label: "Now playing",
            tabindex: "-1",
            onmounted: move |evt| async move {
                let _ = evt.set_focus(true).await;
            },
            onkeydown: move |evt: KeyboardEvent| {
                if evt.key() == Key::Escape && overlay.is_top() {
                    evt.stop_propagation();
                    if !music_player::dismiss_active_sheet() {
                        music_player::set_view_mode(PlayerViewMode::Bar);
                    }
                }
            },
            crate::components::overlay::OverlayShown { overlay }

            // Ambient blurred cover-art wash
            if let Some(ref bg_url) = safe_bg {
                div {
                    class: "nb-audio-ambient-halo-bg opacity-25 dark:opacity-30 pointer-events-none",
                    style: "background-image: url('{bg_url}');",
                }
            }

            // Swipeable Header Bar
            div {
                class: "relative z-10 flex items-center justify-between px-4 pt-safe-top pb-2 border-b border-border/40 bg-background/60 backdrop-blur-md touch-none",
                onpointerdown: move |evt: Event<PointerData>| {
                    swipe_start_y.set(Some(evt.client_coordinates().y));
                },
                onpointerup: move |evt: Event<PointerData>| {
                    if let Some(start_y) = *swipe_start_y.peek()
                        && evt.client_coordinates().y - start_y > 72.0
                    {
                        music_player::set_view_mode(PlayerViewMode::Bar);
                    }
                    swipe_start_y.set(None);
                },
                button {
                    r#type: "button",
                    class: "h-10 w-10 p-0 inline-flex items-center justify-center rounded-full hover:bg-accent transition-colors",
                    aria_label: "Collapse player",
                    onclick: move |_| music_player::set_view_mode(PlayerViewMode::Bar),
                    icons::ChevronDownIcon { class: "w-5 h-5" }
                }
                div { class: "flex flex-col items-center",
                    div { class: "w-8 h-1 rounded-full bg-muted-foreground/30 mb-1" }
                    span { class: "text-[11px] text-muted-foreground uppercase tracking-wider font-semibold",
                        "{header_eyebrow}"
                    }
                }
                button {
                    r#type: "button",
                    class: "h-10 w-10 p-0 inline-flex items-center justify-center rounded-full hover:bg-accent transition-colors",
                    title: "Minimize to floating orb",
                    onclick: move |_| music_player::minimize_to_floating(),
                    icons::MinimizeIcon { class: "w-4 h-4" }
                }
            }

            // Scrollable Main Content + Lower Tabbed Drawer
            div { class: "relative z-10 flex-1 overflow-y-auto scrollbar-minimal",
                div { class: "max-w-lg mx-auto w-full px-6 py-6 flex flex-col items-center",
                    // Artwork (swaps smoothly to chapter image when active)
                    div { class: "w-60 h-60 sm:w-72 sm:h-72 rounded-2xl overflow-hidden bg-muted shadow-2xl border border-border/50 mb-6 shrink-0",
                        ChapterArtwork {
                            fallback_art: art_url.clone(),
                            alt: track.title.clone(),
                            class: "w-full h-full object-cover".to_string(),
                        }
                    }

                    // Track Info + Context Banner
                    div { class: "w-full text-center mb-5",
                        div { class: "flex items-center justify-center gap-2 mb-1",
                            if track.is_live_stream {
                                span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[10px] font-bold uppercase bg-red-500/15 text-red-500 shrink-0",
                                    span { class: "w-1.5 h-1.5 rounded-full bg-red-500 animate-pulse" }
                                    "LIVE"
                                }
                            }
                            h2 { class: "text-xl font-bold nb-font-editorial truncate",
                                if track.is_live_stream {
                                    if let Some(ref np) = now_playing {
                                        if let Some(display) = np.display_string() {
                                            "{display}"
                                        } else {
                                            "{track.title}"
                                        }
                                    } else {
                                        "{track.title}"
                                    }
                                } else {
                                    "{track.title}"
                                }
                            }
                        }
                        p { class: "text-sm text-muted-foreground truncate",
                            if let Some(show_route) = track.get_show_route() {
                                Link {
                                    to: show_route,
                                    onclick: move |_| music_player::set_view_mode(PlayerViewMode::Bar),
                                    class: "hover:text-foreground hover:underline",
                                    "{track.artist}"
                                }
                            } else if let Some(artist_id) = &track.artist_id {
                                Link {
                                    to: crate::route_paths::music_artist(&(artist_id.clone())),
                                    onclick: move |_| music_player::set_view_mode(PlayerViewMode::Bar),
                                    class: "hover:text-foreground hover:underline",
                                    "{track.artist}"
                                }
                            } else {
                                "{track.context_subtitle(None)}"
                            }
                        }
                        ActiveMarkerBanner { track: track.clone() }
                        if let Some(ref error) = playback_error {
                            p { class: "text-xs text-destructive mt-2 flex items-center justify-center gap-1.5",
                                icons::AlertTriangleIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                "{error}"
                            }
                        } else if is_buffering {
                            p { class: "text-xs text-muted-foreground mt-2 flex items-center justify-center gap-1.5",
                                icons::RefreshIcon { class: "w-3.5 h-3.5 animate-spin shrink-0".to_string() }
                                "Buffering…"
                            }
                        }
                    }

                    // Scrubber (isolated leaf) OR Live Edge Reconnect Pill
                    if caps.supports_seek {
                        ExpandedSeekBar {}
                    } else if track.is_live_stream {
                        div { class: "w-full flex items-center justify-center mb-5",
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-2 px-4 py-1.5 rounded-full text-xs font-semibold bg-red-500/12 text-red-500 border border-red-500/30 hover:bg-red-500/20 transition",
                                onclick: move |_| music_player::reconnect_live_stream(),
                                span { class: "w-2 h-2 rounded-full bg-red-500 animate-pulse" }
                                "Live Edge · Reconnect"
                            }
                        }
                    }

                    // Adaptive 5-Slot Transport Row
                    div { class: "flex items-center justify-center gap-3 mb-6",
                        // Slot 1 (far left)
                        if caps.supports_loop_shuffle {
                            {
                                let loop_mode = *store.loop_mode().read();
                                let loop_active = loop_mode != LoopMode::None;
                                rsx! {
                                    button {
                                        r#type: "button",
                                        class: if loop_active {
                                            "h-10 w-10 p-0 inline-flex items-center justify-center rounded-full text-primary bg-primary/10 transition-colors"
                                        } else {
                                            "h-10 w-10 p-0 inline-flex items-center justify-center rounded-full hover:bg-accent transition-colors"
                                        },
                                        title: match loop_mode {
                                            LoopMode::None => "Repeat off",
                                            LoopMode::Queue => "Repeat queue",
                                            LoopMode::Track => "Repeat track",
                                        },
                                        onclick: move |_| music_player::toggle_loop(),
                                        match loop_mode {
                                            LoopMode::Track => rsx! { icons::RepeatOneIcon { class: "w-[18px] h-[18px]" } },
                                            _ => rsx! { icons::Repeat2Icon { class: "w-[18px] h-[18px]" } },
                                        }
                                    }
                                }
                            }
                        } else if caps.supports_skip_buttons && (has_markers || queue_len > 1) {
                            button {
                                r#type: "button",
                                class: "h-10 w-10 p-0 inline-flex items-center justify-center rounded-full hover:bg-accent transition-colors",
                                title: if has_markers { "Previous chapter / verse" } else { "Previous" },
                                onclick: move |_| {
                                    if has_markers {
                                        music_player::jump_prev_marker();
                                    } else {
                                        music_player::previous_track();
                                    }
                                },
                                icons::SkipBackIcon { class: "w-4 h-4" }
                            }
                        }

                        // Slot 2 (inner left)
                        if caps.supports_skip_buttons {
                            button {
                                r#type: "button",
                                class: "h-12 w-12 p-0 inline-flex items-center justify-center rounded-full hover:bg-accent transition-colors",
                                title: "Rewind 15s",
                                onclick: move |_| music_player::skip_backward(caps.skip_back_secs),
                                icons::Rewind15Icon { class: "w-5 h-5" }
                            }
                        } else if !track.is_live_stream || queue_len > 1 {
                            button {
                                r#type: "button",
                                class: "h-12 w-12 p-0 inline-flex items-center justify-center rounded-full hover:bg-accent transition-colors",
                                title: if track.is_live_stream { "Previous station" } else { "Previous track" },
                                onclick: move |_| music_player::previous_track(),
                                icons::SkipBackIcon { class: "w-5 h-5" }
                            }
                        }

                        // Slot 3 (center Play/Pause)
                        button {
                            r#type: "button",
                            class: "h-16 w-16 p-0 inline-flex items-center justify-center rounded-full bg-primary hover:bg-primary/90 text-primary-foreground transition-colors shadow-lg",
                            aria_label: if is_playing { "Pause" } else { "Play" },
                            onclick: move |_| music_player::toggle_play(),
                            if is_playing {
                                icons::PauseIcon { class: "w-6 h-6" }
                            } else {
                                icons::PlayIcon { class: "w-6 h-6" }
                            }
                        }

                        // Slot 4 (inner right)
                        if caps.supports_skip_buttons {
                            button {
                                r#type: "button",
                                class: "h-12 w-12 p-0 inline-flex items-center justify-center rounded-full hover:bg-accent transition-colors",
                                title: "Forward {caps.skip_forward_secs as u32}s",
                                onclick: move |_| music_player::skip_forward(caps.skip_forward_secs),
                                icons::Forward15Icon { class: "w-5 h-5" }
                            }
                        } else if !track.is_live_stream || queue_len > 1 {
                            button {
                                r#type: "button",
                                class: "h-12 w-12 p-0 inline-flex items-center justify-center rounded-full hover:bg-accent transition-colors",
                                title: if track.is_live_stream { "Next station" } else { "Next track" },
                                onclick: move |_| music_player::next_track(),
                                icons::SkipForwardIcon { class: "w-5 h-5" }
                            }
                        }

                        // Slot 5 (far right)
                        if caps.supports_loop_shuffle {
                            {
                                let shuffle_active = *store.shuffle_enabled().read();
                                rsx! {
                                    button {
                                        r#type: "button",
                                        class: if shuffle_active {
                                            "h-10 w-10 p-0 inline-flex items-center justify-center rounded-full text-primary bg-primary/10 transition-colors"
                                        } else {
                                            "h-10 w-10 p-0 inline-flex items-center justify-center rounded-full hover:bg-accent transition-colors"
                                        },
                                        title: if shuffle_active { "Shuffle on" } else { "Shuffle off" },
                                        onclick: move |_| music_player::toggle_shuffle(),
                                        icons::ShuffleIcon { class: "w-[18px] h-[18px]" }
                                    }
                                }
                            }
                        } else if caps.supports_skip_buttons && (has_markers || queue_len > 1) {
                            button {
                                r#type: "button",
                                class: "h-10 w-10 p-0 inline-flex items-center justify-center rounded-full hover:bg-accent transition-colors",
                                title: if has_markers { "Next chapter / verse" } else { "Next" },
                                onclick: move |_| {
                                    if has_markers {
                                        music_player::jump_next_marker();
                                    } else {
                                        music_player::next_track();
                                    }
                                },
                                icons::SkipForwardIcon { class: "w-4 h-4" }
                            }
                        }
                    }

                    // Volume control (RESTORED for ALL profiles including Live Radio!)
                    div { class: "w-full flex items-center gap-2.5 mb-5 px-2",
                        button {
                            r#type: "button",
                            class: "h-8 w-8 p-0 inline-flex items-center justify-center rounded-full hover:bg-accent transition-colors shrink-0",
                            aria_label: if is_muted { "Unmute" } else { "Mute" },
                            onclick: move |_| music_player::toggle_mute(),
                            if is_muted {
                                icons::VolumeXIcon { class: "w-4 h-4" }
                            } else {
                                icons::VolumeIcon { class: "w-4 h-4" }
                            }
                        }
                        input {
                            r#type: "range",
                            min: "0",
                            max: "100",
                            value: "{(volume * 100.0) as u32}",
                            class: "flex-1 h-1.5 appearance-none bg-secondary rounded-full cursor-pointer accent-primary",
                            oninput: move |evt| {
                                if let Ok(value) = evt.value().parse::<f64>() {
                                    music_player::set_volume(value / 100.0);
                                }
                            },
                        }
                    }

                    // Utility Action Row
                    div { class: "w-full flex flex-wrap items-center justify-center gap-2 mb-6",
                        if caps.supports_variable_speed || caps.supports_voice_boost {
                            button {
                                r#type: "button",
                                class: "h-9 px-3.5 inline-flex items-center gap-1.5 rounded-full border border-border bg-card/80 hover:bg-accent text-xs font-semibold font-mono transition",
                                onclick: move |_| music_player::set_active_sheet(ActivePlayerSheet::AudioControls),
                                icons::GaugeIcon { class: "w-4 h-4 text-primary" }
                                if caps.supports_variable_speed {
                                    "{effective_speed:.2}x"
                                } else {
                                    "Audio"
                                }
                            }
                        }
                        button {
                            r#type: "button",
                            class: if sleep_active {
                                "h-9 px-3.5 inline-flex items-center gap-1.5 rounded-full border border-primary/40 bg-primary/12 text-primary text-xs font-semibold transition"
                            } else {
                                "h-9 px-3.5 inline-flex items-center gap-1.5 rounded-full border border-border bg-card/80 hover:bg-accent text-xs font-medium transition"
                            },
                            onclick: move |_| music_player::set_active_sheet(ActivePlayerSheet::SleepTimer),
                            icons::MoonIcon { class: "w-4 h-4" }
                            "Sleep"
                        }
                        if caps.supports_monetization {
                            button {
                                r#type: "button",
                                class: "h-9 px-3.5 inline-flex items-center gap-1.5 rounded-full bg-amber-500/15 hover:bg-amber-500/25 text-amber-600 dark:text-amber-400 border border-amber-500/30 text-xs font-semibold transition",
                                onclick: move |_| music_player::show_zap_dialog(),
                                icons::ZapIcon { class: "w-4 h-4" }
                                "{caps.monetization_label}"
                            }
                        }
                        if caps.supports_clip_maker {
                            button {
                                r#type: "button",
                                class: "h-9 px-3.5 inline-flex items-center gap-1.5 rounded-full border border-border bg-card/80 hover:bg-accent text-xs font-medium transition",
                                onclick: move |_| music_player::set_active_sheet(ActivePlayerSheet::ClipMaker),
                                icons::SparklesIcon { class: "w-4 h-4" }
                                "Clip"
                            }
                        }
                        if !track.alternate_enclosures.is_empty() {
                            button {
                                r#type: "button",
                                class: "h-9 px-3.5 inline-flex items-center gap-1.5 rounded-full border border-border bg-card/80 hover:bg-accent text-xs font-medium transition",
                                onclick: move |_| {
                                    let next = if show_enclosure_picker {
                                        ActivePlayerSheet::None
                                    } else {
                                        ActivePlayerSheet::AlternateEnclosures
                                    };
                                    music_player::set_active_sheet(next);
                                },
                                "Format ({track.alternate_enclosures.len()})"
                            }
                        }
                        if !track.is_live_stream {
                            crate::components::downloads::DownloadButton {
                                track: track.clone(),
                                class: "h-9 w-9 border border-border bg-card/80".to_string(),
                            }
                        }
                        button {
                            r#type: "button",
                            class: "h-9 px-3 inline-flex items-center gap-1.5 rounded-full border border-border bg-card/80 hover:bg-accent text-xs font-medium transition",
                            onclick: move |_| show_share_modal.set(true),
                            icons::ShareIcon { class: "w-4 h-4" }
                            "Share"
                        }
                        button {
                            r#type: "button",
                            class: "h-9 px-3 inline-flex items-center gap-1.5 rounded-full border border-border bg-card/80 hover:bg-destructive/15 text-destructive text-xs font-medium transition",
                            onclick: move |_| music_player::close_player(),
                            icons::XIcon { class: "w-4 h-4" }
                            {tr("common.close")}
                        }
                    }

                    // Alternate Enclosure Switcher inline card
                    if show_enclosure_picker && !track.alternate_enclosures.is_empty() {
                        div { class: "w-full mb-5 p-3.5 rounded-2xl border border-border bg-card/90 space-y-2",
                            p { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                                "Alternate Media Sources"
                            }
                            for (i, alt) in track.alternate_enclosures.iter().enumerate() {
                                {
                                    let active = track.media_url == alt.url;
                                    let url_c = alt.url.clone();
                                    let label = alt
                                        .title
                                        .clone()
                                        .unwrap_or_else(|| alt.enclosure_type.clone());
                                    rsx! {
                                        button {
                                            key: "alt-enc-{i}",
                                            r#type: "button",
                                            class: if active {
                                                "w-full flex items-center justify-between px-3 py-2 rounded-xl bg-primary/12 border border-primary/30 text-xs font-medium"
                                            } else {
                                                "w-full flex items-center justify-between px-3 py-2 rounded-xl hover:bg-muted text-xs"
                                            },
                                            onclick: move |_| {
                                                music_player::select_alternate_enclosure(url_c.clone());
                                                music_player::set_active_sheet(ActivePlayerSheet::None);
                                            },
                                            span { class: "truncate", "{label}" }
                                            if let Some(br) = alt.bitrate {
                                                span { class: "font-mono text-muted-foreground shrink-0 ml-2",
                                                    "{br} kbps"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Lower Tabbed Drawer (Up Next | Chapters | Transcript | Show Notes)
                    div { class: "w-full rounded-2xl border border-border/70 bg-card/60 backdrop-blur-xs overflow-hidden mb-10",
                        div { class: "flex items-center gap-1 p-1.5 border-b border-border/60 overflow-x-auto scrollbar-hide",
                            button {
                                r#type: "button",
                                class: if *drawer_tab.read() == DrawerTab::Queue {
                                    "px-3 py-1.5 rounded-xl bg-primary text-primary-foreground text-xs font-semibold whitespace-nowrap transition"
                                } else {
                                    "px-3 py-1.5 rounded-xl text-muted-foreground hover:text-foreground text-xs font-medium whitespace-nowrap transition"
                                },
                                onclick: move |_| drawer_tab.set(DrawerTab::Queue),
                                "{tr(\"audio.queue\")} ({queue_len})"
                            }
                            if has_markers {
                                button {
                                    r#type: "button",
                                    class: if *drawer_tab.read() == DrawerTab::Chapters {
                                        "px-3 py-1.5 rounded-xl bg-primary text-primary-foreground text-xs font-semibold whitespace-nowrap transition"
                                    } else {
                                        "px-3 py-1.5 rounded-xl text-muted-foreground hover:text-foreground text-xs font-medium whitespace-nowrap transition"
                                    },
                                    onclick: move |_| drawer_tab.set(DrawerTab::Chapters),
                                    if caps.profile == PlayerProfile::ScriptureBible {
                                        "Verses"
                                    } else {
                                        {tr("audio.chapters")}
                                    }
                                }
                            }
                            if has_transcripts {
                                button {
                                    r#type: "button",
                                    class: if *drawer_tab.read() == DrawerTab::Transcript {
                                        "px-3 py-1.5 rounded-xl bg-primary text-primary-foreground text-xs font-semibold whitespace-nowrap transition"
                                    } else {
                                        "px-3 py-1.5 rounded-xl text-muted-foreground hover:text-foreground text-xs font-medium whitespace-nowrap transition"
                                    },
                                    onclick: move |_| drawer_tab.set(DrawerTab::Transcript),
                                    {tr("audio.transcript")}
                                }
                            }
                            if has_notes {
                                button {
                                    r#type: "button",
                                    class: if *drawer_tab.read() == DrawerTab::Notes {
                                        "px-3 py-1.5 rounded-xl bg-primary text-primary-foreground text-xs font-semibold whitespace-nowrap transition"
                                    } else {
                                        "px-3 py-1.5 rounded-xl text-muted-foreground hover:text-foreground text-xs font-medium whitespace-nowrap transition"
                                    },
                                    onclick: move |_| drawer_tab.set(DrawerTab::Notes),
                                    "Show Notes"
                                }
                            }
                        }
                        div { class: "p-4 max-h-80 overflow-y-auto scrollbar-styled",
                            match *drawer_tab.read() {
                                DrawerTab::Queue => rsx! { QueueListBody {} },
                                DrawerTab::Chapters => rsx! { ExpandedMarkersList {} },
                                DrawerTab::Transcript => {
                                    #[cfg(feature = "podcasts")]
                                    {
                                        rsx! {
                                            ExpandedTranscriptTab {
                                                transcripts: track.transcripts.clone(),
                                            }
                                        }
                                    }
                                    #[cfg(not(feature = "podcasts"))]
                                    {
                                        rsx! {}
                                    }
                                }
                                DrawerTab::Notes => {
                                    if let Some(ref desc) = track.description {
                                        let plain_notes = html_to_plain_paragraphs(desc);
                                        rsx! {
                                            div { class: "space-y-2.5 text-sm text-muted-foreground leading-relaxed whitespace-pre-wrap break-words",
                                                "{plain_notes}"
                                            }
                                        }
                                    } else {
                                        rsx! {
                                            p { class: "text-sm text-muted-foreground text-center py-4",
                                                "No show notes available."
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

/// Convert HTML show notes into clean, readable plain text paragraphs without `dangerous_inner_html`.
fn html_to_plain_paragraphs(raw: &str) -> String {
    let with_breaks = raw
        .replace("<br>", "\n")
        .replace("<br/>", "\n")
        .replace("<br />", "\n")
        .replace("</p>", "\n\n")
        .replace("</li>", "\n")
        .replace("</div>", "\n");
    let mut out = String::with_capacity(with_breaks.len());
    let mut in_tag = false;
    for ch in with_breaks.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    let decoded = out
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ");
    let mut cleaned = String::with_capacity(decoded.len());
    let mut blank_run = 0u8;
    for line in decoded.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if blank_run == 0 && !cleaned.is_empty() {
                cleaned.push('\n');
            }
            blank_run = blank_run.saturating_add(1);
        } else {
            if !cleaned.is_empty() {
                cleaned.push('\n');
            }
            cleaned.push_str(trimmed);
            blank_run = 0;
        }
    }
    cleaned
}
