//! Docked persistent audio mini-bar for an active NIP-53 Nest session.
//!
//! Mounted in `src/routes/layout.rs`. Visible whenever the user is joined to a
//! Nest audio room and browsing elsewhere in the app (profiles, Home, DMs,
//! Communities, etc.) so audio never interrupts on navigation.

use crate::components::icons::{
    MicrophoneIcon, MicrophoneOffIcon, PhoneOffIcon, WavesIcon,
};
use crate::components::nests::session_host::{leave_active_nest_session, toggle_active_nest_mute};
use crate::components::{ConfirmModal, UserAvatar};
use crate::routes::Route;
use crate::stores::auth_store;
use crate::stores::nest_room_store::{self, NestRoomStateStoreExt, NEST_ROOM};
use crate::stores::profiles;
use crate::utils::format::format_npub_short;
use crate::utils::nips::nip53::{rebuild_meeting_space_tags, RoomStatus};
use dioxus::prelude::*;

#[component]
pub fn NestMiniBar() -> Element {
    let current_route = use_route::<Route>();
    let mut show_host_confirm = use_signal(|| false);

    let is_joined = *NEST_ROOM.resolve().is_joined().read();
    if !is_joined {
        return rsx! {};
    }
    let active_naddr = NEST_ROOM.resolve().naddr().read().clone();
    if active_naddr.is_empty() {
        return rsx! {};
    }

    // Hide while viewing the active Nest itself.
    let viewing_this_nest = match &current_route {
        Route::AddressViewer { address } => {
            address.trim_start_matches("nostr:") == active_naddr.trim_start_matches("nostr:")
        }
        Route::NestDetail { naddr } => {
            naddr.trim_start_matches("nostr:") == active_naddr.trim_start_matches("nostr:")
        }
        _ => false,
    };
    if viewing_this_nest {
        return rsx! {};
    }

    let space = NEST_ROOM.resolve().space().read().clone();
    let is_publishing = *NEST_ROOM.resolve().is_publishing().read();
    let is_muted = *NEST_ROOM.resolve().is_muted().read();
    let invite_pending = *NEST_ROOM.resolve().speaker_invite_pending().read();
    let participants = NEST_ROOM.resolve().participants().read().clone();
    let speaking_now = NEST_ROOM.resolve().speaking_now().read().clone();

    let my_pk = auth_store::AUTH_STATE
        .read()
        .pubkey
        .clone()
        .unwrap_or_default();
    let is_host = space.as_ref().is_some_and(|ms| ms.is_host(&my_pk));

    let room_title = space
        .as_ref()
        .map(|s| s.room_name.clone())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "Live Audio Nest".to_string());
    let listener_count = participants.len().max(1);

    // Pick up to 2 speaker/host avatars (prioritizing actively speaking peers).
    let mut avatar_pks: Vec<String> = speaking_now.iter().cloned().collect();
    if avatar_pks.is_empty() {
        for p in &participants {
            if (p.publishing || p.onstage) && !avatar_pks.contains(&p.pubkey) {
                avatar_pks.push(p.pubkey.clone());
            }
            if avatar_pks.len() >= 2 {
                break;
            }
        }
    }
    if avatar_pks.is_empty()
        && let Some(ref ms) = space
    {
        avatar_pks.push(ms.pubkey.clone());
    }
    avatar_pks.truncate(2);

    let handle_leave = move |_: Event<MouseData>| {
        if is_host {
            show_host_confirm.set(true);
            return;
        }
        spawn(async move {
            leave_active_nest_session().await;
        });
    };

    let handle_close_and_leave = move |_| {
        show_host_confirm.set(false);
        let space_snap = NEST_ROOM.resolve().space().peek().clone();
        let room_relays = NEST_ROOM.resolve().room_relays().peek().clone();
        spawn(async move {
            if let Some(ms) = space_snap {
                let tags = rebuild_meeting_space_tags(&ms, RoomStatus::Closed);
                let ts = nostrblue_protocol::event::next_monotonic_created_at(
                    ms.created_at,
                    crate::platform::timestamp::now_secs(),
                );
                let builder = nostr::event::EventBuilder::new(nostr::event::Kind::Custom(30312), "")
                    .tags(tags)
                    .custom_created_at(ts);
                let _ = crate::stores::publish_queue::enqueue_builder_to_relays_and_outbox(
                    builder,
                    crate::stores::publish_queue::types::QueueEventType::Other("nest".to_string()),
                    &room_relays,
                )
                .await;
            }
            leave_active_nest_session().await;
        });
    };

    let handle_just_leave = move |_| {
        show_host_confirm.set(false);
        spawn(async move {
            leave_active_nest_session().await;
        });
    };

    let nav_naddr = active_naddr.clone();

    rsx! {
        div {
            class: "fixed left-3 right-3 sm:left-auto sm:right-5 sm:w-[360px] z-40 rounded-2xl bg-card/95 backdrop-blur-xl border border-border/80 shadow-xl px-3 py-2.5 flex items-center gap-2.5",
            style: "bottom: calc(var(--mobile-nav-bottom-offset, 0px) + 4.5rem);",
            role: "region",
            aria_label: "Active Nest Audio Room",
            Link {
                to: Route::AddressViewer { address: nav_naddr },
                onclick: move |_| nest_room_store::set_minimized(false),
                class: "flex items-center gap-2.5 min-w-0 flex-1 group",
                div { class: "flex -space-x-2 shrink-0 items-center",
                    for pk in &avatar_pks {
                        {
                            let meta = profiles::get_profile_tracked(pk);
                            if meta.is_none() {
                                profiles::queue_profile_request(pk.to_string());
                            }
                            let display_name = meta
                                .as_ref()
                                .and_then(|m| m.display_name.clone().or_else(|| m.name.clone()))
                                .unwrap_or_else(|| format_npub_short(pk));
                            let pic = meta.and_then(|m| m.picture);
                            let speaking = speaking_now.contains(pk);
                            let ring = if speaking {
                                "ring-2 ring-emerald-500"
                            } else {
                                "ring-2 ring-card"
                            };
                            rsx! {
                                UserAvatar {
                                    key: "{pk}",
                                    picture: pic,
                                    name: display_name,
                                    class: format!("w-8 h-8 rounded-full {ring}"),
                                    author_pubkey: Some(pk.to_string()),
                                }
                            }
                        }
                    }
                }
                div { class: "min-w-0 flex-1",
                    div { class: "flex items-center gap-1.5",
                        span { class: "w-2 h-2 rounded-full bg-red-500 animate-pulse shrink-0" }
                        span { class: "text-xs font-semibold text-foreground truncate group-hover:text-primary transition",
                            "{room_title}"
                        }
                    }
                    div { class: "flex items-center gap-1.5 text-[11px] text-muted-foreground",
                        WavesIcon { class: "w-3 h-3 text-emerald-500 shrink-0".to_string() }
                        if invite_pending {
                            span { class: "text-emerald-600 dark:text-emerald-400 font-medium truncate",
                                "Invited to speak · Tap to open"
                            }
                        } else {
                            span { class: "truncate",
                                "{listener_count} in room · Tap to return"
                            }
                        }
                    }
                }
            }
            div { class: "flex items-center gap-1.5 shrink-0",
                if is_publishing {
                    button {
                        r#type: "button",
                        aria_label: if is_muted { "Unmute microphone" } else { "Mute microphone" },
                        title: if is_muted { "Unmute" } else { "Mute" },
                        class: if is_muted {
                            "w-9 h-9 rounded-full bg-destructive/15 text-destructive hover:bg-destructive/25 flex items-center justify-center transition cursor-pointer"
                        } else {
                            "w-9 h-9 rounded-full bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 hover:bg-emerald-500/25 flex items-center justify-center transition cursor-pointer"
                        },
                        onclick: move |_| {
                            spawn(async move {
                                toggle_active_nest_mute().await;
                            });
                        },
                        if is_muted {
                            MicrophoneOffIcon { class: "w-4 h-4".to_string() }
                        } else {
                            MicrophoneIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                }
                button {
                    r#type: "button",
                    aria_label: "Leave Nest audio room",
                    title: "Leave room",
                    class: "w-9 h-9 rounded-full bg-destructive text-destructive-foreground hover:bg-destructive/90 flex items-center justify-center transition cursor-pointer",
                    onclick: handle_leave,
                    PhoneOffIcon { class: "w-4 h-4".to_string() }
                }
            }
        }
        if *show_host_confirm.read() {
            ConfirmModal {
                title: "End this nest?".to_string(),
                message: "You're the host. Closing the room will disconnect everyone. Choose \"Just Leave\" if you want to keep it open.".to_string(),
                confirm_text: Some("Close Room".to_string()),
                cancel_text: Some("Just Leave".to_string()),
                on_confirm: handle_close_and_leave,
                on_cancel: handle_just_leave,
            }
        }
    }
}
