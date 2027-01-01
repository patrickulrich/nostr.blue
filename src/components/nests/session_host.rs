//! Root-mounted background host for an active joined Nest audio session.
//!
//! Mounted inside `LayoutBackgroundWatchers` (`src/routes/watchers.rs`) so
//! audio, subscriptions, presence heartbeats, cliff detection, JWT refresh,
//! network recovery, admin commands, and Android PiP/ForegroundService actions
//! keep running seamlessly when the user navigates away from `NestViewer`.

use crate::hooks::use_relay_subscription_to;
use crate::services::nests_audio::{self, ConnectionState};
use crate::stores::auth_store;
use crate::stores::nest_room_store::{self, NestRoomStateStoreExt, NEST_ROOM};
use crate::stores::nostr_client;
use crate::stores::relay::effective_room_relays;
use crate::utils::nips::nip19::parse_naddr;
use crate::utils::nips::nip53::{
    is_joinable, parse_meeting_space, parse_room_presence, should_honor_admin_command, AdminAction,
    RoomStatus,
};
use dioxus::prelude::*;

#[cfg(feature = "mobile_platform")]
use crate::platform::pip;

async fn restore_post_recycle_audio_state(pid: &str) {
    nest_room_store::clear_last_frame_at();
    let joined = *NEST_ROOM.resolve().is_joined().peek();
    let publishing = *NEST_ROOM.resolve().is_publishing().peek();
    let muted = *NEST_ROOM.resolve().is_muted().peek();
    if joined {
        let master_vol = *NEST_ROOM.resolve().master_volume().peek();
        let deafened = *NEST_ROOM.resolve().is_deafened().peek();
        let speaker_vols = NEST_ROOM.resolve().participant_volumes().peek().clone();
        let _ = nests_audio::room::set_master_volume(pid, master_vol).await;
        let _ = nests_audio::room::set_deafened(pid, deafened).await;
        for (pk, vol) in speaker_vols {
            let _ = nests_audio::room::set_local_hush(pid, &pk, vol).await;
        }
        nest_room_store::set_connection_state(if publishing {
            ConnectionState::Publishing
        } else {
            ConnectionState::Connected
        });
        if publishing
            && !muted
            && let Err(e) = nests_audio::room::unmute(pid).await
        {
            log::warn!("Restoring unmuted state after recycle failed: {e}");
            nest_room_store::set_muted(true);
        }
    }
}

/// Recycle the audio session (cliff, network change) and restore volume,
/// deafen, and mute state.
pub async fn recycle_active_session(pid: &str) -> Result<(), String> {
    nest_room_store::set_connection_state(ConnectionState::Connecting);
    let result = nests_audio::reconnect::recycle(pid).await;
    if result.is_ok() {
        restore_post_recycle_audio_state(pid).await;
    } else if let Err(ref e) = result {
        nest_room_store::clear_last_frame_at();
        nest_room_store::set_connection_state(ConnectionState::Error(e.clone()));
    }
    result
}

/// Proactively refresh the MoQ JWT and recycle the session. Authenticaton runs
/// **before** tearing down the existing connection, so transient auth/signer
/// errors leave the live room and its `ConnectionState` undisturbed.
async fn recycle_active_session_proactive_jwt(pid: &str) -> Result<(), String> {
    match nests_audio::reconnect::recycle_proactive_jwt(pid).await {
        nests_audio::reconnect::ProactiveRecycleOutcome::Reconnected => {
            restore_post_recycle_audio_state(pid).await;
            Ok(())
        }
        nests_audio::reconnect::ProactiveRecycleOutcome::PreAuthFailed(e) => {
            log::warn!("Nest proactive JWT pre-auth failed (keeping active session alive): {e}");
            Err(e)
        }
        nests_audio::reconnect::ProactiveRecycleOutcome::ReconnectFailed(e) => {
            nest_room_store::clear_last_frame_at();
            nest_room_store::set_connection_state(ConnectionState::Error(e.clone()));
            Err(e)
        }
    }
}

