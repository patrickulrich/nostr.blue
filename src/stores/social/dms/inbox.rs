use crate::stores::{nostr_client, relay};
use dioxus::signals::ReadableExt;
use nostr::prelude::{Event, Filter, Kind, PublicKey};
use std::collections::HashMap;
use std::time::Duration;

/// Outcome of a NIP-17 `kind 10050` recipient inbox relay lookup, distinguishing
/// a confirmed absence of inbox relays (`NotConfigured`) from transient
/// discovery/indexer connectivity errors (`DiscoveryUnavailable`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum InboxRelayLookup {
    Found(Vec<nostr::types::url::RelayUrl>),
    NotConfigured,
    DiscoveryUnavailable(String),
}

/// The newest kind-10050 (NIP-17) inbox list of `recipient_pk` found in
/// `events`, as relay URLs.
///
/// Selects the winner using NIP-01 replaceable tie-breaking
/// `(created_at, Reverse(id))` and parses via `relay::nip65::parse_dm_relay_list`
/// so both canonical `"relay"` tags and legacy `"r"` tags are honored.
pub(super) fn inbox_relays_from(
    events: impl IntoIterator<Item = Event>,
) -> Vec<nostr::types::url::RelayUrl> {
    let Some(newest) = events
        .into_iter()
        .max_by_key(|event| (event.created_at, std::cmp::Reverse(event.id)))
    else {
        return Vec::new();
    };
    let mut urls = Vec::new();
    for raw in relay::nip65::parse_dm_relay_list(&newest) {
        if let Ok(parsed) = nostr::types::url::RelayUrl::parse(&raw)
            && !urls.contains(&parsed)
        {
            urls.push(parsed);
        }
    }
    urls
}

/// How long a recipient's cached kind-10050 DM inbox relay list is considered
/// fresh before triggering a background refresh from relays/indexers.
const RECIPIENT_INBOX_REFRESH_TTL: Duration = Duration::from_secs(15 * 60);

static RECIPIENT_INBOX_REFRESHED: std::sync::LazyLock<
    std::sync::Mutex<HashMap<PublicKey, universal_time::Instant>>,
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
    map.insert(pk, universal_time::Instant::now());
}

async fn query_relays_unauthenticated(
    relay_urls: &[String],
    filter: Filter,
    connect_wait: Duration,
) -> Result<Vec<Event>, String> {
    if relay_urls.is_empty() {
        return Err("No discovery relays available".to_string());
    }
    let eph = nostr_client::ephemeral::ephemeral_client(
        None,
        relay_urls,
        nostr_sdk::relay::RelayCapabilities::READ,
    )
    .await
    .map_err(|e| format!("Failed to initialize unauthenticated discovery client: {e}"))?;
    eph.connect().and_wait(connect_wait).await;
    let connected_any = eph
        .relays()
        .await
        .values()
        .any(|r| r.status() == nostr_sdk::relay::RelayStatus::Connected);
    if !connected_any {
        eph.shutdown().await;
        return Err("Could not connect to any discovery relay".to_string());
    }
    let res = nostr_client::fetch_with_client(
        &eph,
        nostr_client::FetchTarget::Auto(vec![filter]),
        nostr_client::FetchProfile::Fast,
    )
    .await
    .map_err(|e| format!("Discovery fetch failed: {e}"));
    eph.shutdown().await;
    res
}

async fn cache_verified_events(db_client: Option<&nostr_sdk::client::Client>, events: &[Event]) {
    let Some(client) = db_client else {
        return;
    };
    let db = client.database();
    for ev in events {
        if ev.verify().is_ok() {
            let _ = db.save_event(ev).await;
        }
    }
}

