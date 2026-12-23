use super::super::signals::get_client;
use super::*;
use crate::stores::relay;
use nostr_sdk::prelude::*;
use std::time::Duration;

/// Fetch events from local nostrdb first (instant), then refresh from relays in background.
/// Only available on native builds. Follows the channel bridge pattern.
#[cfg(feature = "native")]
#[allow(dead_code)]
pub async fn fetch_events_ndb_first(
    filter: Filter,
    timeout: std::time::Duration,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    let ndb_jsons =
        crate::stores::ndb::queries::sdk_filters_to_ndb_jsons(std::slice::from_ref(&filter));
    match crate::stores::ndb::queries::query_note_keys(ndb_jsons, 1000).await {
        Ok(note_keys) if !note_keys.is_empty() => {
            let mut events = Vec::new();
            for (key, _) in note_keys {
                match crate::stores::ndb::queries::get_note_data(key).await {
                    Ok(note_data) => {
                        if let Ok(event) =
                            crate::stores::ndb::queries::note_data_to_event(&note_data)
                            && !crate::stores::ndb::policy_db::is_event_suppressed_by_policy(&event)
                            {
                                events.push(event);
                            }
                    }
                    Err(e) => log::warn!("Failed to get note data: {}", e),
                }
            }
            if !events.is_empty() {
                log::info!("Loaded {} events from nostrdb", events.len());
                if let Some(client) = get_client() {
                    let filter_clone = filter.clone();
                    dioxus::prelude::spawn(async move {
                        let _ = client
                            .fetch_events(filter_clone)
                            .timeout(timeout)
                            .await;
                    });
                }
                return Ok(events);
            }
        }
        Ok(_) => {}
        Err(e) => log::warn!("nostrdb query failed: {}, falling back to relays", e),
    }

    fetch_events_from_connected_relays(filter, timeout).await
}

