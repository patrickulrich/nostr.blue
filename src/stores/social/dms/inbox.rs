use crate::stores::{nostr_client, relay};
use dioxus::signals::ReadableExt;
use nostr::prelude::{Event, Filter, Kind, PublicKey};
use std::collections::HashMap;
use std::time::Duration;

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

pub(super) async fn fetch_recipient_inbox_relays_network(
    client: &nostr_sdk::client::Client,
    recipient_pk: PublicKey,
) -> Vec<nostr::types::url::RelayUrl> {
    let filter = Filter::new()
        .author(recipient_pk)
        .kind(Kind::InboxRelays)
        .limit(1);
    // Query general READ relays AND DISCOVERY-only indexers in parallel so a
    // stale copy on a READ relay never shadows a newer kind-10050 on indexers.
    let (pool_res, indexer_res) = tokio::join!(
        nostr_client::fetch_with_client(
            client,
            nostr_client::FetchTarget::Auto(vec![filter.clone()]),
            nostr_client::FetchProfile::Fast,
        ),
        relay::nip65::fetch_events_from_indexers(client, filter.clone(), Duration::from_secs(5))
    );
    let mut any_succeeded = pool_res.is_ok() || indexer_res.is_ok();
    let mut combined: Vec<Event> = Vec::new();
    if let Ok(events) = pool_res {
        combined.extend(events);
    }
    if let Ok(events) = indexer_res {
        combined.extend(events);
    }
    // Phase 2: if general pool + indexers returned no kind-10050 inbox list,
    // query the recipient's NIP-65 kind-10002 write relays directly so users
    // who publish kind-10050 only to their own outbox relays remain reachable.
    if inbox_relays_from(combined.clone()).is_empty() {
        let recipient_hex = recipient_pk.to_hex();
        let write_relays = relay::coverage::resolve_user_relays(
            &recipient_hex,
            relay::coverage::RelayPurpose::Write,
        )
        .await;
        if !write_relays.is_empty() {
            let ephemeral =
                relay::coverage::connect_ephemeral_relays_guarded(client, &write_relays).await;
            let targets: Vec<String> = ephemeral.connected.iter().map(|u| u.to_string()).collect();
            if !targets.is_empty() {
                match relay::connection::fetch_events_from_relays(
                    client,
                    filter,
                    targets,
                    Duration::from_secs(4),
                )
                .await
                {
                    Ok(events) => {
                        any_succeeded = true;
                        combined.extend(events);
                    }
                    Err(e) => {
                        log::debug!(
                            "Phase-2 kind-10050 fetch from recipient write relays failed: {e}"
                        );
                    }
                }
            }
            ephemeral.cleanup().await;
        }
    }
    if any_succeeded {
        mark_recipient_inbox_refreshed(recipient_pk);
    }
    inbox_relays_from(combined)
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
                    let _ = fetch_recipient_inbox_relays_network(&client_bg, recipient_pk).await;
                },
            );
        }
        return cached;
    }

    fetch_recipient_inbox_relays_network(client, recipient_pk).await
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
///    `kind 10002` **read** relays (DB first, then pool + indexers).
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
        let (pool_res, indexer_res) = tokio::join!(
            nostr_client::fetch_with_client(
                client,
                nostr_client::FetchTarget::Auto(vec![filter.clone()]),
                nostr_client::FetchProfile::Fast,
            ),
            relay::nip65::fetch_events_from_indexers(client, filter, Duration::from_secs(5))
        );
        if let Ok(found) = pool_res {
            events.extend(found);
        }
        if let Ok(found) = indexer_res {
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

/// Signed-in user's own inbox relays (falling back to own write relays only when
/// no kind-10050 inbox list is configured) for gift-wrap self-copies.
pub async fn own_inbox_or_write_relay_urls(
    client: &nostr_sdk::client::Client,
) -> Vec<String> {
    own_inbox_relay_urls(client).await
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
                .filter(|relay| relay.read)
                .map(|relay| relay.url.clone())
                .collect()
        })
        .unwrap_or_default()
}

