//! Spoken-Word Audio Controls sheet: playback speed (`0.5x–3.0x` slider +
//! presets), per-show speed / skip-intro / skip-outro preferences, Skip Silence,
//! and Voice Boost.

use crate::components::icons;
use crate::components::sheet::{Sheet, SheetContent, SheetSide};
use crate::stores::music_player::{
    self, ActivePlayerSheet, AudioDspStatus, MusicPlayerStateStoreExt, MusicTrack, PlayerProfile,
    ShowPlaybackPrefs, MUSIC_PLAYER,
};
use dioxus::prelude::*;

const SPEED_PRESETS: [f64; 8] = [0.75, 1.0, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0];

fn apply_speed_change(
    track: &MusicTrack,
    supports_per_show_prefs: bool,
    show_prefs: &mut Signal<ShowPlaybackPrefs>,
    next: f64,
) {
    let clamped = ((next * 20.0).round() / 20.0).clamp(0.5, 3.0);
    if supports_per_show_prefs && show_prefs.peek().speed.is_some() {
        let mut p = show_prefs.peek().clone();
        p.speed = Some(clamped);
        show_prefs.set(p.clone());
        music_player::set_show_prefs(track, p);
    } else {
        music_player::set_playback_speed(clamped);
    }
}

#[component]
pub fn AudioControlsSheet() -> Element {
    let store = MUSIC_PLAYER.resolve();
    let track_opt = store.current_track().cloned();
    let mut show_prefs = use_signal(|| {
        track_opt
            .as_ref()
            .map(music_player::get_show_prefs)
            .unwrap_or_default()
    });
    let track_id_for_prefs = track_opt.as_ref().map(|t| t.id.clone());
    use_effect(use_reactive((&track_id_for_prefs,), move |_| {
        let current_opt = MUSIC_PLAYER.resolve().current_track().peek().clone();
        if let Some(current) = current_opt {
            show_prefs.set(music_player::get_show_prefs(&current));
        }
    }));

    let Some(track) = track_opt else {
        return rsx! {};
    };
    let caps = track.capabilities();
    let global_speed = *store.playback_speed().read();
    let skip_silence = *store.skip_silence().read();
    let voice_boost = *store.voice_boost().read();
    let dsp_status = *store.audio_dsp_status().read();
    let effective_speed = if caps.supports_per_show_prefs {
        show_prefs.read().speed.unwrap_or(global_speed)
    } else {
        global_speed
    };
    let use_per_show_speed = show_prefs.read().speed.is_some();

    let close = move || music_player::set_active_sheet(ActivePlayerSheet::None);
    let track_for_slider = track.clone();

    rsx! {
        Sheet {
            open: true,
            on_open_change: move |next: bool| {
                if !next {
                    close();
                }
            },
            SheetContent {
                side: SheetSide::Bottom,
                class: "max-h-[82vh] rounded-t-2xl p-0 bg-background border-t border-border flex flex-col".to_string(),
                style: "gap: 0;",
                aria_label: "Audio controls",
                div { class: "flex items-center justify-between px-5 py-4 border-b border-border",
                    div { class: "flex items-center gap-2",
                        icons::GaugeIcon { class: "w-5 h-5 text-primary" }
                        h3 { class: "text-base font-semibold nb-font-editorial", "Audio Controls" }
                    }
                    button {
                        r#type: "button",
                        class: "p-1.5 rounded-full hover:bg-muted transition",
                        aria_label: "Close audio controls",
                        onclick: move |_| close(),
                        icons::XIcon { class: "w-4 h-4" }
                    }
                }
                div { class: "p-5 space-y-5 overflow-y-auto scrollbar-styled",
                    if caps.supports_variable_speed {
                        div { class: "space-y-3",
                            div { class: "flex items-center justify-between",
                                span { class: "text-xs font-medium uppercase tracking-wider text-muted-foreground",
                                    "Playback Speed"
                                }
                                span { class: "text-lg font-bold font-mono text-primary",
                                    "{effective_speed:.2}x"
                                }
                            }
                            input {
                                r#type: "range",
                                min: "50",
                                max: "300",
                                step: "5",
                                value: "{(effective_speed * 100.0).round() as u32}",
                                class: "w-full h-2 appearance-none bg-secondary rounded-full cursor-pointer accent-primary",
                                oninput: move |evt| {
                                    if let Ok(v) = evt.value().parse::<f64>() {
                                        apply_speed_change(
                                            &track_for_slider,
                                            caps.supports_per_show_prefs,
                                            &mut show_prefs,
                                            v / 100.0,
                                        );
                                    }
                                },
                            }
                            div { class: "grid grid-cols-4 gap-2",
                                for preset in SPEED_PRESETS {
                                    {
                                        let active = (effective_speed - preset).abs() < 0.03;
                                        let t_preset = track.clone();
                                        rsx! {
                                            button {
                                                key: "spd-{preset}",
                                                r#type: "button",
                                                class: if active {
                                                    "py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold transition"
                                                } else {
                                                    "py-2 rounded-xl border border-border bg-card hover:bg-accent text-xs font-medium transition"
                                                },
                                                onclick: move |_| apply_speed_change(
                                                    &t_preset,
                                                    caps.supports_per_show_prefs,
                                                    &mut show_prefs,
                                                    preset,
                                                ),
                                                "{preset}x"
                                            }
                                        }
                                    }
                                }
                            }
                            if caps.supports_per_show_prefs {
                                {
                                    let t_toggle = track.clone();
                                    rsx! {
                                        label { class: "flex items-center justify-between gap-3 pt-1 cursor-pointer text-sm",
                                            span { "Remember speed for this show" }
                                            input {
                                                r#type: "checkbox",
                                                class: "h-4 w-4 rounded border-border accent-primary",
                                                checked: use_per_show_speed,
                                                onchange: move |evt| {
                                                    let mut p = show_prefs.peek().clone();
                                                    p.speed = if evt.checked() { Some(effective_speed) } else { None };
                                                    show_prefs.set(p.clone());
                                                    music_player::set_show_prefs(&t_toggle, p);
                                                },
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Per-show Skip Intro & Skip Outro (podcasts only)
                    if caps.supports_per_show_prefs {
                        div { class: "space-y-3 pt-2 border-t border-border/60",
                            p { class: "text-xs font-medium uppercase tracking-wider text-muted-foreground",
                                "Show Skip Rules"
                            }
                            div { class: "space-y-2",
                                div { class: "flex items-center justify-between text-xs",
                                    span { class: "text-muted-foreground", "Skip Intro" }
                                    span { class: "font-mono font-medium", "{show_prefs.read().skip_intro_secs}s" }
                                }
                                div { class: "flex flex-wrap gap-1.5",
                                    for secs in [0u32, 15, 30, 45, 60, 90] {
                                        {
                                            let active = show_prefs.read().skip_intro_secs == secs;
                                            let t_intro = track.clone();
                                            rsx! {
                                                button {
                                                    key: "intro-{secs}",
                                                    r#type: "button",
                                                    class: if active {
                                                        "px-2.5 py-1 rounded-full bg-primary text-primary-foreground text-xs font-medium"
                                                    } else {
                                                        "px-2.5 py-1 rounded-full border border-border bg-card hover:bg-accent text-xs"
                                                    },
                                                    onclick: move |_| {
                                                        let mut p = show_prefs.peek().clone();
                                                        p.skip_intro_secs = secs;
                                                        show_prefs.set(p.clone());
                                                        music_player::set_show_prefs(&t_intro, p);
                                                    },
                                                    if secs == 0 { "Off" } else { "{secs}s" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            div { class: "space-y-2",
                                div { class: "flex items-center justify-between text-xs",
                                    span { class: "text-muted-foreground", "Skip Outro" }
                                    span { class: "font-mono font-medium", "{show_prefs.read().skip_outro_secs}s" }
                                }
                                div { class: "flex flex-wrap gap-1.5",
                                    for secs in [0u32, 15, 30, 60] {
                                        {
                                            let active = show_prefs.read().skip_outro_secs == secs;
                                            let t_outro = track.clone();
                                            rsx! {
                                                button {
                                                    key: "outro-{secs}",
                                                    r#type: "button",
                                                    class: if active {
                                                        "px-2.5 py-1 rounded-full bg-primary text-primary-foreground text-xs font-medium"
                                                    } else {
                                                        "px-2.5 py-1 rounded-full border border-border bg-card hover:bg-accent text-xs"
                                                    },
                                                    onclick: move |_| {
                                                        let mut p = show_prefs.peek().clone();
                                                        p.skip_outro_secs = secs;
                                                        show_prefs.set(p.clone());
                                                        music_player::set_show_prefs(&t_outro, p);
                                                    },
                                                    if secs == 0 { "Off" } else { "{secs}s" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Audio DSP enhancements
                    if caps.supports_skip_silence || caps.supports_voice_boost {
                        {
                            let dsp_requested = (voice_boost && caps.supports_voice_boost)
                                || (skip_silence && caps.supports_skip_silence);
                            let dsp_unsupported = matches!(dsp_status, AudioDspStatus::Unsupported);
                            let dsp_cors_restricted =
                                dsp_requested && matches!(dsp_status, AudioDspStatus::CrossOriginRestricted);
                            let can_download_offline = matches!(
                                caps.profile,
                                PlayerProfile::Podcast
                                    | PlayerProfile::ScriptureBible
                                    | PlayerProfile::ScriptureQuran
                            );
                            let status_badge = |enabled: bool| -> Option<(&'static str, &'static str)> {
                                if dsp_unsupported {
                                    Some((
                                        "Unsupported",
                                        "bg-muted text-muted-foreground border-border",
                                    ))
                                } else if !enabled {
                                    None
                                } else {
                                    match dsp_status {
                                        AudioDspStatus::Native | AudioDspStatus::WebAudioActive => Some((
                                            "Active",
                                            "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 border-emerald-500/30",
                                        )),
                                        AudioDspStatus::CrossOriginRestricted => Some((
                                            "Unavailable on this stream",
                                            "bg-amber-500/15 text-amber-700 dark:text-amber-300 border-amber-500/30",
                                        )),
                                        AudioDspStatus::Unsupported => Some((
                                            "Unsupported",
                                            "bg-muted text-muted-foreground border-border",
                                        )),
                                        AudioDspStatus::Inactive => None,
                                    }
                                }
                            };
                            rsx! {
                                div { class: "space-y-3 pt-2 border-t border-border/60",
                                    p { class: "text-xs font-medium uppercase tracking-wider text-muted-foreground",
                                        "Speech Enhancement"
                                    }
                                    if caps.supports_voice_boost {
                                        label { class: "flex items-center justify-between gap-3 cursor-pointer p-3 rounded-xl border border-border bg-card",
                                            div { class: "space-y-1 min-w-0",
                                                div { class: "flex items-center flex-wrap gap-2",
                                                    p { class: "text-sm font-medium", "Voice Boost" }
                                                    if let Some((badge_text, badge_cls)) = status_badge(voice_boost) {
                                                        span { class: "text-[10px] font-semibold px-2 py-0.5 rounded-full border {badge_cls}",
                                                            "{badge_text}"
                                                        }
                                                    }
                                                }
                                                p { class: "text-xs text-muted-foreground",
                                                    "Levels quiet speech with dynamic loudness compression."
                                                }
                                            }
                                            input {
                                                r#type: "checkbox",
                                                class: "h-4 w-4 rounded border-border accent-primary shrink-0 disabled:opacity-50",
                                                disabled: dsp_unsupported,
                                                checked: voice_boost && !dsp_unsupported,
                                                onchange: move |evt| music_player::set_voice_boost(evt.checked()),
                                            }
                                        }
                                    }
                                    if caps.supports_skip_silence {
                                        label { class: "flex items-center justify-between gap-3 cursor-pointer p-3 rounded-xl border border-border bg-card",
                                            div { class: "space-y-1 min-w-0",
                                                div { class: "flex items-center flex-wrap gap-2",
                                                    p { class: "text-sm font-medium", "Skip Silence" }
                                                    if let Some((badge_text, badge_cls)) = status_badge(skip_silence) {
                                                        span { class: "text-[10px] font-semibold px-2 py-0.5 rounded-full border {badge_cls}",
                                                            "{badge_text}"
                                                        }
                                                    }
                                                }
                                                p { class: "text-xs text-muted-foreground",
                                                    "Automatically speeds past long pauses between spoken phrases."
                                                }
                                            }
                                            input {
                                                r#type: "checkbox",
                                                class: "h-4 w-4 rounded border-border accent-primary shrink-0 disabled:opacity-50",
                                                disabled: dsp_unsupported,
                                                checked: skip_silence && !dsp_unsupported,
                                                onchange: move |evt| music_player::set_skip_silence(evt.checked()),
                                            }
                                        }
                                    }
                                    if dsp_cors_restricted {
                                        div {
                                            role: "status",
                                            class: "flex items-start gap-2.5 p-3 rounded-xl border border-amber-500/30 bg-amber-500/10 text-xs text-amber-700 dark:text-amber-300",
                                            icons::InfoIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                                            p {
                                                if can_download_offline {
                                                    "This remote stream's host restricts browser audio processing (CORS), so Voice Boost and Skip Silence cannot process it while streaming. Download the episode for offline playback to enable them."
                                                } else {
                                                    "This remote stream's host restricts browser audio processing (CORS), so Voice Boost and Skip Silence cannot process it."
                                                }
                                            }
                                        }
                                    }
                                    if dsp_unsupported {
                                        div {
                                            role: "status",
                                            class: "flex items-start gap-2.5 p-3 rounded-xl border border-border bg-muted/50 text-xs text-muted-foreground",
                                            icons::InfoIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                                            p {
                                                "Web Audio processing is not available in this browser environment, so Voice Boost and Skip Silence are disabled."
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
