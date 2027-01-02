use nostrblue_protocol::CompactSortExt;
use crate::platform::storage;
use crate::services::trending::{get_trending_notes, TrendingNote};
use crate::stores::{nostr_client, profiles, relay};
use nostr_sdk::prelude::{
    Event,
    Filter,
    Kind,
    PublicKey,
    SingleLetterTag,
    Timestamp,
};

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::Duration;

const NOSTR_ARCHIVES_API: &str = "https://api.nostrarchives.com";
const MAX_NOSTRARCHIVES_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
pub const DITTO_RELAY_URL: &str = "wss://relay.ditto.pub/";
const DITTO_STATS_PUBKEY: &str = "5f68e85ee174102ca8978eef302129f081f03456c884185d5ec1c1224ab633ea";
pub const HOT_POST_SOURCE_KEY: &str = "right_sidebar.hot_posts_source";
pub const TREND_SOURCE_KEY: &str = "right_sidebar.trend_source";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HotPostSource {
    NostrWine,
    Ditto,
    Nostrarchives,
}

impl HotPostSource {
    pub fn from_query(source: &str) -> Option<Self> {
        match source {
            "nostr_wine" => Some(Self::NostrWine),
            "ditto" => Some(Self::Ditto),
            "nostrarchives" => Some(Self::Nostrarchives),
            _ => None,
        }
    }

