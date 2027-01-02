//! Podcast RSS Feed Parser
//!
//! Parses Podcasting 2.0 RSS feeds with full namespace support including:
//! - Standard RSS podcast fields
//! - podcast:value (V4V Lightning payments)
//! - podcast:chapters (JSON chapters)
//! - podcast:transcript
//! - podcast:soundbite
//! - podcast:person
//! - podcast:funding
//!
//! Reference: https://github.com/Podcastindex-org/podcast-namespace
#[cfg(target_arch = "wasm32")]
use nostrblue_platform::http::http_client;
#[cfg(not(target_arch = "wasm32"))]
use nostrblue_platform::http::{pinned_http_client, resolve_and_validate_public_host, REQUEST_TIMEOUT};
use nostrblue_platform::http::{
    is_onion_host, is_proxy_active, read_response_json_bounded, read_response_text_bounded,
    send_with_timeout,
};
use nostrblue_protocol::podcast::{
    ChaptersFile, FundingLink, Person, Soundbite, TranscriptRef, ValueBlock, ValueRecipient,
    ValueRemoteItem, ValueTimeSplit,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

/// Maximum podcast RSS XML body size (10 MiB).
const MAX_RSS_FEED_BYTES: usize = 10 * 1024 * 1024;
/// Maximum podcast JSON chapters or transcript body size (2 MiB).
const MAX_CHAPTERS_OR_TRANSCRIPT_BYTES: usize = 2 * 1024 * 1024;
/// Maximum XML nesting depth accepted when parsing untrusted RSS feeds (`W4-P1-13`).
const MAX_XML_DEPTH: usize = 64;
const MAX_CATEGORIES: usize = 64;
const MAX_EPISODES_PER_FEED: usize = 5_000;
const MAX_LIVE_ITEMS_PER_FEED: usize = 64;
const MAX_PERSONS: usize = 64;
const MAX_TRANSCRIPTS_PER_EPISODE: usize = 32;
const MAX_SOUNDBITES_PER_EPISODE: usize = 64;
const MAX_PODROLL_ITEMS: usize = 256;
const MAX_VALUE_TIME_SPLITS: usize = 512;
/// Podcasting 2.0 `podcast:guid` UUIDv5 namespace (`ead4c236-bf58-58c6-a2c6-a6b28d128cb6`).
const PODCAST_GUID_NAMESPACE: [u8; 16] = [
    0xea, 0xd4, 0xc2, 0x36, 0xbf, 0x58, 0x58, 0xc6, 0xa2, 0xc6, 0xa6, 0xb2, 0x8d, 0x12, 0x8c, 0xb6,
];
/// Maximum redirect hops followed on native podcast RSS / chapter downloads.
#[cfg(not(target_arch = "wasm32"))]
const MAX_PODCAST_REDIRECTS: usize = 5;

/// Validate a podcast RSS / chapters URL against SSRF, embedded credentials,
/// control characters, and clearnet `.onion` DNS leaks (both `http://*.onion`
/// and `https://*.onion` are blocked when `allow_onion == false`).
fn validate_podcast_url(raw: &str, allow_onion: bool) -> Result<url::Url, String> {
    if raw.bytes().any(|b| b.is_ascii_control()) {
        return Err("Invalid or empty URL".to_string());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|b| b.is_ascii_whitespace()) {
        return Err("Invalid or empty URL".to_string());
    }
    let parsed = nostrblue_protocol::validation::validate_public_media_download_url(
        trimmed,
        allow_onion,
    )?;
    if parsed.host_str().is_some_and(is_onion_host) && !allow_onion {
        return Err(".onion podcast URLs require an active Tor/SOCKS5 proxy".to_string());
    }
    Ok(parsed)
}

/// Fetch a podcast RSS or chapters URL with per-hop native DNS-rebinding IP
/// pinning (`resolve_and_validate_public_host` + `pinned_http_client`),
/// HTTPS-to-HTTP downgrade protection, and `.onion` DNS-leak prevention.
async fn fetch_podcast_response(
    url: &str,
    context: &str,
) -> Result<(reqwest::Response, String), String> {
    let allow_onion = is_proxy_active();
    let initial = validate_podcast_url(url, allow_onion)?;

    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut current = initial;
        let mut had_https = current.scheme() == "https";
        for hop in 0..=MAX_PODCAST_REDIRECTS {
            if current.scheme() == "https" {
                had_https = true;
            }
            let host = current
                .host_str()
                .ok_or_else(|| "Podcast URL missing host".to_string())?;
            let client = if is_onion_host(host) {
                if !allow_onion {
                    return Err(".onion podcast URLs require an active Tor/SOCKS5 proxy".to_string());
                }
                pinned_http_client(host, &[], false, REQUEST_TIMEOUT)?
            } else {
                let port = current
                    .port_or_known_default()
                    .ok_or_else(|| "Podcast URL missing port".to_string())?;
                let addrs = resolve_and_validate_public_host(
                    host,
                    port,
                    nostrblue_protocol::validation::is_non_public_ip,
                )
                .await?;
                pinned_http_client(host, &addrs, false, REQUEST_TIMEOUT)?
            };
            let response = send_with_timeout(client.get(current.as_str()), context).await?;
            if response.status().is_redirection() {
                if hop == MAX_PODCAST_REDIRECTS {
                    return Err("Too many redirects".to_string());
                }
                let loc = response
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(|| "Redirect response missing Location header".to_string())?;
                if loc.bytes().any(|b| b.is_ascii_control()) {
                    return Err("Redirect Location header contains control characters".to_string());
                }
                let next = current
                    .join(loc.trim())
                    .map_err(|e| format!("Invalid redirect target URL: {e}"))?;
                if had_https && next.scheme() == "http" {
                    return Err("Blocked insecure HTTPS-to-HTTP redirect downgrade".to_string());
                }
                current = validate_podcast_url(next.as_str(), allow_onion)
                    .map_err(|e| format!("Blocked unsafe redirect target: {e}"))?;
                continue;
            }
            return Ok((response, current.to_string()));
        }
        Err("Too many redirects".to_string())
    }

    #[cfg(target_arch = "wasm32")]
    {
        let initial_was_https = initial.scheme() == "https";
        let fetch_url = initial.to_string();
        let client = http_client().map_err(|e| format!("HTTP client init failed: {}", e))?;
        let response = send_with_timeout(client.get(&fetch_url), context).await?;
        let landed = validate_podcast_url(response.url().as_str(), false)
            .map_err(|e| format!("Blocked unsafe redirect target: {e}"))?;
        if initial_was_https && landed.scheme() == "http" {
            return Err("Blocked insecure HTTPS-to-HTTP redirect downgrade".to_string());
        }
        Ok((response, landed.to_string()))
    }
}

