use nostrblue_protocol::CompactSortExt;
use dioxus::prelude::*;
use nostr_sdk::prelude::*;
use nostr::event::Event as NostrEvent;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

use crate::stores::nostr_client;
use crate::stores::relay;
use crate::utils::resolve_thread_root_id;
use crate::hooks::use_stale_guard::StaleGuard;

use super::thread::*;

pub(super) fn dedup_replies(all_replies: Vec<NostrEvent>) -> Vec<NostrEvent> {
    let mut seen_ids = std::collections::HashSet::new();
    all_replies
        .into_iter()
        .filter(|event| seen_ids.insert(event.id))
        .collect()
}

pub(super) async fn fetch_author_relays_replies(
    event_id: EventId,
    root_author_pubkey: &PublicKey,
) -> Vec<NostrEvent> {
    let author_relays =
        crate::stores::relay::coverage::get_relays_for_pubkey(&root_author_pubkey.to_hex());
    if author_relays.is_empty() {
        return Vec::new();
    }
    let reply_filter = Filter::new()
        .kinds(vec![Kind::TextNote, Kind::Comment])
        .event(event_id)
        .limit(100);
    let Some(client) = nostr_client::get_client() else {
        return Vec::new();
    };
    let ephemeral = relay::coverage::connect_ephemeral_relays(&client, &author_relays).await;
    if ephemeral.connected.is_empty() {
        return Vec::new();
    }
    let result = relay::connection::fetch_events_from_relays(
        &client,
        reply_filter,
        ephemeral.connected.clone(),
        Duration::from_secs(5),
    )
    .await
    .unwrap_or_default();
    relay::coverage::cleanup_ephemeral_relays(&client, &ephemeral.newly_added).await;
    result
}

pub(super) async fn fetch_replies_from_root_inbox(
    root_event_id: EventId,
    root_author: &PublicKey,
) -> Vec<NostrEvent> {
    let kinds = vec![
        Kind::TextNote,
        Kind::Comment,
        Kind::VoiceMessage,
        Kind::VoiceMessageReply,
        Kind::Custom(crate::stores::nostr_client::edits::KIND_NOTE_EDIT),
        Kind::EventDeletion,
    ];
    let Some(client) = nostr_client::get_client() else {
        return Vec::new();
    };

    // 1. DB-first: surface cached root replies instantly
    let db_filter = Filter::new()
        .kinds(kinds.clone())
        .event(root_event_id)
        .limit(500);
    let mut result: Vec<NostrEvent> = client
        .database()
        .query(db_filter)
        .await
        .map(|events| events.into_iter().collect())
        .unwrap_or_default();

    // 2. Native nostrdb bridge (direct query, bypasses SDK filter translation)
    #[cfg(feature = "native")]
    {
        let bridge = crate::stores::ndb::get_cached_replies(&root_event_id, &kinds);
        result.extend(bridge);
    }

    // 3. Network: root author's NIP-65 read relays (freshness + completeness)
    let read_relays = crate::stores::relay::coverage::resolve_user_relays(
        &root_author.to_hex(),
        crate::stores::relay::coverage::RelayPurpose::Read,
    )
    .await;
    if !read_relays.is_empty() {
        let net_filter = Filter::new()
            .kinds(kinds)
            .event(root_event_id)
            .limit(500);
        let net = relay::connection::fetch_events_from_relays(
            &client,
            net_filter,
            read_relays,
            Duration::from_secs(5),
        )
        .await
        .unwrap_or_default();
        result.extend(net);
    }

    // 4. Dedup + client-side guard (drop events not referencing the root)
    let root_hex = root_event_id.to_hex();
    dedup_replies(result)
        .into_iter()
        .filter(|e| {
            e.id == root_event_id
                || e.tags.iter().any(|tag| {
                    let slice = tag.as_slice();
                    slice.first().map(|s| s.as_str()) == Some("e")
                        && slice.get(1).map(|s| s.as_str()) == Some(root_hex.as_str())
                })
        })
        .collect()
}