/// Cleanly leave the currently joined Nest audio room from anywhere in the app
/// (NestViewer, NestMiniBar, Android PiP/Notification Leave, Admin Kick, Room Close).
pub async fn leave_active_nest_session() {
    let (coord, pid, added) = {
        let s = NEST_ROOM.peek();
        (
            s.coordinate.clone(),
            s.publisher_id.clone(),
            s.pool_added_relays.clone(),
        )
    };
    if !coord.is_empty() {
        nests_audio::room::publish_presence_goodbye(&coord);
    }
    if !added.is_empty() {
        nest_room_store::clear_pool_added_relays();
    }
    #[cfg(feature = "mobile_platform")]
    {
        let _ = pip::set_nest_active(false);
        #[cfg(all(target_os = "android", feature = "mobile_platform"))]
        {
            let _ = nests_audio::android::stop_nest_notification();
        }
    }
    nest_room_store::clear_session_audio_state();
    if !pid.is_empty() {
        let _ = nests_audio::room::leave_room(&pid).await;
    }
    if !added.is_empty()
        && let Some(client) = nostr_client::get_client()
    {
        crate::stores::relay::room_relays::cleanup_room_relays(&client, &added).await;
    }
}

/// Toggle local microphone mute for the currently joined publishing Nest speaker
/// and immediately broadcast an updated kind-10312 presence event.
pub async fn toggle_active_nest_mute() {
    let joined = *NEST_ROOM.resolve().is_joined().peek();
    let publishing = *NEST_ROOM.resolve().is_publishing().peek();
    if !joined || !publishing {
        return;
    }
    let pid = NEST_ROOM.resolve().publisher_id().peek().clone();
    let coord = NEST_ROOM.resolve().coordinate().peek().clone();
    let currently_muted = *NEST_ROOM.resolve().is_muted().peek();
    let hand = *NEST_ROOM.resolve().hand_raised().peek();
    let onstage = *NEST_ROOM.resolve().onstage().peek();
    if pid.is_empty() {
        return;
    }
    let res = if currently_muted {
        nests_audio::room::unmute(&pid).await
    } else {
        nests_audio::room::mute(&pid).await
    };
    if res.is_ok() {
        let next_muted = !currently_muted;
        nest_room_store::set_muted(next_muted);
        if !coord.is_empty() {
            let _ = nests_audio::room::publish_presence(&coord, next_muted, true, hand, onstage)
                .await;
        }
    }
}

