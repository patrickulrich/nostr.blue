use crate::stores::nostr_client::get_client;
use nostr_sdk::prelude::{Event, EventId, Filter, Kind};
use serde::{Deserialize, Serialize};

const NOSTR_WINE_API: &str = "https://api.nostr.wine";
const MAX_TRENDING_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrendingNote {
    pub event: Event,
    pub author: TrendingAuthor,
    pub profile: Option<TrendingProfile>,
    pub stats: Option<TrendingStats>,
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
fn ensure_trending_api_allowed(full_proxy_active: bool) -> Result<(), String> {
    if full_proxy_active {
        return Err(
            "Third-party trending API disabled while Tor/SOCKS5 proxy is active".to_string(),
        );
    }
    Ok(())
}

/// Fetch trending notes from nostr.wine API
/// Returns the top trending posts ordered by reactions
///
/// Parameters:
/// - limit: Number of events to return (1-200, default 10)
///
/// Note: Hours is fixed at 24 and order is fixed to "reactions" for best engagement signal.
pub async fn get_trending_notes(limit: Option<usize>) -> Result<Vec<TrendingNote>, String> {
    ensure_trending_api_allowed(crate::platform::http::is_full_proxy_active())?;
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
            if event.verify().is_err() {
                log::warn!(
                    "Trending: skipping unverified nostr.wine event {}",
                    event.id.to_hex()
                );
                continue;
            }
            let stats = stats_map.get(&item.event_id).cloned();
            let author = TrendingAuthor {
                pubkey: event.pubkey.to_hex(),
            };
            trending_notes.push(TrendingNote {
                event: event.clone(),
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

    #[test]
    fn trending_api_fails_closed_when_full_proxy_is_active() {
        assert!(ensure_trending_api_allowed(false).is_ok());
        let err = ensure_trending_api_allowed(true)
            .expect_err("nostr.wine REST API must fail closed under full Tor/SOCKS5 proxy");
        assert!(err.contains("Tor/SOCKS5 proxy"));
    }
}