/// Full Podcasting 2.0 podcast representation
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RssPodcast {
    /// Podcast GUID (from podcast:guid or generated)
    pub guid: String,
    /// Podcast title
    pub title: String,
    /// Podcast description
    pub description: Option<String>,
    /// Author/owner
    pub author: Option<String>,
    /// Cover image URL
    pub image: Option<String>,
    /// Website link
    pub link: Option<String>,
    /// Language code
    pub language: Option<String>,
    /// iTunes categories
    pub categories: Vec<String>,
    /// Episodes
    pub episodes: Vec<RssEpisode>,
    /// Live items (`<podcast:liveItem>`)
    #[serde(default)]
    pub live_items: Vec<RssLiveItem>,
    /// RSS feed URL
    pub feed_url: String,
    /// Funding links (podcast:funding)
    pub funding: Vec<FundingLink>,
    /// V4V Lightning payments (podcast:value)
    pub value: Option<ValueBlock>,
    /// Is the feed locked (podcast:locked)
    pub locked: bool,
    /// Medium type: audio, video, music, etc. (podcast:medium)
    pub medium: Option<String>,
    /// Show-level hosts (podcast:person)
    pub persons: Vec<Person>,
    /// Trailer info (podcast:trailer)
    pub trailer: Option<TrailerInfo>,
    /// License (podcast:license)
    pub license: Option<String>,
    /// Recommended shows (podcast:podroll)
    pub podroll: Vec<PodrollItem>,
    /// Explicit content flag
    pub explicit: bool,
}
/// Podcasting 2.0 episode representation
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RssEpisode {
    /// Episode GUID
    pub guid: String,
    /// Episode title
    pub title: String,
    /// Episode description/show notes
    pub description: Option<String>,
    /// Audio file URL
    pub enclosure_url: String,
    /// Audio MIME type
    pub enclosure_type: String,
    /// File length in bytes
    pub enclosure_length: Option<u64>,
    /// Publication date (RFC 2822)
    pub pub_date: Option<String>,
    /// Duration in seconds
    pub duration: Option<u64>,
    /// Episode image URL
    pub image: Option<String>,
    /// Season number
    pub season: Option<u32>,
    /// Episode number
    pub episode_number: Option<u32>,
    /// Episode type: full, trailer, bonus
    pub episode_type: Option<String>,
    /// Chapters URL (podcast:chapters) - JSON format
    pub chapters_url: Option<String>,
    /// Transcripts (podcast:transcript)
    pub transcripts: Vec<TranscriptRef>,
    /// Soundbites (podcast:soundbite)
    pub soundbites: Vec<Soundbite>,
    /// Episode-level guests (podcast:person)
    pub persons: Vec<Person>,
    /// Episode-level V4V override (podcast:value)
    pub value: Option<ValueBlock>,
    /// Location (podcast:location)
    pub location: Option<String>,
    /// Alternate enclosures (podcast:alternateEnclosure)
    pub alternate_enclosures: Vec<AlternateEnclosure>,
    /// Episode-level funding links (podcast:funding)
    #[serde(default)]
    pub funding: Vec<FundingLink>,
}
/// Alternate enclosure for different formats/bitrates
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AlternateEnclosure {
    /// Media URL
    pub url: String,
    /// MIME type
    pub enclosure_type: String,
    /// File length in bytes
    pub length: Option<u64>,
    /// Bitrate in kbps
    pub bitrate: Option<u32>,
    /// Is this the default enclosure
    pub default: bool,
    /// Title/label
    pub title: Option<String>,
}
/// Trailer reference
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrailerInfo {
    /// Trailer URL
    pub url: String,
    /// Publication date
    pub pub_date: Option<String>,
    /// File length in bytes
    pub length: Option<u64>,
    /// MIME type
    pub media_type: Option<String>,
    /// Season this trailer is for
    pub season: Option<u32>,
}
/// Content link inside `<podcast:liveItem>` (`<podcast:contentLink href="...">Label</podcast:contentLink>`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveContentLink {
    pub href: String,
    pub label: Option<String>,
}
/// Podcasting 2.0 `<podcast:liveItem>` entry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RssLiveItem {
    /// Lowercased status: `"pending"`, `"live"`, or `"ended"`
    pub status: String,
    /// ISO-8601 start timestamp attribute
    pub start: Option<String>,
    /// ISO-8601 end timestamp attribute
    pub end: Option<String>,
    /// Live item GUID
    pub guid: String,
    /// Live item title
    pub title: String,
    /// Live item description
    pub description: Option<String>,
    /// Live item image URL
    pub image: Option<String>,
    /// Primary `<enclosure>` URL
    pub enclosure_url: String,
    /// Primary `<enclosure>` MIME type
    pub enclosure_type: String,
    /// Primary `<enclosure>` length
    pub enclosure_length: Option<u64>,
    /// Alternate enclosures (`<podcast:alternateEnclosure>`)
    #[serde(default)]
    pub alternate_enclosures: Vec<AlternateEnclosure>,
    /// Content links (`<podcast:contentLink>`)
    #[serde(default)]
    pub content_links: Vec<LiveContentLink>,
    /// Live item persons (`<podcast:person>`)
    #[serde(default)]
    pub persons: Vec<Person>,
    /// Live item V4V override (`<podcast:value>`)
    #[serde(default)]
    pub value: Option<ValueBlock>,
}
/// Podroll recommendation
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PodrollItem {
    /// Podcast GUID
    pub guid: String,
    /// RSS feed URL
    pub feed_url: Option<String>,
}
/// Fetch and parse a podcast RSS feed
pub async fn fetch_podcast_feed(url: &str) -> Result<RssPodcast, String> {
    log::info!("Fetching RSS feed from: {}", url);
    if url.trim().is_empty() {
        return Err("RSS feed URL is empty".to_string());
    }
    let (response, fetch_url) = fetch_podcast_response(url, "fetch RSS feed")
        .await
        .map_err(|e| format!("Blocked or failed RSS feed fetch: {e}"))?;
    if !response.status().is_success() {
        return Err(format!("HTTP {} from {}", response.status(), fetch_url));
    }
    let xml = read_response_text_bounded(response, MAX_RSS_FEED_BYTES)
        .await
        .map_err(|e| format!("Failed to read response from {}: {}", fetch_url, e))?;
    log::info!("Successfully fetched RSS feed ({} bytes)", xml.len());
    parse_podcast_feed(&xml, url)
}
/// Unescape and normalize an XML attribute value per XML 1.0 so signed URLs
/// and text attributes decode `&amp;`, `&lt;`, `&gt;`, `&quot;`, `&apos;`, and
/// numeric character references cleanly.
fn unescape_attr_value(attr: &quick_xml::events::attributes::Attribute<'_>) -> String {
    attr.normalized_value(quick_xml::XmlVersion::Implicit1_0)
        .map(|v| v.into_owned())
        .unwrap_or_else(|_| attr.value.to_string())
}

/// Resolve a `quick-xml 0.42` `Event::GeneralRef` (numeric character references,
/// predefined XML entities, and common HTML entities seen in RSS feeds).
fn resolve_general_ref(e: &quick_xml::events::BytesRef<'_>) -> String {
    if let Ok(Some(ch)) = e.resolve_char_ref() {
        return ch.to_string();
    }
    if let Some(resolved) = quick_xml::escape::resolve_predefined_entity(e.as_ref()) {
        return resolved.to_string();
    }
    match e.as_ref() {
        "nbsp" => "\u{00A0}".to_string(),
        "mdash" => "\u{2014}".to_string(),
        "ndash" => "\u{2013}".to_string(),
        "rsquo" => "\u{2019}".to_string(),
        "lsquo" => "\u{2018}".to_string(),
        "rdquo" => "\u{201D}".to_string(),
        "ldquo" => "\u{201C}".to_string(),
        "hellip" => "\u{2026}".to_string(),
        "copy" => "\u{00A9}".to_string(),
        other => format!("&{other};"),
    }
}