pub(super) fn merge_new_replies(
    new_events: Vec<NostrEvent>,
    mut replies: Signal<Vec<NostrEvent>>,
    mut reply_ids: Signal<HashSet<EventId>>,
    root_event_id: EventId,
) {
    let mut added = false;
    for event in new_events {
        if reply_ids.write().insert(event.id) {
            replies.write().push(event);
            added = true;
        }
    }
    if added {
        replies.write().sort_compact_by_key(|a| a.created_at);
        crate::utils::thread_tree::invalidate_thread_tree_cache(&root_event_id);
    }
}


pub(super) async fn fetch_replies_db(
    event_id: EventId,
) -> std::result::Result<Vec<NostrEvent>, String> {
    let Some(client) = nostr_client::get_client() else {
        return Err("Client not initialized".to_string());
    };
    let event_id_hex = event_id.to_hex();

    let filter_lower = Filter::new()
        .kinds(vec![
            Kind::TextNote,
            Kind::Comment,
            Kind::VoiceMessage,
            Kind::VoiceMessageReply,
            Kind::Custom(crate::stores::nostr_client::edits::KIND_NOTE_EDIT),
        ])
        .event(event_id)
        .limit(100);

    let upper_e_tag = SingleLetterTag::from_char('E').unwrap();
    let filter_upper = Filter::new()
        .kinds(vec![
            Kind::VoiceMessage,
            Kind::VoiceMessageReply,
            Kind::Comment,
        ])
        .custom_tag(upper_e_tag, event_id_hex)
        .limit(100);

    let (lower_db, upper_db) = tokio::join!(
        client.database().query(filter_lower),
        client.database().query(filter_upper),
    );

    let mut db_replies = Vec::new();
    if let Ok(events) = lower_db {
        db_replies.extend(events);
    }
    if let Ok(events) = upper_db {
        db_replies.extend(events);
    }

    #[cfg(feature = "native")]
    {
        let reply_kinds = vec![
            Kind::TextNote,
            Kind::VoiceMessage,
            Kind::VoiceMessageReply,
            Kind::Comment,
            Kind::Custom(crate::stores::nostr_client::edits::KIND_NOTE_EDIT),
        ];
        let bridge_replies = crate::stores::ndb::get_cached_replies(&event_id, &reply_kinds);
        log::debug!("fetch_replies_db: bridge cache found {} replies for {:?}", bridge_replies.len(), event_id.to_hex());
        db_replies.extend(bridge_replies);
    }

    Ok(dedup_replies(db_replies))
}

pub(super) struct BfsRepliesResult {
    pub(super) replies: Vec<NostrEvent>,
    pub(super) next_frontier: Vec<EventId>,
}

pub(super) async fn fetch_replies_from_relays(
    event_id: EventId,
    root_author_pubkey: Option<PublicKey>,
) -> std::result::Result<BfsRepliesResult, String> {
    let root_id = match resolve_root_from_self_or_tags(event_id).await {
        Some(id) => id,
        None => event_id,
    };
    fetch_replies_bfs(root_id, root_author_pubkey, 4).await
}

pub(super) async fn resolve_root_from_self_or_tags(event_id: EventId) -> Option<EventId> {
    let client = nostr_client::get_client()?;
    if let Ok(Some(event)) = client.database().event_by_id(&event_id).await {
        let root = resolve_thread_root_id(&event);
        if root.is_some() {
            return root;
        }
    }
    None
}

pub(super) async fn fetch_replies_bfs(
    root_event_id: EventId,
    root_author_pubkey: Option<PublicKey>,
    max_rounds: usize,
) -> std::result::Result<BfsRepliesResult, String> {
    let mut seen: HashSet<EventId> = HashSet::new();
    seen.insert(root_event_id);
    fetch_replies_bfs_from_frontier(
        vec![root_event_id],
        seen,
        Some(root_event_id),
        root_author_pubkey,
        max_rounds,
    )
    .await
}

