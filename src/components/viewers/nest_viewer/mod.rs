//! NIP-53 Nest live audio room viewer (`NestViewer`).
//!
//! Layout & design-system architecture:
//! - Single `52px` frosted top bar (`ADDRESS_CUSTOM_HEADER_ACTIVE` on mobile).
//! - Desktop (`>= 1024px`): 2-column split — Left 60% Stage, Room Banner,
//!   EGG-11 Recording / Scheduled Countdown, Audience & Hands (`.scrollbar-minimal`);
//!   Right 40% persistent `NestChat` (`.scrollbar-minimal`) + live `NestReactions`.
//! - Mobile/Tablet (`< 1024px`): Clean vertical stack with bounded Stage
//!   (`.scrollbar-minimal`) + Chat/Audience/Hands tabs (`.scrollbar-minimal`) +
//!   room-scoped `ActionBar`.
//! - Persistent audio: navigating away minimizes into `NestMiniBar` without
//!   dropping the MoQ session (owned by `NestSessionHost`).

mod audio;
mod roles;
mod subscriptions;
mod tabs;

use audio::use_nest_viewer_lifecycle;
use crate::components::icons::{
    ArrowLeftIcon, ClockIcon, EditIcon, ExternalLinkIcon, FlagIcon, LockIcon, MoreHorizontalIcon,
    PhoneCallIcon, PlayIcon, RadioIcon, RefreshIcon, SettingsIcon, ShareIcon, UsersIcon, WavesIcon,
    ZapIcon,
};
use crate::components::nests::session_host::{leave_active_nest_session, toggle_active_nest_mute};
use crate::components::nests::{
    ActionBar, EditNestSheet, NestChat, NestHeader, NestReactions, ParticipantActionSheet,
    ParticipantGallery, SpeakerQueue, StageGrid,
};
use crate::components::{ConfirmModal, PopoverBackdrop, ReportModal, ZapModal};
use crate::platform::clipboard::copy_to_clipboard;
use crate::routes::Route;
use crate::services::nests_audio::{self, AudioCapabilities, ConnectionState};
use crate::stores::audio::music_player::{self, MusicTrack};
use crate::stores::auth_store::get_pubkey;
use crate::stores::nest_room_store::{self, NestRoomStateStoreExt, RoomTab, NEST_ROOM};
use crate::stores::nostr_client;
use crate::stores::nostr_music::TrackSource;
use crate::stores::profiles;
use crate::stores::relay::effective_room_relays;
use crate::stores::ui::notices::{self, NoticeLevel, UserNotice};
use crate::utils::format::{format_npub_short, format_relative_time_or};
use crate::utils::nips::nip19::parse_naddr;
use crate::utils::nips::nip53::{
    is_joinable, rebuild_meeting_space_tags, MeetingSpace, RoomPresence, RoomStatus,
};
use dioxus::prelude::*;
use nostr::event::Tag;
use roles::{publish_role_update, SpeakerPromotion, UNJOINABLE_ROOM_ERROR};
use subscriptions::use_nest_subscriptions;
use tabs::{NestRoomTabs, SpeakerInviteDialog};

#[cfg(feature = "mobile_platform")]
use crate::platform::pip;

/// Whether `my_pubkey` is explicitly permitted by the `kind:30312` event to
/// join a `RoomStatus::Private` ("Invite-Listed") room: the host, any moderator
/// (`admin`), or any participant listed in a `p` tag (`ms.providers`).
fn can_join_private_room(ms: &MeetingSpace, my_pubkey: &str) -> bool {
    !my_pubkey.is_empty()
        && (ms.is_host(my_pubkey)
            || ms.can_moderate(my_pubkey)
            || ms
                .providers
                .iter()
                .any(|p| p.pubkey.eq_ignore_ascii_case(my_pubkey)))
}

