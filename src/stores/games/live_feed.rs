//! `#gaming` NIP-53 (`kind 30311`) live streams feed for the `/games` Live Feed tab.

use nostrblue_protocol::CompactSortExt;
use std::collections::HashMap;

use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, Filter, Kind};

use crate::stores::{nostr_client, relay};

const GAMING_STREAM_TAGS: &[&str] = &["gaming", "games", "game", "chess", "speedrun", "esports", "arcade"];

/// Active & recent `#gaming` NIP-53 live stream events (`kind 30311`).
pub static GAMING_LIVE_STREAMS: GlobalSignal<Vec<Event>> = Signal::global(Vec::new);

pub async fn fetch_gaming_live_streams() -> Result<Vec<Event>, String> {
    let Some(client) = nostr_client::get_client() else {
        return Err("Nostr client not initialized".to_string());
    };
    let _ = relay::specialty::ensure_livestream_relays_connected(&client).await;

    let filter = Filter::new()
        .kind(Kind::Custom(30311))
        .hashtags(GAMING_STREAM_TAGS.iter().copied())
        .limit(40);

    let mut by_addr: HashMap<String, Event> = HashMap::new();
    if let Ok(db) = client.database().query(filter.clone()).await {
        for ev in db {
            let key = format!(
                "{}:{}",
                ev.pubkey.to_hex(),
                ev.tags.identifier().unwrap_or_default()
            );
            if by_addr
                .get(&key)
                .is_none_or(|prev| ev.created_at > prev.created_at)
            {
                by_addr.insert(key, ev);
            }
        }
    }

    if let Ok(net) = nostr_client::fetch(filter, nostr_client::FetchProfile::Fast).await {
        for ev in net {
            let key = format!(
                "{}:{}",
                ev.pubkey.to_hex(),
                ev.tags.identifier().unwrap_or_default()
            );
            if by_addr
                .get(&key)
                .is_none_or(|prev| ev.created_at > prev.created_at)
            {
                by_addr.insert(key, ev);
            }
        }
    }

    let mut streams: Vec<Event> = by_addr.into_values().collect();
    // Sort live streams first, then newest first.
    streams.sort_compact_by(|a, b| {
        let a_live = is_stream_live(a);
        let b_live = is_stream_live(b);
        b_live
            .cmp(&a_live)
            .then_with(|| b.created_at.cmp(&a.created_at))
    });

    *GAMING_LIVE_STREAMS.write() = streams.clone();
    Ok(streams)
}

fn is_stream_live(event: &Event) -> bool {
    event.tags.iter().any(|t| {
        let s = t.as_slice();
        s.first().map(String::as_str) == Some("status")
            && s.get(1).is_some_and(|v| v.eq_ignore_ascii_case("live"))
    })
}