/// Parse RSS XML into a RssPodcast
pub fn parse_podcast_feed(xml: &str, feed_url: &str) -> Result<RssPodcast, String> {
    use quick_xml::events::Event;
    use quick_xml::Reader;
    let mut reader = Reader::from_str(xml);
    // Keep `trim_text(false)` so whitespace adjacent to `Event::GeneralRef`
    // (e.g. `Rock &amp; Roll`) or `Event::CData` is preserved until committed on
    // `Event::End`, where each element's accumulated text is trimmed once.
    reader.config_mut().expand_empty_elements = true;
    let mut podcast = RssPodcast {
        guid: String::new(),
        title: String::new(),
        description: None,
        author: None,
        image: None,
        link: None,
        language: None,
        categories: Vec::new(),
        episodes: Vec::new(),
        live_items: Vec::new(),
        feed_url: feed_url.to_string(),
        funding: Vec::new(),
        value: None,
        locked: false,
        medium: None,
        persons: Vec::new(),
        trailer: None,
        license: None,
        podroll: Vec::new(),
        explicit: false,
    };
    let mut categories_seen: HashSet<String> = HashSet::new();
    let mut element_stack: Vec<String> = Vec::new();
    let mut text_buf = String::new();
    let mut in_channel = false;
    let mut in_item = false;
    let mut in_image = false;
    let mut in_value = false;
    let mut in_alt_enclosure = false;
    let mut in_podroll = false;
    let mut live_item_depth: usize = 0;
    let mut in_live_value = false;
    let mut in_live_alt_enclosure = false;
    let mut value_time_split_depth: usize = 0;
    let mut current_time_split: Option<ValueTimeSplit> = None;
    let mut current_channel_value: Option<ValueBlock> = None;
    let mut current_episode_value: Option<ValueBlock> = None;
    let mut current_live_value: Option<ValueBlock> = None;
    let mut current_episode: Option<RssEpisode> = None;
    let mut current_live_item: Option<RssLiveItem> = None;
    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                if element_stack.len() >= MAX_XML_DEPTH {
                    return Err(format!(
                        "RSS XML exceeds maximum nesting depth ({MAX_XML_DEPTH})"
                    ));
                }
                let name = e.name().as_ref().to_string();
                text_buf.clear();
                element_stack.push(name.clone());

                // Isolate `<podcast:liveItem>` completely so live-stream metadata,
                // artwork, persons, and V4V blocks never clobber channel metadata.
                if live_item_depth > 0 {
                    if name == "podcast:liveItem" {
                        live_item_depth += 1;
                    } else if live_item_depth == 1 {
                        match name.as_str() {
                            "enclosure" => {
                                if let Some(ref mut live) = current_live_item {
                                    for attr in e.attributes().flatten() {
                                        let key = attr.key.as_ref();
                                        let value = unescape_attr_value(&attr);
                                        match key {
                                            "url" => live.enclosure_url = value,
                                            "type" => live.enclosure_type = value,
                                            "length" => {
                                                live.enclosure_length = value.trim().parse().ok()
                                            }
                                            _ => {}
                                        }
                                    }
                                }
                            }
                            "podcast:alternateEnclosure" => {
                                in_live_alt_enclosure = true;
                                if let Some(ref mut live) = current_live_item
                                    && live.alternate_enclosures.len() < 32
                                {
                                    live.alternate_enclosures
                                        .push(parse_alternate_enclosure_element(e));
                                }
                            }
                            "podcast:source" if in_live_alt_enclosure => {
                                if let Some(ref mut live) = current_live_item
                                    && let Some(alt) = live.alternate_enclosures.last_mut()
                                    && alt.url.is_empty()
                                {
                                    for attr in e.attributes().flatten() {
                                        if attr.key.as_ref() == "uri" {
                                            let uri =
                                                unescape_attr_value(&attr).trim().to_string();
                                            if !uri.is_empty() {
                                                alt.url = uri;
                                                break;
                                            }
                                        }
                                    }
                                }
                            }
                            "podcast:contentLink" => {
                                if let Some(ref mut live) = current_live_item
                                    && live.content_links.len() < 32
                                {
                                    let mut href = String::new();
                                    for attr in e.attributes().flatten() {
                                        if attr.key.as_ref() == "href" {
                                            href = unescape_attr_value(&attr).trim().to_string();
                                        }
                                    }
                                    if !href.is_empty() {
                                        live.content_links.push(LiveContentLink {
                                            href,
                                            label: None,
                                        });
                                    }
                                }
                            }
                            "podcast:person" => {
                                if let Some(ref mut live) = current_live_item
                                    && live.persons.len() < MAX_PERSONS
                                {
                                    live.persons.push(parse_person_element(e));
                                }
                            }
                            "itunes:image" => {
                                if let Some(ref mut live) = current_live_item {
                                    for attr in e.attributes().flatten() {
                                        let key = attr.key.as_ref();
                                        if key == "href" || key == "url" {
                                            live.image =
                                                Some(upgrade_to_https(unescape_attr_value(&attr)));
                                        }
                                    }
                                }
                            }
                            "podcast:image" => {
                                if let Some((url, is_primary)) = parse_podcast_image_element(e)
                                    && let Some(ref mut live) = current_live_item
                                    && (is_primary || live.image.is_none())
                                {
                                    live.image = Some(url);
                                }
                            }
                            "podcast:value" => {
                                in_live_value = true;
                                value_time_split_depth = 0;
                                current_time_split = None;
                                current_live_value = Some(parse_value_element(e));
                            }
                            "podcast:valueTimeSplit" if in_live_value => {
                                value_time_split_depth += 1;
                                if value_time_split_depth == 1 {
                                    current_time_split = parse_value_time_split_element(e);
                                }
                            }
                            "podcast:valueRecipient" if in_live_value => {
                                let recipient = parse_value_recipient_element(e);
                                if value_time_split_depth == 0 {
                                    if let Some(ref mut vb) = current_live_value
                                        && vb.recipients.len() < MAX_PERSONS
                                    {
                                        vb.recipients.push(recipient);
                                    }
                                } else if value_time_split_depth == 1
                                    && let Some(ref mut ts) = current_time_split
                                    && ts.recipients.len() < MAX_PERSONS
                                {
                                    ts.recipients.push(recipient);
                                }
                            }
                            "podcast:remoteItem"
                                if in_live_value && value_time_split_depth == 1 =>
                            {
                                if let Some(ref mut ts) = current_time_split
                                    && ts.remote_item.is_none()
                                {
                                    ts.remote_item = parse_value_remote_item_element(e);
                                }
                            }
                            _ => {}
                        }
                    }
                    continue;
                }
                if name == "podcast:liveItem" && in_channel && !in_item {
                    live_item_depth = 1;
                    in_live_value = false;
                    in_live_alt_enclosure = false;
                    current_live_value = None;
                    current_live_item = Some(parse_live_item_start(e));
                    continue;
                }
                match name.as_str() {
                    "channel" => in_channel = true,
                    "image" if !in_item => in_image = true,
                    "item" => {
                        in_item = true;
                        current_episode = Some(RssEpisode {
                            guid: String::new(),
                            title: String::new(),
                            description: None,
                            enclosure_url: String::new(),
                            enclosure_type: "audio/mpeg".to_string(),
                            enclosure_length: None,
                            pub_date: None,
                            duration: None,
                            image: None,
                            season: None,
                            episode_number: None,
                            episode_type: None,
                            chapters_url: None,
                            transcripts: Vec::new(),
                            soundbites: Vec::new(),
                            persons: Vec::new(),
                            value: None,
                            location: None,
                            alternate_enclosures: Vec::new(),
                            funding: Vec::new(),
                        });
                    }
                    "enclosure" => {
                        if let Some(ref mut ep) = current_episode {
                            for attr in e.attributes().flatten() {
                                let key = attr.key.as_ref();
                                let value = unescape_attr_value(&attr);
                                match key {
                                    "url" => ep.enclosure_url = value,
                                    "type" => ep.enclosure_type = value,
                                    "length" => ep.enclosure_length = value.trim().parse().ok(),
                                    _ => {}
                                }
                            }
                        }
                    }
                    "podcast:value" => {
                        let value_block = parse_value_element(e);
                        in_value = true;
                        value_time_split_depth = 0;
                        current_time_split = None;
                        if in_item {
                            current_episode_value = Some(value_block);
                        } else if in_channel {
                            current_channel_value = Some(value_block);
                        }
                    }
                    "podcast:valueTimeSplit" if in_value => {
                        value_time_split_depth += 1;
                        if value_time_split_depth == 1 {
                            current_time_split = parse_value_time_split_element(e);
                        }
                    }
                    "podcast:valueRecipient" if in_value => {
                        let recipient = parse_value_recipient_element(e);
                        if value_time_split_depth == 0 {
                            if in_item {
                                if let Some(ref mut vb) = current_episode_value
                                    && vb.recipients.len() < MAX_PERSONS
                                {
                                    vb.recipients.push(recipient);
                                }
                            } else if let Some(ref mut vb) = current_channel_value
                                && vb.recipients.len() < MAX_PERSONS
                            {
                                vb.recipients.push(recipient);
                            }
                        } else if value_time_split_depth == 1
                            && let Some(ref mut ts) = current_time_split
                            && ts.recipients.len() < MAX_PERSONS
                        {
                            ts.recipients.push(recipient);
                        }
                    }
                    "podcast:remoteItem" if in_value && value_time_split_depth == 1 => {
                        if let Some(ref mut ts) = current_time_split
                            && ts.remote_item.is_none()
                        {
                            ts.remote_item = parse_value_remote_item_element(e);
                        }
                    }
                    "podcast:chapters" => {
                        if let Some(ref mut ep) = current_episode {
                            for attr in e.attributes().flatten() {
                                if attr.key.as_ref() == "url" {
                                    ep.chapters_url = Some(unescape_attr_value(&attr));
                                }
                            }
                        }
                    }
                    "podcast:transcript" => {
                        if let Some(ref mut ep) = current_episode
                            && ep.transcripts.len() < MAX_TRANSCRIPTS_PER_EPISODE
                        {
                            ep.transcripts.push(parse_transcript_element(e));
                        }
                    }
                    "podcast:soundbite" => {
                        if let Some(ref mut ep) = current_episode
                            && ep.soundbites.len() < MAX_SOUNDBITES_PER_EPISODE
                        {
                            ep.soundbites.push(parse_soundbite_element(e));
                        }
                    }
                    "podcast:person" => {
                        let person = parse_person_element(e);
                        if in_item {
                            if let Some(ref mut ep) = current_episode
                                && ep.persons.len() < MAX_PERSONS
                            {
                                ep.persons.push(person);
                            }
                        } else if in_channel && podcast.persons.len() < MAX_PERSONS {
                            podcast.persons.push(person);
                        }
                    }
                    "podcast:funding" => {
                        let funding = parse_funding_element(e);
                        if in_item {
                            if let Some(ref mut ep) = current_episode
                                && ep.funding.len() < 32
                            {
                                ep.funding.push(funding);
                            }
                        } else if in_channel && podcast.funding.len() < 32 {
                            podcast.funding.push(funding);
                        }
                    }
                    "podcast:trailer" => {
                        podcast.trailer = Some(parse_trailer_element(e));
                    }
                    "podcast:alternateEnclosure" => {
                        in_alt_enclosure = true;
                        if let Some(ref mut ep) = current_episode
                            && ep.alternate_enclosures.len() < 32
                        {
                            ep.alternate_enclosures
                                .push(parse_alternate_enclosure_element(e));
                        }
                    }
                    "podcast:source" if in_alt_enclosure => {
                        if let Some(ref mut ep) = current_episode
                            && let Some(alt) = ep.alternate_enclosures.last_mut()
                            && alt.url.is_empty()
                        {
                            for attr in e.attributes().flatten() {
                                if attr.key.as_ref() == "uri" {
                                    let uri = unescape_attr_value(&attr).trim().to_string();
                                    if !uri.is_empty() {
                                        alt.url = uri;
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    "podcast:podroll" => {
                        in_podroll = true;
                    }
                    "podcast:remoteItem" if in_podroll && value_time_split_depth == 0 => {
                        if podcast.podroll.len() < MAX_PODROLL_ITEMS {
                            let mut guid = String::new();
                            let mut remote_feed_url: Option<String> = None;
                            for attr in e.attributes().flatten() {
                                let key = attr.key.as_ref();
                                let value = unescape_attr_value(&attr).trim().to_string();
                                match key {
                                    "feedGuid" => guid = value,
                                    "feedUrl" if !value.is_empty() => remote_feed_url = Some(value),
                                    _ => {}
                                }
                            }
                            if !guid.is_empty() {
                                podcast.podroll.push(PodrollItem {
                                    guid,
                                    feed_url: remote_feed_url,
                                });
                            }
                        }
                    }
                    "itunes:category" if in_channel && !in_item => {
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == "text" {
                                let cat = unescape_attr_value(&attr).trim().to_string();
                                if !cat.is_empty()
                                    && podcast.categories.len() < MAX_CATEGORIES
                                    && categories_seen.insert(cat.clone())
                                {
                                    podcast.categories.push(cat);
                                }
                            }
                        }
                    }
                    "itunes:image" => {
                        for attr in e.attributes().flatten() {
                            let key = attr.key.as_ref();
                            if key == "href" || key == "url" {
                                let url = upgrade_to_https(unescape_attr_value(&attr));
                                if in_item {
                                    if let Some(ref mut ep) = current_episode {
                                        ep.image = Some(url);
                                    }
                                } else if in_channel {
                                    podcast.image = Some(url);
                                }
                            }
                        }
                    }
                    "podcast:image" => {
                        if let Some((url, is_primary_artwork)) = parse_podcast_image_element(e) {
                            if in_item {
                                if let Some(ref mut ep) = current_episode
                                    && (is_primary_artwork || ep.image.is_none())
                                {
                                    ep.image = Some(url);
                                }
                            } else if in_channel && (is_primary_artwork || podcast.image.is_none()) {
                                podcast.image = Some(url);
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(ref e)) => {
                if live_item_depth <= 1 && value_time_split_depth == 0 {
                    text_buf.push_str(e.as_ref());
                }
            }
            Ok(Event::CData(ref e)) => {
                if live_item_depth <= 1 && value_time_split_depth == 0 {
                    text_buf.push_str(e.as_ref());
                }
            }
            Ok(Event::GeneralRef(ref e)) => {
                if live_item_depth <= 1 && value_time_split_depth == 0 {
                    text_buf.push_str(&resolve_general_ref(e));
                }
            }
            Ok(Event::End(ref e)) => {
                let end_name_owned = e.name();
                let end_name = end_name_owned.as_ref();
                let raw_text = std::mem::take(&mut text_buf);
                let text = raw_text.trim().to_string();
                let is_matching_leaf =
                    element_stack.last().map(String::as_str) == Some(end_name);

                if live_item_depth > 0 {
                    if live_item_depth == 1 {
                        if !text.is_empty()
                            && is_matching_leaf
                            && value_time_split_depth == 0
                            && let Some(ref mut live) = current_live_item
                        {
                            match end_name {
                                "title" => live.title = text,
                                "description" | "itunes:summary"
                                    if live.description.is_none() =>
                                {
                                    live.description = Some(text);
                                }
                                "content:encoded" => live.description = Some(text),
                                "guid" => live.guid = text,
                                "podcast:person" => {
                                    if let Some(person) = live.persons.last_mut() {
                                        person.name = text;
                                    }
                                }
                                "podcast:contentLink" => {
                                    if let Some(link) = live.content_links.last_mut() {
                                        link.label = Some(text);
                                    }
                                }
                                _ => {}
                            }
                        }
                        match end_name {
                            "podcast:alternateEnclosure" => in_live_alt_enclosure = false,
                            "podcast:valueTimeSplit" => {
                                if value_time_split_depth == 1
                                    && let Some(ts) = current_time_split.take()
                                    && (!ts.recipients.is_empty() || ts.remote_item.is_some())
                                    && let Some(ref mut vb) = current_live_value
                                    && vb.time_splits.len() < MAX_VALUE_TIME_SPLITS
                                {
                                    vb.time_splits.push(ts);
                                }
                                value_time_split_depth = value_time_split_depth.saturating_sub(1);
                            }
                            "podcast:value" => {
                                in_live_value = false;
                                value_time_split_depth = 0;
                                current_time_split = None;
                                if let Some(vb) = current_live_value.take()
                                    && let Some(ref mut live) = current_live_item
                                    && should_replace_value_block(live.value.as_ref(), &vb)
                                {
                                    live.value = Some(vb);
                                }
                            }
                            "podcast:liveItem" => {
                                live_item_depth = 0;
                                in_live_value = false;
                                in_live_alt_enclosure = false;
                                value_time_split_depth = 0;
                                current_time_split = None;
                                current_live_value = None;
                                if let Some(mut live) = current_live_item.take()
                                    && podcast.live_items.len() < MAX_LIVE_ITEMS_PER_FEED
                                    && (!live.enclosure_url.is_empty()
                                        || !live.alternate_enclosures.is_empty()
                                        || !live.content_links.is_empty())
                                {
                                    if live.guid.is_empty() {
                                        let seed = if !live.enclosure_url.is_empty() {
                                            live.enclosure_url.as_str()
                                        } else if let Some(alt) = live.alternate_enclosures.first() {
                                            alt.url.as_str()
                                        } else if let Some(link) = live.content_links.first() {
                                            link.href.as_str()
                                        } else {
                                            live.title.as_str()
                                        };
                                        live.guid = podcast_guid_v5(seed);
                                    }
                                    podcast.live_items.push(live);
                                }
                            }
                            _ => {}
                        }
                    } else if end_name == "podcast:liveItem" {
                        live_item_depth -= 1;
                    }
                    if is_matching_leaf {
                        element_stack.pop();
                    }
                    continue;
                }

                if !text.is_empty() && is_matching_leaf && value_time_split_depth == 0 {
                    if in_image {
                        if end_name == "url" && podcast.image.is_none() {
                            podcast.image = Some(upgrade_to_https(text));
                        }
                    } else if in_item {
                        if let Some(ref mut ep) = current_episode {
                            match end_name {
                                "title" => ep.title = text,
                                "description" | "itunes:summary"
                                    if ep.description.is_none() =>
                                {
                                    ep.description = Some(text);
                                }
                                "content:encoded" => ep.description = Some(text),
                                "guid" => ep.guid = text,
                                "pubDate" => ep.pub_date = Some(text),
                                "itunes:duration" => ep.duration = parse_duration(&text),
                                "itunes:season" => ep.season = text.parse().ok(),
                                "itunes:episode" => ep.episode_number = text.parse().ok(),
                                "itunes:episodeType" => ep.episode_type = Some(text),
                                "podcast:location" => ep.location = Some(text),
                                "podcast:person" => {
                                    if let Some(person) = ep.persons.last_mut() {
                                        person.name = text;
                                    }
                                }
                                "podcast:soundbite" => {
                                    if let Some(sb) = ep.soundbites.last_mut() {
                                        sb.title = Some(text);
                                    }
                                }
                                "podcast:funding" => {
                                    if let Some(funding) = ep.funding.last_mut() {
                                        funding.name = Some(text);
                                    }
                                }
                                _ => {}
                            }
                        }
                    } else if in_channel {
                        match end_name {
                            "title" => podcast.title = text,
                            "description" | "itunes:summary"
                                if podcast.description.is_none() =>
                            {
                                podcast.description = Some(text);
                            }
                            "content:encoded" => podcast.description = Some(text),
                            "itunes:author" | "author" => podcast.author = Some(text),
                            "link" => podcast.link = Some(text),
                            "language" => podcast.language = Some(text),
                            "itunes:category" => {
                                if podcast.categories.len() < MAX_CATEGORIES
                                    && categories_seen.insert(text.clone())
                                {
                                    podcast.categories.push(text);
                                }
                            }
                            "podcast:person" => {
                                if let Some(person) = podcast.persons.last_mut() {
                                    person.name = text;
                                }
                            }
                            "podcast:funding" => {
                                if let Some(funding) = podcast.funding.last_mut() {
                                    funding.name = Some(text);
                                }
                            }
                            "podcast:guid" => podcast.guid = text,
                            "podcast:medium" => podcast.medium = Some(text),
                            "podcast:license" => podcast.license = Some(text),
                            "itunes:explicit" => {
                                podcast.explicit =
                                    text.eq_ignore_ascii_case("yes") || text.eq_ignore_ascii_case("true");
                            }
                            "podcast:locked" => {
                                podcast.locked =
                                    text.eq_ignore_ascii_case("yes") || text.eq_ignore_ascii_case("true");
                            }
                            _ => {}
                        }
                    }
                }

                match end_name {
                    "channel" => in_channel = false,
                    "image" if !in_item => in_image = false,
                    "podcast:alternateEnclosure" => in_alt_enclosure = false,
                    "podcast:podroll" => in_podroll = false,
                    "podcast:valueTimeSplit" => {
                        if value_time_split_depth == 1
                            && let Some(ts) = current_time_split.take()
                            && (!ts.recipients.is_empty() || ts.remote_item.is_some())
                        {
                            let target_vb = if in_item {
                                current_episode_value.as_mut()
                            } else {
                                current_channel_value.as_mut()
                            };
                            if let Some(vb) = target_vb
                                && vb.time_splits.len() < MAX_VALUE_TIME_SPLITS
                            {
                                vb.time_splits.push(ts);
                            }
                        }
                        value_time_split_depth = value_time_split_depth.saturating_sub(1);
                    }
                    "podcast:value" => {
                        in_value = false;
                        value_time_split_depth = 0;
                        current_time_split = None;
                        if in_item {
                            if let Some(vb) = current_episode_value.take()
                                && let Some(ref mut ep) = current_episode
                                && should_replace_value_block(ep.value.as_ref(), &vb)
                            {
                                ep.value = Some(vb);
                            }
                        } else if let Some(vb) = current_channel_value.take()
                            && should_replace_value_block(podcast.value.as_ref(), &vb)
                        {
                            podcast.value = Some(vb);
                        }
                    }
                    "item" => {
                        in_item = false;
                        if let Some(ep) = current_episode.take()
                            && !ep.enclosure_url.is_empty()
                            && podcast.episodes.len() < MAX_EPISODES_PER_FEED
                        {
                            podcast.episodes.push(ep);
                        }
                    }
                    _ => {}
                }
                if is_matching_leaf {
                    element_stack.pop();
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(format!("XML parsing error: {}", e)),
            _ => {}
        }
    }
    if podcast.guid.is_empty() {
        podcast.guid = podcast_guid_v5(feed_url);
    }
    for ep in &mut podcast.episodes {
        if ep.guid.is_empty() {
            ep.guid = generate_guid(&ep.title, &ep.enclosure_url);
        }
    }
    Ok(podcast)
}
/// Fetch and parse JSON chapters file (direct request, may have CORS issues)
/// Note: For browser use, prefer podcast_index::fetch_chapters_proxied
pub async fn fetch_chapters(url: &str) -> Result<ChaptersFile, String> {
    let (response, _) = fetch_podcast_response(url, "fetch chapters")
        .await
        .map_err(|e| format!("Blocked or failed chapters fetch: {e}"))?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status()));
    }
    read_response_json_bounded::<ChaptersFile>(response, MAX_CHAPTERS_OR_TRANSCRIPT_BYTES)
        .await
        .map_err(|e| format!("Failed to parse chapters: {}", e))
}
/// Fetch a podcast transcript file directly (SSRF-pinned on native; may hit CORS in browsers).
pub async fn fetch_transcript_text(url: &str) -> Result<String, String> {
    let (response, _) = fetch_podcast_response(url, "fetch transcript")
        .await
        .map_err(|e| format!("Blocked or failed transcript fetch: {e}"))?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status()));
    }
    read_response_text_bounded(response, MAX_CHAPTERS_OR_TRANSCRIPT_BYTES)
        .await
        .map_err(|e| format!("Failed to read transcript: {}", e))
}
fn upgrade_to_https(url: String) -> String {
    if url.starts_with("http://") {
        url.replacen("http://", "https://", 1)
    } else {
        url
    }
}
/// Parse a non-negative seconds component, supporting optional fractional
/// seconds (e.g. `"1234.5"` or `"34.75"` -> rounded to nearest whole second)
/// with checked integer arithmetic so untrusted XML can never overflow.
fn parse_seconds_component(s: &str) -> Option<u64> {
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed.starts_with('+') || trimmed.starts_with('-') {
        return None;
    }
    if let Ok(whole) = trimmed.parse::<u64>() {
        return Some(whole);
    }
    let (int_str, frac_str) = trimmed.split_once('.')?;
    if frac_str.is_empty() || !frac_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let int_part: u64 = if int_str.is_empty() {
        0
    } else {
        int_str.parse().ok()?
    };
    if frac_str.as_bytes()[0] >= b'5' {
        int_part.checked_add(1)
    } else {
        Some(int_part)
    }
}

/// Parse duration string to seconds.
/// Supports formats: `"HH:MM:SS"`, `"MM:SS"`, `"SS"`, and fractional seconds
/// (e.g. `"1234.5"`, `"00:12:34.5"`), using checked arithmetic to prevent overflow.
fn parse_duration(s: &str) -> Option<u64> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }
    if !trimmed.contains(':') {
        return parse_seconds_component(trimmed);
    }
    let parts: Vec<&str> = trimmed.split(':').collect();
    match parts.len() {
        3 => {
            let hours: u64 = parts[0].trim().parse().ok()?;
            let mins: u64 = parts[1].trim().parse().ok()?;
            let secs: u64 = parse_seconds_component(parts[2])?;
            hours
                .checked_mul(3600)?
                .checked_add(mins.checked_mul(60)?)?
                .checked_add(secs)
        }
        2 => {
            let mins: u64 = parts[0].trim().parse().ok()?;
            let secs: u64 = parse_seconds_component(parts[1])?;
            mins.checked_mul(60)?.checked_add(secs)
        }
        _ => None,
    }
}
/// Normalize a feed or media URL per Podcasting 2.0 `podcast:guid`:
/// strip `http://`/`https://` scheme and trailing `/` characters.
fn normalize_url_for_podcast_guid(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_scheme = if trimmed.len() >= 8 && trimmed[..8].eq_ignore_ascii_case("https://") {
        &trimmed[8..]
    } else if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("http://") {
        &trimmed[7..]
    } else {
        trimmed
    };
    without_scheme.trim_end_matches('/').to_string()
}

