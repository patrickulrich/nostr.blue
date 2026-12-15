//! NIP-84: Highlights
//!
//! Kind 9802 events for highlighting content from articles, URLs, or other sources.
//! The `.content` field contains the highlighted text, with source references in tags.
#![cfg_attr(not(feature = "scripture"), allow(dead_code))]
use crate::utils::event::{tag_value};
use crate::stores::nostr_client;
use nostr::event::Event as NostrEvent;
use nostr_sdk::prelude::*;
/// NIP-84 Highlights use Kind 9802
pub const KIND_HIGHLIGHT: u16 = 9802;
/// Get the Kind for highlights (no built-in Kind::Highlight in SDK)
pub fn highlight_kind() -> Kind {
    Kind::Custom(KIND_HIGHLIGHT)
}
/// Parsed highlight from a Kind 9802 event
#[derive(Clone, Debug, PartialEq)]
pub struct Highlight {
    /// Original Nostr event
    pub event: NostrEvent,
    /// The highlighted text (from event content)
    pub content: String,
    /// Context tag - surrounding text or reference (e.g., "John 3:16 (BSB)")
    pub context: Option<String>,
    /// Comment tag - user's commentary on the highlight
    pub comment: Option<String>,
    /// Parsed source from a/e/r tags
    pub source: HighlightSource,
    /// Attributed authors from `p` tags with `"author"` role (NIP-84)
    pub authors: Vec<String>,
    /// Attributed editors from `p` tags with `"editor"` role (NIP-84)
    pub editors: Vec<String>,
    /// Optional NIP-73 external content identifier (`i` tag)
    pub external_id: Option<String>,
    /// Author's pubkey (hex)
    pub pubkey: String,
    /// Created timestamp (unix seconds)
    pub created_at: u64,
}
/// Source of the highlighted content
#[derive(Clone, Debug, PartialEq)]
pub enum HighlightSource {
    /// Nostr article reference (from "a" tag) - format: "kind:pubkey:identifier"
    Article {
        coordinate: String,
        relay_hint: Option<String>,
    },
    /// Nostr event reference (from "e" tag)
    Event {
        event_id: String,
        relay_hint: Option<String>,
    },
    /// URL reference (from "r" tag)
    Url(String),
    /// No source specified
    Unknown,
}
impl HighlightSource {
    /// Returns the URL if this is a URL source
    pub fn as_url(&self) -> Option<&str> {
        match self {
            HighlightSource::Url(url) => Some(url),
            _ => None,
        }
    }
}
/// Parse a Kind 9802 event into a Highlight struct
pub fn parse_highlight(event: &NostrEvent) -> Option<Highlight> {
    if event.kind.as_u16() != KIND_HIGHLIGHT {
        return None;
    }
    if event.verify().is_err() {
        log::warn!("Invalid highlight event signature: {}", event.id);
        return None;
    }
    let content = event.content.clone();
    let context = tag_value(event, "context");
    let comment = tag_value(event, "comment");
    let source = parse_highlight_source(event);
    let (authors, editors) = parse_highlight_roles(event);
    let external_id = tag_value(event, "i");
    Some(Highlight {
        event: event.clone(),
        content,
        context,
        comment,
        source,
        authors,
        editors,
        external_id,
        pubkey: event.pubkey.to_hex(),
        created_at: event.created_at.as_secs(),
    })
}

/// Extract attributed `author` and `editor` pubkeys from NIP-84 `p` tags.
fn parse_highlight_roles(event: &NostrEvent) -> (Vec<String>, Vec<String>) {
    let mut authors = Vec::new();
    let mut editors = Vec::new();
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(|s| s.as_str()) != Some("p") {
            continue;
        }
        let Some(pk) = slice.get(1).filter(|s| !s.is_empty()) else {
            continue;
        };
        let role = slice
            .get(3)
            .map(String::as_str)
            .or_else(|| slice.get(2).map(String::as_str).filter(|s| *s == "author" || *s == "editor"));
        match role {
            Some("author") if !authors.contains(pk) => authors.push(pk.clone()),
            Some("editor") if !editors.contains(pk) => editors.push(pk.clone()),
            _ => {}
        }
    }
    (authors, editors)
}

