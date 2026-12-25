//! Room-scoped bottom audio action bar (`ActionBar`).
//!
//! Positioned inside the room flex column (`sticky bottom-0`) instead of
//! `fixed bottom-0 left-0 right-0 z-50` so it never overlaps sidebars,
//! `MobileBottomBar`, or the chat composer.

use crate::components::icons::{
    ChevronDownIcon, HandIcon, MicrophoneIcon, MicrophoneOffIcon, PhoneOffIcon, SettingsIcon,
    VolumeIcon, VolumeXIcon, ZapIcon,
};
use crate::components::PopoverBackdrop;
use crate::services::nests_audio::room as audio_room;
use crate::stores::nest_room_store::{self, NestRoomStateStoreExt, NEST_ROOM};
use dioxus::prelude::*;

#[derive(Props, Clone, PartialEq)]
pub struct ActionBarProps {
    pub is_connected: bool,
    pub is_muted: bool,
    pub is_publishing: bool,
    pub is_host: bool,
    pub can_moderate: bool,
    pub hand_raised: bool,
    #[props(default = 0)]
    pub speaker_request_count: u32,
    pub on_toggle_mute: EventHandler<()>,
    pub on_leave_stage: EventHandler<()>,
    pub on_raise_hand: EventHandler<()>,
    pub on_open_hands: EventHandler<()>,
    pub on_zap_room: EventHandler<()>,
    pub on_leave: EventHandler<()>,
}

