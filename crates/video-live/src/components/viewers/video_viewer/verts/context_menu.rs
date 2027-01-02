//! Desktop right-click context menu for the `/videos/verts` stage.
//!
//! Only mounted on non-mobile targets (`!cfg!(feature = "mobile_platform")`).
//! Uses `PopoverBackdrop` for click-away dismissal without raw fullscreen traps.

use crate::components::icons::{
    CopyIcon, ExternalLinkIcon, EyeOffIcon, FlagIcon, ListIcon, PauseIcon, PlayIcon, SettingsIcon,
    SparklesIcon, VolumeIcon, VolumeXIcon,
};
use crate::components::PopoverBackdrop;
use crate::platform::clipboard::copy_to_clipboard;
use crate::stores::ui::settings_store::VertsPrefetchMode;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};

#[derive(Props, Clone, PartialEq)]
pub(crate) struct VertsContextMenuProps {
    pub open: bool,
    pub x: f64,
    pub y: f64,
    pub is_paused: bool,
    pub is_muted: bool,
    pub playback_speed_pct: u16,
    pub captions_enabled: bool,
    pub supports_unseen_first: bool,
    pub unseen_first: bool,
    pub prefetch_mode: VertsPrefetchMode,
    pub has_signer: bool,
    pub is_own_short: bool,
    pub route_id: String,
    pub on_close: EventHandler<()>,
    pub on_toggle_play: EventHandler<()>,
    pub on_toggle_mute: EventHandler<()>,
    pub on_cycle_speed: EventHandler<()>,
    pub on_toggle_captions: EventHandler<()>,
    pub on_toggle_unseen_first: EventHandler<()>,
    pub on_cycle_prefetch: EventHandler<()>,
    pub on_open_save_list: EventHandler<()>,
    pub on_hide_short: EventHandler<()>,
    pub on_open_report: EventHandler<()>,
}