/// Targeted event fetch with hybrid broadcast+targeted strategy.
///
/// 1. Bridge cache check (instant, native only — bridges nostrdb async ingestion gap)
/// 2. DB check (instant, direct primary key lookup)
/// 3. Broadcast to connected relays (fast, uses existing connections)
/// 4. Targeted author relays via NIP-65 resolution (if author known)
/// 5. Relay hints from nevent (if available)
/// 6. Fallback — gossip/outbox model
pub async fn fetch_event_targeted(
    parsed: crate::utils::nips::nip19::ParsedEventId,
    timeout: Duration,
) -> std::result::Result<Option<nostr::event::Event>, String> {
    let client = get_client().ok_or("Client not initialized")?;
    let event_id = parsed.event_id;

    // Phase 0: Reactive memory cache (0 ms, all platforms) + native bridge cache.
    if let Some(entity) = crate::stores::event_cache::peek_note(&event_id) {
        log::debug!("fetch_event_targeted: Phase 0 event_cache hit for {:?}", event_id.to_hex());
        return Ok(Some((*entity.event).clone()));
    }
    #[cfg(feature = "native")]
    {
        let bridge_hit = crate::stores::ndb::get_cached_event(&event_id.to_bytes());
        log::debug!("fetch_event_targeted: Phase 0 bridge cache check for {:?} -> {}", event_id.to_hex(), if bridge_hit.is_some() { "HIT" } else { "MISS" });
        if let Some(event) = bridge_hit {
            crate::stores::event_cache::ingest_event(&event);
            return Ok(Some(event));
        }
    }

    // Phase 1: DB check (instant) — direct primary key lookup across all platforms
    match client.database().event_by_id(&event_id).await {
        Ok(Some(event)) => {
            log::debug!("fetch_event_targeted: Phase 1 DB hit for {:?}", event_id.to_hex());
            crate::stores::event_cache::ingest_event(&event);
            return Ok(Some(event));
        }
        Ok(None) => {
            log::debug!("fetch_event_targeted: Phase 1 DB miss for {:?}", event_id.to_hex());
        }
        Err(e) => {
            log::debug!("fetch_event_targeted: Phase 1 DB error for {:?}: {}", event_id.to_hex(), e);
        }
    }

    let filter = Filter::new().id(event_id).limit(1);

    // Phase 2: Connected READ relays — fast-path returns on first verified match
    // (`event.id == event_id`), cancelling slower relays immediately.
    let connected_urls = connected_read_relay_urls(&client, "fetch_event_targeted").await;
    if !connected_urls.is_empty() {
        let targets: Vec<(RelayUrl, Vec<Filter>)> = connected_urls
            .into_iter()
            .map(|u| (u, vec![filter.clone()]))
            .collect();
        match fetch_single_event_by_id_from_relays(
            &client,
            event_id,
            targets,
            timeout.min(Duration::from_secs(4)),
        )
        .await
        {
            Ok(Some(event)) => {
                log::debug!("fetch_event_targeted: Phase 2 fast hit for {:?}", event_id.to_hex());
                #[cfg(feature = "native")]
                crate::stores::ndb::cache_event(&event);
                crate::stores::event_cache::ingest_event(&event);
                return Ok(Some(event));
            }
            Ok(None) => {
                log::debug!("fetch_event_targeted: Phase 2 broadcast miss for {:?}", event_id.to_hex());
            }
            Err(e) => {
                log::debug!("fetch_event_targeted: Phase 2 broadcast error for {:?}: {}", event_id.to_hex(), e);
            }
        }
    }

    // Phase 3: Targeted author relays (if known)
    if let Some(author) = &parsed.author {
        let relay_urls = relay::coverage::resolve_user_relays(
            &author.to_hex(),
            relay::coverage::RelayPurpose::Write,
        )
        .await;
        let ephemeral =
            relay::coverage::connect_ephemeral_relays_guarded(&client, &relay_urls).await;
        if !ephemeral.connected.is_empty() {
            let targets: Vec<(RelayUrl, Vec<Filter>)> = ephemeral
                .connected
                .iter()
                .filter_map(|u| RelayUrl::parse(u).ok())
                .map(|u| (u, vec![filter.clone()]))
                .collect();
            let result = fetch_single_event_by_id_from_relays(
                &client,
                event_id,
                targets,
                timeout,
            )
            .await;
            ephemeral.cleanup().await;
            if let Ok(Some(event)) = result {
                log::debug!("fetch_event_targeted: Phase 3 author relays hit for {:?}", event_id.to_hex());
                #[cfg(feature = "native")]
                crate::stores::ndb::cache_event(&event);
                crate::stores::event_cache::ingest_event(&event);
                return Ok(Some(event));
            }
        } else {
            ephemeral.cleanup().await;
        }
    }

    // Phase 4: Relay hints from nevent + HintIndex (`seen_on` and `e`/`q` hints)
    let mut combined_hints = parsed.relay_hints.clone();
    for indexed_hint in relay::hint_index::hints_for_event(&event_id) {
        if !combined_hints.contains(&indexed_hint) {
            combined_hints.push(indexed_hint);
        }
    }
    if !combined_hints.is_empty() {
        let ephemeral =
            relay::coverage::connect_ephemeral_relays_guarded(&client, &combined_hints).await;
        if !ephemeral.connected.is_empty() {
            let targets: Vec<(RelayUrl, Vec<Filter>)> = ephemeral
                .connected
                .iter()
                .filter_map(|u| RelayUrl::parse(u).ok())
                .map(|u| (u, vec![filter.clone()]))
                .collect();
            let result = fetch_single_event_by_id_from_relays(
                &client,
                event_id,
                targets,
                timeout,
            )
            .await;
            ephemeral.cleanup().await;
            if let Ok(Some(event)) = result {
                log::debug!("fetch_event_targeted: Phase 4 relay hints hit for {:?}", event_id.to_hex());
                #[cfg(feature = "native")]
                crate::stores::ndb::cache_event(&event);
                crate::stores::event_cache::ingest_event(&event);
                return Ok(Some(event));
            }
        } else {
            ephemeral.cleanup().await;
        }
    }

    // Phase 5: Fallback — outbox (gossip model)
    let events = fetch_events_aggregated_outbox(filter, timeout).await?;
    let event = events.into_iter().find(|e| e.id == event_id);
    if let Some(ref e) = event {
        #[cfg(feature = "native")]
        crate::stores::ndb::cache_event(e);
        crate::stores::event_cache::ingest_event(e);
    }
    Ok(event)
}

