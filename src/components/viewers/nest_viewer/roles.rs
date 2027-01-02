//! Pure role detection, speaker-promotion consent rules, and NIP-53 role update
//! publishing for [`super::NestViewer`].

use crate::stores::nest_room_store::{NestRoomStateStoreExt, NEST_ROOM};
use crate::utils::nips::nip53::MeetingSpace;
use dioxus::prelude::ReadableExt;

/// Shown when a room's audio service fails [`crate::utils::nips::nip53::is_joinable`] —
/// at join time or when a speaker promotion would connect to it.
pub(super) const UNJOINABLE_ROOM_ERROR: &str =
    "This room's audio service is not a public HTTPS endpoint, so it can't be joined.";

/// The local user's role on the current room event. The event author is the
/// implicit host; everyone else reads their explicit `p`-tag role.
#[cfg(test)]
pub(super) fn local_role<'a>(ms: &'a MeetingSpace, my_pk: &str) -> &'a str {
    ms.role_of(my_pk).unwrap_or("")
}

/// Roles that carry the right to publish audio in the room.
#[cfg(test)]
pub(super) fn is_speak_capable(role: &str) -> bool {
    matches!(
        role.to_ascii_lowercase().as_str(),
        "host" | "admin" | "speaker"
    )
}

/// What the speaker-promotion effect does for the local user's current state.
///
/// Pure, so the consent rule is unit-testable: there is deliberately no
/// decision that publishes audio. The only route to a publish task is
/// [`PromotionDecision::Invite`] followed by the user accepting the
/// invitation dialog.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PromotionDecision {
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

#[cfg(test)]
pub(super) fn promotion_decision(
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

/// Bundles the parameters needed to promote a listener to speaker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SpeakerPromotion {
    pub(super) pid: String,
    pub(super) auth_url: String,
    pub(super) relay_url: String,
    pub(super) namespace: String,
    pub(super) my_pk: String,
    pub(super) coordinate: String,
    pub(super) hand_now: bool,
}

impl SpeakerPromotion {
    /// Promote the local user from listener to speaker. Only ever called
    /// from the invitation dialog's accept handler.
    pub(super) async fn promote(&self) -> Result<(), String> {
        let prev_subs = crate::services::nests_audio::reconnect::tracked_subscriptions(&self.pid);
        crate::stores::nest_room_store::clear_subscribed_pubkeys();
        crate::stores::nest_room_store::clear_last_frame_at();
        let _ = crate::services::nests_audio::room::leave_room(&self.pid).await;
        crate::services::nests_audio::room::join_room_with_retry(
            &self.pid,
            &self.auth_url,
            &self.relay_url,
            &self.namespace,
            &self.my_pk,
            /*publish=*/ true,
            3,
        )
        .await?;
        crate::services::nests_audio::room::mute(&self.pid).await?;
        crate::services::nests_audio::room::start_publishing(&self.pid).await?;
        crate::services::nests_audio::reconnect::resubscribe_all(&self.pid, &prev_subs).await;
        crate::stores::nest_room_store::set_hand_raised(false);
        let _ = crate::services::nests_audio::room::publish_presence(
            &self.coordinate,
            /*muted=*/ true,
            /*publishing=*/ true,
            /*hand_raised=*/ false,
            /*onstage=*/ true,
        )
        .await;
        Ok(())
    }
}

/// Only the room host (the `kind:30312` event's author) may publish updated
/// `kind:30312` speaker/admin role tags. A non-host `admin` signing a
/// `kind:30312` under their own pubkey creates a forked ghost room instead of
/// updating the host's addressable event.
pub(super) fn can_publish_role_update(ms: &MeetingSpace, actor_pubkey: &str) -> bool {
    ms.is_host(actor_pubkey)
}

