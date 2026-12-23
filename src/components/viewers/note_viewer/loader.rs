#![allow(unused_imports)]
use dioxus::prelude::*;
use nostr_sdk::prelude::*;
use nostr::event::Event as NostrEvent;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

use crate::components::{ClientInitializing, EditProposalCard, NoteCard, ThreadedComment, VoiceMessageCard};
use crate::hooks::{use_mute_block_cache, use_relay_subscription};
use crate::routes::Route;
use crate::services::aggregation::{
    fetch_interaction_counts_batch_partitioned, fetch_local_db_counts,
    invalidate_interaction_counts_batch, merge_counts_batch_into, stream_interaction_counts_since,
    InteractionCounts, InteractionStreamHandle, StreamDeltaRecorder,
};
use crate::stores::back_navigation;
use crate::stores::nostr_client;
use crate::stores::nostr_client::fetching::fetch_event_targeted;
use crate::utils::nips::nip19::parse_event_id;
use crate::stores::relay;
use crate::stores::relay::coverage::RelayPurpose;
use crate::utils::{
    build_thread_tree, event::is_voice_message, filter_replies_to_descendants,
    resolve_thread_root_id, ThreadNode,
};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::hooks::use_stale_guard::StaleGuard;

use super::replies::*;
use super::thread::*;


pub(super) async fn fetch_main_note(note_id: &str) -> std::result::Result<NostrEvent, String> {
    let parsed = parse_event_id(note_id).ok_or("Invalid note ID")?;
    fetch_event_targeted(parsed, Duration::from_secs(12))
        .await?
        .ok_or("Event not found".to_string())
}

pub(super) fn extract_relay_hints(note: &NostrEvent) -> Vec<(EventId, Option<String>)> {
    note.tags
        .iter()
        .filter_map(|tag| {
            if let Ok(Nip10Tag::Event { id, relay_hint, .. }) = Nip10Tag::try_from(tag) {
                let url = relay_hint.as_ref().map(|u| u.to_string());
                Some((id, url))
            } else {
                None
            }
        })
        .collect()
}

pub(super) fn extract_author_from_etags(note: &NostrEvent) -> HashMap<EventId, PublicKey> {
    let mut author_map = HashMap::new();
    for tag in note.tags.iter() {
        if let Ok(Nip10Tag::Event {
            id,
            public_key: Some(pk),
            ..
        }) = Nip10Tag::try_from(tag)
        {
            author_map.insert(id, pk);
        }
    }
    author_map
}

pub(super) struct ParentFetchResult {
    pub(super) parents: Vec<NostrEvent>,
    pub(super) missing_ids: HashSet<EventId>,
}

