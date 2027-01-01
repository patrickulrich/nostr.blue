//! Isolated 3-slot warm video carousel (`prev` / `current` / `next`).
//!
//! Reads zero interaction, side-panel, or scrubber signals so likes, comments,
//! and 60 fps progress compositing never re-render mounted `<video>` elements.

use crate::components::icons::EyeOffIcon;
use crate::components::video::{VideoPreloadMode, VideoSurface, VideoSurfaceMode};
use crate::stores::ui::settings_store::SensitiveContentPolicy;
use crate::utils::video_kinds::{CaptionTrack, ParsedVideo};
use dioxus::prelude::*;
use std::rc::Rc;

/// Precomputed per-slot view model so `div { key: "slot-{slot.slot_id_hex}", ... }`
/// sits directly as the root element of `for slot in props.slots` (preserving
/// Dioxus keyed diffing across slide transitions).
#[derive(Clone, PartialEq)]
pub(crate) struct VertsSlotRender {
    pub rel_offset: isize,
    pub is_cur: bool,
    pub slot_id_hex: String,
    pub cw_id: String,
    pub slot_dom_id: String,
    pub slot_ident: String,
    pub slot_parsed: Rc<ParsedVideo>,
    pub cw_reason: Option<Option<String>>,
    pub cw_labels: Vec<String>,
    pub cw_policy: SensitiveContentPolicy,
    pub cw_locked: bool,
    pub slot_active: bool,
    pub preload_mode: VideoPreloadMode,
    pub override_url: Option<String>,
    pub stale_failover_nonce: u64,
    pub detected_dimensions_override: Option<(u32, u32)>,
}

#[derive(Props, Clone, PartialEq)]
pub(crate) struct VertsSlotStageProps {
    pub slots: Vec<VertsSlotRender>,
    pub is_muted: bool,
    pub loop_video: bool,
    pub captions_enabled: bool,
    pub playback_rate: f64,
    pub external_bridge: bool,
    pub on_stage_tap: EventHandler<MouseEvent>,
    pub on_playing: EventHandler<bool>,
    pub on_pause: EventHandler<bool>,
    pub on_ended: EventHandler<bool>,
    pub on_autoplay_blocked: EventHandler<bool>,
    pub on_all_failed: EventHandler<(bool, String)>,
    pub on_skip: EventHandler<()>,
    pub on_reveal_cw: EventHandler<String>,
    pub on_captions_available: EventHandler<bool>,
    pub on_captions_resolved: EventHandler<(String, Vec<CaptionTrack>)>,
}

#[component]
pub(crate) fn VertsSlotStage(props: VertsSlotStageProps) -> Element {
    rsx! {
        for slot in props.slots {
            div {
                key: "slot-{slot.slot_id_hex}",
                "data-verts-slot": "",
                "data-rel-offset": "{slot.rel_offset}",
                class: "absolute inset-0 w-full h-full transition-transform duration-200 ease-out motion-reduce:transition-none",
                style: format!("transform: translate3d(0, {}%, 0);", slot.rel_offset * 100),
                onclick: move |e| {
                    if slot.is_cur && !slot.cw_locked {
                        e.stop_propagation();
                        props.on_stage_tap.call(e);
                    }
                },
                VideoSurface {
                    video_dom_id: slot.slot_dom_id.clone(),
                    parsed: (*slot.slot_parsed).clone(),
                    identity_key: slot.slot_ident,
                    active: slot.slot_active,
                    preload_mode: slot.preload_mode,
                    mode: VideoSurfaceMode::ShortLoop,
                    muted: props.is_muted,
                    loop_video: props.loop_video,
                    native_controls: false,
                    smart_aspect_fit: true,
                    captions_enabled: props.captions_enabled,
                    playback_rate: props.playback_rate,
                    override_url: slot.override_url,
                    external_bridge: props.external_bridge,
                    disable_native_tracks: true,
                    stale_failover_nonce: slot.stale_failover_nonce,
                    detected_dimensions_override: slot.detected_dimensions_override,
                    on_playing: move |_| props.on_playing.call(slot.is_cur),
                    on_pause: move |_| props.on_pause.call(slot.is_cur),
                    on_ended: move |_| props.on_ended.call(slot.is_cur),
                    on_autoplay_blocked: move |_| props.on_autoplay_blocked.call(slot.is_cur),
                    on_all_failed: move |reason: String| {
                        props.on_all_failed.call((slot.is_cur, reason));
                    },
                    on_skip: move |_| props.on_skip.call(()),
                    on_captions_available: move |avail| {
                        if slot.is_cur {
                            props.on_captions_available.call(avail);
                        }
                    },
                    on_captions_resolved: {
                        let dom = slot.slot_dom_id.clone();
                        move |tracks| props.on_captions_resolved.call((dom.clone(), tracks))
                    },
                }

                // Content warning gate honoring SensitiveContentPolicy (`Blur` vs `Hide`)
                if slot.cw_locked {
                    div {
                        class: if slot.cw_policy == SensitiveContentPolicy::Hide {
                            "absolute inset-0 z-20 bg-black flex flex-col items-center justify-center p-6 text-center gap-3"
                        } else {
                            "absolute inset-0 z-20 bg-black/80 backdrop-blur-xl flex flex-col items-center justify-center p-6 text-center gap-3"
                        },
                        "data-verts-no-swipe": "",
                        onclick: move |e| e.stop_propagation(),
                        div { class: "w-12 h-12 rounded-full bg-white/10 flex items-center justify-center",
                            EyeOffIcon { class: "w-6 h-6 text-amber-400".to_string() }
                        }
                        p { class: "text-sm font-semibold",
                            if slot.cw_policy == SensitiveContentPolicy::Hide {
                                "Sensitive content hidden"
                            } else {
                                "Sensitive content"
                            }
                        }
                        if let Some(Some(reason_text)) = slot.cw_reason {
                            p { class: "text-xs text-white/75 max-w-xs", "{reason_text}" }
                        }
                        if !slot.cw_labels.is_empty() {
                            div { class: "flex flex-wrap items-center justify-center gap-1.5 max-w-xs",
                                for lbl in slot.cw_labels {
                                    span {
                                        key: "slbl-{lbl}",
                                        class: "px-2 py-0.5 rounded-full bg-amber-500/20 text-amber-300 text-[11px] font-medium",
                                        "{lbl}"
                                    }
                                }
                            }
                        }
                        div { class: "flex items-center gap-2 pt-1",
                            button {
                                r#type: "button",
                                class: "px-4 py-2 rounded-full bg-white text-black text-xs font-semibold hover:bg-white/90 transition cursor-pointer",
                                onclick: move |_| props.on_reveal_cw.call(slot.cw_id.clone()),
                                "Show video"
                            }
                            button {
                                r#type: "button",
                                class: "px-4 py-2 rounded-full bg-white/15 hover:bg-white/25 text-white text-xs font-medium transition cursor-pointer",
                                onclick: move |_| props.on_skip.call(()),
                                "Skip"
                            }
                        }
                    }
                }
            }
        }
    }
}
