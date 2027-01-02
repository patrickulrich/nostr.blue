use crate::utils::nips::nip19::parse_pubkey;
use nostr::event::Event;
use nostr::nips::nip19::{Nip19Coordinate, Nip19Event, Nip19Profile};
use nostr_sdk::prelude::{EventId, Kind, PublicKey, RelayUrl, ToBech32};

pub fn profile_route_id(pubkey: &str) -> String {
    let pk = match parse_pubkey(pubkey) {
        Some(pk) => pk,
        None => return pubkey.to_string(),
    };

    if let Some(relays) =
        crate::stores::relay::coverage::get_known_user_relays(&pk.to_hex())
    {
        let relay_urls: Vec<RelayUrl> = relays
            .iter()
            .take(2)
            .filter_map(|s| RelayUrl::parse(s).ok())
            .collect();
        if !relay_urls.is_empty() {
            let nprofile = Nip19Profile::new(pk, relay_urls);
            if let Ok(bech32) = nprofile.to_bech32() {
                return bech32;
            }
        }
    }

    pk.to_bech32().unwrap_or_else(|_| pk.to_hex())
}

pub fn note_route_id(event_id: &str, author_pubkey: Option<&str>) -> String {
    note_route_id_with_kind(event_id, author_pubkey, None)
}

pub fn note_route_id_with_kind(
    event_id: &str,
    author_pubkey: Option<&str>,
    kind: Option<Kind>,
) -> String {
    let id = match crate::utils::nips::nip19::parse_event_id(event_id) {
        Some(parsed) => parsed.event_id,
        None => match EventId::from_hex(event_id) {
            Ok(id) => id,
            Err(_) => return event_id.to_string(),
        },
    };

    if let Some(author_hex) = author_pubkey
        && let Ok(author) = PublicKey::from_hex(author_hex) {
            let relay_urls: Vec<RelayUrl> = crate::stores::relay::coverage::get_known_user_relays(
                author_hex,
            )
            .unwrap_or_default()
            .iter()
            .take(2)
            .filter_map(|s| RelayUrl::parse(s).ok())
            .collect();
            let mut nevent = Nip19Event::new(id).author(author).relays(relay_urls);
            if let Some(k) = kind {
                nevent = nevent.kind(k);
            }
            if let Ok(bech32) = nevent.to_bech32() {
                return bech32;
            }
        }

    if let Some(k) = kind
        && let Ok(bech32) = Nip19Event::new(id).kind(k).to_bech32()
    {
        return bech32;
    }

    id.to_bech32().unwrap_or_else(|_| id.to_hex())
}

/// Canonical NIP-19 route address for a NIP-71 video event.
///
/// Emits `naddr1...` (embedding up to 2 known author/event relay hints) for
/// addressable video kinds (`34235`/`34236`) and `nevent1...` (with author,
/// kind, and relay hints) for regular video kinds (`21`/`22`).
pub fn video_route_id(event: &Event, extra_relay_hints: &[String]) -> String {
    let author_hex = event.pubkey.to_hex();
    let mut relays: Vec<RelayUrl> = extra_relay_hints
        .iter()
        .filter_map(|s| RelayUrl::parse(s.trim()).ok())
        .take(2)
        .collect();
    if relays.len() < 2
        && let Some(known) = crate::stores::relay::coverage::get_known_user_relays(&author_hex)
    {
        for r in known {
            if relays.len() >= 2 {
                break;
            }
            if let Ok(url) = RelayUrl::parse(&r)
                && !relays.contains(&url)
            {
                relays.push(url);
            }
        }
    }

    if let Some(coord) = event.coordinate()
        && let Ok(naddr) = Nip19Coordinate::new(coord, relays.clone()).to_bech32()
    {
        return naddr;
    }

    let nevent = Nip19Event::new(event.id)
        .author(event.pubkey)
        .kind(event.kind)
        .relays(relays);
    nevent
        .to_bech32()
        .unwrap_or_else(|_| note_route_id_with_kind(&event.id.to_hex(), Some(&author_hex), Some(event.kind)))
}
