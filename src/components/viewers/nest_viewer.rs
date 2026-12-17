use crate::components::icons::{ArrowLeftIcon, LockIcon, PhoneCallIcon, RadioIcon};
use crate::components::nests::{
    ActionBar, NestChat, NestHeader, NestReactions, ParticipantActionSheet, ParticipantGallery,
    SpeakerQueue, StageGrid,
};
use crate::components::ConfirmModal;
use crate::components::modal::{DialogDescription, DialogTitle, Modal};
use crate::hooks::use_relay_subscription_to;
use crate::routes::Route;
use crate::stores::auth_store::get_pubkey;
use crate::stores::nest_room_store::{self, NEST_ROOM};
use crate::stores::nostr_client::{self, CLIENT_INITIALIZED};
use crate::stores::profiles;
use crate::stores::relay::effective_room_relays;
use crate::utils::nips::nip19::parse_naddr;

use crate::utils::nips::nip53::{
    is_joinable, parse_meeting_space, parse_room_presence, rebuild_meeting_space_tags,
    should_honor_admin_command, MeetingSpace, RoomPresence, RoomStatus,
};
use dioxus::prelude::*;

#[cfg(feature = "mobile_platform")]
use crate::platform::pip;

/// Shown when a room's audio service fails [`is_joinable`] — at join time
/// or when a speaker promotion would connect to it.
const UNJOINABLE_ROOM_ERROR: &str =
    "This room's audio service is not a public HTTPS endpoint, so it can't be joined.";

/// The local user's role on the current room event. The event author is the
/// implicit host; everyone else reads their explicit `p`-tag role.
fn local_role<'a>(ms: &'a MeetingSpace, my_pk: &str) -> &'a str {
    ms.providers
        .iter()
        .find(|p| p.pubkey == my_pk)
        .map(|p| p.role.as_deref().unwrap_or("participant"))
        .unwrap_or_else(|| {
            if ms.pubkey == my_pk {
                "host"
            } else {
                ""
            }
        })
}

/// Roles that carry the right to publish audio in the room.
fn is_speak_capable(role: &str) -> bool {
    matches!(role, "host" | "admin" | "speaker")
}

/// What the speaker-promotion effect does for the local user's current
/// state.
///
/// Pure, so the consent rule is unit-testable: there is deliberately no
/// decision that publishes audio. The only route to a publish task is
/// [`PromotionDecision::Invite`] followed by the user accepting the
/// invitation dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PromotionDecision {
    /// Nothing to offer: not joined, not speak-capable, already publishing,
    /// or the user already declined.
    Skip,
    /// The user left, or lost the speak-capable role, while an invitation
    /// was on screen — withdraw it.
    Withdraw,
    /// The user holds a speak-capable role on a joinable room: raise the
    /// invitation dialog and wait for consent. Nothing is published yet.
    Invite,
    /// The role is speak-capable but the room's audio service is not
    /// joinable — refuse to promote and say why.
    RefuseUnjoinable,
}

fn promotion_decision(
    is_joined: bool,
    speak_capable: bool,
    is_publishing: bool,
    declined: bool,
    invitation_open: bool,
    joinable: bool,
) -> PromotionDecision {
    if invitation_open {
        return if is_joined && speak_capable {
            PromotionDecision::Skip
        } else {
            PromotionDecision::Withdraw
        };
    }
    if !is_joined || !speak_capable || is_publishing || declined {
        return PromotionDecision::Skip;
    }
    if joinable {
        PromotionDecision::Invite
    } else {
        PromotionDecision::RefuseUnjoinable
    }
}

/// Lifecycle of a speaker invitation (the consent gate for publishing).
#[derive(Clone, Debug, PartialEq, Eq)]
enum SpeakerInvite {
    /// No invitation.
    None,
    /// The host promoted the local user. The dialog is up and nothing is
    /// published until they answer.
    Pending(SpeakerPromotion),
    /// Accepted; the publish task is running. Blocks the effect from
    /// re-raising the invitation while the store still reads "not
    /// publishing".
    InFlight,
}

