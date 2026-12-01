use crate::stores::nostr_client::NOSTR_CLIENT;
use crate::services::aggregation::{prime_zap_recipient_keys, verified_zap};
use dioxus::prelude::ReadableExt;
use nostr_sdk::prelude::*;
use std::collections::HashMap;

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

        match crate::stores::nostr_client::fetch_with_client(
            &client,
            crate::stores::nostr_client::FetchTarget::Auto(vec![filter]),
            crate::stores::nostr_client::FetchProfile::Ui,
        )
        .await
        {
            Ok(events) => {
                // Zap receipts can only be verified once their recipients'
                // LNURL provider keys are known: resolve them before counting.
                prime_zap_recipient_keys(&events).await;
                for event in events {
                    let target_id = extract_e_tag_event_id(&event);
                    if let Some(target_id) = target_id {
                        if let Some(data) = engagement.get_mut(&target_id) {
                            match event.kind.as_u16() {
                                7 => data.reaction_count += 1,
                                6 => data.repost_count += 1,
                                // Only a verified receipt whose zap request
                                // references this note contributes to the total.
                                9735 => {
                                    if let Some(zap) = verified_zap(&event, Some(&target_id)) {
                                        data.zap_total_msat += zap.amount_msats;
                                    }
                                }
                                _ => {}
                            }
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
    for tag in event.tags.iter() {
        if tag.single_letter_tag() == Some(SingleLetterTag::from_char('e').unwrap()) {
            if let Some(content) = tag.content() {
                if let Ok(id) = EventId::from_hex(content) {
                    return Some(id);
                }
            }
        }
        if tag.single_letter_tag() == Some(SingleLetterTag::from_char('E').unwrap()) {
            if let Some(content) = tag.content() {
                if let Ok(id) = EventId::from_hex(content) {
                    return Some(id);
                }
            }
        }
    }
    None
}

