use crate::stores::nostr_client::get_client;
use nostr_sdk::prelude::{EventId, Filter, Kind};
use serde::{Deserialize, Serialize};

const NOSTR_WINE_API: &str = "https://api.nostr.wine";
const MAX_TRENDING_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrendingNote {
    pub event: TrendingEvent,
    pub author: TrendingAuthor,
    pub profile: Option<TrendingProfile>,
    pub stats: Option<TrendingStats>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrendingEvent {
    pub id: String,
    pub pubkey: String,
    pub created_at: u64,
    pub kind: u16,
    pub tags: Vec<Vec<String>>,
    pub content: String,
    pub sig: String,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrendingAuthor {
    pub pubkey: String,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrendingProfile {
    pub name: Option<String>,
    pub display_name: Option<String>,
    pub picture: Option<String>,
    pub nip05: Option<String>,
    pub about: Option<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrendingStats {
    pub replies: Option<u32>,
    pub reactions: Option<u32>,
    pub reposts: Option<u32>,
    pub zaps: Option<u32>,
}
/// Response item from nostr.wine trending API
#[derive(Debug, Clone, Deserialize)]
struct NostrWineTrendingItem {
    event_id: String,
    replies: u32,
    reactions: u32,
    reposts: u32,
    zap_count: u32,
}
/// Fetch trending notes from nostr.wine API
/// Returns the top trending posts ordered by reactions
///
/// Parameters:
/// - limit: Number of events to return (1-200, default 10)
///
/// Note: Hours is fixed at 24 and order is fixed to "reactions" for best engagement signal.
pub async fn get_trending_notes(limit: Option<usize>) -> Result<Vec<TrendingNote>, String> {
    let limit = limit.unwrap_or(10).clamp(1, 200);
    let url = format!(
        "{}/trending?limit={}&hours=24&order=reactions",
        NOSTR_WINE_API, limit,
    );
    log::info!("Fetching trending from nostr.wine: {}", url);
    let client = crate::platform::http::http_client()?;
    let request = client
        .get(&url)
        .header(reqwest::header::ACCEPT, "application/json");
    let resp = crate::platform::http::send_with_timeout(request, "fetch trending from nostr.wine")
        .await?;
    if !resp.status().is_success() {
        return Err(format!("API returned status: {}", resp.status().as_u16()));
    }
    let bytes =
        crate::platform::http::read_response_bytes_bounded(resp, MAX_TRENDING_RESPONSE_BYTES)
            .await?;
    let trending_items: Vec<NostrWineTrendingItem> = serde_json::from_slice(&bytes)
        .map_err(|e| format!("Failed to deserialize trending items: {}", e))?;
    log::info!(
        "Got {} trending event IDs from nostr.wine",
        trending_items.len()
    );
    if trending_items.is_empty() {
        return Ok(Vec::new());
    }
    let stats_map: std::collections::HashMap<String, TrendingStats> = trending_items
        .iter()
        .map(|item| {
            (
                item.event_id.clone(),
                TrendingStats {
                    replies: Some(item.replies),
                    reactions: Some(item.reactions),
                    reposts: Some(item.reposts),
                    zaps: Some(item.zap_count),
                },
            )
        })
        .collect();
    let client = get_client().ok_or("Client not initialized")?;
    let event_ids: Vec<EventId> = trending_items
        .iter()
        .filter_map(|item| EventId::from_hex(&item.event_id).ok())
        .collect();
    let filter = Filter::new().ids(event_ids.clone()).kind(Kind::TextNote);
    let events = crate::stores::nostr_client::fetch_with_client(
        &client,
        crate::stores::nostr_client::FetchTarget::Auto(vec![filter]),
        crate::stores::nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch events: {}", e))?;
    log::info!("Fetched {} events from relays", events.len());
    let mut trending_notes: Vec<TrendingNote> = Vec::new();
    let events_map: std::collections::HashMap<String, _> =
        events.into_iter().map(|e| (e.id.to_hex(), e)).collect();
    for item in &trending_items {
        if let Some(event) = events_map.get(&item.event_id) {
            let stats = stats_map.get(&item.event_id).cloned();
            let tags: Vec<Vec<String>> = event
                .tags
                .iter()
                .map(|tag| tag.as_slice().iter().map(|s| s.to_string()).collect())
                .collect();
            let trending_event = TrendingEvent {
                id: event.id.to_hex(),
                pubkey: event.pubkey.to_hex(),
                created_at: event.created_at.as_secs(),
                kind: event.kind.as_u16(),
                tags,
                content: event.content.clone(),
                sig: event.sig.to_string(),
            };
            let author = TrendingAuthor {
                pubkey: event.pubkey.to_hex(),
            };
            trending_notes.push(TrendingNote {
                event: trending_event,
                author,
                profile: None,
                stats,
            });
        }
    }
    if trending_notes.len() < trending_items.len() {
        log::warn!(
            "Trending: only fetched {} of {} items from relays (missing {})",
            trending_notes.len(),
            trending_items.len(),
            trending_items.len() - trending_notes.len()
        );
    }
    log::info!(
        "Built {} trending notes from nostr.wine",
        trending_notes.len()
    );
    Ok(trending_notes)
}

/// Truncate content to a maximum length
pub fn truncate_content(content: &str, max_length: usize) -> String {
    if content.len() <= max_length {
        content.to_string()
    } else {
        let truncate_at = content
            .char_indices()
            .take_while(|(idx, _)| *idx < max_length)
            .last()
            .map(|(idx, ch)| idx + ch.len_utf8())
            .unwrap_or(0);
        format!("{}...", content[..truncate_at].trim())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deserializes_nostr_wine_trending_items() {
        let payload = br#"[{"event_id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","replies":3,"reactions":42,"reposts":7,"zap_count":5}]"#;
        let parsed: Vec<NostrWineTrendingItem> =
            serde_json::from_slice(payload).expect("valid nostr.wine JSON");
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].reactions, 42);
        assert_eq!(parsed[0].zap_count, 5);
    }
}