/// Fetch a user's events by targeting their NIP-65 relays for a given `purpose`
/// (`RelayPurpose::Write` for authored events, `RelayPurpose::Read` for events
/// addressed to them such as received NIP-57 zaps).
///
/// Resolves the user's relay list via the three-tier resolver, connects to those
/// relays (ephemerally), and fetches events. Falls back to the standard
/// `fetch_profile_events_from_relays` (SDK gossip) if no NIP-65 data is available
/// or the targeted fetch returns no results.
pub async fn fetch_profile_events_targeted_for(
    pubkey_hex: &str,
    purpose: relay::coverage::RelayPurpose,
    filter: Filter,
    timeout: Duration,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    let client = get_client().ok_or("Client not initialized")?;

    let relay_urls = relay::coverage::resolve_user_relays(pubkey_hex, purpose).await;

    if !relay_urls.is_empty() {
        let ephemeral =
            relay::coverage::connect_ephemeral_relays_guarded(&client, &relay_urls).await;
        if !ephemeral.connected.is_empty() {
            let result = relay::connection::fetch_events_from_relays(
                &client,
                filter.clone(),
                ephemeral.connected.clone(),
                timeout,
            )
            .await;
            ephemeral.cleanup().await;
            if let Ok(events) = result
                && !events.is_empty() {
                    log::debug!(
                        "fetch_profile_events_targeted_for({:?}): got {} events from author relays",
                        purpose,
                        events.len()
                    );
                    return Ok(events);
                }
        } else {
            ephemeral.cleanup().await;
        }
    }

    fetch_profile_events_from_relays(filter, timeout).await
}

/// Fetch a user's events by targeting their NIP-65 write relays.
pub async fn fetch_profile_events_targeted(
    pubkey_hex: &str,
    filter: Filter,
    timeout: Duration,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    fetch_profile_events_targeted_for(
        pubkey_hex,
        relay::coverage::RelayPurpose::Write,
        filter,
        timeout,
    )
    .await
}

/// Parse a kind-0 event's content into `Metadata`.
///
/// Blank content is a valid profile wipe (the author cleared their
/// replaceable kind 0) and yields empty metadata rather than an error —
/// erroring would leave a stale older profile rendered forever.
pub fn parse_metadata_content(event: &nostr::event::Event) -> Result<nostr::nips::nip01::Metadata, String> {
    if event.content.trim().is_empty() {
        return Ok(nostr::nips::nip01::Metadata::new());
    }
    nostr::nips::nip01::Metadata::from_json(&event.content)
        .map_err(|e| format!("Failed to parse metadata: {}", e))
}