#[component]
pub fn NestSessionHost() -> Element {
    let is_joined = *NEST_ROOM.resolve().is_joined().read();
    let active_naddr = NEST_ROOM.resolve().naddr().read().clone();
    let active_coord = NEST_ROOM.resolve().coordinate().read().clone();
    let room_relays = NEST_ROOM.resolve().room_relays().read().clone();

    let my_pk = auth_store::AUTH_STATE
        .read()
        .pubkey
        .clone()
        .unwrap_or_default();

    let parsed = parse_naddr(&active_naddr).ok();
    let naddr_hints = parsed
        .as_ref()
        .map(|p| p.relay_hints.clone())
        .unwrap_or_default();
    let room_author = parsed
        .as_ref()
        .map(|p| p.pubkey.clone())
        .unwrap_or_default();
    let room_d_tag = parsed
        .as_ref()
        .map(|p| p.identifier.clone())
        .unwrap_or_default();

    let user_relays = crate::stores::relay::user_nip65_relays();
    let effective_relays = effective_room_relays(&user_relays, &naddr_hints, &room_relays);

    // 1. Live kind-10312 presence subscription while joined (bounded by pinned freshness window).
    {
        let pinned_now = crate::hooks::use_pinned_since((is_joined, active_coord.clone()));
        let since_ts = nostr::types::Timestamp::from(
            pinned_now
                .as_secs()
                .saturating_sub(nest_room_store::PRESENCE_FRESHNESS_SECS),
        );
        let presence_filter = if is_joined && !active_coord.is_empty() {
            Some(
                nostr::filter::Filter::new()
                    .kind(nostr::event::Kind::Custom(10312))
                    .custom_tag(
                        nostr::filter::SingleLetterTag::LOWERCASE_A,
                        active_coord.as_str(),
                    )
                    .since(since_ts),
            )
        } else {
            None
        };
        let expected_coord = active_coord.clone();
        use_relay_subscription_to(
            presence_filter,
            None,
            effective_relays.clone(),
            move |event: &nostr::event::Event| {
                if event.kind.as_u16() == 10312
                    && let Ok(presence) = parse_room_presence(event)
                    && presence.room_coordinate == expected_coord
                {
                    nest_room_store::upsert_participant(presence);
                }
            },
        );
    }

    // 2. Live kind-30312 room-update subscription while joined (handles remote
    //    room close, title/metadata edits, and role promotions/demotions even
    //    when minimized to NestMiniBar).
    {
        let space_filter = if is_joined && !room_author.is_empty() && !room_d_tag.is_empty() {
            let mut f = nostr::filter::Filter::new()
                .kind(nostr::event::Kind::Custom(30312))
                .custom_tag(
                    nostr::filter::SingleLetterTag::LOWERCASE_D,
                    room_d_tag.as_str(),
                );
            if let Ok(pk) = nostr::key::PublicKey::parse(&room_author) {
                f = f.author(pk);
            }
            Some(f)
        } else {
            None
        };
        let expected_author = room_author.clone();
        let expected_d_tag = room_d_tag.clone();
        use_relay_subscription_to(
            space_filter,
            None,
            effective_relays.clone(),
            move |event: &nostr::event::Event| {
                if event.kind.as_u16() != 30312 {
                    return;
                }
                if let Ok(ms) = parse_meeting_space(event) {
                    if !ms.pubkey.eq_ignore_ascii_case(&expected_author)
                        || ms.d_tag != expected_d_tag
                    {
                        return;
                    }
                    let (was_open, prev_created_at) = NEST_ROOM
                        .resolve()
                        .space()
                        .peek()
                        .as_ref()
                        .map(|old| (old.status != RoomStatus::Closed, old.created_at))
                        .unwrap_or((false, 0));
                    if ms.created_at < prev_created_at {
                        return;
                    }
                    let now_closed = ms.status == RoomStatus::Closed;
                    let joined_now = *NEST_ROOM.resolve().is_joined().peek();
                    if !now_closed && !is_joinable(&ms) {
                        log::warn!(
                            "Rejecting mid-session kind-30312 update for {} with unsafe audio endpoint",
                            ms.coordinate
                        );
                        if joined_now {
                            nest_room_store::set_audio_error(Some(
                                "Disconnected: host updated room to a non-public audio endpoint."
                                    .to_string(),
                            ));
                            crate::platform::spawn::spawn_forever_catch_unwind(
                                "nest_unsafe_endpoint_leave",
                                async move {
                                    leave_active_nest_session().await;
                                },
                            );
                        }
                        return;
                    }
                    let new_relays = ms.relays.clone();
                    nest_room_store::set_space(Some(ms));
                    if !new_relays.is_empty() {
                        nest_room_store::set_room_relays(new_relays);
                    }
                    if was_open && now_closed && joined_now {
                        log::info!("Active Nest closed by host, disconnecting");
                        crate::platform::spawn::spawn_forever_catch_unwind(
                            "nest_host_closed_leave",
                            async move {
                                leave_active_nest_session().await;
                            },
                        );
                    }
                }
            },
        );
    }

    // 3. Live kind-4312 admin command subscription while joined (Kick & Force-Mute).
    {
        let admin_filter = if is_joined && !active_coord.is_empty() && !my_pk.is_empty() {
            Some(
                nostr::filter::Filter::new()
                    .kind(nostr::event::Kind::Custom(4312))
                    .custom_tag(
                        nostr::filter::SingleLetterTag::LOWERCASE_A,
                        active_coord.as_str(),
                    )
                    .custom_tag(
                        nostr::filter::SingleLetterTag::LOWERCASE_P,
                        my_pk.as_str(),
                    )
                    .limit(10),
            )
        } else {
            None
        };
        let mut seen_admin_ids =
            use_signal(std::collections::HashSet::<nostr::event::EventId>::new);
        use_relay_subscription_to(
            admin_filter,
            None,
            effective_relays.clone(),
            move |event: &nostr::event::Event| {
                if event.kind.as_u16() != 4312 {
                    return;
                }
                let Some(space) = NEST_ROOM.resolve().space().peek().clone() else {
                    return;
                };
                let now_secs = crate::platform::timestamp::now_secs();
                let action = {
                    let mut seen = seen_admin_ids.write();
                    should_honor_admin_command(event, &space, &mut seen, now_secs)
                };
                let Some(admin_action) = action else {
                    return;
                };
                log::warn!("Honoring Nest admin command: {:?}", admin_action);
                match admin_action {
                    AdminAction::Kick => {
                        crate::stores::ui::notices::push_notice(
                            crate::stores::ui::notices::UserNotice::General {
                                level: crate::stores::ui::notices::NoticeLevel::Warning,
                                title: "Removed from Nest".to_string(),
                                body: "A room host or admin removed you from the audio session."
                                    .to_string(),
                            },
                        );
                        crate::platform::spawn::spawn_forever_catch_unwind(
                            "nest_admin_kick_leave",
                            async move {
                                leave_active_nest_session().await;
                            },
                        );
                    }
                    AdminAction::Mute => {
                        let publishing = *NEST_ROOM.resolve().is_publishing().peek();
                        let muted = *NEST_ROOM.resolve().is_muted().peek();
                        if publishing && !muted {
                            nest_room_store::set_muted(true);
                            let pid = NEST_ROOM.resolve().publisher_id().peek().clone();
                            let coord = NEST_ROOM.resolve().coordinate().peek().clone();
                            let hand = *NEST_ROOM.resolve().hand_raised().peek();
                            let onstage = *NEST_ROOM.resolve().onstage().peek();
                            crate::stores::ui::notices::push_notice(
                                crate::stores::ui::notices::UserNotice::General {
                                    level: crate::stores::ui::notices::NoticeLevel::Info,
                                    title: "Muted by moderator".to_string(),
                                    body: "Your microphone was muted by a room moderator."
                                        .to_string(),
                                },
                            );
                            spawn(async move {
                                if !pid.is_empty() {
                                    let _ = nests_audio::room::mute(&pid).await;
                                }
                                if !coord.is_empty() {
                                    let _ = nests_audio::room::publish_presence(
                                        &coord, true, true, hand, onstage,
                                    )
                                    .await;
                                }
                            });
                        }
                    }
                }
            },
        );
    }

    // 4. Reconcile audio subscriptions (Nostr presence ∪ MoQ ANNOUNCE).
    {
        use_effect(move || {
            let joined = *NEST_ROOM.resolve().is_joined().read();
            let parts_vec = NEST_ROOM.resolve().participants().read().clone();
            let announced = NEST_ROOM.resolve().announced_speakers().read().clone();
            let pid = NEST_ROOM.resolve().publisher_id().read().clone();
            let my_pk_now = auth_store::AUTH_STATE
                .read()
                .pubkey
                .clone()
                .unwrap_or_default();
            if !joined || pid.is_empty() {
                return;
            }
            let current_subscribed = NEST_ROOM.resolve().subscribed_pubkeys().peek().clone();
            let mut desired = std::collections::HashSet::<String>::new();
            for p in &parts_vec {
                if p.publishing && !p.pubkey.eq_ignore_ascii_case(&my_pk_now) {
                    desired.insert(p.pubkey.clone());
                }
            }
            for pk in &announced {
                if !pk.eq_ignore_ascii_case(&my_pk_now) {
                    desired.insert(pk.clone());
                }
            }
            let to_subscribe: Vec<String> = desired
                .iter()
                .filter(|pk| !current_subscribed.contains(*pk))
                .cloned()
                .collect();
            let to_unsubscribe: Vec<String> = current_subscribed
                .iter()
                .filter(|pk| !desired.contains(*pk))
                .cloned()
                .collect();
            if to_subscribe.is_empty() && to_unsubscribe.is_empty() {
                return;
            }
            spawn(async move {
                let mut succeeded = Vec::new();
                for pk in to_subscribe {
                    match nests_audio::room::subscribe_to_participant(&pid, &pk).await {
                        Ok(()) => {
                            let vol = NEST_ROOM
                                .resolve()
                                .participant_volumes()
                                .peek()
                                .get(&pk)
                                .copied();
                            if let Some(vol) = vol {
                                let _ = nests_audio::room::set_local_hush(&pid, &pk, vol).await;
                            }
                            succeeded.push(pk);
                        }
                        Err(e) => {
                            log::warn!("Failed to subscribe to participant {pk}: {e}");
                        }
                    }
                }
                for pk in &to_unsubscribe {
                    let _ = nests_audio::room::unsubscribe_from_participant(&pid, pk).await;
                }
                for pk in succeeded {
                    nest_room_store::mark_subscribed(pk);
                }
                for pk in to_unsubscribe {
                    nest_room_store::mark_unsubscribed(&pk);
                }
            });
        });
    }

    // 5. Speaker promotion / demotion watcher (field-granular lenses).
    {
        use_effect(move || {
            let space = NEST_ROOM.resolve().space().read().clone();
            let joined = *NEST_ROOM.resolve().is_joined().read();
            let publishing = *NEST_ROOM.resolve().is_publishing().read();
            let declined = *NEST_ROOM.resolve().declined_publish().read();
            let pid = NEST_ROOM.resolve().publisher_id().read().clone();
            let coord = NEST_ROOM.resolve().coordinate().read().clone();
            let my_pk_now = auth_store::AUTH_STATE
                .read()
                .pubkey
                .clone()
                .unwrap_or_default();
            let hand_now = *NEST_ROOM.resolve().hand_raised().peek();

            let Some(ms) = space else {
                nest_room_store::set_speaker_invite_pending(false);
                return;
            };
            let speak_capable = ms.is_speak_capable(&my_pk_now);
            if !speak_capable {
                if declined {
                    nest_room_store::set_declined_publish(false);
                }
                nest_room_store::set_speaker_invite_pending(false);
                if joined && publishing {
                    log::info!("Local user demoted from speaker; switching back to listener");
                    nest_room_store::set_publishing(false);
                    nest_room_store::set_muted(true);
                    nest_room_store::set_onstage(false);
                    let auth_url = ms.service_url.clone();
                    let relay_url = ms.endpoint_url.clone().unwrap_or_default();
                    let namespace = format!("nests/{}", ms.coordinate);
                    let endpoints_safe = nostrblue_protocol::validation::is_public_media_url(
                        &auth_url,
                    ) && nostrblue_protocol::validation::is_public_media_url(&relay_url);
                    spawn(async move {
                        let prev_subs = nests_audio::reconnect::tracked_subscriptions(&pid);
                        let _ = nests_audio::room::mute(&pid).await;
                        if !coord.is_empty() {
                            let _ = nests_audio::room::publish_presence(
                                &coord, true, false, hand_now, false,
                            )
                            .await;
                        }
                        nest_room_store::clear_subscribed_pubkeys();
                        nest_room_store::clear_last_frame_at();
                        let _ = nests_audio::room::leave_room(&pid).await;
                        if !endpoints_safe {
                            nest_room_store::set_audio_error(Some(
                                "Disconnected: room audio endpoints are not public HTTPS URLs."
                                    .to_string(),
                            ));
                            crate::platform::spawn::spawn_forever_catch_unwind(
                                "nest_demote_unsafe_leave",
                                async move {
                                    leave_active_nest_session().await;
                                },
                            );
                            return;
                        }
                        if *NEST_ROOM.resolve().is_joined().peek()
                            && nests_audio::room::join_room_with_retry(
                                &pid,
                                &auth_url,
                                &relay_url,
                                &namespace,
                                &my_pk_now,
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
                return;
            }

            // Host joins directly as publisher; non-host promoted mid-session
            // sees the consent invite dialog (and indicator on NestMiniBar).
            if joined && speak_capable && !publishing && !declined && !ms.is_host(&my_pk_now) {
                if is_joinable(&ms) {
                    nest_room_store::set_speaker_invite_pending(true);
                } else {
                    nest_room_store::set_declined_publish(true);
                }
            } else {
                nest_room_store::set_speaker_invite_pending(false);
            }
        });
    }

    // 6. Background polling loops spawned ONLY while joined (cancelled cleanly on leave).
    use_effect(move || {
        let joined = *NEST_ROOM.resolve().is_joined().read();
        if !joined {
            return;
        }
        // Presence heartbeat (30s ± 5s jitter) + 6-minute stale pruning.
        let hb_task = spawn(async move {
            let mut tick: u64 = 0;
            loop {
                let jitter_ms =
                    ((crate::platform::timestamp::now_millis() ^ (tick * 7919)) % 10_000) as u32;
                crate::platform::timer::sleep_ms(25_000 + jitter_ms).await;
                tick = tick.wrapping_add(1);
                let now_secs = crate::platform::timestamp::now_secs();
                nest_room_store::prune_stale_participants(
                    now_secs,
                    nest_room_store::PRESENCE_FRESHNESS_SECS,
                );
                if !*NEST_ROOM.resolve().is_joined().peek() {
                    break;
                }
                let coord = NEST_ROOM.resolve().coordinate().peek().clone();
                if coord.is_empty() {
                    continue;
                }
                let muted = *NEST_ROOM.resolve().is_muted().peek();
                let publishing = *NEST_ROOM.resolve().is_publishing().peek();
                let hand = *NEST_ROOM.resolve().hand_raised().peek();
                let onstage = *NEST_ROOM.resolve().onstage().peek();
                let _ = nests_audio::room::publish_presence(
                    &coord, muted, publishing, hand, onstage,
                )
                .await;
            }
        });
        nest_room_store::set_heartbeat_task(hb_task);

        // 100ms speaking-level poll + 3s MoQ ANNOUNCE discovery poll.
        let level_task = spawn(async move {
            let mut speaking_until_secs: f64 = 0.0;
            let mut remote_speaking_until: std::collections::HashMap<String, f64> =
                std::collections::HashMap::new();
            const SPEAKING_THRESHOLD: f32 = 0.06;
            const HYSTERESIS_SECS: f64 = 0.25;
            let mut tick_count: u32 = 0;

            loop {
                crate::platform::timer::sleep_ms(100).await;
                if !*NEST_ROOM.resolve().is_joined().peek() {
                    break;
                }
                let pid_live = NEST_ROOM.resolve().publisher_id().peek().clone();
                if pid_live.is_empty() {
                    continue;
                }
                let publishing = *NEST_ROOM.resolve().is_publishing().peek();
                let my_pk_live = auth_store::get_pubkey().unwrap_or_default();
                let now_secs = crate::platform::timestamp::now_millis() as f64 / 1000.0;

                if publishing {
                    let level = nests_audio::room::get_mic_level(&pid_live).await;
                    nest_room_store::set_mic_level(level);
                    if level >= SPEAKING_THRESHOLD {
                        speaking_until_secs = now_secs + HYSTERESIS_SECS;
                        nest_room_store::set_local_speaking(true);
                        if !my_pk_live.is_empty() {
                            nest_room_store::mark_speaking(my_pk_live.clone());
                        }
                    } else if now_secs >= speaking_until_secs {
                        nest_room_store::set_local_speaking(false);
                        if !my_pk_live.is_empty() {
                            nest_room_store::mark_not_speaking(&my_pk_live);
                        }
                    }
                } else {
                    nest_room_store::set_mic_level(0.0);
                    nest_room_store::set_local_speaking(false);
                    if !my_pk_live.is_empty() {
                        nest_room_store::mark_not_speaking(&my_pk_live);
                    }
                }

                let levels = nests_audio::room::get_all_participant_levels(&pid_live).await;
                for (pk, level) in &levels {
                    if *level >= SPEAKING_THRESHOLD {
                        remote_speaking_until.insert(pk.clone(), now_secs + HYSTERESIS_SECS);
                        nest_room_store::mark_speaking(pk.clone());
                    } else if let Some(&deadline) = remote_speaking_until.get(pk) {
                        if now_secs >= deadline {
                            nest_room_store::mark_not_speaking(pk);
                            remote_speaking_until.remove(pk);
                        }
                    } else {
                        nest_room_store::mark_not_speaking(pk);
                    }
                }
                let stale: Vec<String> = remote_speaking_until
                    .keys()
                    .filter(|k| !levels.contains_key(*k))
                    .cloned()
                    .collect();
                for pk in &stale {
                    nest_room_store::mark_not_speaking(pk);
                    remote_speaking_until.remove(pk);
                }

                // Every 3s (30 ticks), poll MoQ ANNOUNCE participants.
                tick_count = tick_count.wrapping_add(1);
                if tick_count.is_multiple_of(30) {
                    let announced =
                        nests_audio::room::poll_announced_participants(&pid_live).await;
                    let remote_announced: std::collections::HashSet<String> = announced
                        .into_iter()
                        .filter(|pk| !pk.is_empty() && !pk.eq_ignore_ascii_case(&my_pk_live))
                        .collect();
                    nest_room_store::set_announced_speakers(remote_announced);
                }
            }
        });
        nest_room_store::set_level_poll_task(level_task);

        // Real decoded-frame cliff detector.
        let cliff_task = spawn(async move {
            const BACKOFF_SCHEDULE_SECS: &[u64] = &[0, 5, 12, 24, 30];
            const CLIFF_STALL_SECS: f64 = 4.0;
            let mut consecutive_recycles: u32 = 0;
            loop {
                crate::platform::timer::sleep_ms(1_500).await;
                if !*NEST_ROOM.resolve().is_joined().peek() {
                    break;
                }
                let (participants, subscribed, pid) = {
                    let s = NEST_ROOM.peek();
                    (
                        s.participants.clone(),
                        s.subscribed_pubkeys.clone(),
                        s.publisher_id.clone(),
                    )
                };
                if pid.is_empty() || subscribed.is_empty() {
                    consecutive_recycles = 0;
                    continue;
                }
                let frame_ms_map = nests_audio::room::get_all_last_frame_ms(&pid).await;
                for (pk, ms) in &frame_ms_map {
                    if *ms > 0.0 {
                        nest_room_store::record_frame(pk.clone(), *ms / 1000.0);
                    }
                }
                let last_frames = NEST_ROOM.resolve().last_frame_at().peek().clone();
                let now_secs = crate::platform::timestamp::now_millis() as f64 / 1000.0;
                let stale_count = participants
                    .iter()
                    .filter(|p| p.publishing && !p.muted && subscribed.contains(&p.pubkey))
                    .filter_map(|p| last_frames.get(&p.pubkey).filter(|&&t| t > 0.0))
                    .filter(|&&t| now_secs - t > CLIFF_STALL_SECS)
                    .count();
                if stale_count == 0 {
                    consecutive_recycles = 0;
                    nest_room_store::set_cliff_backoff_step(0);
                    continue;
                }
                let step =
                    consecutive_recycles.min(BACKOFF_SCHEDULE_SECS.len() as u32 - 1) as usize;
                let backoff_secs = BACKOFF_SCHEDULE_SECS[step];
                nest_room_store::set_cliff_backoff_step(step as u32);
                log::warn!(
                    "Nest cliff detected: {} stale unmuted speaker(s), recycling (step={}, backoff={}s)",
                    stale_count,
                    step,
                    backoff_secs,
                );
                if backoff_secs > 0 {
                    crate::platform::timer::sleep_ms((backoff_secs * 1000) as u32).await;
                }
                if !*NEST_ROOM.resolve().is_joined().peek() {
                    break;
                }
                let _ = recycle_active_session(&pid).await;
                consecutive_recycles = consecutive_recycles.saturating_add(1);
            }
        });
        nest_room_store::set_cliff_task(cliff_task);

        // Proactive 540s JWT refresh (and native MoQ bridge handover/cliff
        // polling on `native_audio`). On `native_audio`, `NativeBridge`'s own
        // `JwtRefreshTracker` drives `take_jwt_refresh_due` so we avoid running
        // a conflicting duplicate 540s timer while keeping `set_jwt_refresh_task`
        // as the single cancellable lifecycle slot.
        let jwt_task = spawn(async move {
            #[cfg(feature = "native_audio")]
            loop {
                crate::platform::timer::sleep_ms(1_000).await;
                if !*NEST_ROOM.resolve().is_joined().peek() {
                    break;
                }
                let pid = NEST_ROOM.resolve().publisher_id().peek().clone();
                if pid.is_empty() {
                    continue;
                }
                if nests_audio::room::take_reconnect_requested(&pid) {
                    log::info!("Native Nest bridge requested reconnect (cliff/handover)");
                    let _ = recycle_active_session(&pid).await;
                    nest_room_store::set_cliff_backoff_step(0);
                    continue;
                }
                if nests_audio::room::take_jwt_refresh_due(&pid) {
                    log::info!("Native Nest bridge proactive JWT refresh due (540s)");
                    if let Err(e) = recycle_active_session_proactive_jwt(&pid).await {
                        log::warn!("Native Nest JWT refresh failed: {e}");
                    }
                }
            }
            #[cfg(not(feature = "native_audio"))]
            loop {
                crate::platform::timer::sleep_ms(540_000).await;
                if !*NEST_ROOM.resolve().is_joined().peek() {
                    break;
                }
                let pid = NEST_ROOM.resolve().publisher_id().peek().clone();
                if pid.is_empty() {
                    continue;
                }
                log::info!("Nest proactive JWT refresh (540s)");
                if let Err(e) = recycle_active_session_proactive_jwt(&pid).await {
                    log::warn!("Nest JWT refresh failed: {e}");
                }
            }
        });
        nest_room_store::set_jwt_refresh_task(jwt_task);
    });

    // 7. Offline -> Online network recovery recycle.
    {
        let mut prev_online =
            use_signal(|| *crate::stores::ui::online_status::ONLINE_STATUS.peek());
        use_effect(move || {
            let now_online = *crate::stores::ui::online_status::ONLINE_STATUS.read();
            let was_online = *prev_online.peek();
            prev_online.set(now_online);
            if was_online || !now_online {
                return;
            }
            if !*NEST_ROOM.resolve().is_joined().peek() {
                return;
            }
            let pid = NEST_ROOM.resolve().publisher_id().peek().clone();
            if pid.is_empty() {
                return;
            }
            #[cfg(feature = "native_audio")]
            {
                log::info!("Network recovered, signalling native Nest handover reconnect");
                nests_audio::room::request_handover_reconnect(&pid);
            }
            #[cfg(not(feature = "native_audio"))]
            spawn(async move {
                log::info!("Network recovered, recycling Nest MoQ session");
                if let Err(e) = recycle_active_session(&pid).await {
                    log::warn!("Network-change Nest recycle failed: {e}");
                }
            });
        });
    }

    // 7b. Tear down active Nest session on logout or account switch.
    {
        let mut prev_pubkey = use_signal(|| auth_store::AUTH_STATE.peek().pubkey.clone());
        use_effect(move || {
            let current_pk = auth_store::AUTH_STATE.read().pubkey.clone();
            let prev_pk = prev_pubkey.peek().clone();
            if prev_pk != current_pk {
                prev_pubkey.set(current_pk.clone());
                if prev_pk.is_some() {
                    let needs_leave = {
                        let s = NEST_ROOM.peek();
                        s.is_joined
                            || matches!(
                                s.connection_state,
                                ConnectionState::Connecting
                                    | ConnectionState::Authenticating
                                    | ConnectionState::Connected
                                    | ConnectionState::Publishing
                            )
                            || !s.pool_added_relays.is_empty()
                    };
                    if needs_leave {
                        crate::platform::spawn::spawn_forever_catch_unwind(
                            "nest_auth_change_leave",
                            async move {
                                leave_active_nest_session().await;
                            },
                        );
                    }
                }
            }
        });
    }

    // 7c. Safety net on unmount (e.g. root teardown or forced deactivation).
    // Never calls scope-bound `spawn` inside `use_drop`; `nest_room_store::reset()`
    // schedules detached cleanup via `spawn_forever_catch_unwind`.
    use_drop(move || {
        #[cfg(feature = "mobile_platform")]
        {
            let _ = pip::set_nest_active(false);
            #[cfg(all(target_os = "android", feature = "mobile_platform"))]
            {
                let _ = nests_audio::android::stop_nest_notification();
            }
        }
        let needs_teardown = {
            let s = NEST_ROOM.peek();
            s.is_joined
                || matches!(
                    s.connection_state,
                    ConnectionState::Connecting
                        | ConnectionState::Authenticating
                        | ConnectionState::Connected
                        | ConnectionState::Publishing
                )
                || !s.pool_added_relays.is_empty()
        };
        if needs_teardown {
            nest_room_store::reset();
        }
    });

    // 8. Android Foreground Service state sync + reactive PiP / notification action loop.
    #[cfg(feature = "mobile_platform")]
    {
        use_effect(move || {
            let joined = *NEST_ROOM.resolve().is_joined().read();
            let publishing = *NEST_ROOM.resolve().is_publishing().read();
            let muted = *NEST_ROOM.resolve().is_muted().read();
            let naddr = NEST_ROOM.resolve().naddr().read().clone();
            let title = NEST_ROOM
                .resolve()
                .space()
                .read()
                .as_ref()
                .map(|s| s.room_name.clone())
                .unwrap_or_else(|| "Live Nest Audio".to_string());
            let _ = pip::set_nest_active(joined);
            #[cfg(all(target_os = "android", feature = "mobile_platform"))]
            {
                if joined {
                    let _ = nests_audio::android::update_nest_notification(
                        &title, &naddr, publishing, muted,
                    );
                } else {
                    let _ = nests_audio::android::stop_nest_notification();
                }
            }
            #[cfg(not(all(target_os = "android", feature = "mobile_platform")))]
            {
                let _ = (publishing, muted, naddr, title);
            }
        });

        let _pip_watcher = use_future(|| async move {
            loop {
                pip::pip_notify().notified().await;
                for ev in pip::drain_pip_events() {
                    match ev {
                        pip::PipEvent::ToggleMute => {
                            toggle_active_nest_mute().await;
                        }
                        pip::PipEvent::LeaveRoom => {
                            leave_active_nest_session().await;
                        }
                        pip::PipEvent::ModeChanged(_in_pip) => {}
                    }
                }
            }
        });
    }

    rsx! {}
}