#[component]
pub(crate) fn VertsContextMenu(props: VertsContextMenuProps) -> Element {
    if !props.open {
        return rsx! {};
    }
    let toast = consume_toast();
    let nav = navigator();
    let speed_label = match props.playback_speed_pct {
        50 => "0.5×",
        75 => "0.75×",
        125 => "1.25×",
        150 => "1.5×",
        200 => "2×",
        _ => "1×",
    };
    let prefetch_label = match props.prefetch_mode {
        VertsPrefetchMode::Auto => "Auto",
        VertsPrefetchMode::WifiOnly => "Wi-Fi",
        VertsPrefetchMode::Off => "Off",
    };
    let left_px = props.x.clamp(12.0, 920.0);
    let top_px = props.y.clamp(56.0, 560.0);

    rsx! {
        PopoverBackdrop {
            on_close: move |_| props.on_close.call(()),
        }
        div {
            role: "menu",
            "data-verts-no-swipe": "",
            class: "fixed z-50 w-56 bg-zinc-950/95 text-white border border-white/15 rounded-2xl shadow-2xl backdrop-blur-xl py-1.5 text-xs",
            style: format!("left: {left_px:.0}px; top: {top_px:.0}px;"),
            onclick: move |e| e.stop_propagation(),
            button {
                r#type: "button",
                role: "menuitem",
                class: "w-full px-3 py-2 flex items-center gap-2.5 hover:bg-white/10 text-left transition cursor-pointer",
                onclick: move |_| {
                    props.on_close.call(());
                    props.on_toggle_play.call(());
                },
                if props.is_paused {
                    PlayIcon { class: "w-3.5 h-3.5 text-white/80".to_string() }
                    span { "Play" }
                } else {
                    PauseIcon { class: "w-3.5 h-3.5 text-white/80".to_string() }
                    span { "Pause" }
                }
            }
            button {
                r#type: "button",
                role: "menuitem",
                class: "w-full px-3 py-2 flex items-center gap-2.5 hover:bg-white/10 text-left transition cursor-pointer",
                onclick: move |_| {
                    props.on_close.call(());
                    props.on_toggle_mute.call(());
                },
                if props.is_muted {
                    VolumeIcon { class: "w-3.5 h-3.5 text-white/80".to_string() }
                    span { "Unmute" }
                } else {
                    VolumeXIcon { class: "w-3.5 h-3.5 text-white/80".to_string() }
                    span { "Mute" }
                }
            }
            button {
                r#type: "button",
                role: "menuitem",
                class: "w-full px-3 py-2 flex items-center justify-between gap-2 hover:bg-white/10 text-left transition cursor-pointer",
                onclick: move |_| {
                    props.on_close.call(());
                    props.on_cycle_speed.call(());
                },
                div { class: "flex items-center gap-2.5",
                    SettingsIcon { class: "w-3.5 h-3.5 text-white/80".to_string() }
                    span { "Playback speed" }
                }
                span { class: "text-white/60 font-medium", "{speed_label}" }
            }
            button {
                r#type: "button",
                role: "menuitem",
                class: "w-full px-3 py-2 flex items-center justify-between gap-2 hover:bg-white/10 text-left transition cursor-pointer",
                onclick: move |_| {
                    props.on_close.call(());
                    props.on_toggle_captions.call(());
                },
                span { class: "pl-6", "Captions (CC)" }
                span { class: "text-white/60 font-medium", if props.captions_enabled { "On" } else { "Off" } }
            }
            if props.supports_unseen_first {
                button {
                    r#type: "button",
                    role: "menuitem",
                    class: "w-full px-3 py-2 flex items-center justify-between gap-2 hover:bg-white/10 text-left transition cursor-pointer",
                    onclick: move |_| {
                        props.on_close.call(());
                        props.on_toggle_unseen_first.call(());
                    },
                    div { class: "flex items-center gap-2.5",
                        SparklesIcon { class: "w-3.5 h-3.5 text-white/80".to_string() }
                        span { "Feed order" }
                    }
                    span { class: "text-white/60 font-medium",
                        if props.unseen_first { "Unseen" } else { "Newest" }
                    }
                }
            }
            button {
                r#type: "button",
                role: "menuitem",
                class: "w-full px-3 py-2 flex items-center justify-between gap-2 hover:bg-white/10 text-left transition cursor-pointer",
                onclick: move |_| {
                    props.on_close.call(());
                    props.on_cycle_prefetch.call(());
                },
                span { class: "pl-6", "Lookahead prefetch" }
                span { class: "text-white/60 font-medium", "{prefetch_label}" }
            }
            div { class: "my-1 border-t border-white/10" }
            button {
                r#type: "button",
                role: "menuitem",
                class: "w-full px-3 py-2 flex items-center gap-2.5 hover:bg-white/10 text-left transition cursor-pointer",
                onclick: {
                    let addr = props.route_id.clone();
                    move |_| {
                        props.on_close.call(());
                        let uri = format!("nostr:{addr}");
                        spawn(async move {
                            if copy_to_clipboard(&uri).await.is_ok() {
                                toast.success("Copied Nostr link".to_string(), ToastOptions::new());
                            }
                        });
                    }
                },
                CopyIcon { class: "w-3.5 h-3.5 text-white/80".to_string() }
                span { "Copy Nostr Link" }
            }
            button {
                r#type: "button",
                role: "menuitem",
                class: "w-full px-3 py-2 flex items-center gap-2.5 hover:bg-white/10 text-left transition cursor-pointer",
                onclick: {
                    let addr = props.route_id.clone();
                    move |_| {
                        props.on_close.call(());
                        nav.push(crate::route_paths::address(&addr));
                    }
                },
                ExternalLinkIcon { class: "w-3.5 h-3.5 text-white/80".to_string() }
                span { "Open Direct Permalink" }
            }
            if props.has_signer {
                button {
                    r#type: "button",
                    role: "menuitem",
                    class: "w-full px-3 py-2 flex items-center gap-2.5 hover:bg-white/10 text-left transition cursor-pointer",
                    onclick: move |_| {
                        props.on_close.call(());
                        props.on_open_save_list.call(());
                    },
                    ListIcon { class: "w-3.5 h-3.5 text-white/80".to_string() }
                    span { "Save to Video List" }
                }
            }
            button {
                r#type: "button",
                role: "menuitem",
                class: "w-full px-3 py-2 flex items-center gap-2.5 hover:bg-white/10 text-left transition cursor-pointer",
                onclick: move |_| {
                    props.on_close.call(());
                    props.on_hide_short.call(());
                },
                EyeOffIcon { class: "w-3.5 h-3.5 text-white/80".to_string() }
                span { "Show less / Hide" }
            }
            if props.has_signer && !props.is_own_short {
                button {
                    r#type: "button",
                    role: "menuitem",
                    class: "w-full px-3 py-2 flex items-center gap-2.5 hover:bg-white/10 text-left text-red-400 transition cursor-pointer",
                    onclick: move |_| {
                        props.on_close.call(());
                        props.on_open_report.call(());
                    },
                    FlagIcon { class: "w-3.5 h-3.5".to_string() }
                    span { "Report Content" }
                }
            }
        }
    }
}