/// Fetch a user's metadata (kind 0) by targeting their NIP-65 write relays.
///
/// Resolves the user's relay list via the three-tier resolver, connects to those
/// relays (ephemerally), and queries for metadata. Falls back to the SDK's
/// broadcast `fetch_events` (READ-flagged relays) if no NIP-65 data is
/// available or the targeted fetch returns no results.
///
/// Returns the metadata together with the source event's `created_at` so
/// callers can apply strictly-newer replacement semantics (kind 0 is
/// replaceable; arrival order is not freshness).
pub async fn fetch_metadata_targeted(
    pubkey_hex: &str,
    timeout: Duration,
) -> std::result::Result<Option<(nostr::nips::nip01::Metadata, u64)>, String> {
    let client = get_client().ok_or("Client not initialized")?;
    let public_key = PublicKey::from_hex(pubkey_hex).map_err(|e| format!("Invalid pubkey: {}", e))?;

    let relay_urls = relay::coverage::resolve_user_relays(
        pubkey_hex,
        relay::coverage::RelayPurpose::Write,
    )
    .await;

    if !relay_urls.is_empty() {
        let ephemeral =
            relay::coverage::connect_ephemeral_relays_guarded(&client, &relay_urls).await;
        if !ephemeral.connected.is_empty() {
            let filter = Filter::new()
                .author(public_key)
                .kind(Kind::Metadata)
                .limit(1);
            let result = relay::connection::fetch_events_from_relays(
                &client,
                filter,
                ephemeral.connected.clone(),
                timeout,
            )
            .await;
            ephemeral.cleanup().await;
            // `min()` = first under `Ord for Event` (descending created_at,
            // then id) — the newest snapshot regardless of collection order.
            if let Ok(events) = result
                && let Some(event) = events.into_iter().min() {
                    match parse_metadata_content(&event) {
                        Ok(metadata) => {
                            log::debug!("fetch_metadata_targeted: found via author relays");
                            return Ok(Some((metadata, event.created_at.as_secs())));
                        }
                        Err(e) => {
                            log::warn!("fetch_metadata_targeted: failed to parse metadata: {}", e);
                        }
                    }
                }
        } else {
            ephemeral.cleanup().await;
        }
    }

    // Broadcast fallback (same shape as `Client::fetch_metadata`, but via
    // `fetch_events` so the source event's `created_at` is available).
    let filter = Filter::new()
        .author(public_key)
        .kind(Kind::Metadata)
        .limit(1);
    match client.fetch_events(filter).timeout(timeout).await {
        Ok(events) => match events.into_iter().min() {
            Some(event) => parse_metadata_content(&event).map(|metadata| Some((metadata, event.created_at.as_secs()))),
            None => Ok(None),
        },
        Err(e) => Err(format!("Failed to fetch metadata: {}", e)),
    }
}

/// Fetch a user's metadata (kind 0) from the dedicated indexer relays.
///
/// Indexers (purplepag.es, coracle, …) are DISCOVERY-only pool members
/// connected at boot and purpose-built for kind 0 / 10002 / 10050 discovery.
/// This is the **fast path** for cold-profile metadata: it avoids the
/// `resolve_user_relays` + ephemeral-connect + outbox-fetch chain of
/// [`fetch_metadata_targeted`], which can take 5–10 s on a never-seen pubkey.
///
/// Returns the metadata together with the source event's `created_at` (see
/// [`fetch_metadata_targeted`]). Falls back to the broadcast `fetch_events`
/// only if the indexer fetch errors (e.g. indexers not yet connected).
pub async fn fetch_metadata_from_indexers(
    pubkey_hex: &str,
    timeout: Duration,
) -> std::result::Result<Option<(nostr::nips::nip01::Metadata, u64)>, String> {
    let client = get_client().ok_or("Client not initialized")?;
    let public_key = PublicKey::from_hex(pubkey_hex).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let filter = Filter::new()
        .author(public_key)
        .kind(Kind::Metadata)
        .limit(1);
    match relay::nip65::fetch_events_from_indexers(&client, filter, timeout).await {
        Ok(events) => {
            // Pick the newest kind 0 event (replaceable: highest created_at wins).
            if let Some(event) = events.into_iter().max_by_key(|e| e.created_at) {
                match parse_metadata_content(&event) {
                    Ok(metadata) => {
                        log::debug!("fetch_metadata_from_indexers: found via indexers");
                        return Ok(Some((metadata, event.created_at.as_secs())));
                    }
                    Err(e) => {
                        log::warn!("fetch_metadata_from_indexers: failed to parse metadata: {}", e);
                    }
                }
            }
            Ok(None)
        }
        Err(e) => {
            log::debug!("fetch_metadata_from_indexers: indexer fetch failed ({}); falling back to broadcast", e);
            // Indexers not connected yet or other transient error — fall back to
            // the broadcast fetch which targets READ-flagged relays.
            let filter = Filter::new()
                .author(public_key)
                .kind(Kind::Metadata)
                .limit(1);
            match client.fetch_events(filter).timeout(timeout).await {
                Ok(events) => match events.into_iter().next() {
                    Some(event) => parse_metadata_content(&event).map(|metadata| Some((metadata, event.created_at.as_secs()))),
                    None => Ok(None),
                },
                Err(e) => Err(format!("Failed to fetch metadata: {}", e)),
            }
        }
    }
}