    pub fn query_value(self) -> &'static str {
        match self {
            Self::NostrWine => "nostr_wine",
            Self::Ditto => "ditto",
            Self::Nostrarchives => "nostrarchives",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::NostrWine => "nostr.wine",
            Self::Ditto => "Ditto",
            Self::Nostrarchives => "Nostrarchives",
        }
    }

    pub fn cycle(self, forward: bool) -> Self {
        match (self, forward) {
            (Self::NostrWine, true) => Self::Ditto,
            (Self::Ditto, true) => Self::Nostrarchives,
            (Self::Nostrarchives, true) => Self::NostrWine,
            (Self::Nostrarchives, false) => Self::Ditto,
            (Self::Ditto, false) => Self::NostrWine,
            (Self::NostrWine, false) => Self::Nostrarchives,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrendSource {
    Ditto,
    Nostrarchives,
}

impl TrendSource {
    #[cfg(test)]
    pub fn from_query(source: &str) -> Option<Self> {
        match source {
            "ditto" => Some(Self::Ditto),
            "nostrarchives" => Some(Self::Nostrarchives),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Ditto => "Ditto",
            Self::Nostrarchives => "Nostrarchives",
        }
    }

    pub fn cycle(self, forward: bool) -> Self {
        match (self, forward) {
            (Self::Ditto, true) => Self::Nostrarchives,
            (Self::Nostrarchives, true) => Self::Ditto,
            (Self::Nostrarchives, false) => Self::Ditto,
            (Self::Ditto, false) => Self::Nostrarchives,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum HotPostItem {
    NostrWine(TrendingNote),
    Ditto(Event),
    Nostrarchives(Event),
}

impl HotPostItem {
    /// Borrow the already-verified Nostr `Event` carried by this hot post item.
    pub fn event(&self) -> &Event {
        match self {
            Self::NostrWine(note) => &note.event,
            Self::Ditto(event) | Self::Nostrarchives(event) => event,
        }
    }

    /// Consume this item and return its verified Nostr `Event`.
    pub fn into_event(self) -> Event {
        match self {
            Self::NostrWine(note) => note.event,
            Self::Ditto(event) | Self::Nostrarchives(event) => event,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum TrendItem {
    Ditto(TrendingTagData),
    Nostrarchives(NostrarchivesTrendingTag),
}

#[derive(Clone, Debug, PartialEq)]
pub struct NostrarchivesTrendingTag {
    pub hashtag: String,
    pub count: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TrendingTagData {
    pub tag: String,
    pub accounts: u32,
    pub uses: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TrendingTagsResult {
    pub tags: Vec<TrendingTagData>,
    pub label_created_at: u64,
}

pub fn load_hot_post_source() -> HotPostSource {
    // Default matches the /trending route (issue #372: unified defaults).
    storage::get(HOT_POST_SOURCE_KEY).unwrap_or(HotPostSource::NostrWine)
}

pub fn save_hot_post_source(source: HotPostSource) -> Result<(), String> {
    storage::set(HOT_POST_SOURCE_KEY, &source)
}

pub fn load_trend_source() -> TrendSource {
    storage::get(TREND_SOURCE_KEY).unwrap_or(TrendSource::Nostrarchives)
}

pub fn save_trend_source(source: TrendSource) -> Result<(), String> {
    storage::set(TREND_SOURCE_KEY, &source)
}

pub async fn get_hot_posts(
    source: HotPostSource,
    limit: usize,
) -> Result<Vec<HotPostItem>, String> {
    match source {
        HotPostSource::NostrWine => Ok(get_trending_notes(Some(limit))
            .await?
            .into_iter()
            .map(HotPostItem::NostrWine)
            .collect()),
        HotPostSource::Ditto => {
            let events = fetch_ditto_events(
                Filter::new()
                    .kind(Kind::TextNote)
                    .search("sort:hot protocol:nostr")
                    .limit(limit),
                Duration::from_secs(8),
            )
            .await?;
            Ok(events.into_iter().map(HotPostItem::Ditto).collect())
        }
        HotPostSource::Nostrarchives => {
            let notes = get_nostrarchives_trending_notes(limit).await?;
            Ok(notes
                .into_iter()
                .map(HotPostItem::Nostrarchives)
                .collect())
        }
    }
}

fn ensure_nostrarchives_api_allowed(full_proxy_active: bool) -> Result<(), String> {
    if full_proxy_active {
        return Err(
            "Third-party Nostrarchives API disabled while Tor/SOCKS5 proxy is active".to_string(),
        );
    }
    Ok(())
}

pub async fn get_nostrarchives_trending_notes(limit: usize) -> Result<Vec<Event>, String> {
    ensure_nostrarchives_api_allowed(crate::platform::http::is_full_proxy_active())?;
    let url = format!("{}/v1/notes/trending?limit={}", NOSTR_ARCHIVES_API, limit);
    log::info!("Fetching trending from Nostrarchives: {}", url);

    let client = crate::platform::http::http_client()?;
    let request = client
        .get(&url)
        .header(reqwest::header::ACCEPT, "application/json");
    let resp =
        crate::platform::http::send_with_timeout(request, "fetch trending notes from Nostrarchives")
            .await?;
    if !resp.status().is_success() {
        return Err(format!(
            "Nostrarchives API returned status: {}",
            resp.status().as_u16()
        ));
    }
    let bytes = crate::platform::http::read_response_bytes_bounded(
        resp,
        MAX_NOSTRARCHIVES_RESPONSE_BYTES,
    )
    .await?;
    let response: NostrarchivesNotesResponse = serde_json::from_slice(&bytes)
        .map_err(|e| format!("Failed to deserialize nostrarchives response: {}", e))?;

    log::info!(
        "Got {} trending notes from Nostrarchives",
        response.notes.len()
    );

    let mut verified_events: Vec<Event> = Vec::with_capacity(response.notes.len());
    for n in response.notes {
        if let Some(event) = reconstruct_nostrarchives_event(&n.event) {
            verified_events.push(event);
        } else {
            log::warn!(
                "Hot posts: dropping unverified Nostrarchives event {}",
                n.event.id
            );
        }
    }

    // These events were fetched over HTTP, not the relay pool, so the SDK never
    // auto-saves them. Persist verified events now so a subsequent click-to-open
    // resolves instantly from the DB instead of reporting "Event not found".
    persist_nostrarchives_events(&verified_events).await;

    Ok(verified_events)
}

/// Reconstruct a Nostr `Event` from a Nostrarchives REST event payload and
/// verify its signature. Returns `None` if any numeric/JSON field is invalid
/// or the signature fails cryptographic verification.
fn reconstruct_nostrarchives_event(
    note: &nostrarchives_api_types::NostrarchivesEventResponse,
) -> Option<Event> {
    let created_at = u64::try_from(note.created_at).ok()?;
    let kind = u16::try_from(note.kind).ok()?;
    let json = serde_json::json!({
        "id": note.id,
        "pubkey": note.pubkey,
        "created_at": created_at,
        "kind": kind,
        "tags": note.tags,
        "content": note.content,
        "sig": note.sig,
    });
    let event = serde_json::from_value::<Event>(json).ok()?;
    event.verify().ok()?;
    Some(event)
}

/// Best-effort save verified Nostrarchives events to the SDK database.
/// Failures are logged and skipped; they never propagate to the caller.
async fn persist_nostrarchives_events(events: &[Event]) {
    let Some(client) = nostr_client::get_client() else {
        return;
    };
    let db = client.database();
    let mut saved = 0;
    for event in events {
        match db.save_event(event).await {
            Ok(status) if status.is_success() => saved += 1,
            Ok(_) => {}
            Err(e) => log::warn!("Hot posts: save_event failed for {}: {}", event.id, e),
        }
    }
    if saved > 0 {
        log::info!("Hot posts: persisted {} Nostrarchives events to DB", saved);
    }
}

pub async fn get_nostrarchives_trending_tags(
    limit: usize,
) -> Result<Vec<NostrarchivesTrendingTag>, String> {
    ensure_nostrarchives_api_allowed(crate::platform::http::is_full_proxy_active())?;
    let url = format!(
        "{}/v1/hashtags/trending?limit={}",
        NOSTR_ARCHIVES_API, limit
    );
    log::info!("Fetching trending hashtags from Nostrarchives: {}", url);

    let client = crate::platform::http::http_client()?;
    let request = client
        .get(&url)
        .header(reqwest::header::ACCEPT, "application/json");
    let resp = crate::platform::http::send_with_timeout(
        request,
        "fetch trending hashtags from Nostrarchives",
    )
    .await?;
    if !resp.status().is_success() {
        return Err(format!(
            "Nostrarchives API returned status: {}",
            resp.status().as_u16()
        ));
    }
    let bytes = crate::platform::http::read_response_bytes_bounded(
        resp,
        MAX_NOSTRARCHIVES_RESPONSE_BYTES,
    )
    .await?;
    let response: NostrarchivesHashtagsResponse = serde_json::from_slice(&bytes)
        .map_err(|e| format!("Failed to deserialize nostrarchives hashtags: {}", e))?;

    log::info!(
        "Got {} trending hashtags from Nostrarchives",
        response.hashtags.len()
    );

    Ok(response
        .hashtags
        .into_iter()
        .map(|h| NostrarchivesTrendingTag {
            hashtag: h.hashtag,
            count: h.count.max(0) as u64,
        })
        .collect())
}

pub async fn get_ditto_trending_tags(limit: usize) -> Result<TrendingTagsResult, String> {
    let stats_pubkey = PublicKey::from_hex(DITTO_STATS_PUBKEY)
        .map_err(|e| format!("Invalid Ditto stats pubkey: {e}"))?;
    let label_filter = Filter::new()
        .kind(Kind::Custom(1985))
        .author(stats_pubkey)
        .custom_tag(
            SingleLetterTag::UPPERCASE_L,
            "pub.ditto.trends",
        )
        .custom_tag(SingleLetterTag::LOWERCASE_L, "#t")
        .limit(1);

    let mut events = fetch_ditto_events(label_filter, Duration::from_secs(8)).await?;
    events.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
    let Some(event) = events.into_iter().next() else {
        return Ok(TrendingTagsResult {
            tags: Vec::new(),
            label_created_at: 0,
        });
    };

    let mut tags: Vec<TrendingTagData> = event.tags.iter().filter_map(parse_trending_tag).collect();
    tags.sort_compact_by(|a, b| b.uses.cmp(&a.uses).then_with(|| a.tag.cmp(&b.tag)));
    tags.truncate(limit);

    Ok(TrendingTagsResult {
        tags,
        label_created_at: event.created_at.as_secs(),
    })
}

pub async fn get_ditto_tag_sparklines(
    tags: &[String],
    label_created_at: u64,
) -> Result<HashMap<String, Vec<u32>>, String> {
    if tags.is_empty() || label_created_at == 0 {
        return Ok(HashMap::new());
    }

    let stats_pubkey = PublicKey::from_hex(DITTO_STATS_PUBKEY)
        .map_err(|e| format!("Invalid Ditto stats pubkey: {e}"))?;
    let mut series: HashMap<String, Vec<u32>> = tags
        .iter()
        .map(|tag| (tag.to_lowercase(), vec![0; 7]))
        .collect();
    let day_ranges = generate_sparkline_days(label_created_at);
    let (Some(&(min_since, _)), Some(&(_, max_until))) = (day_ranges.first(), day_ranges.last())
    else {
        return Ok(series);
    };

    // Single batched REQ across all tags and the full 7-day window instead of `tags.len() * 7` serial REQs.
    let tags_lower: Vec<String> = series.keys().cloned().collect();
    let filter = Filter::new()
        .kind(Kind::Custom(1985))
        .author(stats_pubkey)
        .custom_tag(SingleLetterTag::UPPERCASE_L, "pub.ditto.trends")
        .custom_tag(SingleLetterTag::LOWERCASE_L, "#t")
        .hashtags(tags_lower)
        .since(min_since)
        .until(max_until)
        .limit(250);
    let mut events = fetch_ditto_events(filter, Duration::from_secs(8)).await?;
    events.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));

    let mut filled: std::collections::HashSet<(String, usize)> = std::collections::HashSet::new();
    for event in &events {
        let Some(slot_index) = day_ranges
            .iter()
            .position(|(since, until)| event.created_at >= *since && event.created_at <= *until)
        else {
            continue;
        };
        for entry in event.tags.iter().filter_map(parse_trending_tag) {
            if let Some(bucket) = series.get_mut(&entry.tag)
                && filled.insert((entry.tag, slot_index))
            {
                bucket[slot_index] = entry.uses;
            }
        }
    }

    Ok(series)
}

pub async fn prefetch_author_profiles(items: &[HotPostItem]) {
    let pubkeys: Vec<PublicKey> = items.iter().map(|item| item.event().pubkey).collect();
    if !pubkeys.is_empty() {
        crate::utils::profile_prefetch::prefetch_pubkeys(pubkeys).await;
    }
}

async fn fetch_ditto_events(filter: Filter, timeout: Duration) -> Result<Vec<Event>, String> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    if !relay::ensure_connected(&client, DITTO_RELAY_URL).await {
        return Err("Failed to connect to relay.ditto.pub".to_string());
    }

    relay::fetch_events_from_relays(&client, filter, vec![DITTO_RELAY_URL.to_string()], timeout)
        .await
}

fn parse_trending_tag(tag: &nostr::event::Tag) -> Option<TrendingTagData> {
    let values = tag.as_slice();
    if values.first().map(|item| item.as_ref()) != Some("t") {
        return None;
    }
    let tag_name = values.get(1)?.to_string().to_lowercase();
    let accounts = values.get(3)?.parse::<u32>().ok()?;
    let uses = values.get(4)?.parse::<u32>().ok()?;
    Some(TrendingTagData {
        tag: tag_name,
        accounts,
        uses,
    })
}

fn generate_sparkline_days(label_created_at: u64) -> Vec<(Timestamp, Timestamp)> {
    let dt = chrono::DateTime::from_timestamp(label_created_at as i64, 0)
        .or_else(|| {
            chrono::DateTime::from_timestamp(crate::platform::timestamp::now_secs() as i64, 0)
        })
        .unwrap_or_default();
    let midnight = dt.date_naive().and_hms_opt(0, 0, 0).unwrap();
    let mut days = Vec::with_capacity(7);
    for i in (0..7).rev() {
        let since = midnight - chrono::TimeDelta::days(i as i64);
        let until = since + chrono::TimeDelta::days(1);
        days.push((
            Timestamp::from_secs(since.and_utc().timestamp() as u64),
            Timestamp::from_secs(until.and_utc().timestamp() as u64),
        ));
    }
    days
}

pub fn profile_display_name(pubkey: &str) -> String {
    profiles::PROFILE_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(pubkey)
        .map(|profile| profile.get_display_name())
        .unwrap_or_else(|| crate::utils::truncate_pubkey(pubkey))
}

pub fn profile_avatar(pubkey: &str) -> String {
    profiles::PROFILE_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(pubkey)
        .map(|profile| profile.get_avatar_url())
        .unwrap_or_else(|| nostrblue_protocol::identicon::identicon_data_url(pubkey))
}

mod nostrarchives_api_types {
    use serde::Deserialize;

    #[derive(Debug, Clone, Deserialize)]
    pub(super) struct NostrarchivesNotesResponse {
        pub notes: Vec<NostrarchivesNoteResponse>,
    }

    #[derive(Debug, Clone, Deserialize)]
    pub struct NostrarchivesNoteResponse {
        pub event: NostrarchivesEventResponse,
    }

    #[derive(Debug, Clone, Deserialize)]
    pub struct NostrarchivesEventResponse {
        pub id: String,
        pub pubkey: String,
        pub created_at: i64,
        pub kind: i32,
        pub content: String,
        pub sig: String,
        pub tags: Vec<Vec<String>>,
    }

    #[derive(Debug, Clone, Deserialize)]
    pub struct NostrarchivesHashtagsResponse {
        pub hashtags: Vec<NostrarchivesHashtagResponse>,
    }

    #[derive(Debug, Clone, Deserialize)]
    pub struct NostrarchivesHashtagResponse {
        pub hashtag: String,
        pub count: i64,
    }
}

use nostrarchives_api_types::{NostrarchivesHashtagsResponse, NostrarchivesNotesResponse};

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;
    use nostr_sdk::prelude::{EventBuilder, Keys, Tag};


    #[test]
    fn parses_ditto_trending_tag() {
        let tag = nostr::event::Tag::parse(["t", "nostr", "", "12", "34"]).unwrap();
        let parsed = parse_trending_tag(&tag).unwrap();
        assert_eq!(parsed.tag, "nostr");
        assert_eq!(parsed.accounts, 12);
        assert_eq!(parsed.uses, 34);
    }

    #[test]
    fn sparkline_days_cover_seven_buckets() {
        let days = generate_sparkline_days(1_700_000_000);
        assert_eq!(days.len(), 7);
        assert!(days.windows(2).all(|window| window[0].1 == window[1].0));
    }

    #[test]
    fn hot_post_source_cycle_forward() {
        assert_eq!(
            HotPostSource::NostrWine.cycle(true),
            HotPostSource::Ditto
        );
        assert_eq!(
            HotPostSource::Ditto.cycle(true),
            HotPostSource::Nostrarchives
        );
        assert_eq!(
            HotPostSource::Nostrarchives.cycle(true),
            HotPostSource::NostrWine
        );
    }

    #[test]
    fn hot_post_source_cycle_backward() {
        assert_eq!(
            HotPostSource::NostrWine.cycle(false),
            HotPostSource::Nostrarchives
        );
        assert_eq!(
            HotPostSource::Nostrarchives.cycle(false),
            HotPostSource::Ditto
        );
        assert_eq!(
            HotPostSource::Ditto.cycle(false),
            HotPostSource::NostrWine
        );
    }

    #[test]
    fn trend_source_cycle() {
        assert_eq!(TrendSource::Ditto.cycle(true), TrendSource::Nostrarchives);
        assert_eq!(TrendSource::Nostrarchives.cycle(true), TrendSource::Ditto);
        assert_eq!(TrendSource::Nostrarchives.cycle(false), TrendSource::Ditto);
        assert_eq!(TrendSource::Ditto.cycle(false), TrendSource::Nostrarchives);
    }

    #[test]
    fn hot_post_source_from_query() {
        assert_eq!(
            HotPostSource::from_query("nostrarchives"),
            Some(HotPostSource::Nostrarchives)
        );
        assert_eq!(HotPostSource::from_query("unknown"), None);
    }

    #[test]
    fn trend_source_from_query() {
        assert_eq!(
            TrendSource::from_query("nostrarchives"),
            Some(TrendSource::Nostrarchives)
        );
        assert_eq!(TrendSource::from_query("unknown"), None);
    }

    #[test]
    fn reconstruct_nostrarchives_event_roundtrip() {
        // Build a real signed event, then reconstruct it from its raw fields
        // exactly as the Nostrarchives REST payload provides them. This guards
        // the serde field contract (created_at as u64, kind, tags shape, sig)
        // that persist_nostrarchives_notes relies on.
        let keys = Keys::generate();
        let event = EventBuilder::new(Kind::TextNote, "hello hot posts")
            .tags(vec![Tag::parse(["t", "nostr"]).unwrap()])
            .finalize(&keys)
            .unwrap();

        let note = nostrarchives_api_types::NostrarchivesEventResponse {
            id: event.id.to_hex(),
            pubkey: event.pubkey.to_hex(),
            created_at: event.created_at.as_secs() as i64,
            kind: event.kind.as_u16() as i32,
            content: event.content.clone(),
            sig: event.sig.to_string(),
            tags: event
                .tags
                .clone()
                .into_iter()
                .map(|t| t.to_vec())
                .collect(),
        };

        let reconstructed = reconstruct_nostrarchives_event(&note)
            .expect("valid event should reconstruct and verify");
        assert_eq!(reconstructed.id, event.id);
        assert_eq!(reconstructed.pubkey, event.pubkey);
        assert_eq!(reconstructed.kind, event.kind);
        assert_eq!(reconstructed.content, event.content);
        assert!(reconstructed.verify().is_ok());

        // HotPostItem::Nostrarchives carries the verified Event directly without lossy DTO rebuild.
        let item = HotPostItem::Nostrarchives(reconstructed.clone());
        assert_eq!(item.into_event(), reconstructed);
    }

    #[test]
    fn reconstruct_nostrarchives_event_rejects_bad_sig_and_out_of_range_fields() {
        let keys = Keys::generate();
        let event = EventBuilder::new(Kind::TextNote, "tampered")
            .finalize(&keys)
            .unwrap();
        // Replace the signature with garbage while keeping the id intact.
        let mut note = nostrarchives_api_types::NostrarchivesEventResponse {
            id: event.id.to_hex(),
            pubkey: event.pubkey.to_hex(),
            created_at: event.created_at.as_secs() as i64,
            kind: event.kind.as_u16() as i32,
            content: event.content.clone(),
            sig: "0".repeat(128),
            tags: Vec::new(),
        };
        // The id was computed over the real signature's payload, so a bogus sig
        // must fail verification (id recomputation may also fail first).
        assert!(reconstruct_nostrarchives_event(&note).is_none());

        // An incorrect id (doesn't match the payload) should also be rejected.
        note.id = "f".repeat(64);
        assert!(reconstruct_nostrarchives_event(&note).is_none());

        // Negative created_at or out-of-range kind must be rejected cleanly (no unchecked casts).
        let mut bad_kind = note.clone();
        bad_kind.kind = -1;
        assert!(reconstruct_nostrarchives_event(&bad_kind).is_none());
        bad_kind.kind = i32::from(u16::MAX) + 1;
        assert!(reconstruct_nostrarchives_event(&bad_kind).is_none());
        let mut neg_ts = note;
        neg_ts.created_at = -10;
        assert!(reconstruct_nostrarchives_event(&neg_ts).is_none());
    }

    #[test]
    fn deserializes_nostrarchives_notes_and_hashtags_payloads() {
        let notes_json = br#"{"notes":[{"event":{"id":"abc","pubkey":"def","created_at":1700000000,"kind":1,"content":"hi","sig":"sig","tags":[["t","nostr"]]}}]}"#;
        let parsed_notes: NostrarchivesNotesResponse =
            serde_json::from_slice(notes_json).expect("valid nostrarchives notes JSON");
        assert_eq!(parsed_notes.notes.len(), 1);
        assert_eq!(parsed_notes.notes[0].event.content, "hi");

        let tags_json = br#"{"hashtags":[{"hashtag":"nostr","count":123}]}"#;
        let parsed_tags: NostrarchivesHashtagsResponse =
            serde_json::from_slice(tags_json).expect("valid nostrarchives hashtags JSON");
        assert_eq!(parsed_tags.hashtags.len(), 1);
        assert_eq!(parsed_tags.hashtags[0].hashtag, "nostr");
        assert_eq!(parsed_tags.hashtags[0].count, 123);
    }

    #[test]
    fn nostrarchives_api_fails_closed_when_full_proxy_is_active() {
        assert!(ensure_nostrarchives_api_allowed(false).is_ok());
        let err = ensure_nostrarchives_api_allowed(true)
            .expect_err("Nostrarchives REST API must fail closed under full Tor/SOCKS5 proxy");
        assert!(err.contains("Tor/SOCKS5 proxy"));
    }
}