/// Compute a canonical Podcasting 2.0 UUIDv5 GUID using namespace
/// `ead4c236-bf58-58c6-a2c6-a6b28d128cb6` over the scheme- and trailing-slash-stripped URL.
pub fn podcast_guid_v5(url: &str) -> String {
    use bitcoin_hashes::sha1;
    let normalized = normalize_url_for_podcast_guid(url);
    let mut input = Vec::with_capacity(PODCAST_GUID_NAMESPACE.len() + normalized.len());
    input.extend_from_slice(&PODCAST_GUID_NAMESPACE);
    input.extend_from_slice(normalized.as_bytes());
    let digest = sha1::Hash::hash(&input).to_byte_array();
    let mut b = [0u8; 16];
    b.copy_from_slice(&digest[..16]);
    b[6] = (b[6] & 0x0f) | 0x50; // RFC 4122 version 5 (SHA-1)
    b[8] = (b[8] & 0x3f) | 0x80; // RFC 4122 variant 1
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3],
        b[4], b[5],
        b[6], b[7],
        b[8], b[9],
        b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

/// Generate a deterministic Podcasting 2.0 UUIDv5 fallback GUID from URL (or title when URL is empty).
fn generate_guid(title: &str, url: &str) -> String {
    let seed = url.trim();
    if seed.is_empty() {
        podcast_guid_v5(title)
    } else {
        podcast_guid_v5(seed)
    }
}