#[component]
pub fn NestViewer(naddr: String) -> Element {
    let nav = navigator();

    {
        let naddr_init = naddr.clone();
        use_hook(move || {
            nest_room_store::ensure_initialized_for(&naddr_init);
        });
    }
    use_effect(use_reactive(&naddr, move |naddr: String| {
        nest_room_store::ensure_initialized_for(&naddr);
    }));

    let parsed_naddr = use_memo(use_reactive(&naddr, |naddr| parse_naddr(&naddr).ok()));
    let my_pubkey = use_memo(move || get_pubkey().unwrap_or_default());

    let room_author = parsed_naddr
        .read()
        .as_ref()
        .map(|p| p.pubkey.clone())
        .unwrap_or_default();
    let room_d_tag = parsed_naddr
        .read()
        .as_ref()
        .map(|p| p.identifier.clone())
        .unwrap_or_default();
    let room_coordinate = format!("30312:{}:{}", room_author, room_d_tag);

    let effective_relays: Memo<Vec<String>> = use_memo(move || {
        let hints = parsed_naddr
            .read()
            .as_ref()
            .map(|p| p.relay_hints.clone())
            .unwrap_or_default();
        let user_relays = crate::stores::relay::user_nip65_relays();
        let room_relays = NEST_ROOM.resolve().room_relays().read().clone();
        effective_room_relays(&user_relays, &hints, &room_relays)
    });

    let signer_relays_ready: Memo<bool> = use_memo(move || {
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        !has_signer || relays_applied
    });

    // Check browser WebCodecs audio support once on mount so unsupported
    // browsers show a friendly diagnostic banner up front.
    let mut audio_caps = use_signal(AudioCapabilities::default);
    use_hook(move || {
        spawn(async move {
            let caps = nests_audio::room::check_audio_capabilities().await;
            audio_caps.set(caps);
        });
    });

    use_nest_subscriptions(
        parsed_naddr,
        &room_author,
        &room_d_tag,
        effective_relays,
        signer_relays_ready,
    );
    use_nest_viewer_lifecycle();

    let mut participant_action_target: Signal<Option<String>> = use_signal(|| None);
    let mut show_edit_sheet = use_signal(|| false);
    let mut show_zap_room = use_signal(|| false);
    let mut show_report_room = use_signal(|| false);
    let mut show_overflow = use_signal(|| false);
    let mut invite_in_flight = use_signal(|| false);
    let mut going_live_now = use_signal(|| false);

    // Join Audio (Host joins directly with publish=true muted; listeners join subscribe-only).
    let handle_join = {
        let coord = room_coordinate.clone();
        move |_: Event<MouseData>| {
            let Some(ms) = NEST_ROOM.resolve().space().peek().clone() else {
                return;
            };
            if !is_joinable(&ms) {
                nest_room_store::set_audio_error(Some(UNJOINABLE_ROOM_ERROR.to_string()));
                return;
            }
            let pid = NEST_ROOM.resolve().publisher_id().peek().clone();
            let my_pk = my_pubkey.peek().clone();
            if ms.status == RoomStatus::Private && !can_join_private_room(&ms, &my_pk) {
                nest_room_store::set_audio_error(Some(
                    "This room is invite-listed; only the host and listed participants can join here."
                        .to_string(),
                ));
                return;
            }
            let join_as_host_speaker = ms.is_host(&my_pk);
            let auth_url = ms.service_url.clone();
            let relay_url = ms.endpoint_url.clone().unwrap_or_default();
            let coordinate = coord.clone();
            spawn(async move {
                nest_room_store::set_audio_error(None);
                nest_room_store::set_connection_state(ConnectionState::Connecting);
                let namespace = format!("nests/{}", coordinate);
                match nests_audio::room::join_room_with_retry(
                    &pid,
                    &auth_url,
                    &relay_url,
                    &namespace,
                    &my_pk,
                    join_as_host_speaker,
                    3,
                )
                .await
                {
                    Ok(()) => {
                        let mut publishing_now = false;
                        if join_as_host_speaker {
                            let _ = nests_audio::room::mute(&pid).await;
                            match nests_audio::room::start_publishing(&pid).await {
                                Ok(()) => {
                                    publishing_now = true;
                                }
                                Err(e) => {
                                    log::warn!("Host publish setup failed ({e}); staying listener");
                                    nest_room_store::set_audio_error(Some(format!(
                                        "Microphone unavailable ({e}); joined as listener."
                                    )));
                                    nest_room_store::set_declined_publish(true);
                                }
                            }
                        }
                        nest_room_store::set_joined(true);
                        nest_room_store::set_muted(true);
                        nest_room_store::set_publishing(publishing_now);
                        nest_room_store::set_onstage(publishing_now);
                        nest_room_store::set_connection_state(if publishing_now {
                            ConnectionState::Publishing
                        } else {
                            ConnectionState::Connected
                        });
                        let master_vol = *NEST_ROOM.resolve().master_volume().peek();
                        let deafened = *NEST_ROOM.resolve().is_deafened().peek();
                        let _ = nests_audio::room::set_master_volume(&pid, master_vol).await;
                        let _ = nests_audio::room::set_deafened(&pid, deafened).await;
                        let _ = nests_audio::room::publish_presence(
                            &coordinate,
                            /*muted=*/ true,
                            publishing_now,
                            /*hand_raised=*/ false,
                            publishing_now,
                        )
                        .await;
                    }
                    Err(e) => {
                        nest_room_store::set_connection_state(ConnectionState::Error(e.clone()));
                        nest_room_store::set_audio_error(Some(e));
                    }
                }
            });
        }
    };

    // Host "Go Live Now" on a Scheduled (`Planned`) room: flips status to Open & joins as host!
    let handle_go_live_now = {
        let coord = room_coordinate.clone();
        move |_: Event<MouseData>| {
            if *going_live_now.peek() {
                return;
            }
            let Some(ms) = NEST_ROOM.resolve().space().peek().clone() else {
                return;
            };
            going_live_now.set(true);
            let pid = NEST_ROOM.resolve().publisher_id().peek().clone();
            let my_pk = my_pubkey.peek().clone();
            let relays = NEST_ROOM.resolve().room_relays().peek().clone();
            let coord = coord.clone();
            spawn(async move {
                let mut live_ms = ms.clone();
                live_ms.status = RoomStatus::Open;
                live_ms.starts = None;
                let tags = rebuild_meeting_space_tags(&live_ms, RoomStatus::Open);
                let ts = nostrblue_protocol::event::next_monotonic_created_at(
                    ms.created_at,
                    crate::platform::timestamp::now_secs(),
                );
                let builder = nostr::event::EventBuilder::new(nostr::event::Kind::Custom(30312), "")
                    .tags(tags)
                    .custom_created_at(ts);
                match crate::stores::publish_queue::enqueue_builder_to_relays_and_outbox(
                    builder,
                    crate::stores::publish_queue::types::QueueEventType::Other("nest".to_string()),
                    &relays,
                )
                .await
                {
                    Ok(ev) => {
                        if let Ok(parsed) = crate::utils::nips::nip53::parse_meeting_space(&ev) {
                            nest_room_store::set_space(Some(parsed));
                        } else {
                            nest_room_store::set_space(Some(live_ms.clone()));
                        }
                        if is_joinable(&live_ms) {
                            let namespace = format!("nests/{}", coord);
                            let auth_url = live_ms.service_url.clone();
                            let relay_url = live_ms.endpoint_url.clone().unwrap_or_default();
                            if nests_audio::room::join_room_with_retry(
                                &pid, &auth_url, &relay_url, &namespace, &my_pk, true, 3,
                            )
                            .await
                            .is_ok()
                            {
                                let _ = nests_audio::room::mute(&pid).await;
                                let pub_ok =
                                    nests_audio::room::start_publishing(&pid).await.is_ok();
                                nest_room_store::set_joined(true);
                                nest_room_store::set_muted(true);
                                nest_room_store::set_publishing(pub_ok);
                                nest_room_store::set_onstage(pub_ok);
                                nest_room_store::set_connection_state(if pub_ok {
                                    ConnectionState::Publishing
                                } else {
                                    ConnectionState::Connected
                                });
                                let _ = nests_audio::room::publish_presence(
                                    &coord, true, pub_ok, false, pub_ok,
                                )
                                .await;
                            }
                        }
                    }
                    Err(e) => {
                        nest_room_store::set_audio_error(Some(format!("Failed to go live: {e}")));
                    }
                }
                going_live_now.set(false);
            });
        }
    };

    let handle_toggle_mute = move |_: ()| {
        spawn(async move {
            toggle_active_nest_mute().await;
        });
    };

    // Speaker voluntarily steps down to audience without disconnecting from the room.
    let handle_leave_stage = {
        let coord = room_coordinate.clone();
        move |_: ()| {
            let Some(ms) = NEST_ROOM.resolve().space().peek().clone() else {
                return;
            };
            let pid = NEST_ROOM.resolve().publisher_id().peek().clone();
            let my_pk = my_pubkey.peek().clone();
            let coord = coord.clone();
            nest_room_store::set_publishing(false);
            nest_room_store::set_muted(true);
            nest_room_store::set_onstage(false);
            nest_room_store::set_declined_publish(true);
            spawn(async move {
                let prev_subs = nests_audio::reconnect::tracked_subscriptions(&pid);
                let _ = nests_audio::room::mute(&pid).await;
                let _ = nests_audio::room::publish_presence(&coord, true, false, false, false)
                    .await;
                nest_room_store::clear_subscribed_pubkeys();
                nest_room_store::clear_last_frame_at();
                let _ = nests_audio::room::leave_room(&pid).await;
                let namespace = format!("nests/{}", ms.coordinate);
                if *NEST_ROOM.resolve().is_joined().peek()
                    && nests_audio::room::join_room_with_retry(
                        &pid,
                        &ms.service_url,
                        ms.endpoint_url.as_deref().unwrap_or_default(),
                        &namespace,
                        &my_pk,
                        false,
                        3,
                    )
                    .await
                    .is_ok()
                {
                    nests_audio::reconnect::resubscribe_all(&pid, &prev_subs).await;
                    nest_room_store::set_connection_state(ConnectionState::Connected);
                }
            });
        }
    };

    let handle_accept_invite = {
        let coord = room_coordinate.clone();
        move |_: ()| {
            if *invite_in_flight.peek() {
                return;
            }
            let Some(ms) = NEST_ROOM.resolve().space().peek().clone() else {
                return;
            };
            let pid = NEST_ROOM.resolve().publisher_id().peek().clone();
            let my_pk = my_pubkey.peek().clone();
            let hand_now = *NEST_ROOM.resolve().hand_raised().peek();
            let promotion = SpeakerPromotion {
                pid,
                auth_url: ms.service_url.clone(),
                relay_url: ms.endpoint_url.clone().unwrap_or_default(),
                namespace: format!("nests/{}", ms.coordinate),
                my_pk,
                coordinate: coord.clone(),
                hand_now,
            };
            invite_in_flight.set(true);
            nest_room_store::set_speaker_invite_pending(false);
            spawn(async move {
                match promotion.promote().await {
                    Ok(()) => {
                        nest_room_store::set_publishing(true);
                        nest_room_store::set_onstage(true);
                        nest_room_store::set_muted(true);
                        nest_room_store::set_connection_state(ConnectionState::Publishing);
                    }
                    Err(e) => {
                        log::warn!("Speaker promotion failed ({e}); staying listener");
                        let prev_subs =
                            nests_audio::reconnect::tracked_subscriptions(&promotion.pid);
                        nest_room_store::clear_subscribed_pubkeys();
                        if nests_audio::room::join_room_with_retry(
                            &promotion.pid,
                            &promotion.auth_url,
                            &promotion.relay_url,
                            &promotion.namespace,
                            &promotion.my_pk,
                            false,
                            3,
                        )
                        .await
                        .is_ok()
                        {
                            nests_audio::reconnect::resubscribe_all(&promotion.pid, &prev_subs)
                                .await;
                        }
                        nest_room_store::set_declined_publish(true);
                        nest_room_store::set_audio_error(Some(format!(
                            "Could not open microphone: {e}"
                        )));
                    }
                }
                invite_in_flight.set(false);
            });
        }
    };

    let handle_decline_invite = {
        let coord = room_coordinate.clone();
        move |_: ()| {
            nest_room_store::set_speaker_invite_pending(false);
            nest_room_store::set_declined_publish(true);
            nest_room_store::set_hand_raised(false);
            let muted = *NEST_ROOM.resolve().is_muted().peek();
            let coord = coord.clone();
            spawn(async move {
                let _ = nests_audio::room::publish_presence(&coord, muted, false, false, false)
                    .await;
            });
        }
    };

    let handle_raise_hand = {
        let coord = room_coordinate.clone();
        move |_: ()| {
            let new_hand = !*NEST_ROOM.resolve().hand_raised().peek();
            nest_room_store::set_hand_raised(new_hand);
            let coord = coord.clone();
            spawn(async move {
                let muted = *NEST_ROOM.resolve().is_muted().peek();
                let publishing = *NEST_ROOM.resolve().is_publishing().peek();
                let onstage = *NEST_ROOM.resolve().onstage().peek();
                let _ = nests_audio::room::publish_presence(
                    &coord, muted, publishing, new_hand, onstage,
                )
                .await;
            });
        }
    };

    let handle_close_and_leave = move |_| {
        nest_room_store::set_show_host_leave_confirm(false);
        let space_opt = NEST_ROOM.resolve().space().peek().clone();
        let room_relays = NEST_ROOM.resolve().room_relays().peek().clone();
        spawn(async move {
            if let Some(ms) = space_opt {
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
            nav.push(Route::NestsHome {});
        });
    };

    let handle_just_leave = move |_| {
        nest_room_store::set_show_host_leave_confirm(false);
        spawn(async move {
            leave_active_nest_session().await;
        });
    };

    let on_leave_clicked = move |_: ()| {
        let joined = *NEST_ROOM.resolve().is_joined().peek();
        let is_host_now = NEST_ROOM
            .resolve()
            .space()
            .peek()
            .as_ref()
            .is_some_and(|ms| ms.is_host(&my_pubkey.peek()));
        if is_host_now && joined {
            nest_room_store::set_show_host_leave_confirm(true);
            return;
        }
        spawn(async move {
            leave_active_nest_session().await;
        });
    };

    let handle_approve_speaker = move |pubkey: String| {
        spawn(async move {
            publish_role_update(&pubkey, "speaker").await;
        });
    };

    let handle_deny_speaker = move |pubkey: String| {
        nest_room_store::deny_hand(&pubkey);
    };

    // Surgical field lenses (100ms mic_level ticks never re-render NestViewer).
    let space_ref = NEST_ROOM.resolve().space().read().clone();
    let loading = *NEST_ROOM.resolve().loading().read();
    let error = NEST_ROOM.resolve().error().read().clone();
    let is_joined = *NEST_ROOM.resolve().is_joined().read();
    let is_muted = *NEST_ROOM.resolve().is_muted().read();
    let is_publishing = *NEST_ROOM.resolve().is_publishing().read();
    let hand_raised = *NEST_ROOM.resolve().hand_raised().read();
    let audio_error = NEST_ROOM.resolve().audio_error().read().clone();
    let conn_state = NEST_ROOM.resolve().connection_state().read().clone();
    let show_host_leave_confirm = *NEST_ROOM.resolve().show_host_leave_confirm().read();
    let invite_pending = *NEST_ROOM.resolve().speaker_invite_pending().read();
    let participants = NEST_ROOM.resolve().participants().read().clone();
    let speaking_now = NEST_ROOM.resolve().speaking_now().read().clone();
    let denied_hands = NEST_ROOM.resolve().denied_hands().read().clone();

    let my_pk_str = my_pubkey.read().clone();
    let is_host = space_ref.as_ref().is_some_and(|ms| ms.is_host(&my_pk_str));
    let can_moderate = space_ref
        .as_ref()
        .is_some_and(|ms| ms.can_moderate(&my_pk_str));
    let can_join_private = space_ref
        .as_ref()
        .is_some_and(|ms| can_join_private_room(ms, &my_pk_str));

    let hand_raised_participants: Vec<RoomPresence> = participants
        .iter()
        .filter(|p| {
            p.hand_raised && !p.onstage && !p.publishing && !denied_hands.contains(&p.pubkey)
        })
        .cloned()
        .collect();
    let speaker_request_count = hand_raised_participants.len() as u32;
    let audience_participants: Vec<RoomPresence> = participants
        .iter()
        .filter(|p| !p.publishing && !p.onstage)
        .cloned()
        .collect();

    #[cfg(feature = "mobile_platform")]
    let is_pip = pip::is_pip_mode();
    #[cfg(not(feature = "mobile_platform"))]
    let is_pip = false;

    let caps = *audio_caps.read();
    let share_naddr = space_ref
        .as_ref()
        .map(|ms| format!("nostr:{}", ms.naddr))
        .unwrap_or_else(|| format!("nostr:{}", NEST_ROOM.resolve().naddr().peek()));
    let top_title = space_ref
        .as_ref()
        .map(|ms| ms.room_name.clone())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "Nest Room".to_string());

    rsx! {
        div { class: "flex flex-col h-[calc(100dvh-var(--mobile-nav-bottom-offset,0px)-3.75rem)] sm:h-[calc(100dvh-var(--persistent-player-offset,0px))] lg:h-[calc(100dvh-var(--persistent-player-offset,0px))] overflow-hidden bg-background",
            // Single unified 52px frosted top bar (never double-stacked)
            if !is_pip {
                div { class: "shrink-0 sticky top-0 z-30 bg-background/90 backdrop-blur-md border-b border-border pt-safe-top",
                    div { class: "h-[52px] px-3 sm:px-4 flex items-center justify-between gap-2",
                        div { class: "flex items-center gap-2 min-w-0 flex-1",
                            Link {
                                to: Route::NestsHome {},
                                onclick: move |_| {
                                    if *NEST_ROOM.resolve().is_joined().peek() {
                                        nest_room_store::set_minimized(true);
                                    }
                                },
                                aria_label: if is_joined { "Minimize to Nests" } else { "Back to Nests" },
                                title: if is_joined { "Minimize (keeps audio playing)" } else { "Back to Nests" },
                                class: "p-2 rounded-xl hover:bg-accent text-muted-foreground hover:text-foreground transition shrink-0",
                                ArrowLeftIcon { class: "w-5 h-5".to_string() }
                            }
                            div { class: "min-w-0 flex items-center gap-2",
                                if is_joined {
                                    span { class: "w-2 h-2 rounded-full bg-red-500 animate-pulse shrink-0" }
                                }
                                h1 { class: "text-sm sm:text-base font-bold text-foreground truncate",
                                    "{top_title}"
                                }
                            }
                            if !participants.is_empty() {
                                span { class: "hidden sm:inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-muted text-muted-foreground text-xs shrink-0",
                                    UsersIcon { class: "w-3 h-3".to_string() }
                                    "{participants.len()}"
                                }
                            }
                        }

                        div { class: "flex items-center gap-1 shrink-0",
                            if space_ref.is_some() {
                                button {
                                    r#type: "button",
                                    aria_label: "Share room link",
                                    title: "Copy room link",
                                    class: "p-2 rounded-xl text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                    onclick: {
                                        let uri = share_naddr.clone();
                                        let name = top_title.clone();
                                        move |_| {
                                            let text = format!("{name} — {uri}");
                                            spawn(async move {
                                                if copy_to_clipboard(&text).await.is_ok() {
                                                    notices::push_notice(UserNotice::General {
                                                        level: NoticeLevel::Success,
                                                        title: "Room link copied".to_string(),
                                                        body: "Share link copied to clipboard.".to_string(),
                                                    });
                                                }
                                            });
                                        }
                                    },
                                    ShareIcon { class: "w-4 h-4".to_string() }
                                }
                                button {
                                    r#type: "button",
                                    aria_label: "Zap this Nest",
                                    title: "Zap room",
                                    class: "p-2 rounded-xl text-amber-600 dark:text-amber-400 hover:bg-amber-500/15 transition cursor-pointer",
                                    onclick: move |_| show_zap_room.set(true),
                                    ZapIcon { class: "w-4 h-4".to_string() }
                                }
                            }
                            if is_host && space_ref.is_some() {
                                button {
                                    r#type: "button",
                                    aria_label: "Edit room settings",
                                    title: "Edit room (keeps audio live)",
                                    class: "p-2 rounded-xl text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                    onclick: move |_| show_edit_sheet.set(true),
                                    EditIcon { class: "w-4 h-4".to_string() }
                                }
                            }
                            button {
                                r#type: "button",
                                aria_label: "Room menu",
                                title: "More options",
                                class: "p-2 rounded-xl text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                onclick: move |_| {
                                    let cur = *show_overflow.peek();
                                    show_overflow.set(!cur);
                                },
                                MoreHorizontalIcon { class: "w-4 h-4".to_string() }
                            }
                        }
                    }
                }
            }

            // Overflow dropdown menu
            if *show_overflow.read() {
                PopoverBackdrop {
                    on_close: move |_| show_overflow.set(false),
                    z_class: "z-40".to_string(),
                    div {
                        class: "fixed top-14 right-4 w-52 rounded-2xl bg-card border border-border shadow-xl p-1.5 space-y-0.5",
                        onclick: move |e| e.stop_propagation(),
                        Link {
                            to: Route::NestServers {},
                            onclick: move |_| show_overflow.set(false),
                            class: "w-full flex items-center gap-2.5 px-3 py-2 rounded-xl text-sm hover:bg-accent transition",
                            SettingsIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                            "Audio Servers"
                        }
                        if space_ref.is_some() && !is_host {
                            button {
                                r#type: "button",
                                class: "w-full flex items-center gap-2.5 px-3 py-2 rounded-xl text-sm text-destructive hover:bg-destructive/10 transition text-left cursor-pointer",
                                onclick: move |_| {
                                    show_overflow.set(false);
                                    show_report_room.set(true);
                                },
                                FlagIcon { class: "w-4 h-4".to_string() }
                                "Report Room"
                            }
                        }
                    }
                }
            }

            if loading {
                div { class: "flex-1 flex items-center justify-center p-6",
                    div { class: "flex flex-col items-center gap-3 text-muted-foreground",
                        div { class: "w-14 h-14 rounded-2xl nb-orb-surface flex items-center justify-center text-primary animate-pulse",
                            RadioIcon { class: "w-7 h-7".to_string() }
                        }
                        p { class: "text-sm", "Connecting to Nest…" }
                    }
                }
            } else if let Some(err) = error.as_ref() {
                div { class: "flex-1 flex items-center justify-center p-6",
                    div { class: "text-center max-w-sm space-y-4",
                        div { class: "w-14 h-14 mx-auto rounded-2xl nb-orb-surface flex items-center justify-center text-destructive",
                            RadioIcon { class: "w-7 h-7".to_string() }
                        }
                        p { class: "text-sm text-destructive", "{err}" }
                        Link {
                            to: Route::NestsHome {},
                            class: "inline-flex items-center gap-2 px-4 py-2 bg-primary text-primary-foreground rounded-full text-sm font-semibold",
                            "Back to Nests"
                        }
                    }
                }
            } else if let Some(ms) = space_ref.as_ref() {
                // Main body: 2-column split on Desktop (lg:flex-row), clean stack on Mobile
                div { class: "flex-1 min-h-0 flex flex-col lg:flex-row overflow-hidden",
                    // LEFT PANE (60% desktop, top section mobile)
                    div { class: "flex flex-col lg:w-[60%] lg:border-r border-border min-h-0 flex-1 lg:flex-initial overflow-hidden",
                        div { class: "flex-1 overflow-y-auto scrollbar-minimal p-3 sm:p-5 space-y-4",
                            if is_pip {
                                div { class: "flex items-center justify-center gap-2 py-2",
                                    span { class: "w-2 h-2 rounded-full bg-red-500 animate-pulse" }
                                    h1 { class: "text-sm font-bold truncate", "{ms.room_name}" }
                                }
                            } else {
                                NestHeader {
                                    space: ms.clone(),
                                    listener_count: participants.len() as u32,
                                    is_host,
                                }
                            }

                            // Browser audio capability warning (e.g., legacy Safari / Firefox Android)
                            if !caps.can_listen {
                                div { class: "p-3 rounded-xl bg-amber-500/10 border border-amber-500/30 text-amber-700 dark:text-amber-300 text-xs",
                                    "Your browser does not support WebCodecs AudioDecoder needed for live MoQ audio. You can still follow chat or open this Nest in Chrome, Edge, Firefox 130+ desktop, or Safari 26+."
                                }
                            } else if !caps.can_speak && is_host {
                                div { class: "p-3 rounded-xl bg-amber-500/10 border border-amber-500/30 text-amber-700 dark:text-amber-300 text-xs",
                                    "Listening is supported, but your browser lacks WebCodecs AudioEncoder for microphone publishing."
                                }
                            }

                            // Connection status / error banner
                            if let Some(ref err) = audio_error {
                                div { class: "p-3 rounded-xl bg-destructive/10 border border-destructive/25 text-destructive text-xs flex items-center justify-between gap-2",
                                    span { "{err}" }
                                    if !is_joined
                                        && (ms.status == RoomStatus::Open
                                            || (ms.status == RoomStatus::Private && can_join_private))
                                    {
                                        button {
                                            r#type: "button",
                                            class: "px-2.5 py-1 rounded-lg bg-destructive/15 hover:bg-destructive/25 font-semibold shrink-0 inline-flex items-center gap-1 cursor-pointer",
                                            onclick: handle_join.clone(),
                                            RefreshIcon { class: "w-3 h-3".to_string() }
                                            "Retry"
                                        }
                                    }
                                }
                            } else if matches!(conn_state, ConnectionState::Connecting | ConnectionState::Authenticating) {
                                div { class: "p-2.5 rounded-xl bg-primary/10 border border-primary/25 text-primary text-xs font-medium flex items-center gap-2",
                                    span { class: "w-2 h-2 rounded-full bg-primary animate-ping" }
                                    "Connecting to MoQ audio relay…"
                                }
                            }

                            // Room-state CTA card (Live / Planned / Private / Closed + EGG-11 Recording)
                            if !is_pip {
                                match ms.status {
                                    RoomStatus::Closed => rsx! {
                                        NestRecordingCard { space: ms.clone() }
                                    },
                                    RoomStatus::Planned => rsx! {
                                        div { class: "p-4 rounded-2xl bg-card border border-border/70 space-y-3",
                                            div { class: "flex items-center gap-2 text-blue-600 dark:text-blue-400 text-sm font-semibold",
                                                ClockIcon { class: "w-4 h-4".to_string() }
                                                if let Some(starts) = ms.starts {
                                                    span { "Scheduled · Starts {format_relative_time_or(starts, \"soon\")}" }
                                                } else {
                                                    span { "Scheduled Audio Nest" }
                                                }
                                            }
                                            p { class: "text-xs text-muted-foreground",
                                                "This room hasn't gone live yet. Chat is open while you wait."
                                            }
                                            if is_host {
                                                button {
                                                    r#type: "button",
                                                    disabled: *going_live_now.read(),
                                                    class: "w-full py-2.5 px-4 rounded-xl bg-blue-500 hover:bg-blue-600 text-white font-semibold text-sm transition flex items-center justify-center gap-2 disabled:opacity-50 cursor-pointer",
                                                    onclick: handle_go_live_now,
                                                    WavesIcon { class: "w-4 h-4".to_string() }
                                                    if *going_live_now.read() { "Starting Room…" } else { "Go Live Now" }
                                                }
                                            }
                                        }
                                    },
                                    RoomStatus::Private if !is_joined => rsx! {
                                        div { class: "p-4 rounded-2xl bg-muted/40 border border-border/70 space-y-3",
                                            div { class: "flex items-start gap-3",
                                                LockIcon { class: "w-5 h-5 text-muted-foreground shrink-0 mt-0.5".to_string() }
                                                div { class: "space-y-1",
                                                    p { class: "text-sm font-semibold text-foreground", "Invite-Listed Nest" }
                                                    p { class: "text-xs text-muted-foreground",
                                                        "This room lists invited participants on Nostr. Standard moq-auth relays validate NIP-98 identity without server-side p-tag ACL enforcement."
                                                    }
                                                }
                                            }
                                            if can_join_private {
                                                if *nostr_client::HAS_SIGNER.read() {
                                                    button {
                                                        r#type: "button",
                                                        disabled: !caps.can_listen,
                                                        class: "w-full py-3 px-4 bg-blue-500 hover:bg-blue-600 text-white font-semibold text-sm rounded-2xl shadow-sm transition flex items-center justify-center gap-2 disabled:opacity-50 cursor-pointer",
                                                        onclick: handle_join.clone(),
                                                        PhoneCallIcon { class: "w-4 h-4".to_string() }
                                                        if is_host {
                                                            "Join & Go On Stage (Muted)"
                                                        } else {
                                                            "Join Invite-Listed Audio"
                                                        }
                                                    }
                                                } else {
                                                    div { class: "p-3 rounded-xl bg-muted/60 border border-border text-center text-xs text-muted-foreground",
                                                        "Sign in with a Nostr account to join live audio"
                                                    }
                                                }
                                            }
                                        }
                                    },
                                    _ if !is_joined => rsx! {
                                        if *nostr_client::HAS_SIGNER.read() {
                                            button {
                                                r#type: "button",
                                                disabled: !caps.can_listen,
                                                class: "w-full py-3 px-4 bg-blue-500 hover:bg-blue-600 text-white font-semibold text-sm rounded-2xl shadow-sm transition flex items-center justify-center gap-2 disabled:opacity-50 cursor-pointer",
                                                onclick: handle_join,
                                                PhoneCallIcon { class: "w-4 h-4".to_string() }
                                                if is_host {
                                                    "Join & Go On Stage (Muted)"
                                                } else {
                                                    "Join Audio as Listener"
                                                }
                                            }
                                        } else {
                                            div { class: "p-3.5 rounded-2xl bg-muted/50 border border-border text-center text-xs text-muted-foreground",
                                                "Sign in with a Nostr account to join live audio"
                                            }
                                        }
                                    },
                                    _ => rsx! {},
                                }
                            }

                            // Stage Grid (always visible; tapping a tile opens ParticipantActionSheet)
                            StageGrid {
                                space: ms.clone(),
                                participants: participants.clone(),
                                my_pubkey: my_pk_str.clone(),
                                is_publishing,
                                is_muted,
                                speaking_now: speaking_now.clone(),
                                on_participant_action: move |pk: String| {
                                    participant_action_target.set(Some(pk));
                                },
                            }

                            // Reactions strip (mobile & desktop)
                            if !is_pip {
                                NestReactions {
                                    room_coordinate: room_coordinate.clone(),
                                    is_joined,
                                    relay_urls: effective_relays.read().clone(),
                                }
                            }

                            // Desktop-only inline Hands queue + Audience gallery in left column
                            if !is_pip {
                                div { class: "hidden lg:block space-y-5 pt-2",
                                    if is_host && !hand_raised_participants.is_empty() {
                                        SpeakerQueue {
                                            hand_raised_participants: hand_raised_participants.clone(),
                                            is_host,
                                            on_approve: handle_approve_speaker,
                                            on_deny: handle_deny_speaker,
                                        }
                                    }
                                    div { class: "space-y-2.5",
                                        h3 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                                            "Audience ({audience_participants.len()})"
                                        }
                                        if audience_participants.is_empty() {
                                            p { class: "text-xs text-muted-foreground py-2",
                                                "No listeners in the audience yet"
                                            }
                                        } else {
                                            ParticipantGallery {
                                                participants: audience_participants.clone(),
                                                max_display: Some(60),
                                                on_select: move |pk: String| {
                                                    participant_action_target.set(Some(pk));
                                                },
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // Mobile/Tablet tabs (< 1024px)
                        if !is_pip && !room_author.is_empty() && !room_d_tag.is_empty() {
                            div { class: "lg:hidden flex flex-col flex-1 min-h-0 max-h-[48dvh]",
                                NestRoomTabs {
                                    room_coordinate: room_coordinate.clone(),
                                    room_author: room_author.clone(),
                                    room_d_tag: room_d_tag.clone(),
                                    room_relays: effective_relays.read().clone(),
                                    participants: participants.clone(),
                                    hand_raised_participants: hand_raised_participants.clone(),
                                    is_host,
                                    on_select_participant: move |pk: String| {
                                        participant_action_target.set(Some(pk));
                                    },
                                    on_approve: handle_approve_speaker,
                                    on_deny: handle_deny_speaker,
                                }
                            }
                        }

                        // Room-scoped bottom ActionBar (never fixed over sidebars/bottom bar!)
                        if is_joined && !is_pip {
                            ActionBar {
                                is_connected: is_joined,
                                is_muted,
                                is_publishing,
                                is_host,
                                can_moderate,
                                hand_raised,
                                speaker_request_count: if is_host { speaker_request_count } else { 0 },
                                on_toggle_mute: handle_toggle_mute,
                                on_leave_stage: handle_leave_stage,
                                on_raise_hand: handle_raise_hand,
                                on_open_hands: move |_| {
                                    nest_room_store::set_active_room_tab(RoomTab::Hands);
                                },
                                on_zap_room: move |_| show_zap_room.set(true),
                                on_leave: on_leave_clicked,
                            }
                        }
                    }

                    // RIGHT PANE (Desktop >= 1024px persistent live Room Chat)
                    if !is_pip && !room_author.is_empty() && !room_d_tag.is_empty() {
                        div { class: "hidden lg:flex lg:w-[40%] flex-col min-h-0 overflow-hidden",
                            NestChat {
                                room_coordinate: room_coordinate.clone(),
                                room_author: room_author.clone(),
                                room_d_tag: room_d_tag.clone(),
                                room_relays: effective_relays.read().clone(),
                            }
                        }
                    }
                }
            }

            if show_host_leave_confirm {
                ConfirmModal {
                    title: "End this nest?".to_string(),
                    message: "You're the host. Closing the room will disconnect everyone. Choose \"Just Leave\" if you want to keep it open.".to_string(),
                    confirm_text: Some("Close Room".to_string()),
                    cancel_text: Some("Just Leave".to_string()),
                    on_confirm: handle_close_and_leave,
                    on_cancel: handle_just_leave,
                }
            }

            if invite_pending {
                SpeakerInviteDialog {
                    on_accept: handle_accept_invite,
                    on_decline: handle_decline_invite,
                }
            }

            if *show_edit_sheet.read()
                && let Some(ref ms) = space_ref
            {
                EditNestSheet {
                    space: ms.clone(),
                    is_host,
                    on_close: move |_| show_edit_sheet.set(false),
                    on_room_ended: move |_| {
                        spawn(async move {
                            leave_active_nest_session().await;
                            nav.push(Route::NestsHome {});
                        });
                    },
                }
            }

            if *show_zap_room.read()
                && let Some(ref ms) = space_ref
            {
                {
                    let host_meta = profiles::get_profile_tracked(&ms.pubkey);
                    let host_name = host_meta
                        .as_ref()
                        .and_then(|m| m.display_name.clone().or_else(|| m.name.clone()))
                        .unwrap_or_else(|| format_npub_short(&ms.pubkey));
                    rsx! {
                        ZapModal {
                            recipient_pubkey: ms.pubkey.clone(),
                            recipient_name: host_name,
                            lud16: host_meta.as_ref().and_then(|m| m.lud16.clone()),
                            lud06: host_meta.as_ref().and_then(|m| m.lud06.clone()),
                            event_id: Some(ms.event_id.clone()),
                            relay_hints: Some(effective_relays.read().clone()),
                            extra_tags: vec![Tag::custom("a", [ms.coordinate.as_str()])],
                            subtitle: Some(ms.room_name.clone()),
                            on_close: move |_| show_zap_room.set(false),
                        }
                    }
                }
            }

            if *show_report_room.read()
                && let Some(ref ms) = space_ref
            {
                ReportModal {
                    event_id: ms.event_id.clone(),
                    author_pubkey: ms.pubkey.clone(),
                    on_close: move |_| show_report_room.set(false),
                }
            }

            if let Some(ref target_pk) = *participant_action_target.read()
                && let Some(ref ms) = space_ref
            {
                {
                    let target_pk = target_pk.clone();
                    let target_on_stage = participants
                        .iter()
                        .any(|p| p.pubkey.eq_ignore_ascii_case(&target_pk) && (p.publishing || p.onstage))
                        || ms.is_speak_capable(&target_pk);
                    let is_target_owner = ms.is_host(&target_pk);
                    let is_target_admin = ms
                        .role_of(&target_pk)
                        .is_some_and(|r| r.eq_ignore_ascii_case("admin"));
                    let coord_for_admin = room_coordinate.clone();
                    let relays_for_admin = effective_relays.read().clone();
                    rsx! {
                        ParticipantActionSheet {
                            target_pubkey: target_pk,
                            room_coordinate: room_coordinate.clone(),
                            room_relays: relays_for_admin.clone(),
                            my_pubkey: my_pk_str.clone(),
                            is_owner: is_host,
                            can_moderate,
                            is_target_owner,
                            is_target_admin,
                            is_target_on_stage: target_on_stage,
                            on_promote: move |pubkey: String| {
                                spawn(async move {
                                    publish_role_update(&pubkey, "speaker").await;
                                });
                            },
                            on_make_admin: move |pubkey: String| {
                                spawn(async move {
                                    publish_role_update(&pubkey, "admin").await;
                                });
                            },
                            on_demote: move |pubkey: String| {
                                spawn(async move {
                                    publish_role_update(&pubkey, "participant").await;
                                });
                            },
                            on_force_mute: {
                                let coord = coord_for_admin.clone();
                                let relays = relays_for_admin.clone();
                                move |pubkey: String| {
                                    let coord = coord.clone();
                                    let relays = relays.clone();
                                    spawn(async move {
                                        let _ = nests_audio::admin::publish_admin_command(
                                            &coord, &pubkey, "mute", &relays,
                                        )
                                        .await;
                                    });
                                }
                            },
                            on_kick: {
                                let coord = coord_for_admin.clone();
                                let relays = relays_for_admin.clone();
                                move |pubkey: String| {
                                    let coord = coord.clone();
                                    let relays = relays.clone();
                                    spawn(async move {
                                        let _ = nests_audio::admin::publish_admin_command(
                                            &coord, &pubkey, "kick", &relays,
                                        )
                                        .await;
                                    });
                                }
                            },
                            on_close: move |_| participant_action_target.set(None),
                        }
                    }
                }
            }
        }
    }
}

/// Inline EGG-11 audio recording playback card for ended Nest rooms, with
/// native `<audio controls>`, playback speed selector, and one-click handoff
/// to the persistent `MusicPlayer`.
#[component]
fn NestRecordingCard(space: MeetingSpace) -> Element {
    let host_meta = profiles::get_profile_tracked(&space.pubkey);
    let host_name = host_meta
        .as_ref()
        .and_then(|m| m.display_name.clone().or_else(|| m.name.clone()))
        .unwrap_or_else(|| format_npub_short(&space.pubkey));

    let Some(recording_url) = space.recording.clone().filter(|u| {
        crate::utils::validation::is_valid_http_url(u)
    }) else {
        return rsx! {
            div { class: "p-4 rounded-2xl bg-muted/40 border border-border text-center space-y-1",
                p { class: "text-sm font-semibold text-foreground", "This Nest has ended" }
                p { class: "text-xs text-muted-foreground", "No recording was attached to this room." }
            }
        };
    };

    let track_for_player = MusicTrack {
        id: format!("nest-rec-{}", space.event_id),
        title: space.room_name.clone(),
        artist: host_name.clone(),
        album: Some("Nest Recording".to_string()),
        media_url: recording_url.clone(),
        album_art_url: space.image.clone(),
        artist_art_url: host_meta.and_then(|m| m.picture),
        duration: None,
        artist_id: Some(space.pubkey.clone()),
        album_id: Some(space.coordinate.clone()),
        artist_npub: nostr::key::PublicKey::from_hex(&space.pubkey)
            .ok()
            .and_then(|pk| nostr::nips::nip19::ToBech32::to_bech32(&pk).ok()),
        source: TrackSource::Nostr {
            coordinate: space.coordinate.clone(),
            pubkey: space.pubkey.clone(),
            d_tag: space.d_tag.clone(),
        },
        msat_total: None,
        created_at: Some(space.created_at),
        is_podcast: true,
        is_live_stream: false,
        value_block: None,
        chapters_url: None,
        transcripts: Vec::new(),
        description: space.summary.clone(),
        alternate_enclosures: Vec::new(),
    };

    rsx! {
        div { class: "p-4 rounded-2xl bg-card border border-border/70 shadow-xs space-y-3",
            div { class: "flex items-center justify-between gap-2 flex-wrap",
                div { class: "flex items-center gap-2",
                    span { class: "w-2 h-2 rounded-full bg-amber-500" }
                    h3 { class: "text-sm font-semibold text-foreground", "Room Recording" }
                }
                div { class: "flex items-center gap-2",
                    button {
                        r#type: "button",
                        class: "px-3 py-1.5 rounded-full bg-primary/12 text-primary hover:bg-primary/20 text-xs font-semibold inline-flex items-center gap-1.5 transition cursor-pointer",
                        onclick: move |_| {
                            music_player::play_track(track_for_player.clone(), None, None);
                        },
                        PlayIcon { class: "w-3.5 h-3.5".to_string() }
                        "Open in Player"
                    }
                    a {
                        href: "{recording_url}",
                        target: "_blank",
                        rel: "noopener noreferrer",
                        class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition",
                        title: "Open recording URL",
                        aria_label: "Open recording URL",
                        ExternalLinkIcon { class: "w-4 h-4".to_string() }
                    }
                }
            }
            audio {
                controls: true,
                preload: "metadata",
                src: "{recording_url}",
                class: "w-full h-10 rounded-lg",
            }
        }
    }
}

#[cfg(test)]
mod private_room_tests {
    use super::can_join_private_room;
    use crate::utils::nips::nip53::{LiveParticipant, MeetingSpace, RoomStatus};

    #[test]
    fn invite_listed_private_room_allows_host_moderators_and_p_tag_participants() {
        let host_pk = "aa".repeat(32);
        let mod_pk = "bb".repeat(32);
        let invited_pk = "cc".repeat(32);
        let outsider_pk = "dd".repeat(32);

        let ms = MeetingSpace {
            d_tag: "priv-1".into(),
            event_id: "evt".into(),
            pubkey: host_pk.clone(),
            naddr: "naddr1priv".into(),
            coordinate: format!("30312:{host_pk}:priv-1"),
            created_at: 1_700_000_000,
            room_name: "Private Jam".into(),
            summary: None,
            image: None,
            status: RoomStatus::Private,
            service_url: "https://moq-auth.example.com".into(),
            endpoint_url: Some("https://moq.example.com:4443".into()),
            recording: None,
            starts: None,
            hashtags: vec![],
            relays: vec![],
            providers: vec![
                LiveParticipant {
                    pubkey: mod_pk.clone(),
                    relay_hint: None,
                    role: Some("admin".into()),
                    proof: None,
                },
                LiveParticipant {
                    pubkey: invited_pk.clone(),
                    relay_hint: None,
                    role: None,
                    proof: None,
                },
            ],
        };

        assert!(can_join_private_room(&ms, &host_pk));
        assert!(can_join_private_room(&ms, &mod_pk));
        assert!(can_join_private_room(&ms, &invited_pk));
        assert!(can_join_private_room(&ms, &invited_pk.to_uppercase()));
        assert!(!can_join_private_room(&ms, &outsider_pk));
        assert!(!can_join_private_room(&ms, ""));
    }
}