/// Extract source reference from highlight event tags per NIP-84.
///
/// Standard NIP-84 `a` and `e` tags carry no `"source"` marker (`["a", coord, relay]` /
/// `["e", id, relay]`); `r` tags may carry an optional `"source"` marker (`["r", url, "source"]`)
/// or be unmarked (`["r", url]`). When multiple tags of the same kind exist, one explicitly
/// marked `"source"` is preferred, falling back to the first unmarked tag.
fn parse_highlight_source(event: &NostrEvent) -> HighlightSource {
    let clean_relay_hint = |slot2: Option<&String>| -> Option<String> {
        slot2
            .map(String::as_str)
            .filter(|s| !s.is_empty() && *s != "source" && *s != "mention")
            .map(str::to_string)
    };

    // 1. Addressable `a` tag (prefer explicit "source", else first unmarked/non-mention)
    let mut fallback_a: Option<HighlightSource> = None;
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(|s| s.as_str()) != Some("a") {
            continue;
        }
        let Some(coord) = slice.get(1).filter(|s| !s.is_empty()) else {
            continue;
        };
        if slice.iter().skip(2).any(|s| s == "mention") {
            continue;
        }
        let candidate = HighlightSource::Article {
            coordinate: coord.clone(),
            relay_hint: clean_relay_hint(slice.get(2)),
        };
        if slice.iter().skip(2).any(|s| s == "source") {
            return candidate;
        }
        if fallback_a.is_none() {
            fallback_a = Some(candidate);
        }
    }
    if let Some(src) = fallback_a {
        return src;
    }

    // 2. Event `e` tag (prefer explicit "source", else first unmarked/non-mention)
    let mut fallback_e: Option<HighlightSource> = None;
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(|s| s.as_str()) != Some("e") {
            continue;
        }
        let Some(id) = slice.get(1).filter(|s| !s.is_empty()) else {
            continue;
        };
        if slice.iter().skip(2).any(|s| s == "mention") {
            continue;
        }
        let candidate = HighlightSource::Event {
            event_id: id.clone(),
            relay_hint: clean_relay_hint(slice.get(2)),
        };
        if slice.iter().skip(2).any(|s| s == "source") {
            return candidate;
        }
        if fallback_e.is_none() {
            fallback_e = Some(candidate);
        }
    }
    if let Some(src) = fallback_e {
        return src;
    }

    // 3. Reference `r` tag (prefer explicit "source", else first unmarked/non-mention)
    let mut fallback_r: Option<HighlightSource> = None;
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(|s| s.as_str()) != Some("r") {
            continue;
        }
        let Some(url) = slice.get(1).filter(|s| !s.is_empty()) else {
            continue;
        };
        if slice.get(2).map(|s| s.as_str()) == Some("mention") {
            continue;
        }
        if slice.iter().skip(2).any(|s| s == "source") {
            return HighlightSource::Url(url.clone());
        }
        if fallback_r.is_none() {
            fallback_r = Some(HighlightSource::Url(url.clone()));
        }
    }
    if let Some(src) = fallback_r {
        return src;
    }

    HighlightSource::Unknown
}
/// Check if event has a specific hashtag
pub fn has_hashtag(event: &NostrEvent, hashtag: &str) -> bool {
    event.tags.iter().any(|tag| {
        let slice = tag.as_slice();
        slice.first().map(|s| s.as_str()) == Some("t")
            && slice.get(1).map(|s| s.as_str()) == Some(hashtag)
    })
}
/// Fetch highlights by a specific user
pub async fn fetch_user_highlights(pubkey: &PublicKey) -> Result<Vec<Highlight>, String> {
    let client = nostr_client::get_client().ok_or("Nostr client not initialized")?;
    nostr_client::ensure_relays_ready(&client).await;
    let filter = Filter::new()
        .author(*pubkey)
        .kind(highlight_kind())
        .limit(100);
    let events = nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(vec![filter]),
        nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch highlights: {}", e))?;
    let mut highlights: Vec<Highlight> = events.iter().filter_map(parse_highlight).collect();
    highlights.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    Ok(highlights)
}
/// Fetch highlights for a specific URL (r tag)
pub async fn fetch_highlights_by_url(url: &str) -> Result<Vec<Highlight>, String> {
    let client = nostr_client::get_client().ok_or("Nostr client not initialized")?;
    nostr_client::ensure_relays_ready(&client).await;
    let filter = Filter::new()
        .kind(highlight_kind())
        .reference(url)
        .limit(100);
    let events = nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(vec![filter]),
        nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch highlights: {}", e))?;
    let mut highlights: Vec<Highlight> = events.iter().filter_map(parse_highlight).collect();
    highlights.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    Ok(highlights)
}
/// Fetch highlights by authors (for Following feed)
///
/// Uses fast fetch (bypasses gossip) for many-author queries to avoid 30+ second timeouts.
pub async fn fetch_highlights_by_authors(
    authors: Vec<PublicKey>,
    limit: usize,
    until: Option<u64>,
) -> Result<Vec<Highlight>, String> {
    let client = nostr_client::get_client().ok_or("Nostr client not initialized")?;
    nostr_client::ensure_relays_ready(&client).await;
    let mut filter = Filter::new()
        .authors(authors)
        .kind(highlight_kind())
        .limit(limit);
    if let Some(ts) = until {
        filter = filter.until(Timestamp::from_secs(ts));
    }
    let relays = client.relays().all().await;
    let connected_urls: Vec<nostr::types::url::RelayUrl> = relays
        .iter()
        .filter(|(_, r)| r.status() == nostr_sdk::relay::RelayStatus::Connected)
        .filter_map(|(url, _)| nostr::types::url::RelayUrl::parse(url.as_str()).ok())
        .collect();
    let events = if connected_urls.is_empty() {
        log::warn!("No connected relays for highlights, falling back to gossip");
        nostr_client::fetch_with_client(
            &client,
            nostr_client::FetchTarget::Auto(vec![filter.clone()]),
            nostr_client::FetchProfile::Std,
        )
        .await
    } else {
        log::info!(
            "Fast fetching highlights from {} connected relays",
            connected_urls.len()
        );
        let targets: Vec<_> = connected_urls
            .into_iter()
            .map(|u| (u, vec![filter.clone()]))
            .collect();
        nostr_client::fetch_with_client(
            &client,
            nostr_client::FetchTarget::Targeted(targets),
            nostr_client::FetchProfile::Std,
        )
        .await
    }
    .map_err(|e| format!("Failed to fetch highlights: {}", e))?;
    let mut highlights: Vec<Highlight> = events.iter().filter_map(parse_highlight).collect();
    highlights.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    Ok(highlights)
}
/// Fetch global highlights (discovery feed)
pub async fn fetch_global_highlights(
    limit: usize,
    until: Option<u64>,
) -> Result<Vec<Highlight>, String> {
    let client = nostr_client::get_client().ok_or("Nostr client not initialized")?;
    nostr_client::ensure_relays_ready(&client).await;
    let mut filter = Filter::new().kind(highlight_kind()).limit(limit);
    if let Some(ts) = until {
        filter = filter.until(Timestamp::from_secs(ts));
    }
    let events = nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(vec![filter]),
        nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch highlights: {}", e))?;
    let mut highlights: Vec<Highlight> = events.iter().filter_map(parse_highlight).collect();
    highlights.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    Ok(highlights)
}
/// Build spec-compliant NIP-84 tags for a highlight event.
pub(crate) fn build_highlight_tags(
    source: &HighlightSource,
    context: Option<&str>,
    comment: Option<&str>,
    hashtags: &[&str],
) -> Result<Vec<Tag>, String> {
    let mut tags = Vec::new();
    match source {
        HighlightSource::Article {
            coordinate,
            relay_hint,
        } => {
            let mut tag_parts = vec!["a".to_string(), coordinate.clone()];
            if let Some(relay) = relay_hint.as_deref().filter(|s| !s.is_empty()) {
                tag_parts.push(relay.to_string());
            }
            tags.push(Tag::parse(&tag_parts).map_err(|e| e.to_string())?);
        }
        HighlightSource::Event {
            event_id,
            relay_hint,
        } => {
            let mut tag_parts = vec!["e".to_string(), event_id.clone()];
            if let Some(relay) = relay_hint.as_deref().filter(|s| !s.is_empty()) {
                tag_parts.push(relay.to_string());
            }
            tags.push(Tag::parse(&tag_parts).map_err(|e| e.to_string())?);
        }
        HighlightSource::Url(url) => {
            tags.push(Tag::custom('r', vec![url.as_str(), "source"]));
        }
        HighlightSource::Unknown => {}
    }
    if let Some(ctx) = context
        && !ctx.trim().is_empty() {
            tags.push(Tag::custom("context", [ctx.to_string()]));
        }
    if let Some(cmt) = comment
        && !cmt.trim().is_empty() {
            tags.push(Tag::custom("comment", [cmt.to_string()]));
        }
    for hashtag in hashtags {
        if !hashtag.trim().is_empty() {
            tags.push(Tag::hashtag(*hashtag));
        }
    }
    Ok(tags)
}