/// Republish the room's kind 30312 event with `pubkey` assigned `role`
/// (`"speaker"`, `"admin"`, or `"participant"`), preserving a strictly monotonic
/// timestamp so same-second edits are never silently dropped.
pub(super) async fn publish_role_update(pubkey: &str, role: &str) {
    let ms = match NEST_ROOM.resolve().space().peek().clone() {
        Some(ms) => ms,
        None => return,
    };
    let Some(my_pk) = crate::stores::auth_store::get_pubkey() else {
        log::warn!("role update to '{role}' blocked: no signed-in pubkey");
        return;
    };
    if !can_publish_role_update(&ms, &my_pk) {
        log::warn!(
            "role update to '{role}' blocked: only room host may republish kind 30312"
        );
        return;
    }
    let room_relays = NEST_ROOM.resolve().room_relays().peek().clone();
    let now_secs = crate::platform::timestamp::now_secs();
    let ts = nostr::types::time::Timestamp::from_secs(std::cmp::max(ms.created_at + 1, now_secs));
    let tags = match crate::utils::nips::nip53::rebuild_meeting_space_tags_with_role(
        &ms, pubkey, role,
    ) {
        Ok(t) => t,
        Err(e) => {
            log::error!("role flip to '{role}' failed: {e}");
            return;
        }
    };
    let builder = nostr::event::EventBuilder::new(nostr::event::Kind::Custom(30312), "")
        .tags(tags)
        .custom_created_at(ts);
    if let Err(e) = crate::stores::publish_queue::enqueue_builder_to_relays_and_outbox(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other("nest-role-update".to_string()),
        &room_relays,
    )
    .await
    {
        log::error!("role update publish failed: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::nips::nip53::{is_joinable, LiveParticipant, RoomStatus};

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
        assert_eq!(
            promotion_decision(true, true, false, false, true, true),
            PromotionDecision::Skip
        );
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
        assert_eq!(
            promotion_decision(true, true, false, false, false, false),
            PromotionDecision::RefuseUnjoinable
        );
    }

    #[test]
    fn role_detection_matches_the_room_event() {
        let me = "cc".repeat(32);
        for role in ["host", "admin", "speaker"] {
            let ms = joinable_space(&me, Some(role));
            assert_eq!(local_role(&ms, &me), role);
            assert!(is_speak_capable(local_role(&ms, &me)), "{role}");
        }
        let ms = joinable_space(&me, Some("participant"));
        assert_eq!(local_role(&ms, &me), "participant");
        assert!(!is_speak_capable(local_role(&ms, &me)));
        let ms = joinable_space(&me, None);
        assert_eq!(local_role(&ms, &me), "participant");
        assert!(!is_speak_capable(local_role(&ms, &me)));
        let mut ms = joinable_space(&me, Some("participant"));
        ms.pubkey = me.clone();
        ms.providers.clear();
        assert_eq!(local_role(&ms, &me), "host");
        assert!(is_speak_capable(local_role(&ms, &me)));
        let ms = joinable_space(&"dd".repeat(32), Some("host"));
        assert_eq!(local_role(&ms, &me), "");
        assert!(!is_speak_capable(local_role(&ms, &me)));
    }

    #[test]
    fn joinable_space_fixture_passes_the_join_predicate() {
        assert!(is_joinable(&joinable_space(
            &"cc".repeat(32),
            Some("speaker")
        )));
    }

    #[test]
    fn only_room_host_may_publish_role_updates() {
        let admin_pk = "cc".repeat(32);
        let ms = joinable_space(&admin_pk, Some("admin"));
        let host_pk = ms.pubkey.clone();
        assert!(
            can_publish_role_update(&ms, &host_pk),
            "room owner (kind 30312 author) may update speaker/admin tags"
        );
        assert!(
            !can_publish_role_update(&ms, &admin_pk),
            "non-host admin must not publish forked kind 30312 role updates"
        );
        assert!(
            !can_publish_role_update(&ms, &"dd".repeat(32)),
            "unrelated listener must not publish kind 30312 role updates"
        );
    }
}
