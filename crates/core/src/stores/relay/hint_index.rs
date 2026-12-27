//! Bounded runtime-free relay hint & provenance index.
//!
//! Tracks relay hints observed across incoming events (`e`, `q`, `a`, `p`
//! tags) and which relays delivered each event (`seen_on`). Because the index
//! is backed by a plain `Mutex<HintIndexInner>` (no Dioxus signals), it can be
//! safely updated from the native notification dispatcher thread as well as
//! async fetch paths on every platform.

use lru::LruCache;
use nostr::event::{Event, EventId};
use nostr::key::PublicKey;
use nostr::types::url::RelayUrl;
use std::num::NonZeroUsize;
use std::sync::{LazyLock, Mutex};

const INDEX_CAPACITY: usize = 4_096;
const MAX_HINTS_PER_KEY: usize = 5;

struct HintIndexInner {
    seen_on: LruCache<[u8; 32], Vec<String>>,
    event_hints: LruCache<[u8; 32], Vec<String>>,
    coord_hints: LruCache<String, Vec<String>>,
    pubkey_hints: LruCache<[u8; 32], Vec<String>>,
}

impl HintIndexInner {
    fn new() -> Self {
        let cap = NonZeroUsize::new(INDEX_CAPACITY).expect("INDEX_CAPACITY > 0");
        Self {
            seen_on: LruCache::new(cap),
            event_hints: LruCache::new(cap),
            coord_hints: LruCache::new(cap),
            pubkey_hints: LruCache::new(cap),
        }
    }

    fn push_url<K: std::hash::Hash + Eq>(
        cache: &mut LruCache<K, Vec<String>>,
        key: K,
        normalized_url: String,
    ) {
        if let Some(list) = cache.get_mut(&key) {
            if !list.contains(&normalized_url) {
                if list.len() >= MAX_HINTS_PER_KEY {
                    list.remove(0);
                }
                list.push(normalized_url);
            }
        } else {
            cache.put(key, vec![normalized_url]);
        }
    }

    fn clear(&mut self) {
        self.seen_on.clear();
        self.event_hints.clear();
        self.coord_hints.clear();
        self.pubkey_hints.clear();
    }
}

static HINT_INDEX: LazyLock<Mutex<HintIndexInner>> =
    LazyLock::new(|| Mutex::new(HintIndexInner::new()));

fn normalize_hint_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if !trimmed.starts_with("wss://") && !trimmed.starts_with("ws://") {
        return None;
    }
    let upgraded = crate::utils::relay::upgrade_to_secure_relay_url(trimmed);
    if !super::coverage::is_connectable_relay_url(&upgraded) {
        return None;
    }
    Some(crate::utils::relay::normalize_known_relay_url(&upgraded))
}

fn decode_hex_32(hex_str: &str) -> Option<[u8; 32]> {
    if hex_str.len() != 64 {
        return None;
    }
    let decoded = hex::decode(hex_str).ok()?;
    decoded.try_into().ok()
}

/// Record provenance (`seen_on`) and `e`/`q`/`a`/`p` relay hints from an event.
pub fn ingest_event(event: &Event, origin_relay: Option<&RelayUrl>) {
    let origin = origin_relay.and_then(|u| normalize_hint_url(u.as_str()));
    let mut e_hints: Vec<([u8; 32], String)> = Vec::new();
    let mut a_hints: Vec<(String, String)> = Vec::new();
    let mut p_hints: Vec<([u8; 32], String)> = Vec::new();

    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.len() < 3 {
            continue;
        }
        let Some(url) = normalize_hint_url(&slice[2]) else {
            continue;
        };
        match slice[0].as_str() {
            "e" | "q" => {
                if let Some(id) = decode_hex_32(&slice[1]) {
                    e_hints.push((id, url));
                }
            }
            "a" => {
                if !slice[1].is_empty() {
                    a_hints.push((slice[1].clone(), url));
                }
            }
            "p" => {
                if let Some(pk) = decode_hex_32(&slice[1]) {
                    p_hints.push((pk, url));
                }
            }
            _ => {}
        }
    }

    if origin.is_none() && e_hints.is_empty() && a_hints.is_empty() && p_hints.is_empty() {
        return;
    }

    let mut guard = HINT_INDEX.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(origin_url) = origin {
        HintIndexInner::push_url(&mut guard.seen_on, event.id.to_bytes(), origin_url);
    }
    for (id, url) in e_hints {
        HintIndexInner::push_url(&mut guard.event_hints, id, url);
    }
    for (coord, url) in a_hints {
        HintIndexInner::push_url(&mut guard.coord_hints, coord, url);
    }
    for (pk, url) in p_hints {
        HintIndexInner::push_url(&mut guard.pubkey_hints, pk, url);
    }
}