#[component]
pub fn NestViewer(naddr: String) -> Element {
    let nav = navigator();

    // Initialize the singleton store synchronously on first render so hooks
    // and tasks read the real `publisher_id` immediately, and re-run if `naddr`
    // changes across room navigation.
    {
        let naddr_init = naddr.clone();
        use_hook(move || {
            nest_room_store::ensure_initialized_for(&naddr_init);
        });
    }
    use_effect(use_reactive(&naddr, move |naddr: String| {
        nest_room_store::ensure_initialized_for(&naddr);
    }));

    let parsed_naddr = use_memo(move || parse_naddr(&naddr).ok());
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

    // Effective relay set for this room (NIP-65 ∪ naddr hints ∪ room relays
    // tag). Reactive — recomputes when the user's relay pool changes or the
    // room event arrives (which populates `room_relays` on NEST_ROOM). All
    // room subscriptions (presence, room updates, admin, chat) target this
    // set so edits and stage promotions on a room-specific relay are
    // received without manual relay addition (a room-relays provider
    // pattern).
    let naddr_hints = parsed_naddr
        .read()
        .as_ref()
        .map(|p| p.relay_hints.clone())
        .unwrap_or_default();
    let effective_relays: Memo<Vec<String>> = use_memo(move || {
        let user_relays = crate::stores::relay::user_nip65_relays();
        let room_relays = NEST_ROOM.read().room_relays.clone();
        effective_room_relays(&user_relays, &naddr_hints, &room_relays)
    });

    // Signer/relay-readiness gate. For authenticated users we don't open the
    // room subscriptions until the user's NIP-65 relay list has been applied —
    // otherwise `effective_relays` collapses to just naddr hints (often empty)
    // and the targeted REQs (presence/room/admin) fire against an incomplete
    // relay set and miss events. Logged-out users proceed immediately on the
    // default pool. Mirrors routes/home/mod.rs:850,856 / routes/dms.rs:190.
    // `get_pubkey()` is NOT a readiness signal (set synchronously from
    // localStorage before the signer attaches).
    let signer_relays_ready: Memo<bool> = use_memo(move || {
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        !has_signer || relays_applied
    });

    // Load the room event from relays on mount / when client becomes ready.
    use_effect(use_reactive(
        (&*CLIENT_INITIALIZED.read(), &parsed_naddr),
        move |(client_ready, _)| {
            if !client_ready {
                return;
            }
            let parsed = (*parsed_naddr.read()).clone();
            let Some(parsed) = parsed else {
                return;
            };
            let naddr_hint_urls = parsed.relay_hints.clone();
            spawn(async move {
                nest_room_store::set_loading(true);
                nest_room_store::set_error(None);
                match nostr_client::fetch_event_by_coordinate_with_relays(
                    parsed.kind,
                    parsed.pubkey.clone(),
                    parsed.identifier,
                    parsed.relay_hints,
                )
                .await
                {
                    Ok(Some(event)) => match parse_meeting_space(&event) {
                        Ok(ms) => {
                            let host_pk = ms
                                .providers
                                .first()
                                .map(|p| p.pubkey.clone())
                                .unwrap_or_default();
                            // Populate room_relays from the parsed event's
                            // `relays` tag so the effective_relays memo (and
                            // therefore all room subscriptions) can include
                            // them on the next render. First make the URLs
                            // pool members: the SDK's targeted subscribe
                            // hard-fails the whole REQ (RelayNotFound) when
                            // any URL isn't a member, and host-published
                            // rooms list the host's outbox here.
                            let room_relays = ms.relays.clone();
                            let mut to_ensure = naddr_hint_urls.clone();
                            to_ensure.extend(room_relays.iter().cloned());
                            if !to_ensure.is_empty()
                                && let Some(client) = nostr_client::get_client() {
                                    let membership =
                                        crate::stores::relay::room_relays::ensure_room_relays(
                                            &client, &to_ensure,
                                        )
                                        .await;
                                    if !membership.newly_added.is_empty() {
                                        nest_room_store::set_pool_added_relays(
                                            membership.newly_added,
                                        );
                                    }
                                }
                            nest_room_store::set_space(Some(ms));
                            if !room_relays.is_empty() {
                                nest_room_store::set_room_relays(room_relays);
                            }
                            nest_room_store::set_loading(false);
                            let _ = profiles::fetch_profile(host_pk).await;
                        }
                        Err(e) => {
                            nest_room_store::set_error(Some(format!("Failed to parse room: {}", e)));
                            nest_room_store::set_loading(false);
                        }
                    },
                    Ok(None) => {
                        nest_room_store::set_error(Some("Room not found".to_string()));
                        nest_room_store::set_loading(false);
                    }
                    Err(e) => {
                        nest_room_store::set_error(Some(format!("Failed to load room: {}", e)));
                        nest_room_store::set_loading(false);
                    }
                }
            });
        },
    ));

    // Presence (kind 10312) live subscription.
    {
        let coordinate = format!("30312:{}:{}", room_author, room_d_tag);
        let presence_filter = if !room_author.is_empty() && *signer_relays_ready.read() {
            // No `limit`: kind 10312 is replaceable, so relays hold at most
            // one presence per participant — the pre-EOSE delivery is
            // naturally bounded by the participant count, and a `limit`
            // would DROP (or previously BAN, see
            // nostr_client::relay_options_default) exactly the busy rooms
            // that exceed it.
            Some(
                nostr::filter::Filter::new()
                    .kind(nostr::event::Kind::Custom(10312))
                    .custom_tag(
                        nostr::filter::SingleLetterTag::LOWERCASE_A,
                        coordinate.as_str(),
                    ),
            )
        } else {
            None
        };
        let relays_for_presence = effective_relays;
        use_relay_subscription_to(
            presence_filter,
            None,
            relays_for_presence.read().clone(),
            move |event: &nostr::event::Event| {
                if event.kind.as_u16() == 10312 {
                    match parse_room_presence(event) {
                        Ok(presence) => nest_room_store::upsert_participant(presence),
                        Err(e) => log::warn!("Failed to parse presence: {}", e),
                    }
                }
            },
        );
    }

    // Room update (kind 30312) subscription — auto-leave when host closes the room.
    {
        let pid_for_close = NEST_ROOM.read().publisher_id.clone();
        let coord_for_close = format!("30312:{}:{}", room_author, room_d_tag);
        let space_filter = if !room_author.is_empty()
            && !room_d_tag.is_empty()
            && *signer_relays_ready.read()
        {
            let mut filter = nostr::filter::Filter::new()
                .kind(nostr::event::Kind::Custom(30312))
                .custom_tag(
                    nostr::filter::SingleLetterTag::LOWERCASE_D,
                    room_d_tag.as_str(),
                );
            if let Ok(pk) = nostr::key::PublicKey::parse(&room_author) {
                filter = filter.author(pk);
            }
            // No `limit` on a live subscription: the SDK counts pre-EOSE
            // deliveries against a single-filter REQ's limit and DROPS the
            // excess (and with ban-on-mismatch enabled it used to BAN the
            // relay). A replaceable 30312 re-delivery (old + new version)
            // would exceed `limit:1` and drop the newer event.
            Some(filter)
        } else {
            None
        };
        let relays_for_space = effective_relays;
        use_relay_subscription_to(
            space_filter,
            None,
            relays_for_space.read().clone(),
            move |event: &nostr::event::Event| {
                if event.kind.as_u16() == 30312 {
                    match parse_meeting_space(event) {
                        Ok(ms) => {
                            let was_open = NEST_ROOM
                                .read()
                                .space
                                .as_ref()
                                .map(|old| old.status != RoomStatus::Closed)
                                .unwrap_or(false);
                            let now_closed = ms.status == RoomStatus::Closed;
                            let joined = NEST_ROOM.read().is_joined;
                            // Capture the room's `relays` tag before publishing
                            // the space update, so subsequent subscriptions can
                            // re-target. Single source of truth: parse_meeting_space
                            // already extracted `ms.relays` for us.
                            let new_room_relays = ms.relays.clone();
                            nest_room_store::set_space(Some(ms));
                            if !new_room_relays.is_empty() {
                                // Make the (possibly extended) relay set pool
                                // members BEFORE flipping the signal so the
                                // re-targeted subscriptions don't hard-fail
                                // with RelayNotFound.
                                let to_ensure = new_room_relays.clone();
                                if let Some(client) = nostr_client::get_client() {
                                    spawn(async move {
                                        let membership =
                                            crate::stores::relay::room_relays::ensure_room_relays(
                                                &client, &to_ensure,
                                            )
                                            .await;
                                        if !membership.newly_added.is_empty() {
                                            nest_room_store::set_pool_added_relays(
                                                membership.newly_added,
                                            );
                                        }
                                        nest_room_store::set_room_relays(to_ensure);
                                    });
                                } else {
                                    nest_room_store::set_room_relays(new_room_relays);
                                }
                            }
                            if was_open && now_closed && joined {
                                crate::services::nests_audio::room::publish_presence_goodbye(
                                    &coord_for_close,
                                );
                                let pid = pid_for_close.clone();
                                spawn(async move {
                                    let _ = crate::services::nests_audio::room::leave_room(&pid).await;
                                    #[cfg(feature = "mobile_platform")]
                                    {
                                        let _ = pip::set_nest_active(false);
                                    }
                                });
                                nest_room_store::set_joined(false);
                                nest_room_store::set_muted(true);
                                nest_room_store::set_publishing(false);
                                nest_room_store::set_hand_raised(false);
                                log::info!("Room closed by host, auto-leaving");
                            }
                        }
                        Err(e) => {
                            log::warn!("Failed to parse space update: {}", e);
                        }
                    }
                }
            },
        );
    }

    let room_coordinate = format!("30312:{}:{}", room_author, room_d_tag);

    // Phase 3.3: Admin commands (kind 4312). Filtered to the local user via
    // `#p` tag. The callback verifies signer authority (host/admin role on
    // the active 30312), 60s freshness, and event-id dedup before honoring.
    // Only `kick` is implemented (reference client's sole action).
    {
        let my_pk_for_admin = (*my_pubkey.read()).clone();
        let admin_filter = if !room_coordinate.is_empty()
            && !my_pk_for_admin.is_empty()
            && *signer_relays_ready.read()
        {
            Some(
                nostr::filter::Filter::new()
                    .kind(nostr::event::Kind::Custom(4312))
                    .custom_tag(
                        nostr::filter::SingleLetterTag::LOWERCASE_A,
                        room_coordinate.as_str(),
                    )
                    .custom_tag(
                        nostr::filter::SingleLetterTag::LOWERCASE_P,
                        my_pk_for_admin.as_str(),
                    )
                    .limit(10),
            )
        } else {
            None
        };
        let mut seen_admin_ids = use_signal(std::collections::HashSet::<nostr::event::EventId>::new);
        let pid_for_kick = NEST_ROOM.read().publisher_id.clone();
        let coord_for_kick = room_coordinate.clone();
        let relays_for_admin = effective_relays;
        use_relay_subscription_to(
            admin_filter,
            None,
            relays_for_admin.read().clone(),
            move |event: &nostr::event::Event| {
                if event.kind.as_u16() != 4312 {
                    return;
                }
                let space = match NEST_ROOM.read().space.clone() {
                    Some(s) => s,
                    None => return,
                };
                let mut seen = seen_admin_ids.write();
                match should_honor_admin_command(event, &space, &mut seen) {
                    Some(nostr_sdk_admin_action) => {
                        // For now, the only honored action is Kick.
                        drop(space);
                        drop(seen);
                        log::warn!("Honoring admin command: {:?}", nostr_sdk_admin_action);
                        crate::services::nests_audio::room::publish_presence_goodbye(&coord_for_kick);
                        let pid = pid_for_kick.clone();
                        spawn(async move {
                            let _ = crate::services::nests_audio::room::leave_room(&pid).await;
                            nest_room_store::set_joined(false);
                            nest_room_store::set_publishing(false);
                            nest_room_store::set_hand_raised(false);
                            nest_room_store::set_onstage(false);
                            #[cfg(feature = "mobile_platform")]
                            {
                                let _ = pip::set_nest_active(false);
                            }
                        });
                    }
                    None => {
                        // Ignored: stale, duplicate, unauthorized, or unknown action.
                    }
                }
            },
        );
    }

    // Reconcile audio subscriptions whenever the participant list or joined
    // state changes.
    {
        let pid = NEST_ROOM.read().publisher_id.clone();
        // EGG-03 rule 6: never subscribe to our own broadcast. Our own
        // presence (60s heartbeats with `publishing=1` once promoted) echoes
        // back from relays whenever our write relays overlap the effective
        // room relays; without this filter the speaker would hear their own
        // audio loop back through the relay (self-subtraction from the
        // speaker list).
        let my_pk_for_reconcile = (*my_pubkey.read()).clone();
        use_effect(use_reactive(&*NEST_ROOM.read(), move |_| {
            let (joined, parts_vec, current_subscribed) = {
                let s = NEST_ROOM.read();
                (
                    s.is_joined,
                    s.participants.clone(),
                    s.subscribed_pubkeys.clone(),
                )
            };
            if !joined {
                return;
            }
            let pid = pid.clone();
            let mut to_subscribe = Vec::new();
            let mut to_unsubscribe = Vec::new();
            for p in &parts_vec {
                if p.pubkey == my_pk_for_reconcile {
                    continue;
                }
                if p.publishing && !current_subscribed.contains(&p.pubkey) {
                    to_subscribe.push(p.pubkey.clone());
                }
            }
            for pk in &current_subscribed {
                if !parts_vec.iter().any(|p| p.pubkey == *pk && p.publishing) {
                    to_unsubscribe.push(pk.clone());
                }
            }
            spawn(async move {
                let mut succeeded_subs = Vec::new();
                for pk in to_subscribe {
                    match crate::services::nests_audio::room::subscribe_to_participant(&pid, &pk)
                        .await
                    {
                        Ok(()) => succeeded_subs.push(pk),
                        Err(e) => {
                            log::warn!("Failed to subscribe to participant {pk}: {e}");
                        }
                    }
                }
                for pk in &to_unsubscribe {
                    let _ =
                        crate::services::nests_audio::room::unsubscribe_from_participant(&pid, pk).await;
                }
                for pk in succeeded_subs {
                    nest_room_store::mark_subscribed(pk);
                }
                for pk in to_unsubscribe {
                    nest_room_store::mark_unsubscribed(&pk);
                }
            });
        }));
    }

    // Presence heartbeat (60s tick while joined).
    {
        let coord = room_coordinate.clone();
        use_hook(move || {
            let task = spawn(async move {
                loop {
                    crate::platform::timer::sleep_ms(60_000).await;
                    let s = NEST_ROOM.read();
                    if !s.is_joined {
                        continue;
                    }
                    let muted = s.is_muted;
                    let publishing = s.is_publishing;
                    let hand = s.hand_raised;
                    let onstage = s.onstage;
                    drop(s);
                    let _ = crate::services::nests_audio::room::publish_presence(
                        &coord, muted, publishing, hand, onstage,
                    )
                    .await;
                }
            });
            nest_room_store::set_heartbeat_task(task);
        });
    }

    // Phase 1.4: Offer the speaker slot when the local user's role on the
    // 30312 transitions to host/admin/speaker. Publishing needs consent:
    // the effect only raises an invitation dialog — no publish task, no
    // re-join with publish scope, and no microphone access happen until the
    // user accepts (`handle_accept_invite`). Declining (or dismissing the
    // dialog) latches `declined_publish` and publishes the decline.
    //
    // Triggers an invitation only when all of these hold:
    //   - We're joined to audio (listener)
    //   - The local user's role on the parsed 30312 is speak-capable
    //   - We're not currently publishing
    //   - We haven't declined (`declined_publish`)
    //   - No invitation is already open (awaiting an answer, or accepted
    //     and still in flight)
    //   - The room is joinable (`is_joinable`: https + public host) — the
    //     same predicate the join button enforces, so a room edit can never
    //     promote us onto a service we would refuse to join.
    //
    // On a failed promotion: auth-listener-fallback (re-join as listener so
    // the user isn't stranded).
    let mut speaker_invite: Signal<SpeakerInvite> = use_signal(|| SpeakerInvite::None);
    {
        let my_pk_for_promote = (*my_pubkey.read()).clone();
        let coord_for_promote = room_coordinate.clone();
        use_effect(use_reactive(&*NEST_ROOM.read(), move |_| {
            let (space, is_joined, is_publishing, declined, pid, hand_now) = {
                let s = NEST_ROOM.read();
                (
                    s.space.clone(),
                    s.is_joined,
                    s.is_publishing,
                    s.declined_publish,
                    s.publisher_id.clone(),
                    s.hand_raised,
                )
            };
            let Some(ms) = space else { return };
            let speak_capable = is_speak_capable(local_role(&ms, &my_pk_for_promote));
            // Demotion handling: if the host removed our speak-capable role
            // while we were publishing, immediately release the mic / downgrade
            // to listener; also reset `declined_publish` when no longer
            // speak-capable so a future re-invitation can prompt cleanly.
            if !speak_capable {
                if declined {
                    nest_room_store::set_declined_publish(false);
                }
                if is_joined && is_publishing {
                    log::info!("Local user demoted from speaker; stopping audio publish");
                    nest_room_store::set_publishing(false);
                    nest_room_store::set_muted(true);
                    nest_room_store::set_onstage(false);
                    let pid_demote = pid.clone();
                    let coord_demote = coord_for_promote.clone();
                    let my_pk_demote = my_pk_for_promote.clone();
                    let auth_url = ms.service_url.clone();
                    let relay_url = ms.endpoint_url.clone().unwrap_or_default();
                    let namespace = format!("nests/{}", ms.coordinate);
                    spawn(async move {
                        let _ = crate::services::nests_audio::room::mute(&pid_demote).await;
                        let _ = crate::services::nests_audio::room::publish_presence(
                            &coord_demote,
                            true,
                            false,
                            hand_now,
                            false,
                        )
                        .await;
                        // Re-establish subscribe-only listener session so the
                        // microphone stream and publisher broadcast are released.
                        let _ = crate::services::nests_audio::room::leave_room(&pid_demote).await;
                        if NEST_ROOM.peek().is_joined {
                            let _ = crate::services::nests_audio::room::join_room(
                                &pid_demote,
                                &auth_url,
                                &relay_url,
                                &namespace,
                                &my_pk_demote,
                                false,
                            )
                            .await;
                        }
                    });
                }
            }
            let invitation_open = !matches!(*speaker_invite.read(), SpeakerInvite::None);
            let decision = promotion_decision(
                is_joined,
                speak_capable,
                is_publishing,
                declined,
                invitation_open,
                is_joinable(&ms),
            );
            match decision {
                PromotionDecision::Skip => {}
                PromotionDecision::Withdraw => {
                    // Only an unanswered invitation is withdrawn; an accepted
                    // one is owned by its publish task. (Bind the peek in its
                    // own statement so its read guard is gone before the set.)
                    let was_pending = matches!(*speaker_invite.peek(), SpeakerInvite::Pending(_));
                    if was_pending {
                        speaker_invite.set(SpeakerInvite::None);
                        log::info!("Speaker invitation withdrawn: role or join state changed");
                    }
                }
                PromotionDecision::RefuseUnjoinable => {
                    // Fail closed: stay a listener, say why, and latch so the
                    // refusal does not repeat on every store tick.
                    log::warn!(
                        "Refusing speaker promotion: the room's audio service is not joinable"
                    );
                    nest_room_store::set_audio_error(Some(UNJOINABLE_ROOM_ERROR.to_string()));
                    nest_room_store::set_declined_publish(true);
                }
                PromotionDecision::Invite => {
                    log::info!("Invited to speak; waiting for consent before publishing");
                    speaker_invite.set(SpeakerInvite::Pending(SpeakerPromotion {
                        pid,
                        auth_url: ms.service_url.clone(),
                        relay_url: ms.endpoint_url.clone().unwrap_or_default(),
                        namespace: format!("nests/{}", ms.coordinate),
                        my_pk: my_pk_for_promote.clone(),
                        coordinate: coord_for_promote.clone(),
                        hand_now,
                    }));
                }
            }
        }));
    }

    // Phase 1.5 + 3.7: Energy-gated speaking detection. Polls the local mic
    // level AND all remote participant levels every 100ms. Lights speaker
    // rings when peak amplitude ≥ 0.06 (~-24 dBFS). 250ms hysteresis
    // prevents flicker when audio dips briefly.
    {
        let my_pk_for_speaking = (*my_pubkey.read()).clone();
        use_hook(move || {
            let task = spawn(async move {
                // Local speaking-state hysteresis.
                let mut speaking_until_secs: f64 = 0.0;
                // Phase 3.7: per-remote-speaker hysteresis deadlines.
                let mut remote_speaking_until: std::collections::HashMap<String, f64> =
                    std::collections::HashMap::new();
                const SPEAKING_THRESHOLD: f32 = 0.06;
                const HYSTERESIS_SECS: f64 = 0.25;

                loop {
                    crate::platform::timer::sleep_ms(100).await;
                    let (joined, publishing, pid_live) = {
                        let s = NEST_ROOM.peek();
                        (s.is_joined, s.is_publishing, s.publisher_id.clone())
                    };
                    if !joined || pid_live.is_empty() {
                        nest_room_store::set_mic_level(0.0);
                        nest_room_store::set_local_speaking(false);
                        nest_room_store::mark_not_speaking(&my_pk_for_speaking);
                        // Clear all remote speakers too.
                        for pk in remote_speaking_until.keys() {
                            nest_room_store::mark_not_speaking(pk);
                        }
                        remote_speaking_until.clear();
                        continue;
                    }

                    let now_secs = crate::platform::timestamp::now_secs() as f64;

                    // --- Local mic level (Phase 1.5) ---
                    if publishing {
                        let level =
                            crate::services::nests_audio::room::get_mic_level(&pid_live).await;
                        nest_room_store::set_mic_level(level);
                        if level >= SPEAKING_THRESHOLD {
                            speaking_until_secs = now_secs + HYSTERESIS_SECS;
                            nest_room_store::set_local_speaking(true);
                            nest_room_store::mark_speaking(my_pk_for_speaking.clone());
                        } else if now_secs >= speaking_until_secs {
                            nest_room_store::set_local_speaking(false);
                            nest_room_store::mark_not_speaking(&my_pk_for_speaking);
                        }
                    } else {
                        nest_room_store::set_mic_level(0.0);
                        nest_room_store::set_local_speaking(false);
                        nest_room_store::mark_not_speaking(&my_pk_for_speaking);
                    }

                    // --- Remote participant levels (Phase 3.7) ---
                    // Batch-poll all levels in one call (one JS eval per tick).
                    let levels = crate::services::nests_audio::room::get_all_participant_levels(
                        &pid_live,
                    )
                    .await;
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
                    // Clean up participants no longer in the levels map.
                    let active_pks: std::collections::HashSet<&str> =
                        levels.keys().map(|s| s.as_str()).collect();
                    let stale: Vec<String> = remote_speaking_until
                        .keys()
                        .filter(|k| !active_pks.contains(k.as_str()))
                        .cloned()
                        .collect();
                    for pk in &stale {
                        nest_room_store::mark_not_speaking(pk);
                        remote_speaking_until.remove(pk);
                    }
                }
            });
            nest_room_store::set_level_poll_task(task);
        });
    }

    // Phase 2.2: Cliff detector — detects when an announced speaker is
    // subscribed but no audio frames have arrived for >2.5s (relay-side
    // forward-queue starvation, a known moq-rs production issue). Triggers a
    // session recycle with escalating backoff (0 → 5s → 12s → 24s → 30s).
    // Cliff detector constants (reference values).
    //
    // The detector only activates once Phase 4.2 plumbs the `onFrame` callback
    // from the audio layer into `NEST_ROOM.last_frame_at`. Until then,
    // `last_frame_at` is empty and the detector is a no-op.
    {
        use_hook(move || {
            let task = spawn(async move {
                // Escalating backoff between consecutive recycles (seconds).
                // Reference curve: 0 → 5 → 12 → 24 → 30 cap.
                const BACKOFF_SCHEDULE_SECS: &[u64] = &[0, 5, 12, 24, 30];
                let mut consecutive_recycles: u32 = 0;
                loop {
                    crate::platform::timer::sleep_ms(1_000).await;
                    let (joined, participants, last_frames, pid) = {
                        let s = NEST_ROOM.peek();
                        (
                            s.is_joined,
                            s.participants.clone(),
                            s.last_frame_at.clone(),
                            s.publisher_id.clone(),
                        )
                    };
                    if !joined || pid.is_empty() {
                        continue;
                    }
                    let now_secs = crate::platform::timestamp::now_secs() as f64;
                    // Find subscribed speakers whose latest frame is stale.
                    // Only consider speakers whose presence still says publishing=1
                    // (otherwise they intentionally stopped, not a cliff).
                    let stale_speakers: Vec<&str> = participants
                        .iter()
                        .filter(|p| p.publishing)
                        .filter_map(|p| {
                            last_frames.get(&p.pubkey).map(|t| (p.pubkey.as_str(), *t))
                        })
                        .filter(|(_, t)| now_secs - t > 2.5)
                        .map(|(pk, _)| pk)
                        .collect();
                    if stale_speakers.is_empty() {
                        consecutive_recycles = 0;
                        nest_room_store::set_cliff_backoff_step(0);
                        continue;
                    }
                    let step =
                        consecutive_recycles.min(BACKOFF_SCHEDULE_SECS.len() as u32 - 1) as usize;
                    let backoff_secs = BACKOFF_SCHEDULE_SECS[step];
                    nest_room_store::set_cliff_backoff_step(step as u32);
                    log::warn!(
                        "Cliff detected: {} stale speaker(s), recycling (step={}, backoff={}s)",
                        stale_speakers.len(),
                        step,
                        backoff_secs,
                    );
                    if backoff_secs > 0 {
                        crate::platform::timer::sleep_ms((backoff_secs * 1000) as u32).await;
                    }
                    match recycle_session(&pid).await {
                        Ok(()) => {
                            consecutive_recycles = consecutive_recycles.saturating_add(1);
                        }
                        Err(e) => {
                            log::warn!("Cliff recycle failed: {e}");
                            consecutive_recycles = consecutive_recycles.saturating_add(1);
                        }
                    }
                }
            });
            nest_room_store::set_cliff_task(task);
        });
    }

    // Phase 2.4: JWT proactive refresh. The moq-auth JWT expires after 600s
    // (the auth server's TOKEN_TTL is 10 minutes). Long sessions silently
    // degrade if the token is never refreshed, so we schedule a recycle at
    // 540s (60s margin) whenever the user is joined. The recycle re-mints a
    // fresh JWT and re-establishes the
    // session via `reconnect::recycle`.
    {
        use_hook(move || {
            let task = spawn(async move {
                loop {
                    crate::platform::timer::sleep_ms(540_000).await;
                    let (joined, pid_live) = {
                        let s = NEST_ROOM.peek();
                        (s.is_joined, s.publisher_id.clone())
                    };
                    if !joined || pid_live.is_empty() {
                        continue;
                    }
                    log::info!("JWT proactive refresh (540s elapsed)");
                    if let Err(e) = recycle_session(&pid_live).await {
                        log::warn!("JWT refresh recycle failed: {e}");
                    }
                }
            });
            nest_room_store::set_jwt_refresh_task(task);
        });
    }

    // Phase 2.5: Network-change session recycle. Subscribe ONLY to
    // `ONLINE_STATUS` (NOT `NEST_ROOM`, which updates every 100ms for mic
    // levels!) and recycle ONLY on a genuine offline -> online edge while
    // joined.
    {
        let mut prev_online = use_signal(|| *crate::stores::ui::online_status::ONLINE_STATUS.peek());
        use_effect(move || {
            let now_online = *crate::stores::ui::online_status::ONLINE_STATUS.read();
            let was_online = *prev_online.peek();
            prev_online.set(now_online);
            if was_online || !now_online {
                return;
            }
            let (joined, pid) = {
                let s = NEST_ROOM.peek();
                (s.is_joined, s.publisher_id.clone())
            };
            if !joined || pid.is_empty() {
                return;
            }
            spawn(async move {
                log::info!("Network recovered (offline -> online), recycling QUIC session");
                if let Err(e) = recycle_session(&pid).await {
                    log::warn!("Network-change recycle failed: {e}");
                }
            });
        });
    }

    // Phase 4.1: MoQ ANNOUNCE hybrid participant discovery. Polls the
    // ANNOUNCE stream every 3s for real-time join/leave detection, then
    // reconciles with Nostr presence (which is durable but 60s-bound).
    // ANNOUNCE is faster (sub-second via MoQ session); Nostr presence is
    // the fallback for hand_raised/muted/onstage state.
    {
        let my_pk_for_announce = (*my_pubkey.read()).clone();
        use_hook(move || {
            spawn(async move {
                loop {
                    crate::platform::timer::sleep_ms(3_000).await;
                    let (joined, pid_live) = {
                        let s = NEST_ROOM.peek();
                        (s.is_joined, s.publisher_id.clone())
                    };
                    if !joined || pid_live.is_empty() {
                        continue;
                    }
                    let announced = crate::services::nests_audio::room::poll_announced_participants(
                        &pid_live,
                    )
                    .await;
                    // Mark announced speakers as online (real-time signal).
                    // Nostr presence handles the detailed state.
                    let now_secs = crate::platform::timestamp::now_secs() as f64;
                    for pk in &announced {
                        if pk != &my_pk_for_announce {
                            nest_room_store::record_frame(pk.clone(), now_secs);
                        }
                    }
                }
            });
        });
    }

    // On unmount: leave audio + clear PiP. Do NOT call reset() — we want audio
    // to survive navigation. State is wiped on next init_for_room() call.
    // (For an explicit leave, the user uses the Leave button; we just disconnect
    // the audio session when the viewer itself unmounts.)
    {
        let coord_for_unmount = room_coordinate.clone();
        use_drop(move || {
            // Final presence so other clients drop us immediately (detached
            // spawn — scope-bound tasks are cancelled during unmount).
            crate::services::nests_audio::room::publish_presence_goodbye(&coord_for_unmount);
            // Remove the room-scoped GOSSIP relays we added for this view so
            // foreign rooms don't accumulate pool members.
            let (added, pid) = {
                let s = NEST_ROOM.peek();
                (s.pool_added_relays.clone(), s.publisher_id.clone())
            };
            if !added.is_empty() {
                nest_room_store::clear_pool_added_relays();
                if let Some(client) = nostr_client::get_client() {
                    crate::platform::spawn::spawn_detached(async move {
                        crate::stores::relay::room_relays::cleanup_room_relays(&client, &added)
                            .await;
                    });
                }
            }
            #[cfg(feature = "mobile_platform")]
            {
                let _ = pip::set_nest_active(false);
                // Phase 4.3: Stop the Android foreground notification.
                #[cfg(all(target_os = "android", feature = "mobile_platform"))]
                {
                    let _ = crate::services::nests_audio::android::stop_nest_notification();
                }
            }
            if !pid.is_empty() {
                crate::platform::spawn::spawn_forever_catch_unwind("nest_leave_room", async move {
                    let _ = crate::services::nests_audio::room::leave_room(&pid).await;
                });
            }
        });
    }

    // PiP integration (mobile).
    #[cfg(feature = "mobile_platform")]
    {
        let pip_pid = NEST_ROOM.read().publisher_id.clone();
        use_effect(move || {
            let joined = NEST_ROOM.read().is_joined;
            let muted = NEST_ROOM.read().is_muted;
            if pip::consume_pip_mute_toggle() && joined {
                let new_muted = !muted;
                nest_room_store::set_muted(new_muted);
                let pid = pip_pid.clone();
                spawn(async move {
                    let result = if new_muted {
                        crate::services::nests_audio::room::mute(&pid).await
                    } else {
                        crate::services::nests_audio::room::unmute(&pid).await
                    };
                    if result.is_err() {
                        nest_room_store::set_muted(!new_muted);
                    }
                });
            }
        });
    }

    let handle_join = {
        let space_val_publisher_id = NEST_ROOM.read().publisher_id.clone();
        let coord = room_coordinate.clone();
        let my_pk = (*my_pubkey.read()).clone();
        move |_: Event<MouseData>| {
            let ms = NEST_ROOM.read().space.clone();
            let Some(ms) = ms else {
                return;
            };
            // The room event is remote-controlled: never connect to an audio
            // service that is not https on a public host (the auth request
            // would otherwise probe the user's own network).
            if !is_joinable(&ms) {
                nest_room_store::set_audio_error(Some(UNJOINABLE_ROOM_ERROR.to_string()));
                return;
            }
            let auth_url = ms.service_url.clone();
            let relay_url = ms.endpoint_url.clone().unwrap_or_default();
            let coordinate = coord.clone();
            let pid = space_val_publisher_id.clone();
            let my_pk = my_pk.clone();
            spawn(async move {
                nest_room_store::set_audio_error(None);
                let namespace = format!("nests/{}", coordinate);
                match crate::services::nests_audio::room::join_room_with_retry(
                    &pid,
                    &auth_url,
                    &relay_url,
                    &namespace,
                    &my_pk,
                    /*publish=*/ false,
                    3,
                )
                .await
                {
                    Ok(()) => {
                        nest_room_store::set_joined(true);
                        nest_room_store::set_muted(true);
                        #[cfg(feature = "mobile_platform")]
                        {
                            let _ = pip::set_nest_active(true);
                            // Phase 4.3: Android foreground notification for
                            // wake lock + persistent notification while in a
                            // nest (ecosystem foreground-service convention).
                            #[cfg(all(target_os = "android", feature = "mobile_platform"))]
                            {
                                let _ = crate::services::nests_audio::android::start_nest_notification(
                                    &ms.room_name,
                                );
                            }
                        }
                        let _ =
                            crate::services::nests_audio::room::publish_presence(
                                &coordinate, true, false, false, false,
                            )
                            .await;
                    }
                    Err(e) => {
                        nest_room_store::set_audio_error(Some(e));
                    }
                }
            });
        }
    };

    let handle_toggle_mute = {
        let pid = NEST_ROOM.read().publisher_id.clone();
        move |_: ()| {
            let joined = NEST_ROOM.read().is_joined;
            if !joined {
                return;
            }
            let pid = pid.clone();
            let currently_muted = NEST_ROOM.read().is_muted;
            spawn(async move {
                let result = if currently_muted {
                    crate::services::nests_audio::room::unmute(&pid).await
                } else {
                    crate::services::nests_audio::room::mute(&pid).await
                };
                if result.is_ok() {
                    nest_room_store::set_muted(!currently_muted);
                }
            });
        }
    };

    // Speaker-invitation consent gate (Phase 1.4). Both handlers act only on
    // a `Pending` invitation, so a double click or a stale dialog can't
    // start a second publish task.
    let handle_accept_invite = {
        move |_: ()| {
            let promotion = match speaker_invite.read().clone() {
                SpeakerInvite::Pending(promotion) => promotion,
                _ => return,
            };
            // Mark in flight first: the effect re-runs on this write and
            // must not raise a fresh invitation while the store still says
            // "not publishing".
            speaker_invite.set(SpeakerInvite::InFlight);
            spawn(async move {
                match promotion.promote().await {
                    Ok(()) => {
                        nest_room_store::set_publishing(true);
                        nest_room_store::set_onstage(true);
                        // `promote` mutes the engine before capture starts;
                        // keep the UI in step so the first unmute is the
                        // user's own click.
                        nest_room_store::set_muted(true);
                        log::info!("Promoted to speaker (muted)");
                    }
                    Err(e) => {
                        log::warn!("Speaker promotion failed ({e}); falling back to listener");
                        // Auth-listener-fallback: re-join as listener (publish=false)
                        // so the user keeps hearing audio even if their publish
                        // JWT mint failed.
                        let _ = crate::services::nests_audio::room::join_room_with_retry(
                            &promotion.pid, &promotion.auth_url, &promotion.relay_url,
                            &promotion.namespace, &promotion.my_pk,
                            /*publish=*/ false, 3,
                        )
                        .await;
                        nest_room_store::set_declined_publish(true);
                    }
                }
                speaker_invite.set(SpeakerInvite::None);
            });
        }
    };

    let handle_decline_invite = {
        move |_: ()| {
            let promotion = match speaker_invite.read().clone() {
                SpeakerInvite::Pending(promotion) => promotion,
                _ => return,
            };
            speaker_invite.set(SpeakerInvite::None);
            // Latch the decline so the effect doesn't raise the invitation
            // again on the next store tick. A decline withdraws the request
            // to speak, so the hand comes down with it.
            nest_room_store::set_declined_publish(true);
            nest_room_store::set_hand_raised(false);
            let muted = NEST_ROOM.read().is_muted;
            spawn(async move {
                // Publish the decline: a presence that still says "listener"
                // (not publishing, not on stage, hand down), so the host's
                // queue and stage drop the user now rather than at the next
                // 60 s heartbeat.
                let _ = crate::services::nests_audio::room::publish_presence(
                    &promotion.coordinate, muted, false, false, false,
                )
                .await;
                log::info!("Declined speaker invitation");
            });
        }
    };

    let handle_raise_hand = {
        let coord = room_coordinate.clone();
        move |_: ()| {
            let new_hand = !NEST_ROOM.read().hand_raised;
            nest_room_store::set_hand_raised(new_hand);
            let coord = coord.clone();
            spawn(async move {
                let s = NEST_ROOM.read();
                let muted = s.is_muted;
                let publishing = s.is_publishing;
                drop(s);
                let _ = crate::services::nests_audio::room::publish_presence(
                    &coord, muted, publishing, new_hand, false,
                )
                .await;
            });
        }
    };

    let handle_close_and_leave = {
        let coord = room_coordinate.clone();
        move |_| {
            nest_room_store::set_show_host_leave_confirm(false);
            let (ms, pid) = {
                let s = NEST_ROOM.peek();
                match s.space.clone() {
                    Some(ms) => (ms, s.publisher_id.clone()),
                    None => return,
                }
            };
            let coord = coord.clone();
            spawn(async move {
                // Final presence before the room-close republish lands.
                crate::services::nests_audio::room::publish_presence_goodbye(&coord);
                let tags = rebuild_meeting_space_tags(&ms, RoomStatus::Closed);
                let builder = nostr::event::EventBuilder::new(nostr::event::Kind::Custom(30312), "")
                    .tags(tags);
                match crate::stores::publish_queue::signing::sign_event_builder(builder).await {
                    Ok(event) => {
                        let _ = crate::stores::publish_queue::enqueue(
                            event,
                            crate::stores::publish_queue::types::QueueEventType::Other(
                                "nest".to_string(),
                            ),
                            None,
                            std::collections::HashMap::new(),
                        )
                        .await;
                    }
                    Err(e) => {
                        log::warn!("Failed to sign Nest room close event: {e}");
                    }
                }
                if !pid.is_empty() {
                    let _ = crate::services::nests_audio::room::leave_room(&pid).await;
                }
                #[cfg(feature = "mobile_platform")]
                {
                    let _ = pip::set_nest_active(false);
                }
                nest_room_store::set_joined(false);
                nest_room_store::set_muted(true);
                nest_room_store::set_publishing(false);
                nest_room_store::set_hand_raised(false);
                nest_room_store::set_audio_error(None);
                nav.push(Route::NestsHome {});
            });
        }
    };

    let handle_just_leave = {
        let pid = NEST_ROOM.read().publisher_id.clone();
        let coord = room_coordinate.clone();
        move |_| {
            nest_room_store::set_show_host_leave_confirm(false);
            let pid = pid.clone();
            let coord = coord.clone();
            spawn(async move {
                crate::services::nests_audio::room::publish_presence_goodbye(&coord);
                let _ = crate::services::nests_audio::room::leave_room(&pid).await;
                #[cfg(feature = "mobile_platform")]
                {
                    let _ = pip::set_nest_active(false);
                }
                nest_room_store::set_joined(false);
                nest_room_store::set_muted(true);
                nest_room_store::set_publishing(false);
                nest_room_store::set_hand_raised(false);
                nest_room_store::set_audio_error(None);
            });
        }
    };

    // Note: hand-raise (handle_raise_hand above) IS the "request to speak"
    // affordance. There is no separate request-to-speak flow — matches
    // The kind 10312 `hand=1` presence puts the
    // user in the host's SpeakerQueue; the host promotes via the 30312 role
    // flip in `handle_approve_speaker` below.

    let handle_approve_speaker = move |pubkey: String| {
        spawn(async move {
            let ms = match NEST_ROOM.read().space.clone() {
                Some(ms) => ms,
                None => return,
            };
            // Monotonic timestamp guard — avoids the same-second silent no-op
            // when the host created the room and immediately promotes in the
            // same wall-clock second (role-transition convention).
            let now_secs = nostr::types::time::Timestamp::now().as_secs();
            let ts = nostr::types::time::Timestamp::from_secs(std::cmp::max(ms.created_at + 1, now_secs));
            let tags = match crate::utils::nips::nip53::rebuild_meeting_space_tags_with_role(
                &ms,
                &pubkey,
                "speaker",
            ) {
                Ok(t) => t,
                Err(e) => {
                    log::error!("role flip failed: {e}");
                    return;
                }
            };
            let builder = nostr::event::EventBuilder::new(nostr::event::Kind::Custom(30312), "")
                .tags(tags)
                .custom_created_at(ts);
            match crate::stores::publish_queue::signing::sign_event_builder(builder).await {
                Ok(event) => {
                    let _ = crate::stores::publish_queue::enqueue(
                        event,
                        crate::stores::publish_queue::types::QueueEventType::Other(
                            "nest-role-update".to_string(),
                        ),
                        None,
                        std::collections::HashMap::new(),
                    )
                    .await;
                }
                Err(e) => log::error!("approve_speaker sign failed: {e}"),
            }
        });
    };

    // Deny is a LOCAL-ONLY dismissal of a raised hand. The reference wire
    // protocol has no "deny" event (EGG-07 defines promote/demote/kick only),
    // and re-publishing the 30312 for a never-promoted listener would append
    // a meaningless `["p", _, _, "participant"]` tag. The hand clears from
    // other clients naturally via the user's own presence when they lower it
    // or leave.
    let handle_deny_speaker = {
        move |pubkey: String| {
            nest_room_store::deny_hand(&pubkey);
        }
    };

    // Phase 3.2: Target pubkey for the ParticipantActionSheet. None when
    // the sheet is closed. Set by the StageGrid / ParticipantGallery
    // `on_participant_action` callbacks (long-press / right-click).
    let mut participant_action_target: Signal<Option<String>> = use_signal(|| None);

    let on_leave_clicked = {
        let is_host = NEST_ROOM
            .read()
            .space
            .as_ref()
            .map(|ms| {
                ms.providers
                    .first()
                    .map(|p| p.pubkey == *my_pubkey.read())
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        let pid = NEST_ROOM.read().publisher_id.clone();
        let coord = room_coordinate.clone();
        move |_: ()| {
            let joined = NEST_ROOM.read().is_joined;
            if is_host && joined {
                nest_room_store::set_show_host_leave_confirm(true);
                return;
            }
            let pid = pid.clone();
            let coord = coord.clone();
            spawn(async move {
                if NEST_ROOM.read().is_joined {
                    crate::services::nests_audio::room::publish_presence_goodbye(&coord);
                }
                let _ = crate::services::nests_audio::room::leave_room(&pid).await;
                #[cfg(feature = "mobile_platform")]
                {
                    let _ = pip::set_nest_active(false);
                }
                nest_room_store::set_joined(false);
                nest_room_store::set_muted(true);
                nest_room_store::set_publishing(false);
                nest_room_store::set_hand_raised(false);
                nest_room_store::set_audio_error(None);
            });
        }
    };

    // Snapshot reads for render. We re-read on each render (Dioxus reruns the
    // component body when any subscribed store field changes).
    let s = NEST_ROOM.read();
    let space_ref = s.space.clone();
    let loading = s.loading;
    let error = s.error.clone();
    let is_joined = s.is_joined;
    let is_muted = s.is_muted;
    let is_publishing = s.is_publishing;
    let hand_raised = s.hand_raised;
    let audio_error = s.audio_error.clone();
    let show_host_leave_confirm = s.show_host_leave_confirm;
    let participants = s.participants.clone();
    let speaking_now = s.speaking_now.clone();
    let denied_hands = s.denied_hands.clone();
    let is_host = space_ref
        .as_ref()
        .map(|ms| {
            ms.providers
                .first()
                .map(|p| p.pubkey == *my_pubkey.read())
                .unwrap_or(false)
        })
        .unwrap_or(false);
    // EGG-01 rule 6: private rooms are live-but-allowlisted; the join button
    // renders locked for clients without an access path.
    let is_private_room = space_ref
        .as_ref()
        .map(|ms| ms.status == crate::utils::nips::nip53::RoomStatus::Private)
        .unwrap_or(false);
    drop(s);

    let hand_raised_participants: Vec<RoomPresence> = participants
        .iter()
        .filter(|p| {
            p.hand_raised
                && !p.onstage
                && !p.publishing
                && !denied_hands.contains(&p.pubkey)
        })
        .cloned()
        .collect();
    let speaker_request_count = hand_raised_participants.len() as u32;

    let content_class = "flex-1 flex flex-col min-h-0 overflow-hidden";

    #[cfg(feature = "mobile_platform")]
    let is_pip = pip::is_pip_mode();
    #[cfg(not(feature = "mobile_platform"))]
    let is_pip = false;

    rsx! {
        div { class: "flex flex-col h-[calc(100dvh-4.5rem)] lg:h-dvh overflow-hidden",
            if !is_pip {
                div { class: "shrink-0 bg-background/95 backdrop-blur-sm border-b border-border p-4",
                    div { class: "flex items-center gap-4",
                        Link {
                            to: Route::NestsHome {},
                            class: "p-2 hover:bg-muted rounded-lg transition",
                            ArrowLeftIcon { class: "w-5 h-5".to_string() }
                        }
                        h1 { class: "text-lg font-bold truncate", "Nest Room" }
                    }
                }
            }

            if loading {
                div { class: "flex-1 flex items-center justify-center",
                    div { class: "animate-pulse text-muted-foreground",
                        RadioIcon { class: "w-12 h-12".to_string() }
                    }
                }
            } else if let Some(err) = error.as_ref() {
                div { class: "flex-1 flex items-center justify-center p-4",
                    div { class: "text-center space-y-4",
                        p { class: "text-destructive", "{err}" }
                        Link {
                            to: Route::NestsHome {},
                            class: "inline-block px-4 py-2 bg-primary text-primary-foreground rounded-lg",
                            "Back to Nests"
                        }
                    }
                }
            } else if let Some(ms) = space_ref.as_ref() {
                div { class: "{content_class}",
                    if is_pip {
                        div { class: "flex items-center justify-center gap-3 p-3",
                            h1 { class: "text-sm font-bold truncate", "{ms.room_name}" }
                            if !participants.is_empty() {
                                span { class: "text-xs text-muted-foreground",
                                    "{participants.len()}"
                                }
                            }
                        }
                    } else {
                        NestHeader {
                            space: ms.clone(),
                            listener_count: participants.len() as u32,
                            is_host: is_host,
                        }
                    }

                    div { class: if is_pip { "p-2" } else { "p-4 space-y-4" },
                        StageGrid {
                            participants: participants.clone(),
                            my_pubkey: (*my_pubkey.read()).clone(),
                            is_publishing: is_publishing,
                            is_muted: is_muted,
                            speaking_now: speaking_now.clone(),
                            on_participant_action: move |pk: String| {
                                participant_action_target.set(Some(pk));
                            },
                        }

                        if !is_pip {
                            NestReactions {
                                room_coordinate: room_coordinate.clone(),
                                is_joined: is_joined,
                                relay_urls: effective_relays.read().clone(),
                            }

                            if !is_joined {
                                if let Some(ref err) = audio_error {
                                    p { class: "text-sm text-destructive text-center", "{err}" }
                                }
                                // EGG-01 rule 6: a `private` room is live but
                                // restricted to an out-of-band allowlist.
                                // Clients without a path to acquire access
                                // MUST render it un-joinable rather than
                                // attempt to connect blind (the auth sidecar
                                // would 403 `not_invited` anyway).
                                if is_private_room {
                                    button {
                                        class: "w-full py-3 bg-muted text-muted-foreground font-bold rounded-xl flex items-center justify-center gap-2 cursor-not-allowed",
                                        disabled: true,
                                        LockIcon { class: "w-5 h-5".to_string() }
                                        "Private room"
                                    }
                                } else if *nostr_client::HAS_SIGNER.read() {
                                    button {
                                        class: "w-full py-3 bg-blue-500 hover:bg-blue-600 text-white font-bold rounded-xl transition flex items-center justify-center gap-2",
                                        onclick: handle_join,
                                        PhoneCallIcon { class: "w-5 h-5".to_string() }
                                        "Join Audio"
                                    }
                                } else {
                                    button {
                                        class: "w-full py-3 bg-muted text-muted-foreground font-bold rounded-xl flex items-center justify-center gap-2 cursor-not-allowed",
                                        disabled: true,
                                        PhoneCallIcon { class: "w-5 h-5".to_string() }
                                        "Sign in to join audio"
                                    }
                                }
                            }
                        }
                    }

                    // Tabbed content (Chat / Audience / Hands). Mirrors
                    // Reference room tab order. Hands tab is
                    // host-only and only shown when there's at least one
                    // raised hand. Skipped entirely in PiP mode.
                    if !is_pip && !room_author.is_empty() && !room_d_tag.is_empty() {
                        {let active_tab = NEST_ROOM.read().active_room_tab;
                         let audience_count = participants.iter().filter(|p| !p.publishing && !p.onstage).count();
                         let show_hands_tab = is_host && !hand_raised_participants.is_empty();
                         let effective_tab = if active_tab == crate::stores::nest_room_store::RoomTab::Hands && !show_hands_tab {
                             crate::stores::nest_room_store::RoomTab::Chat
                         } else {
                             active_tab
                         };
                         rsx! {
                            div { class: "border-t border-border flex flex-col flex-1 min-h-0",
                                // Tab strip
                                div { class: "flex border-b border-border shrink-0",
                                    button {
                                        class: if effective_tab == crate::stores::nest_room_store::RoomTab::Chat {
                                            "flex-1 px-4 py-2.5 text-sm font-medium border-b-2 border-primary text-primary"
                                        } else {
                                            "flex-1 px-4 py-2.5 text-sm font-medium border-b-2 border-transparent text-muted-foreground hover:text-foreground transition"
                                        },
                                        onclick: move |_| nest_room_store::set_active_room_tab(crate::stores::nest_room_store::RoomTab::Chat),
                                        "Chat"
                                    }
                                    button {
                                        class: if effective_tab == crate::stores::nest_room_store::RoomTab::Audience {
                                            "flex-1 px-4 py-2.5 text-sm font-medium border-b-2 border-primary text-primary"
                                        } else {
                                            "flex-1 px-4 py-2.5 text-sm font-medium border-b-2 border-transparent text-muted-foreground hover:text-foreground transition"
                                        },
                                        onclick: move |_| nest_room_store::set_active_room_tab(crate::stores::nest_room_store::RoomTab::Audience),
                                        span { "Audience" }
                                        if audience_count > 0 {
                                            span { class: "ml-1.5 text-xs text-muted-foreground",
                                                "({audience_count})"
                                            }
                                        }
                                    }
                                    if show_hands_tab {
                                        button {
                                            class: if effective_tab == crate::stores::nest_room_store::RoomTab::Hands {
                                                "flex-1 px-4 py-2.5 text-sm font-medium border-b-2 border-primary text-primary"
                                            } else {
                                                "flex-1 px-4 py-2.5 text-sm font-medium border-b-2 border-transparent text-muted-foreground hover:text-foreground transition"
                                            },
                                            onclick: move |_| nest_room_store::set_active_room_tab(crate::stores::nest_room_store::RoomTab::Hands),
                                            span { "Hands" }
                                            span { class: "ml-1.5 text-xs text-muted-foreground",
                                                "({speaker_request_count})"
                                            }
                                        }
                                    }
                                }

                                // Tab content
                                div { class: "flex-1 overflow-y-auto min-h-0",
                                    match effective_tab {
                                        crate::stores::nest_room_store::RoomTab::Chat => rsx! {
                                            NestChat {
                                                room_coordinate: room_coordinate.clone(),
                                                room_author: room_author.clone(),
                                                room_d_tag: room_d_tag.clone(),
                                                room_relays: effective_relays.read().clone(),
                                            }
                                        },
                                        crate::stores::nest_room_store::RoomTab::Audience => rsx! {
                                            div { class: "p-4",
                                                if audience_count > 0 {
                                                    ParticipantGallery {
                                                        participants: participants.iter().filter(|p| !p.publishing && !p.onstage).cloned().collect(),
                                                        max_display: Some(50),
                                                    }
                                                } else {
                                                    p { class: "text-sm text-muted-foreground text-center py-8",
                                                        "No listeners yet"
                                                    }
                                                }
                                            }
                                        },
                                        crate::stores::nest_room_store::RoomTab::Hands => rsx! {
                                            div { class: "p-4",
                                                SpeakerQueue {
                                                    hand_raised_participants: hand_raised_participants,
                                                    is_host: is_host,
                                                    on_approve: handle_approve_speaker,
                                                    on_deny: handle_deny_speaker,
                                                }
                                            }
                                        },
                                    }
                                }
                            }
                         }}
                    }
                }

                if is_joined && !is_pip {
                    ActionBar {
                        is_connected: is_joined,
                        is_muted: is_muted,
                        is_publishing: is_publishing,
                        is_host: is_host,
                        hand_raised: hand_raised,
                        speaker_request_count: speaker_request_count,
                        on_toggle_mute: handle_toggle_mute,
                        on_raise_hand: handle_raise_hand,
                        on_leave: on_leave_clicked,
                    }
                }
            }

            if show_host_leave_confirm {
                ConfirmModal {
                    title: "End this nest?".to_string(),
                    message: "You're the host. Closing the room will disconnect everyone. Choose \"Just Leave\" if you want to come back later.".to_string(),
                    confirm_text: Some("Close Room".to_string()),
                    cancel_text: Some("Just Leave".to_string()),
                    on_confirm: handle_close_and_leave,
                    on_cancel: handle_just_leave,
                }
            }

            // Phase 1.4: speaker-invitation consent dialog. Up while the host's
            // promotion is awaiting an answer; nothing publishes until
            // "Join stage muted" is clicked, and dismissing the dialog is a
            // decline.
            if matches!(*speaker_invite.read(), SpeakerInvite::Pending(_)) {
                SpeakerInviteDialog {
                    on_accept: handle_accept_invite,
                    on_decline: handle_decline_invite,
                }
            }

            // Phase 3.2: Per-participant host-action sheet. Opens when the
            // user long-presses / right-clicks a stage or audience tile.
            // Host sees Promote/Demote/Kick; non-hosts see profile nav.
            // Handlers are duplicated (not shared with the SpeakerQueue
            // above) because Dioxus closures move into the component.
            if let Some(ref target_pk) = *participant_action_target.read() {
                {let target_pk = target_pk.clone();
                 let target_on_stage = participants
                    .iter()
                    .any(|p| p.pubkey == target_pk && (p.publishing || p.onstage));
                 let coord_for_kick = room_coordinate.clone();
                 rsx! {
                    ParticipantActionSheet {
                        target_pubkey: target_pk,
                        is_host: is_host,
                        is_target_on_stage: target_on_stage,
                        on_promote: move |pubkey: String| {
                            spawn(async move {
                                let ms = match NEST_ROOM.read().space.clone() {
                                    Some(ms) => ms,
                                    None => return,
                                };
                                let now_secs = nostr::types::time::Timestamp::now().as_secs();
                                let ts = nostr::types::time::Timestamp::from_secs(std::cmp::max(ms.created_at + 1, now_secs));
                                let tags = match crate::utils::nips::nip53::rebuild_meeting_space_tags_with_role(
                                    &ms, &pubkey, "speaker",
                                ) {
                                    Ok(t) => t,
                                    Err(e) => { log::error!("role flip failed: {e}"); return; }
                                };
                                let builder = nostr::event::EventBuilder::new(nostr::event::Kind::Custom(30312), "")
                                    .tags(tags).custom_created_at(ts);
                                if let Ok(event) = crate::stores::publish_queue::signing::sign_event_builder(builder).await {
                                    let _ = crate::stores::publish_queue::enqueue(
                                        event,
                                        crate::stores::publish_queue::types::QueueEventType::Other("nest-role-update".to_string()),
                                        None, std::collections::HashMap::new(),
                                    ).await;
                                }
                            });
                        },
                        // Demote = re-publish the 30312 with the target's role
                        // set to "participant" (EGG-07 rule 2), mirroring the
                        // approve path above. A 4312 admin command is NOT used
                        // here: `remove_speaker` is a nostr.blue-ism that
                        // other clients correctly ignore
                        // as an unknown verb, so demotions emitted that way
                        // never propagate cross-client.
                        on_demote: move |pubkey: String| {
                            spawn(async move {
                                let ms = match NEST_ROOM.read().space.clone() {
                                    Some(ms) => ms,
                                    None => return,
                                };
                                let now_secs = nostr::types::time::Timestamp::now().as_secs();
                                let ts = nostr::types::time::Timestamp::from_secs(
                                    std::cmp::max(ms.created_at + 1, now_secs),
                                );
                                let tags = match crate::utils::nips::nip53::rebuild_meeting_space_tags_with_role(
                                    &ms, &pubkey, "participant",
                                ) {
                                    Ok(t) => t,
                                    Err(e) => { log::error!("demote role flip failed: {e}"); return; }
                                };
                                let builder = nostr::event::EventBuilder::new(nostr::event::Kind::Custom(30312), "")
                                    .tags(tags).custom_created_at(ts);
                                if let Ok(event) = crate::stores::publish_queue::signing::sign_event_builder(builder).await {
                                    let _ = crate::stores::publish_queue::enqueue(
                                        event,
                                        crate::stores::publish_queue::types::QueueEventType::Other("nest-role-update".to_string()),
                                        None, std::collections::HashMap::new(),
                                    ).await;
                                }
                            });
                        },
                        on_kick: move |pubkey: String| {
                            let coord = coord_for_kick.clone();
                            spawn(async move {
                                let _ = crate::services::nests_audio::admin::publish_admin_command(
                                    &coord, &pubkey, "kick",
                                ).await;
                            });
                        },
                        on_close: move |_| participant_action_target.set(None),
                    }
                 }}
            }
        }
    }
}

/// Bundles the parameters needed to promote a listener to speaker. Passed as
/// a single value to stay under clippy's `too many arguments` threshold.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SpeakerPromotion {
    pid: String,
    auth_url: String,
    relay_url: String,
    namespace: String,
    my_pk: String,
    coordinate: String,
    hand_now: bool,
}

impl SpeakerPromotion {
    /// Promote the local user from listener to speaker. Only ever called
    /// from the invitation dialog's accept handler.
    ///
    /// 1. Tear down the existing listener session.
    /// 2. Re-join with `publish=true` so the JWT carries the `put` claim for our
    ///    pubkey (`moq-auth/src/index.ts:188-197`).
    /// 3. Mute the engine, THEN start publishing microphone audio. Both
    ///    engines also start every connection muted, but the mute here is
    ///    explicit so the order is guaranteed regardless of engine defaults
    ///    or state left over from an earlier session: no audio frame can
    ///    leave the device before the user unmutes.
    /// 4. Publish a kind 10312 presence with `publishing=1, onstage=1,
    ///    muted=1`.
    async fn promote(&self) -> Result<(), String> {
        let _ = crate::services::nests_audio::room::leave_room(&self.pid).await;
        crate::services::nests_audio::room::join_room_with_retry(
            &self.pid, &self.auth_url, &self.relay_url, &self.namespace, &self.my_pk,
            /*publish=*/ true, 3,
        )
        .await?;
        crate::services::nests_audio::room::mute(&self.pid).await?;
        crate::services::nests_audio::room::start_publishing(&self.pid).await?;
        let _ = crate::services::nests_audio::room::publish_presence(
            &self.coordinate,
            /*muted=*/ true,
            /*publishing=*/ true,
            self.hand_now,
            /*onstage=*/ true,
        )
        .await;
        Ok(())
    }
}

/// Recycle the audio session (cliff, JWT refresh, network change) and then
/// put the engine back in step with the room's mute state.
///
/// Both engines start every *new* connection muted — that is what keeps a
/// recycled session from reopening a muted microphone. The flip side is that
/// a speaker the user had deliberately unmuted comes back muted while the UI
/// still shows them live, so the stored state is re-applied: an unmuted
/// publisher gets an explicit unmute; a muted one needs nothing (the fresh
/// engine is already muted).
async fn recycle_session(pid: &str) -> Result<(), String> {
    let result = crate::services::nests_audio::reconnect::recycle(pid).await;
    let (joined, publishing, muted) = {
        let s = NEST_ROOM.read();
        (s.is_joined, s.is_publishing, s.is_muted)
    };
    if result.is_ok() && joined && publishing && !muted
        && let Err(e) = crate::services::nests_audio::room::unmute(pid).await {
            log::warn!("Restoring unmuted state after recycle failed: {e}");
            // Keep the UI honest: the engine is muted now.
            nest_room_store::set_muted(true);
        }
    result
}

/// Speaker-invitation consent dialog (Phase 1.4). Raised when the host
/// promotes the joined listener to speaker; the microphone is not touched
/// until "Join stage muted" is clicked, and the publisher it starts is
/// muted. Any dismissal (Decline, Escape, backdrop) is a decline.
#[component]
fn SpeakerInviteDialog(on_accept: EventHandler<()>, on_decline: EventHandler<()>) -> Element {
    // Rendered only while the invitation stands.
    let open = use_signal(|| true);
    rsx! {
        Modal {
            open,
            on_close: Some(EventHandler::new(move |_| on_decline.call(()))),
            class: "w-full max-w-md p-6".to_string(),
            DialogTitle { class: "text-lg font-bold", "Invited to speak" }
            DialogDescription { class: "text-muted-foreground text-sm",
                "The host invited you to speak in this nest. If you join the stage you start muted — nothing from your microphone is sent until you unmute yourself."
            }
            div { class: "mt-6 flex gap-3 justify-end",
                button {
                    class: "px-4 py-2 rounded-lg hover:bg-accent transition",
                    r#type: "button",
                    onclick: move |_| on_decline.call(()),
                    "Decline"
                }
                button {
                    class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition",
                    r#type: "button",
                    onclick: move |_| on_accept.call(()),
                    "Join stage muted"
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::nips::nip53::LiveParticipant;

    /// A room whose audio service passes `is_joinable`, with `my_pk`
    /// listed under `role`.
    fn joinable_space(my_pk: &str, role: Option<&str>) -> MeetingSpace {
        MeetingSpace {
            d_tag: "room-7".into(),
            event_id: "evt".into(),
            pubkey: "bb".repeat(32),
            naddr: "naddr1test".into(),
            coordinate: format!("30312:{}", "bb".repeat(32)),
            created_at: 1000,
            room_name: "Test Nest".into(),
            summary: None,
            image: None,
            status: RoomStatus::Open,
            service_url: "https://moq-auth.example.com".into(),
            endpoint_url: Some("https://moq.example.com:4443".into()),
            recording: None,
            starts: None,
            hashtags: vec![],
            relays: vec![],
            providers: vec![LiveParticipant {
                pubkey: my_pk.to_string(),
                relay_hint: None,
                role: role.map(str::to_string),
                proof: None,
            }],
        }
    }

    /// Exhaustive check of the consent rule over every input combination.
    #[test]
    fn promotion_never_publishes_without_an_accepted_invitation() {
        for is_joined in [false, true] {
            for speak_capable in [false, true] {
                for is_publishing in [false, true] {
                    for declined in [false, true] {
                        for invitation_open in [false, true] {
                            for joinable in [false, true] {
                                let d = promotion_decision(
                                    is_joined,
                                    speak_capable,
                                    is_publishing,
                                    declined,
                                    invitation_open,
                                    joinable,
                                );
                                // There is no "publish now" decision at all:
                                // the only forward move is an invitation.
                                assert!(
                                    matches!(
                                        d,
                                        PromotionDecision::Skip
                                            | PromotionDecision::Withdraw
                                            | PromotionDecision::Invite
                                            | PromotionDecision::RefuseUnjoinable
                                    ),
                                    "unexpected decision {d:?}"
                                );
                                let should_invite = is_joined
                                    && speak_capable
                                    && !is_publishing
                                    && !declined
                                    && !invitation_open
                                    && joinable;
                                assert_eq!(
                                    d == PromotionDecision::Invite,
                                    should_invite,
                                    "is_joined={is_joined} speak_capable={speak_capable} \
                                     is_publishing={is_publishing} declined={declined} \
                                     invitation_open={invitation_open} joinable={joinable}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn speak_capable_listener_on_a_joinable_room_is_invited_not_promoted() {
        assert_eq!(
            promotion_decision(true, true, false, false, false, true),
            PromotionDecision::Invite
        );
    }

    #[test]
    fn open_invitation_is_never_reissued() {
        // Awaiting an answer, or accepted and still in flight: the effect
        // must stay quiet so one promotion yields at most one publish task.
        assert_eq!(
            promotion_decision(true, true, false, false, true, true),
            PromotionDecision::Skip
        );
        // ...even while the store still reads "not publishing" and the user
        // has not declined.
        assert_ne!(
            promotion_decision(true, true, false, false, true, true),
            PromotionDecision::Invite
        );
    }

    #[test]
    fn open_invitation_is_withdrawn_when_it_no_longer_applies() {
        assert_eq!(
            promotion_decision(false, true, false, false, true, true),
            PromotionDecision::Withdraw,
            "leaving the room withdraws the invitation"
        );
        assert_eq!(
            promotion_decision(true, false, false, false, true, true),
            PromotionDecision::Withdraw,
            "losing the speak-capable role withdraws the invitation"
        );
    }

    #[test]
    fn declined_or_publishing_or_listener_state_skips() {
        assert_eq!(
            promotion_decision(true, true, false, true, false, true),
            PromotionDecision::Skip,
            "a decline latches"
        );
        assert_eq!(
            promotion_decision(true, true, true, false, false, true),
            PromotionDecision::Skip,
            "already publishing"
        );
        assert_eq!(
            promotion_decision(true, false, false, false, false, true),
            PromotionDecision::Skip,
            "listener without a speak-capable role"
        );
        assert_eq!(
            promotion_decision(false, true, false, false, false, true),
            PromotionDecision::Skip,
            "not joined to audio"
        );
    }

    #[test]
    fn unjoinable_room_is_refused_rather_than_invited() {
        // A speak-capable role on a room whose service is not https/public:
        // no invitation, no publish — fail closed.
        assert_eq!(
            promotion_decision(true, true, false, false, false, false),
            PromotionDecision::RefuseUnjoinable
        );
    }

    #[test]
    fn role_detection_matches_the_room_event() {
        let me = "cc".repeat(32);
        // Explicit roles.
        for role in ["host", "admin", "speaker"] {
            let ms = joinable_space(&me, Some(role));
            assert_eq!(local_role(&ms, &me), role);
            assert!(is_speak_capable(local_role(&ms, &me)), "{role}");
        }
        let ms = joinable_space(&me, Some("participant"));
        assert_eq!(local_role(&ms, &me), "participant");
        assert!(!is_speak_capable(local_role(&ms, &me)));
        // Missing role on a listed participant.
        let ms = joinable_space(&me, None);
        assert_eq!(local_role(&ms, &me), "participant");
        assert!(!is_speak_capable(local_role(&ms, &me)));
        // Implicit host = event author, even without a p-tag.
        let mut ms = joinable_space(&me, Some("participant"));
        ms.pubkey = me.clone();
        ms.providers.clear();
        assert_eq!(local_role(&ms, &me), "host");
        assert!(is_speak_capable(local_role(&ms, &me)));
        // Someone who is neither listed nor the author has no role.
        let ms = joinable_space(&"dd".repeat(32), Some("host"));
        assert_eq!(local_role(&ms, &me), "");
        assert!(!is_speak_capable(local_role(&ms, &me)));
    }

    #[test]
    fn joinable_space_fixture_passes_the_join_predicate() {
        // Guard for the tests above: the fixture must be a room the join
        // button would accept, so the decision tests exercise `Invite` and
        // not the refusal arm.
        assert!(is_joinable(&joinable_space(&"cc".repeat(32), Some("speaker"))));
    }
}