/// Unauthenticated NIP-17 `kind 10050` discovery query.
///
/// Uses a throwaway unauthenticated read-only `ephemeral_client(None, ...)`
/// (zero NIP-42 AUTH, zero signed-in identity leak) against DISCOVERY indexers,
/// then falls back to the recipient's NIP-65 `kind 10002` write relays (also
/// queried unauthenticated) so users who publish `kind 10050` only to their
/// outbox remain reachable — including from `send_dm_with_temporary_keys`.
pub(super) async fn fetch_recipient_inbox_relays_unauthenticated(
    db_client: Option<&nostr_sdk::client::Client>,
    recipient_pk: PublicKey,
) -> InboxRelayLookup {
    let inbox_filter = Filter::new()
        .author(recipient_pk)
        .kind(Kind::InboxRelays)
        .limit(5);
    let indexer_urls = relay::nip65::get_indexer_relay_urls();
    let mut combined: Vec<Event> = Vec::new();
    let mut any_succeeded = false;
    let mut last_err: Option<String> = None;

    match query_relays_unauthenticated(&indexer_urls, inbox_filter.clone(), Duration::from_secs(3))
        .await
    {
        Ok(events) => {
            any_succeeded = true;
            cache_verified_events(db_client, &events).await;
            combined.extend(events);
        }
        Err(err) => {
            log::debug!("Unauthenticated indexer kind-10050 lookup failed: {err}");
            last_err = Some(err);
        }
    }

    let initial_relays = inbox_relays_from(combined.clone());
    if !initial_relays.is_empty() {
        mark_recipient_inbox_refreshed(recipient_pk);
        return InboxRelayLookup::Found(initial_relays);
    }

    // Phase 2: resolve recipient's NIP-65 kind-10002 write relays (from local DB
    // cache first, then unauthenticated indexer lookup) and query those write
    // relays unauthenticated for kind-10050.
    let mut write_relays: Vec<String> = Vec::new();
    let nip65_filter = Filter::new()
        .author(recipient_pk)
        .kind(Kind::RelayList)
        .limit(1);
    let mut nip65_events: Vec<Event> = if let Some(client) = db_client {
        client
            .database()
            .query(nip65_filter.clone())
            .await
            .unwrap_or_default()
            .into_iter()
            .collect()
    } else {
        Vec::new()
    };
    if nip65_events.is_empty()
        && let Ok(found) =
            query_relays_unauthenticated(&indexer_urls, nip65_filter, Duration::from_secs(3)).await
    {
        cache_verified_events(db_client, &found).await;
        nip65_events.extend(found);
    }
    if let Some(newest_nip65) = nip65_events
        .into_iter()
        .max_by_key(|ev| (ev.created_at, std::cmp::Reverse(ev.id)))
    {
        for cfg in relay::nip65::parse_relay_list_event(&newest_nip65) {
            if cfg.write && !write_relays.contains(&cfg.url) {
                write_relays.push(cfg.url);
            }
        }
    }

    if !write_relays.is_empty() {
        match query_relays_unauthenticated(&write_relays, inbox_filter, Duration::from_secs(3))
            .await
        {
            Ok(events) => {
                any_succeeded = true;
                cache_verified_events(db_client, &events).await;
                combined.extend(events);
            }
            Err(err) => {
                log::debug!(
                    "Phase-2 unauthenticated kind-10050 lookup on recipient write relays failed: {err}"
                );
                if last_err.is_none() {
                    last_err = Some(err);
                }
            }
        }
    }

    let found = inbox_relays_from(combined);
    if !found.is_empty() {
        mark_recipient_inbox_refreshed(recipient_pk);
        InboxRelayLookup::Found(found)
    } else if any_succeeded {
        mark_recipient_inbox_refreshed(recipient_pk);
        InboxRelayLookup::NotConfigured
    } else {
        InboxRelayLookup::DiscoveryUnavailable(
            last_err.unwrap_or_else(|| "Discovery relays unavailable".to_string()),
        )
    }
}

/// Look up `recipient_pk`'s NIP-17 `kind 10050` DM inbox relays using local DB
/// cache (with a 15-minute TTL background refresh) and unauthenticated
/// discovery queries on cache miss.
pub(super) async fn lookup_recipient_inbox_relays(
    client: &nostr_sdk::client::Client,
    recipient_pk: PublicKey,
) -> InboxRelayLookup {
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
            let session_gen = crate::stores::auth_store::session_generation();
            let client_bg = client.clone();
            crate::platform::spawn::spawn_forever_catch_unwind(
                "dm_recipient_inbox_refresh",
                async move {
                    if !crate::stores::auth_store::session_current(session_gen)
                        || client_bg.is_shutdown()
                    {
                        return;
                    }
                    let _ = fetch_recipient_inbox_relays_unauthenticated(
                        Some(&client_bg),
                        recipient_pk,
                    )
                    .await;
                },
            );
        }
        return InboxRelayLookup::Found(cached);
    }

    fetch_recipient_inbox_relays_unauthenticated(Some(client), recipient_pk).await
}

