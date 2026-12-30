//! Per-participant action sheet for Nest stage and audience tiles.
//!
//! Includes per-speaker volume / local hush slider (wired to `set_local_hush`),
//! Zap Speaker (`ZapModal`), View Profile (keeps audio live via `NestMiniBar`),
//! Report / Block, and moderator controls (Promote Speaker, Make/Remove Admin,
//! Move to Audience, Force-Mute `4312 mute`, Kick `4312 kick`).

use crate::components::icons::{
    ChevronDownIcon, CrownIcon, FlagIcon, MicrophoneIcon, MicrophoneOffIcon, ShieldIcon, UserIcon,
    VolumeIcon, VolumeXIcon, XCircleIcon, ZapIcon,
};
use crate::components::viewers::profile::trust_sheet::{ProfileTrustBadge, ProfileTrustSheet};
use crate::components::{ReportModal, Sheet, SheetContent, SheetSide, UserAvatar, ZapModal};
use crate::routes::Route;
use crate::stores::nest_room_store::{self, NestRoomStateStoreExt, NEST_ROOM};
use crate::stores::profiles;
use crate::utils::format::format_npub_short;
use crate::utils::nips::nip19_urls::profile_route_id;
use dioxus::prelude::*;
use nostr::event::Tag;

#[derive(Props, Clone, PartialEq)]
pub struct ParticipantActionSheetProps {
    pub target_pubkey: String,
    pub room_coordinate: String,
    pub room_relays: Vec<String>,
    pub my_pubkey: String,
    pub is_owner: bool,
    pub can_moderate: bool,
    pub is_target_owner: bool,
    pub is_target_admin: bool,
    pub is_target_on_stage: bool,
    pub on_promote: EventHandler<String>,
    pub on_make_admin: EventHandler<String>,
    pub on_demote: EventHandler<String>,
    pub on_force_mute: EventHandler<String>,
    pub on_kick: EventHandler<String>,
    pub on_close: EventHandler<()>,
}