/// Create and publish a highlight event
/// Uses proper nostr-sdk Tag helpers where available
pub async fn create_highlight(
    content: &str,
    source: HighlightSource,
    context: Option<&str>,
    comment: Option<&str>,
    hashtags: Vec<&str>,
) -> Result<EventId, String> {
    let client = nostr_client::get_client().ok_or("Nostr client not initialized")?;
    if !nostr_client::has_signer() {
        return Err("No signer attached - please sign in".to_string());
    }
    nostr_client::ensure_relays_ready(&client).await;
    let tags = build_highlight_tags(&source, context, comment, &hashtags)?;
    let builder = EventBuilder::new(highlight_kind(), content).tags(tags);
    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other("highlight".to_string()),
    )
    .await
    .map_err(|e| format!("Failed to sign: {}", e))?;
    let event_id = event.id;
    Ok(event_id)
}
/// Check if a highlight is a Bible highlight (has "bible" hashtag or nostr.blue/bible URL)
pub fn is_bible_highlight(highlight: &Highlight) -> bool {
    let has_bible_tag = has_hashtag(&highlight.event, "bible");
    let has_bible_url = matches!(
        &highlight.source,
        HighlightSource::Url(url)
        if url.contains("nostr.blue/bible")
    );
    has_bible_tag || has_bible_url
}
/// Filter highlights to only Bible highlights
pub fn filter_bible_highlights(highlights: Vec<Highlight>) -> Vec<Highlight> {
    highlights.into_iter().filter(is_bible_highlight).collect()
}