pub(super) async fn fetch_parents_with_hints(
    initial_ids: Vec<EventId>,
    clicked_note: &NostrEvent,
    max_depth: usize,
) -> std::result::Result<ParentFetchResult, String> {
    let mut all_parents = Vec::new();
    let mut fetched_ids: HashSet<EventId> = HashSet::new();
    fetched_ids.insert(clicked_note.id);

    let hints = extract_relay_hints(clicked_note);
    let mut hint_map: HashMap<EventId, String> = hints
        .into_iter()
        .filter_map(|(id, url)| url.map(|u| (id, u)))
        .collect();

    let clicked_author_hints = extract_author_from_etags(clicked_note);

    let mut ids_to_fetch: Vec<EventId> = initial_ids
        .into_iter()
        .filter(|id| !fetched_ids.contains(id))
        .collect();

    let client = nostr_client::get_client().ok_or("Client not initialized")?;

    for _ in 0..max_depth {
        if ids_to_fetch.is_empty() {
            break;
        }

        let mut new_events = Vec::new();

        // DB-first drain: pull cached ancestors before hitting relays
        if !ids_to_fetch.is_empty() {
            let db_filter = Filter::new()
                .ids(ids_to_fetch.clone())
                .kinds(vec![
                    Kind::TextNote,
                    Kind::VoiceMessage,
                    Kind::VoiceMessageReply,
                    Kind::Comment,
                ]);
            if let Ok(db_events) = client.database().query(db_filter).await {
                for e in db_events {
                    fetched_ids.insert(e.id);
                    new_events.push(e);
                }
                ids_to_fetch.retain(|id| !fetched_ids.contains(id));
            }
        }
        // Native nostrdb bridge (direct per-id lookup, bypasses SDK filter translation)
        #[cfg(feature = "native")]
        if !ids_to_fetch.is_empty() {
            let mut still_missing = Vec::new();
            for id in &ids_to_fetch {
                if let Some(event) = crate::stores::ndb::get_cached_event(&id.to_bytes()) {
                    fetched_ids.insert(event.id);
                    new_events.push(event);
                } else {
                    still_missing.push(*id);
                }
            }
            ids_to_fetch = still_missing;
        }

        let mut hinted_grouped: HashMap<String, Vec<EventId>> = HashMap::new();
        let mut unhinted_ids = Vec::new();

        for id in &ids_to_fetch {
            if let Some(url) = hint_map.get(id) {
                hinted_grouped
                    .entry(url.clone())
                    .or_default()
                    .push(*id);
            } else {
                unhinted_ids.push(*id);
            }
        }

        if !hinted_grouped.is_empty() {
            let hint_urls: Vec<String> = hinted_grouped.keys().cloned().collect();
            let ephemeral =
                relay::coverage::connect_ephemeral_relays_guarded(&client, &hint_urls).await;
            if !ephemeral.connected.is_empty() {
                let connected_set: HashSet<&str> =
                    ephemeral.connected.iter().map(String::as_str).collect();
                let futs: Vec<_> = hinted_grouped
                    .iter()
                    .filter(|(relay_url, _)| connected_set.contains(relay_url.as_str()))
                    .map(|(relay_url, ids)| {
                        let client = client.clone();
                        let relay_url = relay_url.clone();
                        let filter = Filter::new().ids(ids.clone()).kinds(vec![
                            Kind::TextNote,
                            Kind::VoiceMessage,
                            Kind::VoiceMessageReply,
                            Kind::Comment,
                        ]);
                        async move {
                            let res = relay::connection::fetch_events_from_relays(
                                &client,
                                filter,
                                vec![relay_url.clone()],
                                Duration::from_secs(5),
                            )
                            .await;
                            (relay_url, res)
                        }
                    })
                    .collect();
                for (relay_url, res) in futures::future::join_all(futs).await {
                    match res {
                        Ok(events) => new_events.extend(events),
                        Err(e) => log::warn!("Hinted relay fetch failed for {}: {}", relay_url, e),
                    }
                }
            }
            ephemeral.cleanup().await;

            let fetched_ids_this_round: HashSet<EventId> =
                new_events.iter().map(|e| e.id).collect();
            for ids in hinted_grouped.values() {
                for id in ids {
                    if !fetched_ids_this_round.contains(id) {
                        unhinted_ids.push(*id);
                    }
                }
            }
        }

        if !unhinted_ids.is_empty() {
            let mut remaining_unhinted = Vec::new();
            let mut author_targeted: HashMap<String, Vec<EventId>> = HashMap::new();

            for id in &unhinted_ids {
                if let Some(author) = clicked_author_hints.get(id) {
                    let relay_urls = relay::coverage::resolve_user_relays(
                        &author.to_hex(),
                        RelayPurpose::Write,
                    )
                    .await;
                    if !relay_urls.is_empty() {
                        for url in &relay_urls {
                            author_targeted
                                .entry(url.clone())
                                .or_default()
                                .push(*id);
                        }
                        continue;
                    }
                }
                remaining_unhinted.push(*id);
            }

            if !author_targeted.is_empty() {
                let author_urls: Vec<String> = author_targeted.keys().cloned().collect();
                let ephemeral =
                    relay::coverage::connect_ephemeral_relays_guarded(&client, &author_urls).await;
                if !ephemeral.connected.is_empty() {
                    let connected_set: HashSet<&str> =
                        ephemeral.connected.iter().map(String::as_str).collect();
                    let futs: Vec<_> = author_targeted
                        .iter()
                        .filter(|(relay_url, _)| connected_set.contains(relay_url.as_str()))
                        .map(|(relay_url, ids)| {
                            let client = client.clone();
                            let relay_url = relay_url.clone();
                            let filter = Filter::new().ids(ids.clone()).kinds(vec![
                                Kind::TextNote,
                                Kind::VoiceMessage,
                                Kind::VoiceMessageReply,
                                Kind::Comment,
                            ]);
                            async move {
                                let res = relay::connection::fetch_events_from_relays(
                                    &client,
                                    filter,
                                    vec![relay_url.clone()],
                                    Duration::from_secs(5),
                                )
                                .await;
                                (relay_url, res)
                            }
                        })
                        .collect();
                    for (relay_url, res) in futures::future::join_all(futs).await {
                        match res {
                            Ok(events) => new_events.extend(events),
                            Err(e) => {
                                log::warn!("Author relay fetch failed for {}: {}", relay_url, e)
                            }
                        }
                    }
                }
                ephemeral.cleanup().await;
            }

            let still_missing: Vec<EventId> = remaining_unhinted
                .iter()
                .filter(|id| !new_events.iter().any(|e| e.id == **id))
                .copied()
                .collect();

            if !still_missing.is_empty() {
                let clicked_relays = relay::coverage::resolve_user_relays(
                    &clicked_note.pubkey.to_hex(),
                    RelayPurpose::Write,
                )
                .await;
                if !clicked_relays.is_empty() {
                    let ephemeral =
                        relay::coverage::connect_ephemeral_relays_guarded(&client, &clicked_relays)
                            .await;
                    if !ephemeral.connected.is_empty() {
                        let filter = Filter::new().ids(still_missing.clone()).kinds(vec![
                            Kind::TextNote,
                            Kind::VoiceMessage,
                            Kind::VoiceMessageReply,
                            Kind::Comment,
                        ]);
                        match relay::connection::fetch_events_from_relays(
                            &client,
                            filter,
                            ephemeral.connected.clone(),
                            Duration::from_secs(5),
                        )
                        .await
                        {
                            Ok(events) => new_events.extend(events),
                            Err(e) => {
                                log::warn!("Clicked-author relay fetch failed: {}", e)
                            }
                        }
                    }
                    ephemeral.cleanup().await;
                }
            }

            let final_missing: Vec<EventId> = remaining_unhinted
                .iter()
                .filter(|id| !new_events.iter().any(|e| e.id == **id))
                .copied()
                .collect();

            if !final_missing.is_empty() {
                let filter = Filter::new().ids(final_missing).kinds(vec![
                    Kind::TextNote,
                    Kind::VoiceMessage,
                    Kind::VoiceMessageReply,
                    Kind::Comment,
                ]);
                if let Ok(events) =
                    nostr_client::fetch_events_db_merge(filter, Duration::from_secs(10)).await
                {
                    new_events.extend(events);
                }
            }
        }

        for id in &ids_to_fetch {
            fetched_ids.insert(*id);
        }

        for event in &new_events {
            relay::coverage::record_relay_list_from_event(event);
        }

        for parent in &new_events {
            for (id, url_opt) in extract_relay_hints(parent) {
                if let Some(url) = url_opt {
                    hint_map.entry(id).or_insert(url);
                }
            }
        }

        ids_to_fetch = new_events
            .iter()
            .filter_map(crate::utils::thread_tree::get_parent_id)
            .filter(|id| !fetched_ids.contains(id))
            .collect();

        all_parents.extend(new_events);
    }

    let missing_ids: HashSet<EventId> = ids_to_fetch
        .into_iter()
        .filter(|id| !fetched_ids.contains(id))
        .collect();

    Ok(ParentFetchResult {
        parents: dedup_replies(all_parents),
        missing_ids,
    })
}