fn parse_live_item_start(e: &quick_xml::events::BytesStart<'_>) -> RssLiveItem {
    let mut status = "pending".to_string();
    let mut start: Option<String> = None;
    let mut end: Option<String> = None;
    for attr in e.attributes().flatten() {
        let key = attr.key.as_ref();
        let val = unescape_attr_value(&attr).trim().to_string();
        if val.is_empty() {
            continue;
        }
        match key {
            "status" => status = val.to_ascii_lowercase(),
            "start" => start = Some(val),
            "end" => end = Some(val),
            _ => {}
        }
    }
    RssLiveItem {
        status,
        start,
        end,
        guid: String::new(),
        title: String::new(),
        description: None,
        image: None,
        enclosure_url: String::new(),
        enclosure_type: "audio/mpeg".to_string(),
        enclosure_length: None,
        alternate_enclosures: Vec::new(),
        content_links: Vec::new(),
        persons: Vec::new(),
        value: None,
    }
}

fn parse_value_time_split_element(
    e: &quick_xml::events::BytesStart<'_>,
) -> Option<ValueTimeSplit> {
    let mut start_time: Option<f64> = None;
    let mut duration: Option<f64> = None;
    let mut remote_start_time: f64 = 0.0;
    let mut remote_percentage: u8 = 100;
    for attr in e.attributes().flatten() {
        let key = attr.key.as_ref();
        let value = unescape_attr_value(&attr);
        let trimmed = value.trim();
        match key {
            "startTime" => {
                if let Ok(v) = trimmed.parse::<f64>()
                    && v.is_finite()
                    && v >= 0.0
                {
                    start_time = Some(v);
                }
            }
            "duration" => {
                if let Ok(v) = trimmed.parse::<f64>()
                    && v.is_finite()
                    && v > 0.0
                {
                    duration = Some(v);
                }
            }
            "remoteStartTime" => {
                if let Ok(v) = trimmed.parse::<f64>()
                    && v.is_finite()
                    && v >= 0.0
                {
                    remote_start_time = v;
                }
            }
            "remotePercentage" => {
                if let Ok(v) = trimmed.parse::<i64>() {
                    remote_percentage = v.clamp(0, 100) as u8;
                } else if let Ok(v) = trimmed.parse::<f64>()
                    && v.is_finite()
                {
                    remote_percentage = v.round().clamp(0.0, 100.0) as u8;
                }
            }
            _ => {}
        }
    }
    Some(ValueTimeSplit {
        start_time: start_time?,
        duration: duration?,
        remote_start_time,
        remote_percentage,
        recipients: Vec::new(),
        remote_item: None,
    })
}

fn parse_value_remote_item_element(
    e: &quick_xml::events::BytesStart<'_>,
) -> Option<ValueRemoteItem> {
    let mut feed_guid = String::new();
    let mut item_guid: Option<String> = None;
    let mut feed_url: Option<String> = None;
    let mut medium: Option<String> = None;
    for attr in e.attributes().flatten() {
        let key = attr.key.as_ref();
        let value = unescape_attr_value(&attr).trim().to_string();
        if value.is_empty() {
            continue;
        }
        match key {
            "feedGuid" => feed_guid = value,
            "itemGuid" => item_guid = Some(value),
            "feedUrl" => feed_url = Some(value),
            "medium" => medium = Some(value),
            _ => {}
        }
    }
    if feed_guid.is_empty() {
        return None;
    }
    Some(ValueRemoteItem {
        feed_guid,
        item_guid,
        feed_url,
        medium,
    })
}
fn parse_value_element(e: &quick_xml::events::BytesStart<'_>) -> ValueBlock {
    let mut block = ValueBlock::default();
    for attr in e.attributes().flatten() {
        let key = attr.key.as_ref();
        let value = unescape_attr_value(&attr);
        match key {
            "type" => block.value_type = value,
            "method" => block.method = value,
            "suggested" => {
                block.suggested = nostrblue_protocol::podcast::parse_suggested_btc(&value);
            }
            _ => {}
        }
    }
    block
}
fn parse_value_recipient_element(e: &quick_xml::events::BytesStart<'_>) -> ValueRecipient {
    let mut recipient = ValueRecipient {
        name: None,
        recipient_type: "node".to_string(),
        address: String::new(),
        split: 0,
        custom_key: None,
        custom_value: None,
        fee: None,
    };
    for attr in e.attributes().flatten() {
        let key = attr.key.as_ref();
        let value = unescape_attr_value(&attr);
        match key {
            "name" => recipient.name = Some(value),
            "type" => recipient.recipient_type = value,
            "address" => recipient.address = value,
            "split" => recipient.split = value.trim().parse().unwrap_or(0),
            "customKey" => recipient.custom_key = Some(value),
            "customValue" => recipient.custom_value = Some(value),
            "fee" => recipient.fee = Some(value == "true" || value == "1"),
            _ => {}
        }
    }
    recipient
}
fn parse_transcript_element(e: &quick_xml::events::BytesStart<'_>) -> TranscriptRef {
    let mut transcript = TranscriptRef {
        url: String::new(),
        transcript_type: "text/plain".to_string(),
        language: None,
        rel: None,
    };
    for attr in e.attributes().flatten() {
        let key = attr.key.as_ref();
        let value = unescape_attr_value(&attr);
        match key {
            "url" => transcript.url = value,
            "type" => transcript.transcript_type = value,
            "language" => transcript.language = Some(value),
            "rel" => transcript.rel = Some(value),
            _ => {}
        }
    }
    transcript
}
fn parse_soundbite_element(e: &quick_xml::events::BytesStart<'_>) -> Soundbite {
    let mut soundbite = Soundbite {
        start_time: 0.0,
        duration: 30.0,
        title: None,
    };
    for attr in e.attributes().flatten() {
        let key = attr.key.as_ref();
        let value = unescape_attr_value(&attr);
        match key {
            "startTime" => soundbite.start_time = value.trim().parse().unwrap_or(0.0),
            "duration" => soundbite.duration = value.trim().parse().unwrap_or(30.0),
            "title" => soundbite.title = Some(value),
            _ => {}
        }
    }
    soundbite
}
fn parse_person_element(e: &quick_xml::events::BytesStart<'_>) -> Person {
    // Per Podcasting 2.0 spec, omitted `role` defaults to "host" and omitted
    // `group` defaults to "cast".
    let mut person = Person {
        name: String::new(),
        role: None,
        group: None,
        img: None,
        href: None,
    };
    for attr in e.attributes().flatten() {
        let key = attr.key.as_ref();
        let value = unescape_attr_value(&attr);
        let trimmed = value.trim();
        match key {
            "role" if !trimmed.is_empty() => person.role = Some(trimmed.to_string()),
            "group" if !trimmed.is_empty() => person.group = Some(trimmed.to_string()),
            "img" if !trimmed.is_empty() => person.img = Some(trimmed.to_string()),
            "href" if !trimmed.is_empty() => person.href = Some(trimmed.to_string()),
            _ => {}
        }
    }
    if person.role.is_none() {
        person.role = Some("host".to_string());
    }
    if person.group.is_none() {
        person.group = Some("cast".to_string());
    }
    person
}
fn parse_funding_element(e: &quick_xml::events::BytesStart<'_>) -> FundingLink {
    let mut funding = FundingLink {
        url: String::new(),
        name: None,
    };
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == "url" {
            funding.url = unescape_attr_value(&attr);
        }
    }
    funding
}
fn parse_trailer_element(e: &quick_xml::events::BytesStart<'_>) -> TrailerInfo {
    let mut trailer = TrailerInfo {
        url: String::new(),
        pub_date: None,
        length: None,
        media_type: None,
        season: None,
    };
    for attr in e.attributes().flatten() {
        let key = attr.key.as_ref();
        let value = unescape_attr_value(&attr);
        match key {
            "url" => trailer.url = value,
            "pubdate" => trailer.pub_date = Some(value),
            "length" => trailer.length = value.trim().parse().ok(),
            "type" => trailer.media_type = Some(value),
            "season" => trailer.season = value.trim().parse().ok(),
            _ => {}
        }
    }
    trailer
}
fn parse_alternate_enclosure_element(e: &quick_xml::events::BytesStart<'_>) -> AlternateEnclosure {
    let mut enclosure = AlternateEnclosure {
        url: String::new(),
        enclosure_type: "audio/mpeg".to_string(),
        length: None,
        bitrate: None,
        default: false,
        title: None,
    };
    for attr in e.attributes().flatten() {
        let key = attr.key.as_ref();
        let value = unescape_attr_value(&attr);
        match key {
            "url" => enclosure.url = value,
            "type" => enclosure.enclosure_type = value,
            "length" => enclosure.length = value.trim().parse().ok(),
            "bitrate" => enclosure.bitrate = value.trim().parse().ok(),
            "default" => enclosure.default = value == "true",
            "title" => enclosure.title = Some(value),
            _ => {}
        }
    }
    enclosure
}

