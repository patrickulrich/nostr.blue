#![allow(unused_imports)]
use super::*;
use crate::error::NostrBlueError;
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::nostr_client::PublishResult;
use crate::stores::{auth_store, nostr_client, relay};
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use dioxus_stores::Store;
use instant::Instant;
use lru::LruCache;
use nostr::nips::nip17;
use nostr::prelude::{Event, EventId, Filter, Kind, PublicKey, Timestamp, UnsignedEvent};
use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// The newest kind-10050 (NIP-17) inbox list of `recipient_pk` found in
/// `events`, as relay URLs.
pub(super) fn inbox_relays_from(
    events: impl IntoIterator<Item = Event>,
) -> Vec<nostr::types::url::RelayUrl> {
    let Some(newest) = events.into_iter().max_by_key(|event| event.created_at) else {
        return Vec::new();
    };
    nip17::extract_relay_list(&newest).collect()
}

/// How long a recipient's cached kind-10050 DM inbox relay list is considered
/// fresh before triggering a background refresh from relays/indexers.
const RECIPIENT_INBOX_REFRESH_TTL: Duration = Duration::from_secs(15 * 60);

static RECIPIENT_INBOX_REFRESHED: std::sync::LazyLock<
    std::sync::Mutex<HashMap<PublicKey, instant::Instant>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

pub(super) fn recipient_inbox_needs_refresh(pk: &PublicKey) -> bool {
    let map = RECIPIENT_INBOX_REFRESHED
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match map.get(pk) {
        Some(ts) => ts.elapsed() >= RECIPIENT_INBOX_REFRESH_TTL,
        None => true,
    }
}

pub(super) fn mark_recipient_inbox_refreshed(pk: PublicKey) {
    let mut map = RECIPIENT_INBOX_REFRESHED
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if map.len() >= 1_024 {
        map.retain(|_, ts| ts.elapsed() < RECIPIENT_INBOX_REFRESH_TTL);
    }
    map.insert(pk, instant::Instant::now());
}

pub(super) async fn fetch_recipient_inbox_relays_network(
    client: &nostr_sdk::client::Client,
    recipient_pk: PublicKey,
) -> Vec<nostr::types::url::RelayUrl> {
    let filter = Filter::new()
        .author(recipient_pk)
        .kind(Kind::InboxRelays)
        .limit(1);
    let relays = match nostr_client::fetch_with_client(
        client,
        nostr_client::FetchTarget::Auto(vec![filter]),
        nostr_client::FetchProfile::Fast,
    )
    .await
    {
        Ok(events) if !events.is_empty() => {
            let relays = inbox_relays_from(events);
            if relays.is_empty() {
                recipient_inbox_relays_from_indexers(client, recipient_pk).await
            } else {
                relays
            }
        }
        _ => recipient_inbox_relays_from_indexers(client, recipient_pk).await,
    };
    mark_recipient_inbox_refreshed(recipient_pk);
    relays
}

/// The recipient's DM inbox relays (NIP-17 kind 10050), newest list first
/// from the local database (with a 15-minute TTL background refresh so updated
/// kind-10050 lists are picked up), then the general pool, then the indexers —
/// the only path that reaches DISCOVERY-only relays. Empty when the recipient
/// has published no inbox list: NIP-17 says such a user is not ready to
/// receive messages and clients must not try.
pub(super) async fn recipient_inbox_relays(
    client: &nostr_sdk::client::Client,
    recipient_pk: PublicKey,
) -> Vec<nostr::types::url::RelayUrl> {
    let filter = Filter::new()
        .author(recipient_pk)
        .kind(Kind::InboxRelays)
        .limit(1);

    let cached_events = client
        .database()
        .query(filter)
        .await
        .unwrap_or_default();
    let cached = inbox_relays_from(cached_events);
    if !cached.is_empty() {
        if recipient_inbox_needs_refresh(&recipient_pk) {
            mark_recipient_inbox_refreshed(recipient_pk);
            let client_bg = client.clone();
            crate::platform::spawn::spawn_forever_catch_unwind(
                "dm_recipient_inbox_refresh",
                async move {
                    let _ = fetch_recipient_inbox_relays_network(&client_bg, recipient_pk).await;
                },
            );
        }
        return cached;
    }

    fetch_recipient_inbox_relays_network(client, recipient_pk).await
}

pub(super) async fn recipient_inbox_relays_from_indexers(
    client: &nostr_sdk::client::Client,
    recipient_pk: PublicKey,
) -> Vec<nostr::types::url::RelayUrl> {
    let indexer_urls = relay::nip65::get_indexer_relay_urls();
    if indexer_urls.is_empty() {
        return Vec::new();
    }
    let relay_urls: Vec<nostr::types::url::RelayUrl> = indexer_urls
        .iter()
        .filter_map(|s| nostr::types::url::RelayUrl::parse(s).ok())
        .collect();
    if relay_urls.is_empty() {
        return Vec::new();
    }
    let filter = Filter::new()
        .author(recipient_pk)
        .kind(Kind::InboxRelays)
        .limit(1);
    let targets: Vec<_> = relay_urls
        .into_iter()
        .map(|u| (u, vec![filter.clone()]))
        .collect();
    match nostr_client::fetch_with_client(
        client,
        nostr_client::FetchTarget::Targeted(targets),
        nostr_client::FetchProfile::Fast,
    )
    .await
    {
        Ok(events) if !events.is_empty() => inbox_relays_from(events),
        _ => Vec::new(),
    }
}

/// The NIP-17 inbox relays of `pk`, for callers outside this module that
/// need to target a gift wrap (marketplace orders).
pub async fn inbox_relay_urls_for(
    client: &nostr_sdk::client::Client,
    pk: nostr::key::PublicKey,
) -> Vec<nostr::types::url::RelayUrl> {
    recipient_inbox_relays(client, pk).await
}

/// Relay URLs as strings, for `publish_queue::enqueue_targeted`.
pub(super) fn relay_urls(relays: &[nostr::types::url::RelayUrl]) -> Vec<String> {
    relays.iter().map(|url| url.as_str().to_string()).collect()
}

/// The signed-in user's own inbox relays (their NIP-17 kind-10050 list),
/// falling back to their NIP-65 write relays ONLY when they have not
/// configured any kind-10050 inbox relays — never mixing public write relays
/// when kind-10050 relays exist.
pub(super) async fn own_inbox_relay_urls(client: &nostr_sdk::client::Client) -> Vec<String> {
    let Ok(me) = nostr_client::get_cached_pubkey() else {
        return Vec::new();
    };
    let inbox = recipient_inbox_relays(client, me).await;
    if !inbox.is_empty() {
        return relay_urls(&inbox);
    }
    if let Some(dm_relays) = crate::stores::relay::nip65::USER_RELAY_METADATA
        .peek()
        .as_ref()
        .map(|metadata| metadata.dm_relays.clone())
        .filter(|relays| !relays.is_empty())
    {
        return dm_relays;
    }
    crate::stores::relay::nip65::USER_RELAY_METADATA
        .peek()
        .as_ref()
        .map(|metadata| {
            metadata
                .relays
                .iter()
                .filter(|relay| relay.write)
                .map(|relay| relay.url.clone())
                .collect()
        })
        .unwrap_or_default()
}