/// Check if a highlight is a Quran highlight (has "quran" hashtag or nostr.blue/quran URL)
pub fn is_quran_highlight(highlight: &Highlight) -> bool {
    let has_quran_tag = has_hashtag(&highlight.event, "quran");
    let has_quran_url = matches!(
        &highlight.source,
        HighlightSource::Url(url)
        if url.contains("nostr.blue/quran")
    );
    has_quran_tag || has_quran_url
}

/// Filter highlights to only Quran highlights
pub fn filter_quran_highlights(highlights: Vec<Highlight>) -> Vec<Highlight> {
    highlights.into_iter().filter(is_quran_highlight).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;

    #[test]
    fn parses_standard_unmarked_nip84_sources_roles_and_i_tag() {
        let keys = Keys::generate();
        let author_pk = Keys::generate().public_key().to_hex();
        let editor_pk = Keys::generate().public_key().to_hex();
        let coord = format!("30023:{}:slug", author_pk);

        let ev = EventBuilder::new(highlight_kind(), "highlighted quote")
            .tags(vec![
                Tag::parse(["a", &coord, "wss://relay.example.com"]).unwrap(),
                Tag::parse(["p", &author_pk, "", "author"]).unwrap(),
                Tag::parse(["p", &editor_pk, "", "editor"]).unwrap(),
                Tag::parse(["i", "isbn:9780765382030"]).unwrap(),
            ])
            .finalize(&keys)
            .unwrap();

        let h = parse_highlight(&ev).expect("valid highlight");
        assert_eq!(
            h.source,
            HighlightSource::Article {
                coordinate: coord,
                relay_hint: Some("wss://relay.example.com".to_string()),
            }
        );
        assert_eq!(h.authors, vec![author_pk]);
        assert_eq!(h.editors, vec![editor_pk]);
        assert_eq!(h.external_id.as_deref(), Some("isbn:9780765382030"));
    }

    #[test]
    fn parses_unmarked_r_tag_and_writes_clean_a_e_tags_without_source_in_relay_slot() {
        let keys = Keys::generate();
        let url_ev = EventBuilder::new(highlight_kind(), "web quote")
            .tag(Tag::parse(["r", "https://example.com/post"]).unwrap())
            .finalize(&keys)
            .unwrap();
        let parsed = parse_highlight(&url_ev).unwrap();
        assert_eq!(
            parsed.source,
            HighlightSource::Url("https://example.com/post".to_string())
        );

        let coord = format!("30023:{}:my-doc", keys.public_key().to_hex());
        let tags = build_highlight_tags(
            &HighlightSource::Article {
                coordinate: coord.clone(),
                relay_hint: None,
            },
            None,
            None,
            &[],
        )
        .unwrap();
        assert_eq!(tags[0].as_slice(), &["a", coord.as_str()]);

        let ev_id = EventId::from_byte_array([0x55; 32]).to_hex();
        let e_tags = build_highlight_tags(
            &HighlightSource::Event {
                event_id: ev_id.clone(),
                relay_hint: Some("wss://relay.example.com".to_string()),
            },
            None,
            None,
            &[],
        )
        .unwrap();
        assert_eq!(
            e_tags[0].as_slice(),
            &["e", ev_id.as_str(), "wss://relay.example.com"]
        );
    }
}
