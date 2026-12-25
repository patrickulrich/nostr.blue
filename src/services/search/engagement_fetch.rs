use crate::stores::nostr_client::NOSTR_CLIENT;
use crate::services::aggregation::{
    allowed_zap_recipients, prime_zap_recipient_keys_filtered, verified_zap_for_recipients,
};
use dioxus::prelude::ReadableExt;
use nostr_sdk::prelude::*;
use std::collections::{HashMap, HashSet};

const CHUNK_SIZE: usize = 100;

#[derive(Clone, Debug, Default)]
pub struct EngagementData {
    pub reaction_count: usize,
    pub repost_count: usize,
    pub zap_total_msat: u64,
}

pub async fn fetch_engagement(
    event_ids: &[EventId],
) -> std::result::Result<HashMap<EventId, EngagementData>, String> {
    if event_ids.is_empty() {
        return Ok(HashMap::new());
    }

    let client_opt = (*NOSTR_CLIENT.read()).clone();
    let client = match client_opt {
        Some(c) => c,
        None => return Err("Nostr client not initialized".to_string()),
    };

    let mut engagement: HashMap<EventId, EngagementData> = HashMap::new();
    for id in event_ids {
        engagement.insert(*id, EngagementData::default());
    }

    let chunks: Vec<Vec<EventId>> = event_ids
        .chunks(CHUNK_SIZE)
        .map(|c| c.to_vec())
        .collect();

    for chunk in chunks {
        let id_hexes: Vec<String> = chunk.iter().map(|id| id.to_hex()).collect();
        let filter = Filter::new()
            .kinds([Kind::Reaction, Kind::Repost, Kind::from(9735)])
            .custom_tags(
                SingleLetterTag::from_char('e').unwrap(),
                id_hexes.iter().map(|s| s.as_str()),
            )
            .limit(500);

        // Resolve legitimate zap recipients (`{ author } ∪ zap splits`) for
        // each anchor in this chunk from local DB + event_cache. Uncached
        // anchors fail closed (`&[]`).
        let mut allowed_by_id: HashMap<EventId, Vec<PublicKey>> = HashMap::new();
        if let Ok(anchor_events) = client
            .database()
            .query(Filter::new().ids(chunk.clone()))
            .await
        {
            for ev in anchor_events {
                allowed_by_id.insert(ev.id, allowed_zap_recipients(&ev));
            }
        }
        for id in &chunk {
            if !allowed_by_id.contains_key(id)
                && let Some(ev) = crate::stores::event_cache::get_note(id)
            {
                allowed_by_id.insert(*id, allowed_zap_recipients(&ev.event));
            }
        }
        let allowed_union: HashSet<PublicKey> = allowed_by_id
            .values()
            .flat_map(|pks| pks.iter().copied())
            .collect();

        match crate::stores::nostr_client::fetch_with_client(
            &client,
            crate::stores::nostr_client::FetchTarget::Auto(vec![filter]),
            crate::stores::nostr_client::FetchProfile::Ui,
        )
        .await
        {
            Ok(events) => {
                // Prime ONLY legitimate anchor recipients (never arbitrary attacker `p` tags).
                prime_zap_recipient_keys_filtered(&events, Some(&allowed_union)).await;
                let mut seen_reactions: HashSet<(EventId, PublicKey)> = HashSet::new();
                let mut seen_reposts: HashSet<(EventId, PublicKey)> = HashSet::new();
                let mut seen_zaps: HashSet<EventId> = HashSet::new();
                for event in events {
                    let target_id = extract_e_tag_event_id(&event);
                    if let Some(target_id) = target_id
                        && let Some(data) = engagement.get_mut(&target_id)
                    {
                        match event.kind.as_u16() {
                            // NIP-25: deduplicate reactions per (target, reactor pubkey) and ignore dislikes.
                            7 => {
                                let c = event.content.trim();
                                if c != "-"
                                    && c != "👎"
                                    && seen_reactions.insert((target_id, event.pubkey))
                                {
                                    data.reaction_count += 1;
                                }
                            }
                            6 => {
                                if seen_reposts.insert((target_id, event.pubkey)) {
                                    data.repost_count += 1;
                                }
                            }
                            // Only a verified receipt whose zap request
                            // references this note AND pays its author or split counts.
                            9735 if seen_zaps.insert(event.id) => {
                                let allowed = allowed_by_id
                                    .get(&target_id)
                                    .map(Vec::as_slice)
                                    .unwrap_or(&[]);
                                if let Some(zap) = verified_zap_for_recipients(
                                    &event,
                                    Some(&target_id),
                                    allowed,
                                ) {
                                    data.zap_total_msat += zap.amount_msats;
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            Err(e) => {
                log::debug!("Failed to fetch engagement for chunk: {}", e);
            }
        }
    }

    Ok(engagement)
}

fn extract_e_tag_event_id(event: &Event) -> Option<EventId> {
    // Per NIP-25, reactions (`kind:7`) place the reacted-to event in the LAST `e` tag.
    let e_tag = SingleLetterTag::from_char('e').unwrap();
    let cap_e_tag = SingleLetterTag::from_char('E').unwrap();
    if event.kind == Kind::Reaction {
        for tag in event.tags.iter().rev() {
            if (tag.single_letter_tag() == Some(e_tag)
                || tag.single_letter_tag() == Some(cap_e_tag))
                && let Some(content) = tag.content()
                && let Ok(id) = EventId::from_hex(content)
            {
                return Some(id);
            }
        }
        return None;
    }
    for tag in event.tags.iter() {
        if (tag.single_letter_tag() == Some(e_tag) || tag.single_letter_tag() == Some(cap_e_tag))
            && let Some(content) = tag.content()
            && let Ok(id) = EventId::from_hex(content)
        {
            return Some(id);
        }
    }
    None
}