#[component]
pub fn ParticipantActionSheet(props: ParticipantActionSheetProps) -> Element {
    let target_pk = props.target_pubkey.clone();
    let is_me = target_pk.eq_ignore_ascii_case(&props.my_pubkey);
    let meta = profiles::get_profile_tracked(&target_pk);
    if meta.is_none() {
        profiles::queue_profile_request(target_pk.clone());
    }
    let display_name = meta
        .as_ref()
        .and_then(|m| m.display_name.clone().or_else(|| m.name.clone()))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format_npub_short(&target_pk));
    let npub_short = format_npub_short(&target_pk);
    let avatar_url = meta.as_ref().and_then(|m| m.picture.clone());
    let lud16 = meta.as_ref().and_then(|m| m.lud16.clone());
    let lud06 = meta.as_ref().and_then(|m| m.lud06.clone());

    let mut show_zap_modal = use_signal(|| false);
    let mut show_report_modal = use_signal(|| false);
    let mut show_trust_sheet = use_signal(|| false);

    let initial_vol = NEST_ROOM
        .resolve()
        .participant_volumes()
        .peek()
        .get(&target_pk)
        .copied()
        .unwrap_or(1.0);
    let mut local_vol = use_signal(|| initial_vol);

    let max_vol: f32 = if cfg!(feature = "native_audio") {
        2.0
    } else {
        1.0
    };
    let max_pct = (max_vol * 100.0).round() as i32;
    let current_pct = (*local_vol.read() * 100.0).round() as i32;

    let pk_vol = target_pk.clone();
    let apply_volume = move |next_vol: f32| {
        let clamped = next_vol.clamp(0.0, max_vol);
        local_vol.set(clamped);
        let pk = pk_vol.clone();
        nest_room_store::set_participant_volume(pk.clone(), clamped);
        let pid = NEST_ROOM.resolve().publisher_id().peek().clone();
        if !pid.is_empty() {
            spawn(async move {
                let _ = crate::services::nests_audio::room::set_local_hush(&pid, &pk, clamped)
                    .await;
            });
        }
    };

    let pk_for_profile_link = target_pk.clone();
    let pk_for_promote = target_pk.clone();
    let pk_for_admin = target_pk.clone();
    let pk_for_demote = target_pk.clone();
    let pk_for_mute = target_pk.clone();
    let pk_for_kick = target_pk.clone();
    let pk_for_block = target_pk.clone();

    let can_act_on_target = props.can_moderate && !is_me && !props.is_target_owner;

    rsx! {
        Sheet {
            open: true,
            on_open_change: move |open: bool| {
                if !open {
                    props.on_close.call(());
                }
            },
            SheetContent {
                side: SheetSide::Bottom,
                class: "p-0 max-h-[85dvh] flex flex-col".to_string(),
                aria_label: "Participant actions",
                div { class: "p-4 space-y-3 overflow-y-auto scrollbar-styled",
                    // Identity header
                    div { class: "flex items-center gap-3 pb-3 border-b border-border",
                        UserAvatar {
                            picture: avatar_url,
                            name: display_name.clone(),
                            class: "w-12 h-12 rounded-full shrink-0".to_string(),
                            author_pubkey: Some(target_pk.clone()),
                        }
                        div { class: "min-w-0 flex-1",
                            div { class: "flex items-center gap-1.5 flex-wrap",
                                p { class: "text-sm font-semibold text-foreground truncate",
                                    "{display_name}"
                                }
                                if props.is_target_owner {
                                    span { class: "inline-flex items-center gap-0.5 px-1.5 py-0.5 rounded-full text-[10px] font-semibold bg-amber-500/15 text-amber-600 dark:text-amber-400",
                                        CrownIcon { class: "w-3 h-3".to_string() }
                                        "Host"
                                    }
                                } else if props.is_target_admin {
                                    span { class: "inline-flex items-center gap-0.5 px-1.5 py-0.5 rounded-full text-[10px] font-semibold bg-sky-500/15 text-sky-600 dark:text-sky-400",
                                        ShieldIcon { class: "w-3 h-3".to_string() }
                                        "Admin"
                                    }
                                }
                            }
                            p { class: "text-xs text-muted-foreground font-mono truncate mt-0.5",
                                "{npub_short}"
                            }
                            div { class: "mt-1.5",
                                ProfileTrustBadge {
                                    pubkey_hex: target_pk.clone(),
                                    is_own_profile: is_me,
                                    on_open_sheet: move |_| show_trust_sheet.set(true),
                                }
                            }
                        }
                    }

                    // Per-speaker volume / local hush slider (for remote speakers on stage)
                    if !is_me && props.is_target_on_stage {
                        div { class: "p-3 rounded-xl bg-muted/40 border border-border/60 space-y-2",
                            div { class: "flex items-center justify-between text-xs",
                                span { class: "font-medium text-foreground inline-flex items-center gap-1.5",
                                    if current_pct == 0 {
                                        VolumeXIcon { class: "w-4 h-4 text-amber-500".to_string() }
                                    } else {
                                        VolumeIcon { class: "w-4 h-4 text-primary".to_string() }
                                    }
                                    "Speaker Volume (Local)"
                                }
                                span { class: "font-mono text-muted-foreground", "{current_pct}%" }
                            }
                            div { class: "flex items-center gap-2",
                                input {
                                    r#type: "range",
                                    min: "0",
                                    max: "{max_pct}",
                                    value: "{current_pct}",
                                    aria_label: "Volume for {display_name}",
                                    class: "flex-1 accent-primary cursor-pointer",
                                    oninput: {
                                        let mut apply = apply_volume.clone();
                                        move |e: Event<FormData>| {
                                            if let Ok(pct) = e.value().parse::<f32>() {
                                                apply(pct / 100.0);
                                            }
                                        }
                                    },
                                }
                                button {
                                    r#type: "button",
                                    class: "px-2 py-1 text-xs rounded-lg bg-muted hover:bg-accent text-foreground transition cursor-pointer",
                                    onclick: {
                                        let mut apply = apply_volume.clone();
                                        move |_| apply(if current_pct == 0 { 1.0 } else { 0.0 })
                                    },
                                    if current_pct == 0 { "Unmute" } else { "Hush" }
                                }
                            }
                        }
                    }

                    // General participant actions
                    div { class: "space-y-1",
                        Link {
                            to: Route::AddressViewer {
                                address: profile_route_id(&pk_for_profile_link),
                            },
                            onclick: move |_| {
                                nest_room_store::set_minimized(true);
                                props.on_close.call(());
                            },
                            class: "w-full flex items-center gap-3 px-3 py-2.5 rounded-xl hover:bg-accent transition text-left",
                            UserIcon { class: "w-4 h-4 shrink-0 text-muted-foreground".to_string() }
                            div {
                                span { class: "text-sm font-medium block", "View profile" }
                                span { class: "text-[11px] text-muted-foreground block", "Keeps room audio playing in mini-bar" }
                            }
                        }

                        if !is_me {
                            button {
                                r#type: "button",
                                class: "w-full flex items-center gap-3 px-3 py-2.5 rounded-xl hover:bg-accent transition text-left text-amber-600 dark:text-amber-400 cursor-pointer",
                                onclick: move |_| show_zap_modal.set(true),
                                ZapIcon { class: "w-4 h-4 shrink-0".to_string() }
                                span { class: "text-sm font-medium", "Zap {display_name}" }
                            }
                        }
                    }

                    // Host & Admin moderation controls
                    if can_act_on_target {
                        div { class: "pt-2 border-t border-border/60 space-y-1",
                            p { class: "px-3 pb-1 text-[11px] font-semibold uppercase tracking-wider text-muted-foreground",
                                "Moderation"
                            }
                            if props.is_owner && !props.is_target_on_stage {
                                button {
                                    r#type: "button",
                                    class: "w-full flex items-center gap-3 px-3 py-2.5 rounded-xl hover:bg-accent transition text-left text-emerald-600 dark:text-emerald-400 cursor-pointer",
                                    onclick: move |_| {
                                        props.on_promote.call(pk_for_promote.clone());
                                        props.on_close.call(());
                                    },
                                    MicrophoneIcon { class: "w-4 h-4 shrink-0".to_string() }
                                    span { class: "text-sm font-medium", "Invite to speak" }
                                }
                            }
                            if props.is_target_on_stage {
                                button {
                                    r#type: "button",
                                    class: "w-full flex items-center gap-3 px-3 py-2.5 rounded-xl hover:bg-accent transition text-left text-foreground cursor-pointer",
                                    onclick: move |_| {
                                        props.on_force_mute.call(pk_for_mute.clone());
                                        props.on_close.call(());
                                    },
                                    MicrophoneOffIcon { class: "w-4 h-4 shrink-0 text-amber-500".to_string() }
                                    span { class: "text-sm font-medium", "Mute speaker" }
                                }
                                if props.is_owner {
                                    button {
                                        r#type: "button",
                                        class: "w-full flex items-center gap-3 px-3 py-2.5 rounded-xl hover:bg-accent transition text-left text-foreground cursor-pointer",
                                        onclick: move |_| {
                                            props.on_demote.call(pk_for_demote.clone());
                                            props.on_close.call(());
                                        },
                                        ChevronDownIcon { class: "w-4 h-4 shrink-0 text-muted-foreground".to_string() }
                                        span { class: "text-sm font-medium", "Move to audience" }
                                    }
                                }
                            }
                            if props.is_owner {
                                button {
                                    r#type: "button",
                                    class: "w-full flex items-center gap-3 px-3 py-2.5 rounded-xl hover:bg-accent transition text-left text-sky-600 dark:text-sky-400 cursor-pointer",
                                    onclick: move |_| {
                                        if props.is_target_admin {
                                            props.on_demote.call(pk_for_admin.clone());
                                        } else {
                                            props.on_make_admin.call(pk_for_admin.clone());
                                        }
                                        props.on_close.call(());
                                    },
                                    ShieldIcon { class: "w-4 h-4 shrink-0".to_string() }
                                    span { class: "text-sm font-medium",
                                        if props.is_target_admin { "Remove admin role" } else { "Make room admin" }
                                    }
                                }
                            }
                            button {
                                r#type: "button",
                                class: "w-full flex items-center gap-3 px-3 py-2.5 rounded-xl hover:bg-destructive/10 transition text-left text-destructive cursor-pointer",
                                onclick: move |_| {
                                    props.on_kick.call(pk_for_kick.clone());
                                    props.on_close.call(());
                                },
                                XCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                span { class: "text-sm font-medium", "Kick from room" }
                            }
                        }
                    }

                    // Safety controls
                    if !is_me {
                        div { class: "pt-2 border-t border-border/60 space-y-1",
                            button {
                                r#type: "button",
                                class: "w-full flex items-center gap-3 px-3 py-2.5 rounded-xl hover:bg-accent transition text-left text-muted-foreground hover:text-destructive cursor-pointer",
                                onclick: move |_| show_report_modal.set(true),
                                FlagIcon { class: "w-4 h-4 shrink-0".to_string() }
                                span { class: "text-sm", "Report user" }
                            }
                            button {
                                r#type: "button",
                                class: "w-full flex items-center gap-3 px-3 py-2.5 rounded-xl hover:bg-destructive/10 transition text-left text-destructive cursor-pointer",
                                onclick: move |_| {
                                    let pk = pk_for_block.clone();
                                    spawn(async move {
                                        let _ = crate::stores::nostr_client::block_user(pk).await;
                                    });
                                    props.on_close.call(());
                                },
                                XCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                span { class: "text-sm", "Block user" }
                            }
                        }
                    }
                }
            }
        }

        if *show_zap_modal.read() {
            ZapModal {
                recipient_pubkey: target_pk.clone(),
                recipient_name: display_name.clone(),
                lud16,
                lud06,
                event_id: None,
                relay_hints: Some(props.room_relays.clone()),
                extra_tags: vec![Tag::custom("a", [props.room_coordinate.as_str()])],
                on_close: move |_| show_zap_modal.set(false),
            }
        }

        if *show_report_modal.read() {
            ReportModal {
                event_id: props.room_coordinate.clone(),
                author_pubkey: target_pk.clone(),
                on_close: move |_| show_report_modal.set(false),
            }
        }

        if *show_trust_sheet.read() {
            {
                let empty_ore = use_signal(|| None);
                rsx! {
                    ProfileTrustSheet {
                        open: show_trust_sheet,
                        pubkey_hex: target_pk.clone(),
                        display_name: display_name.clone(),
                        ore_stats: empty_ore,
                    }
                }
            }
        }
    }
}