/// When a feed declares multiple `<podcast:value>` blocks (e.g. `lightning`
/// alongside `hive` or `webmonetization`), prefer the `lightning` block so
/// V4V Lightning payments are never clobbered by a trailing non-Lightning block.
fn should_replace_value_block(existing: Option<&ValueBlock>, candidate: &ValueBlock) -> bool {
    match existing {
        None => true,
        Some(cur) => {
            let cur_is_ln = cur.value_type.eq_ignore_ascii_case("lightning");
            let cand_is_ln = candidate.value_type.eq_ignore_ascii_case("lightning");
            !cur_is_ln || cand_is_ln
        }
    }
}

/// Parse `<podcast:image>` supporting `href`, `url`, and `srcset` while
/// skipping non-image MIME types (e.g. `video/mp4`) and marking non-artwork
/// `purpose` values (`social`, `banner`, etc.) as lower priority than cover art.
fn parse_podcast_image_element(e: &quick_xml::events::BytesStart<'_>) -> Option<(String, bool)> {
    let mut href: Option<String> = None;
    let mut srcset: Option<String> = None;
    let mut media_type: Option<String> = None;
    let mut purpose: Option<String> = None;
    for attr in e.attributes().flatten() {
        let key = attr.key.as_ref();
        let value = unescape_attr_value(&attr).trim().to_string();
        if value.is_empty() {
            continue;
        }
        match key {
            "href" | "url" => href = Some(value),
            "srcset" => srcset = Some(value),
            "type" => media_type = Some(value.to_ascii_lowercase()),
            "purpose" => purpose = Some(value.to_ascii_lowercase()),
            _ => {}
        }
    }
    if let Some(ref mt) = media_type
        && !mt.starts_with("image/")
    {
        return None;
    }
    let raw_url = href.or_else(|| {
        srcset.and_then(|s| {
            s.split(',')
                .next()
                .and_then(|entry| entry.split_whitespace().next())
                .filter(|u| !u.is_empty())
                .map(str::to_string)
        })
    })?;
    let is_primary_artwork = match purpose.as_deref() {
        None => true,
        Some(p) => p.split_whitespace().any(|tok| tok == "artwork"),
    };
    Some((upgrade_to_https(raw_url), is_primary_artwork))
}
pub use nostrblue_protocol::duration::format_duration_timecode as format_duration;
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_parse_duration() {
        assert_eq!(parse_duration("3600"), Some(3600));
        assert_eq!(parse_duration("1:30:00"), Some(5400));
        assert_eq!(parse_duration("30:00"), Some(1800));
        assert_eq!(parse_duration("45"), Some(45));
        // Fractional seconds (P2-66)
        assert_eq!(parse_duration("1234.5"), Some(1235));
        assert_eq!(parse_duration("1234.4"), Some(1234));
        assert_eq!(parse_duration("00:12:34.5"), Some(755));
        assert_eq!(parse_duration("12:34.25"), Some(754));
        // Overflow and invalid inputs never panic or wrap
        assert_eq!(parse_duration("99999999999999999:00:00"), None);
        assert_eq!(parse_duration("00:999999999999999999:00"), None);
        assert_eq!(parse_duration("-10"), None);
        assert_eq!(parse_duration("00:10:-5"), None);
        assert_eq!(parse_duration("18446744073709551615.9"), None);
    }

    #[test]
    fn test_item_funding_person_defaults_and_suggested_btc() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:podcast="https://podcastindex.org/namespace/1.0">
<channel>
    <title>Spec Show</title>
    <podcast:funding url="https://example.com/show-donate">Show Donate</podcast:funding>
    <podcast:person>Default Host</podcast:person>
    <podcast:value type="lightning" method="keysend" suggested="0.00000005000">
        <podcast:valueRecipient name="Host" type="node" address="03abc" split="100"/>
    </podcast:value>
    <item>
        <title>Ep With Funding</title>
        <guid>ep-fund</guid>
        <enclosure url="https://example.com/ep.mp3" type="audio/mpeg"/>
        <podcast:funding url="https://example.com/ep-charity">Episode Charity</podcast:funding>
        <podcast:transcript url="https://example.com/ep.html" type="text/html" language="en"/>
    </item>
</channel>
</rss>"#;
        let feed = parse_podcast_feed(xml, "https://example.com/feed.xml").unwrap();
        assert_eq!(feed.persons.len(), 1);
        assert_eq!(feed.persons[0].name, "Default Host");
        assert_eq!(feed.persons[0].role.as_deref(), Some("host"));
        assert_eq!(feed.persons[0].group.as_deref(), Some("cast"));

        assert_eq!(feed.funding.len(), 1);
        assert_eq!(feed.funding[0].url, "https://example.com/show-donate");
        assert_eq!(feed.funding[0].name.as_deref(), Some("Show Donate"));

        let vb = feed.value.as_ref().expect("value block");
        assert_eq!(vb.suggested_sats(), Some(5));

        let ep = &feed.episodes[0];
        assert_eq!(ep.funding.len(), 1);
        assert_eq!(ep.funding[0].url, "https://example.com/ep-charity");
        assert_eq!(ep.funding[0].name.as_deref(), Some("Episode Charity"));
        assert_eq!(ep.transcripts.len(), 1);
        assert_eq!(ep.transcripts[0].transcript_type, "text/html");
    }
    #[test]
    fn test_format_duration() {
        assert_eq!(format_duration(3600), "1:00:00");
        assert_eq!(format_duration(90), "1:30");
        assert_eq!(format_duration(45), "0:45");
    }
    #[test]
    fn test_generate_guid() {
        let guid1 = generate_guid("Episode 1", "https://example.com/ep1.mp3");
        let guid2 = generate_guid("Episode 2", "https://example.com/ep2.mp3");
        assert_ne!(guid1, guid2);
    }
    #[test]
    fn test_parse_podcast_feed_self_closing_tags() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"
  xmlns:itunes="http://www.itunes.com/dtds/podcast-1.0.dtd"
  xmlns:podcast="https://podcastindex.org/namespace/1.0">
<channel>
    <title>Test Show</title>
    <image>
        <url>http://example.com/rss-image.jpg</url>
        <title>Test Show</title>
        <link>https://example.com</link>
    </image>
    <itunes:image href="http://example.com/itunes-art.jpg"/>
    <podcast:image href="http://example.com/podcast-art.jpg"/>
    <item>
        <title>Episode 1</title>
        <guid>ep1</guid>
        <enclosure url="https://example.com/ep1.mp3" type="audio/mpeg" length="12345"/>
        <itunes:image href="http://example.com/ep1-art.jpg"/>
        <podcast:chapters url="https://example.com/chapters.json" type="application/json"/>
    </item>
    <item>
        <title>Episode 2</title>
        <guid>ep2</guid>
        <enclosure url="https://example.com/ep2.mp3" type="audio/mpeg"/>
    </item>
