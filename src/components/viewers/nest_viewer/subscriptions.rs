//! Initial room load and unjoined preview subscriptions for [`super::NestViewer`].
//!
//! Once the user joins the room (`is_joined == true`), live `10312`, `30312`,
//! and `4312` subscriptions are owned by the root-mounted `NestSessionHost` so
//! audio & room updates survive navigation without duplicating REQs.

use crate::hooks::{use_relay_subscription_to, use_stale_guard};
use crate::stores::nest_room_store::{self, NestRoomStateStoreExt, NEST_ROOM};
use crate::stores::nostr_client::{self, CLIENT_INITIALIZED};
use crate::stores::profiles;
use crate::utils::nips::nip19::ParsedNaddr;
use crate::utils::nips::nip53::{parse_meeting_space, parse_room_presence};
use dioxus::prelude::*;

pub(super) fn use_nest_subscriptions(
    parsed_naddr: Memo<Option<ParsedNaddr>>,
    room_author: &str,
    room_d_tag: &str,
    effective_relays: Memo<Vec<String>>,
    signer_relays_ready: Memo<bool>,
) {
    let is_joined = *NEST_ROOM.resolve().is_joined().read();

    // Load the room event from relays on mount / when client becomes ready.
    let room_fetch_guard = use_stale_guard();
    use_effect(move || {
        let client_ready = *CLIENT_INITIALIZED.read();
        let relays_ready = *signer_relays_ready.read();
        let parsed = (*parsed_naddr.read()).clone();
        if !client_ready || !relays_ready {
            return;
        }
        let Some(parsed) = parsed else {
            return;
        };
        let stamp = room_fetch_guard.bump();
        let naddr_hint_urls = parsed.relay_hints.clone();
        spawn(async move {
            if NEST_ROOM.resolve().space().peek().is_none() {
                nest_room_store::set_loading(true);
            }
            nest_room_store::set_error(None);
            match nostr_client::fetch_event_by_coordinate_with_relays(
                parsed.kind,
                parsed.pubkey.clone(),
                parsed.identifier,
                parsed.relay_hints,
            )
            .await
            {
                Ok(Some(event)) => {
                    if room_fetch_guard.is_stale(stamp) {
                        return;
                    }
                    match parse_meeting_space(&event) {
                        Ok(ms) => {
                            let host_pk = ms.pubkey.clone();
                            let room_relays = ms.relays.clone();
                            let mut to_ensure = naddr_hint_urls.clone();
                            to_ensure.extend(room_relays.iter().cloned());
                            if !to_ensure.is_empty()
                                && let Some(client) = nostr_client::get_client()
                            {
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
                            if room_fetch_guard.is_stale(stamp) {
                                return;
                            }
                            nest_room_store::set_space(Some(ms));
                            if !room_relays.is_empty() {
                                nest_room_store::set_room_relays(room_relays);
                            }
                            nest_room_store::set_loading(false);
                            profiles::queue_profile_request(host_pk);
                        }
                        Err(e) => {
                            nest_room_store::set_error(Some(format!(
                                "Failed to parse room: {}",
                                e
                            )));
                            nest_room_store::set_loading(false);
                        }
                    }
                }
                Ok(None) => {
                    if !room_fetch_guard.is_stale(stamp) {
                        nest_room_store::set_error(Some("Room not found".to_string()));
                        nest_room_store::set_loading(false);
                    }
                }
                Err(e) => {
                    if !room_fetch_guard.is_stale(stamp) {
                        nest_room_store::set_error(Some(format!(
                            "Failed to load room: {}",
                            e
                        )));
                        nest_room_store::set_loading(false);
                    }
                }
            }
        });
    });

    // Preview presence subscription (active ONLY when NOT joined; joined rooms
    // receive presence via root-mounted `NestSessionHost` with zero duplication).
    // Bounded by a pinned `.since(...)` freshness window so historical speakers
    // from prior sessions never resurface.
    {
        let coordinate = format!("30312:{}:{}", room_author, room_d_tag);
        let pinned_now = crate::hooks::use_pinned_since((!is_joined, coordinate.clone()));
        let since_ts = nostr::types::Timestamp::from(
            pinned_now
                .as_secs()
                .saturating_sub(nest_room_store::PRESENCE_FRESHNESS_SECS),
        );
        let presence_filter =
            if !is_joined && !room_author.is_empty() && *signer_relays_ready.read() {
                Some(
                    nostr::filter::Filter::new()
                        .kind(nostr::event::Kind::Custom(10312))
                        .custom_tag(
                            nostr::filter::SingleLetterTag::LOWERCASE_A,
                            coordinate.as_str(),
                        )
                        .since(since_ts),
                )
            } else {
                None
            };
        let expected_coord = coordinate.clone();
        use_relay_subscription_to(
            presence_filter,
            None,
            effective_relays.read().clone(),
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

    // Preview room-update subscription (active ONLY when NOT joined).
    {
        let space_filter = if !is_joined
            && !room_author.is_empty()
            && !room_d_tag.is_empty()
            && *signer_relays_ready.read()
        {
            let mut filter = nostr::filter::Filter::new()
                .kind(nostr::event::Kind::Custom(30312))
                .custom_tag(nostr::filter::SingleLetterTag::LOWERCASE_D, room_d_tag);
            if let Ok(pk) = nostr::key::PublicKey::parse(room_author) {
                filter = filter.author(pk);
            }
            Some(filter)
        } else {
            None
        };
        use_relay_subscription_to(
            space_filter,
            None,
            effective_relays.read().clone(),
            move |event: &nostr::event::Event| {
                if event.kind.as_u16() == 30312
                    && let Ok(ms) = parse_meeting_space(event)
                {
                    let new_relays = ms.relays.clone();
                    nest_room_store::set_space(Some(ms));
                    if !new_relays.is_empty() {
                        nest_room_store::set_room_relays(new_relays);
                    }
                }
            },
        );
    }
}
