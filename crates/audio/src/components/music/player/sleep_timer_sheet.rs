//! Two-mode Sleep Timer sheet (countdown clock with 10s smooth fade-out OR
//! end of current track/episode/chapter).

use crate::components::icons;
use crate::components::sheet::{Sheet, SheetContent, SheetSide};
use crate::stores::music_player::{
    self, ActivePlayerSheet, MusicPlayerStateStoreExt, SleepTimerState, MUSIC_PLAYER,
};
use dioxus::prelude::*;

fn format_countdown(secs: u64) -> String {
    let mins = secs / 60;
    let rem = secs % 60;
    if mins >= 60 {
        format!("{}h {:02}m", mins / 60, mins % 60)
    } else {
        format!("{}:{:02}", mins, rem)
    }
}

#[component]
pub fn SleepTimerSheet() -> Element {
    let store = MUSIC_PLAYER.resolve();
    let timer = store.sleep_timer().cloned();
    let has_markers = store.active_markers().read().iter().any(|m| m.toc);
    let track = store.current_track().cloned();
    let mut custom_mins = use_signal(String::new);
    let mut now_secs = use_signal(crate::platform::timestamp::now_secs);

    use_future(move || async move {
        loop {
            crate::platform::timer::sleep_ms(1000).await;
            now_secs.set(crate::platform::timestamp::now_secs());
        }
    });

    let remaining = music_player::sleep_timer_remaining_secs(timer, *now_secs.read());
    let is_live = track.as_ref().is_some_and(|t| t.is_live_stream);

    let close = move || music_player::set_active_sheet(ActivePlayerSheet::None);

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
                class: "max-h-[76vh] rounded-t-2xl p-0 bg-background border-t border-border flex flex-col".to_string(),
                style: "gap: 0;",
                aria_label: "Sleep timer",
                div { class: "flex items-center justify-between px-5 py-4 border-b border-border",
                    div { class: "flex items-center gap-2",
                        icons::MoonIcon { class: "w-5 h-5 text-primary" }
                        h3 { class: "text-base font-semibold nb-font-editorial", "Sleep Timer" }
                    }
                    button {
                        r#type: "button",
                        class: "p-1.5 rounded-full hover:bg-muted transition",
                        aria_label: "Close sleep timer",
                        onclick: move |_| close(),
                        icons::XIcon { class: "w-4 h-4" }
                    }
                }
                div { class: "p-5 space-y-5 overflow-y-auto scrollbar-styled",
                    // Active status banner
                    match timer {
                        SleepTimerState::Countdown { .. } => {
                            let rem = remaining.unwrap_or(0);
                            rsx! {
                                div { class: "flex items-center justify-between p-3.5 rounded-xl bg-primary/10 border border-primary/25",
                                    div {
                                        p { class: "text-xs text-muted-foreground", "Pausing with 10s smooth fade-out in" }
                                        p { class: "text-xl font-bold font-mono text-primary", "{format_countdown(rem)}" }
                                    }
                                    div { class: "flex items-center gap-2",
                                        button {
                                            r#type: "button",
                                            class: "px-3 py-1.5 rounded-full bg-primary text-primary-foreground text-xs font-medium hover:bg-primary/90 transition",
                                            onclick: move |_| music_player::extend_sleep_timer(5),
                                            "+5m"
                                        }
                                        button {
                                            r#type: "button",
                                            class: "px-3 py-1.5 rounded-full bg-muted text-foreground text-xs font-medium hover:bg-muted/80 transition",
                                            onclick: move |_| music_player::cancel_sleep_timer(),
                                            "Off"
                                        }
                                    }
                                }
                            }
                        }
                        SleepTimerState::EndOfTrack => rsx! {
                            div { class: "flex items-center justify-between p-3.5 rounded-xl bg-primary/10 border border-primary/25",
                                div {
                                    p { class: "text-sm font-medium text-primary", "Stopping at end of current item" }
                                    p { class: "text-xs text-muted-foreground", "Playback will pause automatically when it finishes." }
                                }
                                button {
                                    r#type: "button",
                                    class: "px-3 py-1.5 rounded-full bg-muted text-foreground text-xs font-medium hover:bg-muted/80 transition",
                                    onclick: move |_| music_player::cancel_sleep_timer(),
                                    "Off"
                                }
                            }
                        },
                        SleepTimerState::EndOfChapter => rsx! {
                            div { class: "flex items-center justify-between p-3.5 rounded-xl bg-primary/10 border border-primary/25",
                                div {
                                    p { class: "text-sm font-medium text-primary", "Stopping at end of current chapter" }
                                    p { class: "text-xs text-muted-foreground", "Playback will pause at the next chapter boundary." }
                                }
                                button {
                                    r#type: "button",
                                    class: "px-3 py-1.5 rounded-full bg-muted text-foreground text-xs font-medium hover:bg-muted/80 transition",
                                    onclick: move |_| music_player::cancel_sleep_timer(),
                                    "Off"
                                }
                            }
                        },
                        SleepTimerState::Off => rsx! {},
                    }

                    // Quick countdown presets
                    div { class: "space-y-2.5",
                        p { class: "text-xs font-medium uppercase tracking-wider text-muted-foreground",
                            "Countdown"
                        }
                        div { class: "grid grid-cols-4 gap-2",
                            for mins in [15u64, 30, 45, 60] {
                                button {
                                    key: "sleep-{mins}",
                                    r#type: "button",
                                    class: "py-2.5 rounded-xl border border-border bg-card hover:bg-accent text-sm font-medium transition",
                                    onclick: move |_| {
                                        music_player::set_sleep_timer_minutes(mins);
                                        close();
                                    },
                                    "{mins}m"
                                }
                            }
                        }
                        form {
                            class: "flex items-center gap-2 pt-1",
                            onsubmit: move |evt: FormEvent| {
                                evt.prevent_default();
                                let parsed = custom_mins.read().trim().parse::<u64>();
                                if let Ok(m) = parsed
                                    && m > 0
                                    && m <= 600
                                {
                                    music_player::set_sleep_timer_minutes(m);
                                    custom_mins.set(String::new());
                                    close();
                                }
                            },
                            input {
                                r#type: "number",
                                min: "1",
                                max: "600",
                                placeholder: "Custom minutes…",
                                class: "flex-1 px-3 py-2 text-sm rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                value: "{custom_mins}",
                                oninput: move |e| custom_mins.set(e.value()),
                            }
                            button {
                                r#type: "submit",
                                class: "px-4 py-2 rounded-xl bg-primary text-primary-foreground text-sm font-medium hover:bg-primary/90 transition",
                                "Set"
                            }
                        }
                    }

                    // End-of-item / End-of-chapter mode (non-live tracks)
                    if !is_live {
                        div { class: "space-y-2",
                            p { class: "text-xs font-medium uppercase tracking-wider text-muted-foreground",
                                "Stop Automatically"
                            }
                            button {
                                r#type: "button",
                                class: "w-full flex items-center justify-between px-4 py-3 rounded-xl border border-border bg-card hover:bg-accent text-sm font-medium transition",
                                onclick: move |_| {
                                    music_player::set_sleep_timer_end_of_track();
                                    close();
                                },
                                span { "End of current episode / track" }
                                if timer == SleepTimerState::EndOfTrack {
                                    icons::CheckIcon { class: "w-4 h-4 text-primary" }
                                }
                            }
                            if has_markers {
                                button {
                                    r#type: "button",
                                    class: "w-full flex items-center justify-between px-4 py-3 rounded-xl border border-border bg-card hover:bg-accent text-sm font-medium transition",
                                    onclick: move |_| {
                                        music_player::set_sleep_timer_end_of_chapter();
                                        close();
                                    },
                                    span { "End of current chapter / verse" }
                                    if timer == SleepTimerState::EndOfChapter {
                                        icons::CheckIcon { class: "w-4 h-4 text-primary" }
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