pub(super) async fn fetch_parents_db(parent_ids: &[EventId]) -> Vec<NostrEvent> {
    if parent_ids.is_empty() {
        return Vec::new();
    }

    let Some(client) = nostr_client::get_client() else {
        return Vec::new();
    };

    let filter = Filter::new()
        .ids(parent_ids.iter().copied())
        .kinds(vec![
            Kind::TextNote,
            Kind::VoiceMessage,
            Kind::VoiceMessageReply,
            Kind::Comment,
        ]);

    let mut db_parents = Vec::new();

    if let Ok(events) = client.database().query(filter).await {
        db_parents.extend(events);
    }

    #[cfg(feature = "native")]
    {
        let found_ids: HashSet<EventId> = db_parents.iter().map(|e| e.id).collect();
        for id in parent_ids {
            if !found_ids.contains(id)
                && let Some(event) = crate::stores::ndb::get_cached_event(&id.to_bytes()) {
                    db_parents.push(event);
                }
        }
    }

    dedup_replies(db_parents)
}


pub(super) async fn retry_missing_parents(
    missing_ids: HashSet<EventId>,
    _thread_root_id: EventId,
    load_generation: StaleGuard,
    this_generation: u64,
    mut parent_events: Signal<Vec<NostrEvent>>,
) {
    let mut still_missing: Vec<EventId> = missing_ids.into_iter().collect();

    for attempt in 0..3 {
        if still_missing.is_empty() {
            break;
        }
        if load_generation.current() != this_generation {
            return;
        }

        crate::platform::timer::sleep_ms(2000).await;

        if load_generation.current() != this_generation {
            return;
        }

        log::info!(
            "Parent retry attempt {}: trying {} missing IDs",
            attempt + 1,
            still_missing.len()
        );

        let filter = Filter::new().ids(still_missing.clone()).kinds(vec![
            Kind::TextNote,
            Kind::VoiceMessage,
            Kind::VoiceMessageReply,
            Kind::Comment,
        ]);

        let found = match nostr_client::fetch_events_db_merge(
            filter,
            Duration::from_secs(10),
        )
        .await
        {
            Ok(events) => events,
            Err(_) => continue,
        };

        if found.is_empty() {
            continue;
        }

        let found_ids: HashSet<EventId> = found.iter().map(|e| e.id).collect();

        let mut current = parent_events.write();
        for event in &found {
            if !current.iter().any(|e| e.id == event.id) {
                current.push(event.clone());
            }
        }
        current.sort_by_key(|a| a.created_at);
        drop(current);

        still_missing.retain(|id| !found_ids.contains(id));

        log::info!(
            "Parent retry attempt {}: found {}, {} still missing",
            attempt + 1,
            found.len(),
            still_missing.len()
        );
    }
}