</channel>
</rss>"#;
        let result = parse_podcast_feed(xml, "https://example.com/feed.xml").unwrap();
        assert_eq!(result.title, "Test Show");
        assert_eq!(
            result.image,
            Some("https://example.com/podcast-art.jpg".to_string())
        );
        assert_eq!(result.episodes.len(), 2);
        let ep1 = &result.episodes[0];
        assert_eq!(ep1.title, "Episode 1");
        assert_eq!(ep1.enclosure_url, "https://example.com/ep1.mp3");
        assert_eq!(ep1.enclosure_type, "audio/mpeg");
        assert_eq!(
            ep1.image,
            Some("https://example.com/ep1-art.jpg".to_string())
        );
        assert_eq!(
            ep1.chapters_url,
            Some("https://example.com/chapters.json".to_string())
        );
        let ep2 = &result.episodes[1];
        assert_eq!(ep2.title, "Episode 2");
    }
    #[test]
    fn test_parse_podcast_feed_image_fallback() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0">
<channel>
    <title>Fallback Show</title>
    <image>
        <url>http://example.com/fallback.jpg</url>
        <title>Fallback Show</title>
        <link>https://example.com</link>
    </image>
    <item>
        <title>Episode A</title>
        <guid>epA</guid>
        <enclosure url="https://example.com/epA.mp3" type="audio/mpeg"/>
    </item>
</channel>
</rss>"#;
        let result = parse_podcast_feed(xml, "https://example.com/feed.xml").unwrap();
        assert_eq!(
            result.image,
            Some("https://example.com/fallback.jpg".to_string())
        );
    }
    #[test]
    fn test_upgrade_to_https() {
        assert_eq!(
            upgrade_to_https("http://example.com/img.jpg".to_string()),
            "https://example.com/img.jpg"
        );
        assert_eq!(
            upgrade_to_https("https://example.com/img.jpg".to_string()),
            "https://example.com/img.jpg"
        );
        assert_eq!(
            upgrade_to_https("//example.com/img.jpg".to_string()),
            "//example.com/img.jpg"
        );
    }

    #[test]
    fn test_parse_podcast_20_namespace_conformance() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"
  xmlns:itunes="http://www.itunes.com/dtds/podcast-1.0.dtd"
  xmlns:podcast="https://podcastindex.org/namespace/1.0">
<channel>
    <title>Podcasting 2.0 Show</title>
    <itunes:category text="Technology">
        <itunes:category text="Software How-To"/>
    </itunes:category>
    <podcast:person role="host" group="cast">Alice Host</podcast:person>
    <podcast:funding url="https://example.com/support">Support the show</podcast:funding>
    <podcast:image href="https://example.com/cover.jpg" type="image/jpeg" purpose="artwork"/>
    <podcast:image href="https://example.com/promo.mp4" type="video/mp4"/>
    <podcast:image href="https://example.com/social-banner.jpg" purpose="social"/>
    <podcast:value type="lightning" method="keysend">
        <podcast:valueRecipient name="Host" type="node" address="03abc" split="100"/>
    </podcast:value>
    <podcast:value type="hive" method="transfer">
        <podcast:valueRecipient name="HiveAcct" type="account" address="alice" split="100"/>
    </podcast:value>
    <podcast:podroll>
        <podcast:remoteItem feedGuid="917393e3-1b1e-5cef-ace4-edaa54e1f810" feedUrl="https://rec.example.com/feed.xml"/>
    </podcast:podroll>
    <item>
        <title>Ep 1</title>
        <guid>ep-1</guid>
        <enclosure url="https://example.com/ep1.mp3" type="audio/mpeg"/>
        <podcast:image srcset="http://example.com/ep1-sm.jpg 300w, http://example.com/ep1-lg.jpg 1200w"/>
        <podcast:person role="guest">Bob Guest</podcast:person>
        <podcast:soundbite startTime="12.5" duration="30.0">Best quote ever</podcast:soundbite>
        <podcast:alternateEnclosure type="audio/opus" length="54321" bitrate="64" default="true" title="Opus">
            <podcast:source uri="https://cdn.example.com/ep1.opus"/>
        </podcast:alternateEnclosure>
    </item>
</channel>
</rss>"#;

        let feed = parse_podcast_feed(xml, "https://example.com/feed.xml").unwrap();
        assert_eq!(feed.categories, vec!["Technology", "Software How-To"]);
        assert_eq!(feed.persons.len(), 1);
        assert_eq!(feed.persons[0].name, "Alice Host");
        assert_eq!(feed.funding.len(), 1);
        assert_eq!(feed.funding[0].url, "https://example.com/support");
        assert_eq!(feed.funding[0].name.as_deref(), Some("Support the show"));
        // Cover art preserved over video and social banner images.
        assert_eq!(feed.image.as_deref(), Some("https://example.com/cover.jpg"));
        // Lightning value block preferred over trailing hive block.
        assert_eq!(feed.value.as_ref().unwrap().value_type, "lightning");
        // Podroll remoteItem parsed.
        assert_eq!(feed.podroll.len(), 1);
        assert_eq!(feed.podroll[0].guid, "917393e3-1b1e-5cef-ace4-edaa54e1f810");
        assert_eq!(
            feed.podroll[0].feed_url.as_deref(),
            Some("https://rec.example.com/feed.xml")
        );

        let ep = &feed.episodes[0];
        assert_eq!(ep.image.as_deref(), Some("https://example.com/ep1-sm.jpg"));
        assert_eq!(ep.persons.len(), 1);
        assert_eq!(ep.persons[0].name, "Bob Guest");
        assert_eq!(ep.soundbites.len(), 1);
        assert_eq!(ep.soundbites[0].title.as_deref(), Some("Best quote ever"));
        assert_eq!(ep.alternate_enclosures.len(), 1);
        assert_eq!(
            ep.alternate_enclosures[0].url,
            "https://cdn.example.com/ep1.opus"
        );
    }

    #[test]
    fn test_entities_cdata_and_unescaped_attributes_in_rss() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"
  xmlns:itunes="http://www.itunes.com/dtds/podcast-1.0.dtd"
  xmlns:podcast="https://podcastindex.org/namespace/1.0">
<channel>
    <title>Rock &amp; Roll &apos;n&apos; &#x26; &#38; Blues</title>
    <itunes:author>Alice &amp; Bob</itunes:author>
    <podcast:funding url="https://example.com/tip?show=1&amp;ref=rss">Tip &amp; Support</podcast:funding>
    <item>
        <title><![CDATA[Episode #1: Q&A <Live>]]></title>
        <guid><![CDATA[guid-cdata-001]]></guid>
        <description>Intro &amp; &quot;Deep Dive&quot; &lt;Part 1&gt;</description>
        <enclosure url="https://cdn.example.com/ep1.mp3?token=abc&amp;sig=xyz" type="audio/mpeg" length="999"/>
        <podcast:chapters url="https://cdn.example.com/ch1.json?v=1&amp;sig=def" type="application/json+chapters"/>
        <podcast:transcript url="https://cdn.example.com/ep1.vtt?a=1&amp;b=2" type="text/vtt"/>
        <podcast:person role="guest">Charlie &amp; Co.</podcast:person>
    </item>
</channel>
</rss>"#;
        let feed = parse_podcast_feed(xml, "https://example.com/feed.xml").unwrap();
        assert_eq!(feed.title, "Rock & Roll 'n' & & Blues");
        assert_eq!(feed.author.as_deref(), Some("Alice & Bob"));
        assert_eq!(feed.funding[0].url, "https://example.com/tip?show=1&ref=rss");
        assert_eq!(feed.funding[0].name.as_deref(), Some("Tip & Support"));

        let ep = &feed.episodes[0];
        assert_eq!(ep.title, "Episode #1: Q&A <Live>");
        assert_eq!(ep.guid, "guid-cdata-001");
        assert_eq!(ep.description.as_deref(), Some("Intro & \"Deep Dive\" <Part 1>"));
        assert_eq!(
            ep.enclosure_url,
            "https://cdn.example.com/ep1.mp3?token=abc&sig=xyz"
        );
        assert_eq!(
            ep.chapters_url.as_deref(),
            Some("https://cdn.example.com/ch1.json?v=1&sig=def")
        );
        assert_eq!(
            ep.transcripts[0].url,
            "https://cdn.example.com/ep1.vtt?a=1&b=2"
        );
        assert_eq!(ep.persons[0].name, "Charlie & Co.");
    }

    #[test]
    fn test_value_time_split_recipients_do_not_leak_into_parent_value_block() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:podcast="https://podcastindex.org/namespace/1.0">
<channel>
    <title>V4V Split Show</title>
    <podcast:value type="lightning" method="keysend">
        <podcast:valueRecipient name="Host" type="node" address="03host" split="90"/>
        <podcast:valueRecipient name="Producer" type="node" address="03prod" split="10"/>
        <podcast:valueTimeSplit startTime="120" duration="180" remotePercentage="95">
            <podcast:valueRecipient name="TimeSplit Guest" type="node" address="03guest" split="100"/>
        </podcast:valueTimeSplit>
    </podcast:value>
    <item>
        <title>Ep With TimeSplit</title>
        <guid>ep-ts</guid>
        <enclosure url="https://example.com/ep.mp3" type="audio/mpeg"/>
        <podcast:value type="lightning" method="keysend">
            <podcast:valueRecipient name="Ep Host" type="node" address="03ephost" split="100"/>
            <podcast:valueTimeSplit startTime="60" duration="240" remotePercentage="90">
                <podcast:valueRecipient name="Music Track Artist" type="node" address="03band" split="100"/>
            </podcast:valueTimeSplit>
        </podcast:value>
    </item>
</channel>
</rss>"#;
        let feed = parse_podcast_feed(xml, "https://example.com/feed.xml").unwrap();
        let ch_val = feed.value.as_ref().expect("channel value block");
        assert_eq!(ch_val.recipients.len(), 2);
        assert_eq!(ch_val.recipients[0].address, "03host");
        assert_eq!(ch_val.recipients[1].address, "03prod");

        let ep_val = feed.episodes[0].value.as_ref().expect("episode value block");
        assert_eq!(ep_val.recipients.len(), 1);
        assert_eq!(ep_val.recipients[0].address, "03ephost");
    }

    #[test]
    fn test_live_item_does_not_clobber_channel_metadata_or_value() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"
  xmlns:itunes="http://www.itunes.com/dtds/podcast-1.0.dtd"
  xmlns:podcast="https://podcastindex.org/namespace/1.0">