pub(super) async fn fetch_deeper_replies_bfs(
    frontier: Vec<EventId>,
    already_seen: HashSet<EventId>,
    max_rounds: usize,
) -> std::result::Result<BfsRepliesResult, String> {
    fetch_replies_bfs_from_frontier(frontier, already_seen, None, None, max_rounds).await
}

async fn fetch_replies_bfs_from_frontier(
    initial_frontier: Vec<EventId>,
    mut seen: HashSet<EventId>,
    root_event_id: Option<EventId>,
    root_author_pubkey: Option<PublicKey>,
    max_rounds: usize,
) -> std::result::Result<BfsRepliesResult, String> {
    let mut all_replies = Vec::new();
    let mut ids_to_query: Vec<EventId> = initial_frontier;

    let reply_kinds = vec![
        Kind::TextNote,
        Kind::Comment,
        Kind::VoiceMessage,
        Kind::VoiceMessageReply,
        Kind::Custom(crate::stores::nostr_client::edits::KIND_NOTE_EDIT),
        Kind::EventDeletion,
    ];
    let comment_kinds = vec![
        Kind::VoiceMessage,
        Kind::VoiceMessageReply,
        Kind::Comment,
    ];
    let upper_e_tag = SingleLetterTag::from_char('E').unwrap();

    for round in 0..max_rounds {
        if ids_to_query.is_empty() {
            break;
        }
        log::info!(
            "BFS round {}: querying {} parent IDs",
            round + 1,
            ids_to_query.len()
        );

        let ids_hex: Vec<String> = ids_to_query.iter().map(|id| id.to_hex()).collect();

        // 500/round (engagement REQs are commonly limited to 1000
        // per relay): 200/round truncated busy threads to a fraction of
        // the badge's claimed reply count.
        let filter_lower = Filter::new()
            .kinds(reply_kinds.clone())
            .events(ids_to_query.clone())
            .limit(500);

        let filter_upper = Filter::new()
            .kinds(comment_kinds.clone())
            .custom_tags(upper_e_tag, ids_hex.clone())
            .limit(500);

        let (lower_result, upper_result, author_result) = tokio::join!(
            nostr_client::fetch_events_from_connected_relays(
                filter_lower,
                Duration::from_secs(5),
            ),
            nostr_client::fetch_events_from_connected_relays(
                filter_upper,
                Duration::from_secs(5),
            ),
            async {
                match (root_event_id, root_author_pubkey) {
                    (Some(root_id), Some(pk)) if round == 0 => {
                        fetch_author_relays_replies(root_id, &pk).await
                    }
                    _ => Vec::new(),
                }
            }
        );

        let mut round_new = Vec::new();
        if let Ok(replies) = lower_result {
            round_new.extend(replies);
        }
        if let Ok(replies) = upper_result {
            round_new.extend(replies);
        }
        round_new.extend(author_result);

        ids_to_query = Vec::new();
        for event in round_new {
            if seen.insert(event.id) {
                ids_to_query.push(event.id);
                all_replies.push(event);
            }
        }

        log::info!(
            "BFS round {}: found {} new replies (total {})",
            round + 1,
            ids_to_query.len(),
            all_replies.len()
        );
    }

    Ok(BfsRepliesResult {
        replies: dedup_replies(all_replies),
        next_frontier: ids_to_query,
    })
}