#[component]
pub fn ActionBar(props: ActionBarProps) -> Element {
    let mut show_audio_settings = use_signal(|| false);
    let master_volume = *NEST_ROOM.resolve().master_volume().read();
    let is_deafened = *NEST_ROOM.resolve().is_deafened().read();
    let selected_device = NEST_ROOM.resolve().selected_input_device().read().clone();
    let devices = NEST_ROOM.resolve().available_input_devices().read().clone();

    let open_audio_settings = move |_| {
        let next = !*show_audio_settings.peek();
        show_audio_settings.set(next);
        if next {
            spawn(async move {
                let list = audio_room::list_input_devices().await;
                nest_room_store::set_available_input_devices(list);
            });
        }
    };

    let master_pct = (master_volume * 100.0).round() as i32;

    rsx! {
        div { class: "relative shrink-0 bg-background/95 backdrop-blur-md border-t border-border px-3 py-2.5",
            div { class: "flex items-center justify-between gap-2 max-w-2xl mx-auto",
                // Left cluster: Audio settings (mic picker, master volume, deafen) + Zap
                div { class: "flex items-center gap-1.5",
                    button {
                        r#type: "button",
                        aria_label: "Audio settings",
                        title: "Audio settings",
                        class: if is_deafened {
                            "h-10 px-2.5 rounded-full bg-amber-500/15 text-amber-600 dark:text-amber-400 hover:bg-amber-500/25 flex items-center gap-1.5 text-xs font-medium transition cursor-pointer"
                        } else {
                            "h-10 w-10 rounded-full bg-muted text-foreground hover:bg-accent flex items-center justify-center transition cursor-pointer"
                        },
                        onclick: open_audio_settings,
                        if is_deafened {
                            VolumeXIcon { class: "w-4 h-4".to_string() }
                            span { class: "hidden sm:inline", "Deafened" }
                        } else {
                            SettingsIcon { class: "w-4 h-4".to_string() }
                        }
                    }

                    button {
                        r#type: "button",
                        aria_label: "Zap this Nest",
                        title: "Zap room",
                        class: "h-10 w-10 rounded-full bg-amber-500/12 text-amber-600 dark:text-amber-400 hover:bg-amber-500/20 flex items-center justify-center transition cursor-pointer",
                        onclick: move |_| props.on_zap_room.call(()),
                        ZapIcon { class: "w-4 h-4".to_string() }
                    }
                }

                // Center cluster: Primary speech / hand controls
                div { class: "flex items-center gap-2",
                    if props.is_publishing {
                        button {
                            r#type: "button",
                            aria_label: if props.is_muted { "Unmute microphone" } else { "Mute microphone" },
                            title: if props.is_muted { "Unmute" } else { "Mute" },
                            class: if props.is_muted {
                                "h-11 px-5 rounded-full bg-destructive/15 text-destructive hover:bg-destructive/25 font-semibold text-sm flex items-center gap-2 transition cursor-pointer"
                            } else {
                                "h-11 px-5 rounded-full bg-emerald-500 text-white hover:bg-emerald-600 font-semibold text-sm flex items-center gap-2 shadow-sm transition cursor-pointer"
                            },
                            onclick: move |_| props.on_toggle_mute.call(()),
                            if props.is_muted {
                                MicrophoneOffIcon { class: "w-4 h-4".to_string() }
                                span { "Muted" }
                            } else {
                                MicrophoneIcon { class: "w-4 h-4".to_string() }
                                span { "Live" }
                            }
                        }

                        if !props.is_host {
                            button {
                                r#type: "button",
                                aria_label: "Step down to audience",
                                title: "Leave stage",
                                class: "h-10 px-3 rounded-full bg-muted text-muted-foreground hover:text-foreground hover:bg-accent text-xs font-medium flex items-center gap-1.5 transition cursor-pointer",
                                onclick: move |_| props.on_leave_stage.call(()),
                                ChevronDownIcon { class: "w-3.5 h-3.5".to_string() }
                                span { class: "hidden sm:inline", "Leave Stage" }
                            }
                        }
                    } else if !props.is_host {
                        button {
                            r#type: "button",
                            aria_label: if props.hand_raised { "Cancel speaker request" } else { "Request to speak" },
                            class: if props.hand_raised {
                                "h-11 px-4 rounded-full bg-amber-500/20 text-amber-600 dark:text-amber-400 hover:bg-amber-500/30 font-semibold text-sm flex items-center gap-2 transition cursor-pointer"
                            } else {
                                "h-11 px-4 rounded-full bg-muted text-foreground hover:bg-accent font-medium text-sm flex items-center gap-2 transition cursor-pointer"
                            },
                            onclick: move |_| props.on_raise_hand.call(()),
                            HandIcon { class: "w-4 h-4".to_string() }
                            span {
                                if props.hand_raised { "Hand Raised" } else { "Raise Hand" }
                            }
                        }
                    }

                    if props.can_moderate && props.speaker_request_count > 0 {
                        button {
                            r#type: "button",
                            aria_label: "View {props.speaker_request_count} raised hands",
                            title: "Speaker requests",
                            class: "relative h-10 px-3 rounded-full bg-amber-500/15 text-amber-600 dark:text-amber-400 hover:bg-amber-500/25 flex items-center gap-1.5 text-xs font-semibold transition cursor-pointer",
                            onclick: move |_| props.on_open_hands.call(()),
                            HandIcon { class: "w-4 h-4".to_string() }
                            span { "{props.speaker_request_count}" }
                        }
                    }
                }

                // Right cluster: Leave Room
                button {
                    r#type: "button",
                    aria_label: "Leave Nest audio room",
                    title: "Leave room",
                    class: "h-10 px-3.5 rounded-full bg-destructive text-destructive-foreground hover:bg-destructive/90 font-semibold text-xs flex items-center gap-1.5 transition cursor-pointer",
                    onclick: move |_| props.on_leave.call(()),
                    PhoneOffIcon { class: "w-4 h-4".to_string() }
                    span { class: "hidden sm:inline", "Leave" }
                }
            }

            if *show_audio_settings.read() {
                PopoverBackdrop {
                    on_close: move |_| show_audio_settings.set(false),
                    z_class: "z-50".to_string(),
                    div {
                        class: "fixed bottom-20 left-4 right-4 sm:left-auto sm:right-6 sm:w-80 rounded-2xl bg-card border border-border shadow-2xl p-4 space-y-4 max-h-[60dvh] overflow-y-auto scrollbar-styled",
                        onclick: move |e| e.stop_propagation(),
                        div { class: "flex items-center justify-between",
                            h4 { class: "text-sm font-bold text-foreground", "Audio Controls" }
                            button {
                                r#type: "button",
                                class: if is_deafened {
                                    "px-2.5 py-1 rounded-full text-xs font-semibold bg-amber-500/20 text-amber-600 dark:text-amber-400 cursor-pointer"
                                } else {
                                    "px-2.5 py-1 rounded-full text-xs font-medium bg-muted text-muted-foreground hover:text-foreground cursor-pointer"
                                },
                                onclick: move |_| {
                                    let next = !*NEST_ROOM.resolve().is_deafened().peek();
                                    nest_room_store::set_deafened(next);
                                    let pid = NEST_ROOM.resolve().publisher_id().peek().clone();
                                    if !pid.is_empty() {
                                        spawn(async move {
                                            let _ = audio_room::set_deafened(&pid, next).await;
                                        });
                                    }
                                },
                                if is_deafened { "Undeafen" } else { "Deafen" }
                            }
                        }

                        // Master Volume slider
                        div { class: "space-y-1.5",
                            div { class: "flex items-center justify-between text-xs",
                                span { class: "text-muted-foreground inline-flex items-center gap-1.5",
                                    VolumeIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Room Volume"
                                }
                                span { class: "font-mono text-foreground", "{master_pct}%" }
                            }
                            input {
                                r#type: "range",
                                min: "0",
                                max: "150",
                                value: "{master_pct}",
                                aria_label: "Master room volume",
                                class: "w-full accent-primary cursor-pointer",
                                oninput: move |e: Event<FormData>| {
                                    if let Ok(pct) = e.value().parse::<f32>() {
                                        let vol = (pct / 100.0).clamp(0.0, 1.5);
                                        nest_room_store::set_master_volume(vol);
                                        let pid = NEST_ROOM.resolve().publisher_id().peek().clone();
                                        if !pid.is_empty() {
                                            spawn(async move {
                                                let _ = audio_room::set_master_volume(&pid, vol).await;
                                            });
                                        }
                                    }
                                },
                            }
                        }

                        // Microphone input selector
                        if props.is_publishing {
                            div { class: "space-y-1.5 pt-2 border-t border-border/60",
                                label { class: "text-xs font-medium text-muted-foreground block",
                                    "Microphone Input"
                                }
                                if devices.is_empty() {
                                    p { class: "text-xs text-muted-foreground", "Using system default microphone" }
                                } else {
                                    select {
                                        class: "w-full px-3 py-2 rounded-xl bg-background border border-border text-xs text-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                        value: "{selected_device.clone().unwrap_or_default()}",
                                        onchange: move |e: Event<FormData>| {
                                            let val = e.value();
                                            let next = if val.is_empty() { None } else { Some(val) };
                                            nest_room_store::set_selected_input_device(next.clone());
                                            let pid = NEST_ROOM.resolve().publisher_id().peek().clone();
                                            if !pid.is_empty() {
                                                spawn(async move {
                                                    let _ = audio_room::set_input_device(
                                                        &pid,
                                                        next.as_deref(),
                                                    )
                                                    .await;
                                                });
                                            }
                                        },
                                        option { value: "", "System default" }
                                        for dev in &devices {
                                            option {
                                                key: "{dev.device_id}",
                                                value: "{dev.device_id}",
                                                "{dev.label}"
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