/// Record external relay hints for an event ID (e.g. from a NIP-19 `nevent1`).
pub fn record_event_hints(event_id: &EventId, urls: &[String]) {
    let normalized: Vec<String> = urls
        .iter()
        .filter_map(|u| normalize_hint_url(u))
        .collect();
    if normalized.is_empty() {
        return;
    }
    let mut guard = HINT_INDEX.lock().unwrap_or_else(|e| e.into_inner());
    let key = event_id.to_bytes();
    for url in normalized {
        HintIndexInner::push_url(&mut guard.event_hints, key, url);
    }
}

/// Record external relay hints for an addressable coordinate (e.g. from a NIP-19 `naddr1`).
pub fn record_coordinate_hints(coord: &str, urls: &[String]) {
    if coord.is_empty() {
        return;
    }
    let normalized: Vec<String> = urls
        .iter()
        .filter_map(|u| normalize_hint_url(u))
        .collect();
    if normalized.is_empty() {
        return;
    }
    let mut guard = HINT_INDEX.lock().unwrap_or_else(|e| e.into_inner());
    for url in normalized {
        HintIndexInner::push_url(&mut guard.coord_hints, coord.to_string(), url);
    }
}

/// Relay URLs known for an event ID (`seen_on` first, then `e`/`q` hints).
pub fn hints_for_event(event_id: &EventId) -> Vec<String> {
    hints_for_event_bytes(&event_id.to_bytes())
}

/// Relay URLs known for raw 32-byte event ID (`seen_on` first, then `e`/`q` hints).
pub fn hints_for_event_bytes(bytes: &[u8; 32]) -> Vec<String> {
    let mut guard = HINT_INDEX.lock().unwrap_or_else(|e| e.into_inner());
    let mut urls = Vec::new();
    if let Some(seen) = guard.seen_on.get(bytes) {
        for url in seen {
            if !urls.contains(url) {
                urls.push(url.clone());
            }
        }
    }
    if let Some(hints) = guard.event_hints.get(bytes) {
        for url in hints {
            if !urls.contains(url) {
                urls.push(url.clone());
            }
        }
    }
    urls
}

/// Relay URLs observed in `a` tags for an addressable coordinate (`kind:pubkey:d`).
pub fn hints_for_coordinate(coord: &str) -> Vec<String> {
    let mut guard = HINT_INDEX.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .coord_hints
        .get(coord)
        .cloned()
        .unwrap_or_default()
}

/// Relay URLs observed in `p` tags for a pubkey.
pub fn hints_for_pubkey(pk: &PublicKey) -> Vec<String> {
    let mut guard = HINT_INDEX.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .pubkey_hints
        .get(&pk.to_bytes())
        .cloned()
        .unwrap_or_default()
}

/// Clear all tracked hints (session/logout boundary).
pub fn clear_for_session() {
    let mut guard = HINT_INDEX.lock().unwrap_or_else(|e| e.into_inner());
    guard.clear();
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent, Kind, Tag};
    use nostr::key::Keys;

    #[test]
    fn ingests_seen_on_and_e_q_a_p_hints() {
        clear_for_session();
        let keys = Keys::generate();
        let parent_id = EventId::from_byte_array([0x11; 32]);
        let quote_id = EventId::from_byte_array([0x22; 32]);
        let mentioned_pk = Keys::generate().public_key();
        let coord = format!("30023:{}:post-1", mentioned_pk.to_hex());

        let event = EventBuilder::new(Kind::TextNote, "reply")
            .tags(vec![
                Tag::parse(["e", &parent_id.to_hex(), "wss://parent.example.com"]).unwrap(),
                Tag::parse(["q", &quote_id.to_hex(), "wss://quote.example.com/"]).unwrap(),
                Tag::parse(["a", &coord, "wss://article.example.com"]).unwrap(),
                Tag::parse(["p", &mentioned_pk.to_hex(), "wss://user.example.com"]).unwrap(),
                // Non-connectable onion hint without proxy must be ignored by default
                Tag::parse(["e", &parent_id.to_hex(), "wss://hidden.onion"]).unwrap(),
            ])
            .finalize(&keys)
            .unwrap();

        let origin = RelayUrl::parse("wss://origin.example.com").unwrap();
        ingest_event(&event, Some(&origin));

        assert_eq!(
            hints_for_event(&event.id),
            vec!["wss://origin.example.com/".to_string()]
        );
        assert_eq!(
            hints_for_event(&parent_id),
            vec!["wss://parent.example.com/".to_string()]
        );
        assert_eq!(
            hints_for_event(&quote_id),
            vec!["wss://quote.example.com/".to_string()]
        );
        assert_eq!(
            hints_for_coordinate(&coord),
            vec!["wss://article.example.com/".to_string()]
        );
        assert_eq!(
            hints_for_pubkey(&mentioned_pk),
            vec!["wss://user.example.com/".to_string()]
        );
    }
}