/// The recipient's DM inbox relays (NIP-17 kind 10050), newest list first
/// from the local database (with a 15-minute TTL background refresh so updated
/// kind-10050 lists are picked up), then unauthenticated discovery queries.
/// Empty when the recipient has published no inbox list (or discovery failed):
/// NIP-17 says such a user is not ready to receive messages and clients must not try.
pub(super) async fn recipient_inbox_relays(
    client: &nostr_sdk::client::Client,
    recipient_pk: PublicKey,
) -> Vec<nostr::types::url::RelayUrl> {
    match lookup_recipient_inbox_relays(client, recipient_pk).await {
        InboxRelayLookup::Found(urls) => urls,
        InboxRelayLookup::NotConfigured | InboxRelayLookup::DiscoveryUnavailable(_) => Vec::new(),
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

/// Resolve gift-wrap delivery relays for `recipient_pk`:
/// 1. Prefer NIP-17 `kind 10050` DM inbox relays (`recipient_inbox_relays`).
/// 2. If `recipient_pk` has no `kind 10050`, fall back to their NIP-65
///    `kind 10002` **read** relays (DB first, then unauthenticated indexers).
/// 3. If neither exists, return an empty list — callers MUST skip delivery
///    rather than broadcasting gift wraps to arbitrary public relays.
pub async fn recipient_inbox_or_read_relays(
    client: &nostr_sdk::client::Client,
    recipient_pk: PublicKey,
) -> Vec<nostr::types::url::RelayUrl> {
    let inbox = recipient_inbox_relays(client, recipient_pk).await;
    if !inbox.is_empty() {
        return inbox;
    }

    let filter = Filter::new()
        .author(recipient_pk)
        .kind(Kind::RelayList)
        .limit(1);
    let mut events: Vec<Event> = client
        .database()
        .query(filter.clone())
        .await
        .unwrap_or_default()
        .into_iter()
        .collect();
    if events.is_empty() {
        let indexer_urls = relay::nip65::get_indexer_relay_urls();
        if let Ok(found) =
            query_relays_unauthenticated(&indexer_urls, filter, Duration::from_secs(3)).await
        {
            cache_verified_events(Some(client), &found).await;
            events.extend(found);
        }
    }
    let Some(newest) = events
        .into_iter()
        .max_by_key(|ev| (ev.created_at, std::cmp::Reverse(ev.id)))
    else {
        return Vec::new();
    };
    let mut urls = Vec::new();
    for cfg in relay::nip65::parse_relay_list_event(&newest) {
        if cfg.read
            && let Ok(parsed) = nostr::types::url::RelayUrl::parse(&cfg.url)
            && !urls.contains(&parsed)
        {
            urls.push(parsed);
        }
    }
    urls
}

/// Relay URLs as strings, for `publish_queue::enqueue_targeted`.
pub fn relay_urls(relays: &[nostr::types::url::RelayUrl]) -> Vec<String> {
    relays.iter().map(|url| url.as_str().to_string()).collect()
}

/// Signed-in user's own inbox relays (falling back to own NIP-65 **read** relays
/// only when no kind-10050 inbox list is configured) for gift-wrap self-copies.
///
/// Kept under its historical symbol name for external callers.
pub async fn own_inbox_or_write_relay_urls(
    client: &nostr_sdk::client::Client,
) -> Vec<String> {
    own_inbox_relay_urls(client).await
}

/// The signed-in user's own inbox relays (their NIP-17 kind-10050 list),
/// falling back to their NIP-65 **read** relays ONLY when they have not
/// configured any kind-10050 inbox relays — never mixing public read relays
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
                .filter(|relay| relay.read)
                .map(|relay| relay.url.clone())
                .collect()
        })
        .unwrap_or_default()
}

