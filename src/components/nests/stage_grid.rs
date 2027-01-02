use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{
    CrownIcon, MicrophoneIcon, MicrophoneOffIcon, ShieldIcon, VolumeXIcon,
};
use crate::components::UserAvatar;
use crate::hooks::{use_long_press, DEFAULT_LONG_PRESS_MS};
use crate::stores::nest_room_store::{NestRoomStateStoreExt, NEST_ROOM};
use crate::stores::profiles;
use crate::utils::format::format_npub_short;
use crate::utils::nips::nip53::{MeetingSpace, RoomPresence};
use dioxus::prelude::*;
use std::collections::HashSet;

#[derive(Props, Clone, PartialEq)]
pub struct StageGridProps {
    pub space: MeetingSpace,
    pub participants: Vec<RoomPresence>,
    pub my_pubkey: String,
    pub is_publishing: bool,
    pub is_muted: bool,
    /// Pubkeys whose decoded audio level is currently above the speaking threshold.
    pub speaking_now: HashSet<String>,
    /// Callback fired when the user taps, right-clicks, or long-presses a stage
    /// tile (opens `ParticipantActionSheet` without navigating away or killing audio).
    pub on_participant_action: EventHandler<String>,
}

#[component]
pub fn StageGrid(props: StageGridProps) -> Element {
    let mut speakers: Vec<RoomPresence> = props
        .participants
        .iter()
        .filter(|p| p.publishing || p.onstage)
        .cloned()
        .collect();

    // Ensure the local user appears on stage immediately when publishing even
    // before their own kind-10312 echo returns from relays.
    if props.is_publishing
        && !props.my_pubkey.is_empty()
        && !speakers
            .iter()
            .any(|p| p.pubkey.eq_ignore_ascii_case(&props.my_pubkey))
    {
        speakers.insert(
            0,
            RoomPresence {
                event_id: String::new(),
                pubkey: props.my_pubkey.clone(),
                created_at: 0,
                room_coordinate: props.space.coordinate.clone(),
                hand_raised: false,
                muted: props.is_muted,
                publishing: true,
                onstage: true,
            },
        );
    }

    // Sort host first, then admins, then actively speaking, then alphabetical.
    speakers.sort_compact_by(|a, b| {
        let rank = |pk: &str| -> u8 {
            if props.space.is_host(pk) {
                0
            } else if props
                .space
                .role_of(pk)
                .is_some_and(|r| r.eq_ignore_ascii_case("admin"))
            {
                1
            } else {
                2
            }
        };
        rank(&a.pubkey)
            .cmp(&rank(&b.pubkey))
            .then_with(|| {
                props
                    .speaking_now
                    .contains(&b.pubkey)
                    .cmp(&props.speaking_now.contains(&a.pubkey))
            })
            .then_with(|| a.pubkey.cmp(&b.pubkey))
    });

    let participant_volumes = NEST_ROOM.resolve().participant_volumes().read().clone();

    rsx! {
        div { class: "space-y-3",
            div { class: "flex items-center justify-between",
                h3 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                    "On Stage ({speakers.len()})"
                }
            }
            if speakers.is_empty() {
                div { class: "rounded-2xl border border-dashed border-border/70 bg-muted/20 py-6 px-4 text-center",
                    p { class: "text-xs text-muted-foreground",
                        "No one is on stage yet"
                    }
                }
            } else {
                div { class: "grid grid-cols-3 sm:grid-cols-4 md:grid-cols-5 gap-3",
                    for speaker in &speakers {
                        {
                            let is_me = speaker.pubkey.eq_ignore_ascii_case(&props.my_pubkey);
                            let is_muted_now = if is_me { props.is_muted } else { speaker.muted };
                            let local_vol = participant_volumes
                                .get(&speaker.pubkey)
                                .copied()
                                .unwrap_or(1.0);
                            let role_label = if props.space.is_host(&speaker.pubkey) {
                                StageRole::Host
                            } else if props
                                .space
                                .role_of(&speaker.pubkey)
                                .is_some_and(|r| r.eq_ignore_ascii_case("admin"))
                            {
                                StageRole::Admin
                            } else {
                                StageRole::Speaker
                            };
                            rsx! {
                                StageTile {
                                    key: "{speaker.pubkey}",
                                    participant: speaker.clone(),
                                    is_me,
                                    is_muted: is_muted_now,
                                    is_speaking: props.speaking_now.contains(&speaker.pubkey) && !is_muted_now,
                                    is_locally_hushed: !is_me && local_vol < 0.99,
                                    role: role_label,
                                    on_action: props.on_participant_action,
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StageRole {
    Host,
    Admin,
    Speaker,
}

#[component]
fn StageTile(
    participant: RoomPresence,
    is_me: bool,
    is_muted: bool,
    is_speaking: bool,
    is_locally_hushed: bool,
    role: StageRole,
    on_action: EventHandler<String>,
) -> Element {
    let pubkey = participant.pubkey.clone();
    let meta = profiles::get_profile_tracked(&pubkey);
    if meta.is_none() {
        profiles::queue_profile_request(pubkey.clone());
    }
    let display_name = meta
        .as_ref()
        .and_then(|m| m.display_name.clone().or_else(|| m.name.clone()))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format_npub_short(&pubkey));
    let avatar_url = meta.and_then(|m| m.picture);

    // 3-state speaking ring: active emerald glow, live subtle ring, muted subtle border.
    let ring_class = if is_speaking {
        "ring-[3px] ring-emerald-500 shadow-[0_0_16px_rgba(16,185,129,0.45)]"
    } else if !is_muted && participant.publishing {
        "ring-2 ring-primary/40"
    } else {
        "ring-2 ring-border"
    };

    let pk_click = pubkey.clone();
    let pk_ctx = pubkey.clone();
    let pk_lp = pubkey.clone();
    let (on_touch_start, on_touch_move, on_touch_end, on_touch_cancel) = use_long_press(
        use_callback(move |_: ()| on_action.call(pk_lp.clone())),
        DEFAULT_LONG_PRESS_MS,
    );

    rsx! {
        button {
            r#type: "button",
            class: "group flex flex-col items-center gap-1.5 p-2 rounded-2xl hover:bg-accent/60 transition cursor-pointer text-center focus:outline-hidden focus:ring-2 focus:ring-primary/40",
            aria_label: "Actions for {display_name}",
            onclick: move |_| on_action.call(pk_click.clone()),
            oncontextmenu: move |e: MouseEvent| {
                if cfg!(feature = "mobile_platform") {
                    return;
                }
                e.prevent_default();
                e.stop_propagation();
                on_action.call(pk_ctx.clone());
            },
            ontouchstart: on_touch_start,
            ontouchmove: on_touch_move,
            ontouchend: on_touch_end,
            ontouchcancel: on_touch_cancel,

            div { class: "relative",
                UserAvatar {
                    picture: avatar_url,
                    name: display_name.clone(),
                    class: format!("w-16 h-16 rounded-full transition-shadow {ring_class}"),
                    author_pubkey: Some(pubkey.clone()),
                }
                if is_muted {
                    div {
                        class: "absolute -bottom-1 -right-1 w-6 h-6 rounded-full bg-card border-2 border-background shadow-xs flex items-center justify-center text-muted-foreground",
                        title: "Muted",
                        MicrophoneOffIcon { class: "w-3.5 h-3.5".to_string() }
                    }
                } else if is_speaking {
                    div {
                        class: "absolute -bottom-1 -right-1 w-6 h-6 rounded-full bg-emerald-500 text-white border-2 border-background shadow-xs flex items-center justify-center",
                        title: "Speaking",
                        MicrophoneIcon { class: "w-3.5 h-3.5".to_string() }
                    }
                }
                if is_locally_hushed {
                    div {
                        class: "absolute -bottom-1 -left-1 w-5 h-5 rounded-full bg-amber-500/90 text-white border-2 border-background flex items-center justify-center",
                        title: "Locally hushed",
                        VolumeXIcon { class: "w-3 h-3".to_string() }
                    }
                }
                if is_me {
                    span {
                        class: "absolute -top-1 -right-1 px-1.5 py-0.5 rounded-full bg-blue-500 text-white text-[9px] font-bold border-2 border-background leading-none",
                        "YOU"
                    }
                }
            }

            div { class: "w-full min-w-0 space-y-0.5",
                p { class: "text-xs font-medium text-foreground truncate",
                    "{display_name}"
                }
                div { class: "flex items-center justify-center gap-1 text-[10px] font-medium",
                    match role {
                        StageRole::Host => rsx! {
                            span { class: "inline-flex items-center gap-0.5 text-amber-600 dark:text-amber-400",
                                CrownIcon { class: "w-3 h-3".to_string() }
                                "Host"
                            }
                        },
                        StageRole::Admin => rsx! {
                            span { class: "inline-flex items-center gap-0.5 text-sky-600 dark:text-sky-400",
                                ShieldIcon { class: "w-3 h-3".to_string() }
                                "Admin"
                            }
                        },
                        StageRole::Speaker => rsx! {
                            span { class: "text-muted-foreground", "Speaker" }
                        },
                    }
                }
            }
        }
    }
}