pub(super) async fn fetch_replies_phase2(
    event_id: EventId,
    reply_authors: HashSet<PublicKey>,
    replies_signal: Signal<Vec<NostrEvent>>,
    reply_ids_signal: Signal<HashSet<EventId>>,
    load_generation: StaleGuard,
    this_generation: u64,
) {
    if reply_authors.is_empty() {
        return;
    }
    let Some(client) = nostr_client::get_client() else {
        return;
    };
    let pubkeys: Vec<PublicKey> = reply_authors.into_iter().collect();

    let filter = Filter::new()
        .kind(Kind::RelayList)
        .authors(pubkeys.clone());
    let Ok(events) = client.database().query(filter).await else {
        return;
    };

    // Keep only the latest relay list per author (kind 10002 is replaceable)
    let mut latest_list: HashMap<PublicKey, &nostr::event::Event> = HashMap::new();
    for event in &events {
        match latest_list.entry(event.pubkey) {
            std::collections::hash_map::Entry::Occupied(mut occupied) => {
                if occupied.get().created_at < event.created_at {
                    occupied.insert(event);
                }
            }
            std::collections::hash_map::Entry::Vacant(vacant) => {
                vacant.insert(event);
            }
        }
    }

    let mut combined_relays: Vec<String> = Vec::new();
    let mut authors_with_relays = HashSet::new();

    for (pk, event) in &latest_list {
        let relays_map: HashMap<RelayUrl, Option<RelayMetadata>> =
            nostr::nips::nip65::extract_relay_list(event).collect();
        if !relays_map.is_empty() {
            let urls: Vec<String> = relays_map
                .iter()
                .filter(|(_, m)| m.is_none() || matches!(m, Some(RelayMetadata::Write)))
                .map(|(u, _)| u.to_string())
                .collect();
            combined_relays.extend(urls);
            authors_with_relays.insert(*pk);
        }
        relay::coverage::record_relay_list_from_event_by_map(pk, &relays_map);
    }

    let missing: Vec<String> = pubkeys
        .iter()
        .filter(|p| !authors_with_relays.contains(p))
        .map(|p| p.to_hex())
        .collect();

    let mut seen = HashSet::new();
    combined_relays.retain(|r| seen.insert(r.clone()));
    combined_relays.truncate(MAX_EPHEMERAL_RELAYS);

    if !combined_relays.is_empty() {
        let ephemeral = relay::coverage::connect_ephemeral_relays(&client, &combined_relays).await;
        if !ephemeral.connected.is_empty() {
            let reply_filter = Filter::new()
                .kinds(vec![
                    Kind::TextNote,
                    Kind::Comment,
                    Kind::VoiceMessage,
                    Kind::VoiceMessageReply,
                ])
                .event(event_id)
                .limit(100);
            if let Ok(events) = relay::connection::fetch_events_from_relays(
                &client,
                reply_filter,
                ephemeral.connected.clone(),
                Duration::from_secs(5),
            )
            .await
            {
                if load_generation.current() != this_generation {
                    relay::coverage::cleanup_ephemeral_relays(&client, &ephemeral.newly_added).await;
                    return;
                }
                log::info!("Phase 2: merging {} additional replies", events.len());
                merge_new_replies(events, replies_signal, reply_ids_signal, event_id);
            }
            relay::coverage::cleanup_ephemeral_relays(&client, &ephemeral.newly_added).await;
        }
    }

    if !missing.is_empty() {
        dioxus::prelude::spawn(async move {
            for chunk in missing.chunks(50) {
                let chunk_pks: Vec<PublicKey> = chunk
                    .iter()
                    .filter_map(|p| PublicKey::from_hex(p).ok())
                    .collect();
                if chunk_pks.is_empty() {
                    continue;
                }
                let filter = Filter::new()
                    .authors(chunk_pks)
                    .kind(Kind::RelayList);
                if let Some(c) = nostr_client::get_client()
                    && let Ok(events) = nostr_client::fetch_with_client(
                        &c,
                        nostr_client::FetchTarget::Auto(vec![filter]),
                        nostr_client::FetchProfile::Ui,
                    )
                    .await
                    {
                        for event in events {
                            relay::coverage::record_relay_list_from_event(&event);
                        }
                    }
            }
        });
    }
}

