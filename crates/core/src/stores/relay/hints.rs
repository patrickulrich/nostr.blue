//! NIP-19 relay hints for addressable events
//!
//! Provides functions for generating relay hints used in NIP-19 bech32 encoding
//! of addressable events (naddr). These hints help other clients locate events.
use nostr_sdk::prelude::*;

fn is_public_relay(url: &str) -> bool {
    crate::utils::relay::is_public_relay_url(url)
}
/// Get URLs of write-enabled relays for use as relay hints in NIP-19 naddrs
/// Returns up to 2 relay URLs that have the WRITE flag enabled.
/// Per NIP-19, relay hints help other clients locate addressable events.
/// Filters out localhost and private IP addresses.
pub async fn get_write_relay_hints(client: &Client) -> Vec<String> {
    let relays = client.relays().await;
    let mut write_relays: Vec<String> = relays
        .iter()
        .filter(|(_, relay)| relay.capabilities().has_write())
        .map(|(url, _)| url.to_string())
        .filter(|url| is_public_relay(url))
        .collect();
    write_relays.sort();
    write_relays.truncate(2);
    write_relays
}
/// Create an naddr (NIP-19) with relay hints for an addressable event
/// This includes relay hints from the user's write relays for better discoverability.
pub async fn make_naddr_with_hints(
    client: &Client,
    kind: u16,
    pubkey: &PublicKey,
    identifier: &str,
) -> Result<String, String> {
    use nostr::nips::nip19::{Nip19Coordinate, ToBech32};
    use nostr::types::url::RelayUrl;
    let coordinate = Coordinate::new(Kind::from(kind), *pubkey).identifier(identifier);
    let relay_hints = get_write_relay_hints(client).await;
    let relay_urls: Vec<RelayUrl> = relay_hints
        .iter()
        .filter_map(|r| RelayUrl::parse(r).ok())
        .collect();
    let nip19 = Nip19Coordinate::new(coordinate, relay_urls);
    nip19
        .to_bech32()
        .map_err(|e| format!("Failed to encode naddr: {}", e))
}

/// Centralized outbox publish relay planner: combines the user's NIP-65 write
/// relays, tagged `p`-recipient inbox (READ) relays, and `hint_index` relays
/// for referenced `e`/`a` parent events, filtering out blocked or unconnectable
/// relays and capping the fan-out size.
pub async fn plan_publish_relays(client: &Client, event: &Event) -> Vec<String> {
    use std::collections::HashSet;

    const MAX_PUBLISH_RELAYS: usize = 12;
    const MAX_TAGGED_RECIPIENTS: usize = 5;

    let mut planned: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let push = |planned: &mut Vec<String>, seen: &mut HashSet<String>, raw: &str| {
        if planned.len() >= MAX_PUBLISH_RELAYS {
            return;
        }
        let upgraded = crate::utils::relay::upgrade_to_secure_relay_url(raw);
        if !super::coverage::is_connectable_relay_url(&upgraded) {
            return;
        }
        let normalized = crate::utils::relay::normalize_known_relay_url(&upgraded);
        if super::is_relay_blocked(&normalized) {
            return;
        }
        if seen.insert(normalized.clone()) {
            planned.push(normalized);
        }
    };

    // 1. User's own write relays first.
    for url in super::nip65::get_write_relays() {
        push(&mut planned, &mut seen, &url);
    }
    if planned.is_empty() {
        for (url, relay) in client.relays().await {
            if relay.capabilities().has_write() {
                push(&mut planned, &mut seen, url.as_str());
            }
        }
    }

    // 2. Relay hints for parent `e` / `q` / `a` / `E` / `A` targets: honor both
    //    inline `slice[2]` relay hints embedded on the outgoing tags AND our
    //    observed `HintIndex`.
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.len() < 2 {
            continue;
        }
        match slice[0].as_str() {
            "e" | "q" | "E" => {
                if let Some(inline_hint) = slice.get(2).map(|s| s.trim()).filter(|s| !s.is_empty())
                {
                    push(&mut planned, &mut seen, inline_hint);
                }
                if let Ok(id) = EventId::from_hex(&slice[1]) {
                    for hint in super::hint_index::hints_for_event(&id) {
                        push(&mut planned, &mut seen, &hint);
                    }
                }
            }
            "a" | "A" => {
                if let Some(inline_hint) = slice.get(2).map(|s| s.trim()).filter(|s| !s.is_empty())
                {
                    push(&mut planned, &mut seen, inline_hint);
                }
                for hint in super::hint_index::hints_for_coordinate(&slice[1]) {
                    push(&mut planned, &mut seen, &hint);
                }
            }
            _ => {}
        }
    }

    // 3. Tagged `p` recipients' inbox (READ) relays (bounded).
    let mut p_count = 0usize;
    for pk in event.tags.public_keys() {
        if p_count >= MAX_TAGGED_RECIPIENTS || planned.len() >= MAX_PUBLISH_RELAYS {
            break;
        }
        if pk == event.pubkey {
            continue;
        }
        p_count += 1;
        let inbox = super::coverage::resolve_user_relays(
            &pk.to_hex(),
            super::coverage::RelayPurpose::Read,
        )
        .await;
        for url in inbox.into_iter().take(2) {
            push(&mut planned, &mut seen, &url);
        }
        for hint in super::hint_index::hints_for_pubkey(&pk).into_iter().take(1) {
            push(&mut planned, &mut seen, &hint);
        }
    }

    planned
}