<channel>
    <title>Canonical Show</title>
    <link>https://canonical.example</link>
    <itunes:image href="https://canonical.example/cover.jpg"/>
    <podcast:person role="host">Real Host</podcast:person>
    <podcast:value type="lightning" method="keysend">
        <podcast:valueRecipient name="Real Host" type="node" address="03real" split="100"/>
    </podcast:value>
    <podcast:liveItem status="live" start="2026-12-30T12:00:00Z">
        <title>LIVE STREAM OVERWRITE ATTEMPT</title>
        <link>https://live.example/override</link>
        <itunes:image href="https://live.example/live-art.jpg"/>
        <podcast:person role="guest">Live Guest</podcast:person>
        <podcast:value type="lightning" method="keysend">
            <podcast:valueRecipient name="Live Guest" type="node" address="03live" split="100"/>
        </podcast:value>
        <enclosure url="https://live.example/stream.mp3" type="audio/mpeg"/>
    </podcast:liveItem>
    <item>
        <title>Regular Episode</title>
        <guid>reg-1</guid>
        <enclosure url="https://canonical.example/ep1.mp3" type="audio/mpeg"/>
    </item>
</channel>
</rss>"#;
        let feed = parse_podcast_feed(xml, "https://canonical.example/feed.xml").unwrap();
        assert_eq!(feed.title, "Canonical Show");
        assert_eq!(feed.link.as_deref(), Some("https://canonical.example"));
        assert_eq!(feed.image.as_deref(), Some("https://canonical.example/cover.jpg"));
        assert_eq!(feed.persons.len(), 1);
        assert_eq!(feed.persons[0].name, "Real Host");
        let val = feed.value.as_ref().expect("channel value block");
        assert_eq!(val.recipients.len(), 1);
        assert_eq!(val.recipients[0].address, "03real");
        assert_eq!(feed.episodes.len(), 1);
        assert_eq!(feed.episodes[0].title, "Regular Episode");
        // Live item is parsed separately into `feed.live_items`.
        assert_eq!(feed.live_items.len(), 1);
        assert_eq!(feed.live_items[0].status, "live");
        assert_eq!(feed.live_items[0].title, "LIVE STREAM OVERWRITE ATTEMPT");
        assert_eq!(feed.live_items[0].enclosure_url, "https://live.example/stream.mp3");
        assert_eq!(feed.live_items[0].persons.len(), 1);
        assert_eq!(feed.live_items[0].value.as_ref().unwrap().recipients[0].address, "03live");
    }

    #[test]
    fn test_podcast_guid_v5_conforms_to_pc20_spec() {
        // Canonical Podcasting 2.0 UUIDv5 strips http/https scheme and trailing slashes.
        let g1 = podcast_guid_v5("https://example.com/feed.xml");
        let g2 = podcast_guid_v5("http://example.com/feed.xml/");
        let g3 = podcast_guid_v5("example.com/feed.xml///");
        assert_eq!(g1, g2);
        assert_eq!(g1, g3);
        assert_eq!(g1.len(), 36);
        // Version 5 nibble at index 14 and RFC 4122 variant nibble at index 19.
        assert_eq!(g1.as_bytes()[14], b'5');
        assert!(matches!(g1.as_bytes()[19], b'8' | b'9' | b'a' | b'b'));
        // Verified RFC 4122 UUIDv5 over namespace ead4c236-bf58-58c6-a2c6-a6b28d128cb6
        // and normalized "feeds.transistor.fm/the-podcasting-20-podcast".
        assert_eq!(
            podcast_guid_v5("https://feeds.transistor.fm/the-podcasting-20-podcast"),
            "e0cd87ff-acbc-5307-98b9-5e67bd829350"
        );
    }

    #[test]
    fn test_parse_live_item_alt_enclosure_content_link_and_value_time_splits() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:podcast="https://podcastindex.org/namespace/1.0">
<channel>
    <title>PC20 Full Show</title>
    <podcast:liveItem status="LIVE" start="2026-12-30T12:00:00Z" end="2026-12-30T14:00:00Z">
        <title>Friday Livestream</title>
        <guid>live-friday-1</guid>
        <podcast:alternateEnclosure type="application/x-mpegURL" default="true">
            <podcast:source uri="https://live.example/hls.m3u8"/>
        </podcast:alternateEnclosure>
        <podcast:contentLink href="https://live.example/watch">Watch Live</podcast:contentLink>
    </podcast:liveItem>
    <item>
        <title>Split Episode</title>
        <guid>ep-splits</guid>
        <enclosure url="https://example.com/ep.mp3" type="audio/mpeg"/>
        <podcast:value type="lightning" method="keysend">
            <podcast:valueRecipient name="Host" type="node" address="03host" split="100"/>
            <podcast:valueTimeSplit startTime="30" duration="90" remotePercentage="150">
                <podcast:valueRecipient name="Guest" type="node" address="03guest" split="100"/>
                <podcast:valueTimeSplit startTime="40" duration="10" remotePercentage="50">
                    <podcast:valueRecipient name="NestedIgnored" type="node" address="03nested" split="100"/>
                </podcast:valueTimeSplit>
            </podcast:valueTimeSplit>
            <podcast:valueTimeSplit startTime="120" duration="60" remoteStartTime="15">
                <podcast:remoteItem feedGuid="917393e3-1b1e-5cef-ace4-edaa54e1f810" itemGuid="track-1"/>
            </podcast:valueTimeSplit>
        </podcast:value>
    </item>
</channel>
</rss>"#;
        let feed = parse_podcast_feed(xml, "https://example.com/feed.xml").unwrap();
        assert_eq!(feed.live_items.len(), 1);
        let live = &feed.live_items[0];
        assert_eq!(live.status, "live");
        assert_eq!(live.start.as_deref(), Some("2026-12-30T12:00:00Z"));
        assert_eq!(live.end.as_deref(), Some("2026-12-30T14:00:00Z"));
        assert_eq!(live.alternate_enclosures[0].url, "https://live.example/hls.m3u8");
        assert_eq!(live.content_links[0].href, "https://live.example/watch");
        assert_eq!(live.content_links[0].label.as_deref(), Some("Watch Live"));

        let ep_val = feed.episodes[0].value.as_ref().unwrap();
        assert_eq!(ep_val.recipients.len(), 1);
        assert_eq!(ep_val.time_splits.len(), 2);
        // Clamped from 150 -> 100; nested valueTimeSplit recipient ignored.
        assert_eq!(ep_val.time_splits[0].remote_percentage, 100);
        assert_eq!(ep_val.time_splits[0].recipients.len(), 1);
        assert_eq!(ep_val.time_splits[0].recipients[0].address, "03guest");
        // Default remotePercentage = 100, remoteStartTime = 15, remoteItem parsed.
        assert_eq!(ep_val.time_splits[1].remote_percentage, 100);
        assert_eq!(ep_val.time_splits[1].remote_start_time, 15.0);
        let remote = ep_val.time_splits[1].remote_item.as_ref().unwrap();
        assert_eq!(remote.feed_guid, "917393e3-1b1e-5cef-ace4-edaa54e1f810");
        assert_eq!(remote.item_guid.as_deref(), Some("track-1"));
    }

    #[test]
    fn test_xml_depth_limit_and_category_cap_enforced() {
        let mut deep = String::from("<rss><channel>");
        for _ in 0..80 {
            deep.push_str("<a>");
        }
        for _ in 0..80 {
            deep.push_str("</a>");
        }
        deep.push_str("</channel></rss>");
        assert!(parse_podcast_feed(&deep, "https://example.com/deep.xml").is_err());

        let mut many_cats = String::from("<rss xmlns:itunes=\"http://www.itunes.com/dtds/podcast-1.0.dtd\"><channel><title>Cats</title>");
        for i in 0..100 {
            many_cats.push_str(&format!("<itunes:category text=\"Cat{i}\"/>"));
            many_cats.push_str(&format!("<itunes:category text=\"Cat{i}\"/>"));
        }
        many_cats.push_str("</channel></rss>");
        let feed = parse_podcast_feed(&many_cats, "https://example.com/cats.xml").unwrap();
        assert_eq!(feed.categories.len(), MAX_CATEGORIES);
    }

    #[test]
    fn test_validate_podcast_url_blocks_ssrf_and_unproxied_onion() {
        assert!(validate_podcast_url("https://feeds.example.com/podcast.xml", false).is_ok());
        assert!(validate_podcast_url("http://feeds.example.com/podcast.xml", false).is_ok());
        assert!(validate_podcast_url("http://podcast123456.onion/feed.xml", true).is_ok());
        assert!(validate_podcast_url("https://podcast123456.onion/feed.xml", true).is_ok());

        for bad in [
            "",
            "http://127.0.0.1/feed.xml",
            "https://169.254.169.254/latest/meta-data",
            "http://10.0.0.1/feed.xml",
            "https://[::1]/feed.xml",
            "https://user:pass@feeds.example.com/feed.xml",
            "http://podcast123456.onion/feed.xml",
            "https://podcast123456.onion/feed.xml",
            "https://feeds.example.com/feed.xml\r\n",
        ] {
            assert!(
                validate_podcast_url(bad, false).is_err(),
                "must reject unsafe or unproxied podcast URL: {bad}"
            );
        }
    }
}
