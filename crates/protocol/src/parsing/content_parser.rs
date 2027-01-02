use crate::sort::CompactSortExt;
use nostr::prelude::*;
use std::sync::LazyLock;
use regex::Regex;
use ::url::Url;
/// Minimum length for naddr identifiers to be considered valid
const MIN_NADDR_LENGTH: usize = 10;
/// YouTube video IDs are exactly 11 characters
const YOUTUBE_VIDEO_ID_LENGTH: usize = 11;
static URL_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"https?://[^\s]+").expect("Failed to compile URL regex"));
/// Clean trailing punctuation from URLs that may have been captured by regex
use crate::parsing::nostr_entities::clean_url_trailing_punctuation;
/// Extract every URL token from note content, applying the same
/// trailing-punctuation cleaning as [`parse_content`].
///
/// Distinct from `parse_content`: its [`ContentToken`] variants store
/// *transformed* values for embeds (YouTube IDs, widget URLs, …), not the
/// raw URLs as written, so they cannot be used to answer "which URLs does
/// this note contain?". Callers that need the literal URL set — e.g.
/// NIP-92 `imeta` matching, which is exact-token,
/// not substring — must use this helper. Deduplication is
/// not performed.
pub fn extract_content_urls(content: &str) -> Vec<String> {
    URL_PATTERN
        .find_iter(content)
        .map(|mat| clean_url_trailing_punctuation(mat.as_str()).to_string())
        .collect()
}
use crate::parsing::nostr_entities::{BARE_BECH32_PATTERN, NOSTR_URI_PATTERN};
static HASHTAG_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"#(\w+)").expect("Failed to compile hashtag regex"));
/// Maximum inline Cashu token length accepted by [`parse_content`] (`W2-P1-23`)
/// so oversized zero-click note payloads cannot stall main-thread rendering.
#[cfg(feature = "cashu")]
const MAX_CASHU_TOKEN_MATCH_LEN: usize = 16 * 1024;

#[cfg(feature = "cashu")]
static CASHU_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"cashu[AB][A-Za-z0-9_=-]+").expect("Failed to compile cashu regex"));
static SCRUPLE_TOKEN_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\bscashA[A-Za-z0-9_-]{24,}\b").expect("Failed to compile scruple token regex")
});
static CLINK_OFFER_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\bnoffer1[qpzry9x8gf2tvdw0s3jn54khce6mua7l]{20,}\b")
        .expect("Failed to compile CLINK offer regex")
});
/// Maximum inline BOLT11 / BOLT12 token length accepted by [`parse_content`]
/// so oversized note payloads cannot stall main-thread parsing.
const MAX_LIGHTNING_TOKEN_MATCH_LEN: usize = 4096;
static BOLT11_INVOICE_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\b(?:lightning:)?(lnbc(?:\d+[munp]?)?1[qpzry9x8gf2tvdw0s3jn54khce6mua7l]{117,})\b",
    )
    .expect("Failed to compile BOLT11 invoice regex")
});
static BOLT12_OFFER_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:lightning:)?(lno1[qpzry9x8gf2tvdw0s3jn54khce6mua7l]{20,})\b")
        .expect("Failed to compile BOLT12 offer regex")
});
static ISBN_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"isbn:[\dXx-]{10,17}").expect("Failed to compile ISBN regex"));
static DOI_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"doi:10\.[^\s]+").expect("Failed to compile DOI regex"));
static ISAN_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"isan:[0-9A-Fa-f-]{16,32}").expect("Failed to compile ISAN regex"));
static PODCAST_FEED_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"podcast:guid:[A-Za-z0-9_-]+").expect("Failed to compile podcast feed regex")
});
static PODCAST_EPISODE_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"podcast:item:guid:[A-Za-z0-9_-]+")
        .expect("Failed to compile podcast episode regex")
});
static BITCOIN_TX_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"bitcoin:tx:[a-fA-F0-9]{64}").expect("Failed to compile bitcoin tx regex")
});
static BITCOIN_ADDRESS_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"bitcoin:address:(?:bc1[a-zA-HJ-NP-Z0-9]{39,87}|[13][a-km-zA-HJ-NP-Z1-9]{25,34})")
        .expect("Failed to compile bitcoin address regex")
});
static GEOHASH_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"geo:[0-9a-z]{1,12}").expect("Failed to compile geohash regex"));
/// BUD-10 Blossom URI: `blossom:<sha256>.<ext>[?xs=…&as=…&sz=…]`
/// <https://github.com/hzrd149/blossom/blob/master/buds/10.md>
static BLOSSOM_URI_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\bblossom:[0-9a-fA-F]{64}\.[A-Za-z0-9]{1,16}(?:\?[^\s]+)?")
        .expect("Failed to compile blossom URI regex")
});
/// Represents different types of content tokens that can appear in a note
#[derive(Debug, Clone, PartialEq)]
pub enum ContentToken {
    Text(String),
    Link(String),
    Image(String),
    Video(String),
    WavlakeTrack(String),
    WavlakeAlbum(String),
    WavlakeArtist(String),
    WavlakePlaylist(String),
    TwitterTweet(String),
    TwitchStream(String),
    TwitchClip(String),
    TwitchVod(String),
    KickStream(String),
    Mention(String),
    EventMention(String),
    Hashtag(String),
    YouTube(String),
    SpotifyTrack(String),
    SpotifyAlbum(String),
    SpotifyPlaylist(String),
    SpotifyEpisode(String),
    SoundCloud(String),
    AppleMusicAlbum(String),
    AppleMusicPlaylist(String),
    AppleMusicSong(String),
    MixCloud(String, String),
    Rumble(String),
    Tidal(String),
    ZapStream(String),
    ZapCookingRecipe(String),
    CashuToken(String),
    ScrupleToken(String),
    ClinkOffer(String),
    Bolt11Invoice(String),
    Bolt12Offer(String),
    Isbn(String),
    Doi(String),
    Isan(String),
    PodcastFeed(String),
    PodcastEpisode(String),
    BitcoinTx(String),
    BitcoinAddress(String),
    Geohash(String),
    /// BUD-10 `blossom:` content-addressed blob reference with discovery hints
    BlossomUri(nostr_blossom::bud10::BlossomUri),
    NostrBlueLiveStream(String),
    NostrBlueVideo(String),
    NostrBluePhoto(String),
    NostrBlueVoice(String),
    NostrBluePodcastShow(String),
    NostrBluePodcastEpisode(String),
    NostrBlueMusicPlaylist(String),
    NostrBlueRadioStation(String),
    NostrBlueRssMusicAlbum(String),
    NostrBlueTrack(String),
    NostrBlueAlbum(String),
    NostrBlueArtist(String),
    NostrBlueArticle(String),
    NostrBlueRecipe(String),
    NostrBlueNote(String),
    NostrBlueProfile(String),
    NostrBlueCalendarEvent(String),
    NostrBlueWiki(String),
    NostrBluePublication(String),
    NostrBlueNip(String),
    NostrBluePinboard(String),
    NostrBlueBadge(String),
    NostrBlueProduct(String),
    NostrBlueCodeRepo(String),
    NostrBlueCommunity(String),
    NostrBlueChannel(String),
    NostrBlueRssPodcastEpisode(String, String),
    NostrBlueRssPodcastShow(String),
    NostrBlueMap(String),
    /// Currency-safe inline (`display: false`) or display (`display: true`) LaTeX math expression.
    Math { tex: String, display: bool },
}
/// Build a map of URL -> lowercase MIME type from NIP-92 `imeta` tags so
/// extensionless media URLs (e.g. Blossom `https://host/<64-hex>`) classify
/// accurately as images or videos.
fn extract_imeta_mimes(tags: &[Tag]) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    for tag in tags {
        if tag.kind() != "imeta" {
            continue;
        }
        let mut url: Option<&str> = None;
        let mut mime: Option<&str> = None;
        for entry in tag.as_slice().iter().skip(1) {
            if let Some((k, v)) = entry.split_once(' ') {
                let v = v.trim();
                match k {
                    "url" if !v.is_empty() => url = Some(v),
                    "m" if !v.is_empty() => mime = Some(v),
                    _ => {}
                }
            }
        }
        if let (Some(u), Some(m)) = (url, mime) {
            map.insert(u.to_string(), m.to_ascii_lowercase());
        }
    }
    map
}

/// Zero-allocation case-insensitive ASCII substring check used to short-circuit
/// case-insensitive regex scans (`NOSTR_URI_PATTERN`, `BARE_BECH32_PATTERN`,
/// `CLINK_OFFER_PATTERN`) on plain notes.
#[inline]
fn contains_ascii_icase(haystack: &[u8], needle_lower: &[u8]) -> bool {
    let n = needle_lower.len();
    if n == 0 {
        return true;
    }
    if haystack.len() < n {
        return false;
    }
    let first = needle_lower[0];
    let first_upper = first.to_ascii_uppercase();
    let last_start = haystack.len() - n;
    let mut i = 0;
    while i <= last_start {
        let b = haystack[i];
        if (b == first || b == first_upper)
            && haystack[i..i + n].eq_ignore_ascii_case(needle_lower)
        {
            return true;
        }
        i += 1;
    }
    false
}

/// Parse note content into structured tokens, also appending standalone NIP-18
/// `q` tag quotes (events or coordinates referenced via `["q", ...]` tags that
/// are not already linked inline in `content`).
pub fn parse_content(content: &str, tags: &[Tag]) -> Vec<ContentToken> {
    let mut tokens = Vec::new();
    let mut last_end = 0;
    let mut matches: Vec<(usize, usize, ContentToken)> = Vec::new();
    let bytes = content.as_bytes();
    let has_colon = bytes.contains(&b':');
    let has_hash = bytes.contains(&b'#');
    let has_one = bytes.contains(&b'1');
    let has_dollar = bytes.contains(&b'$');

    if has_colon && content.contains("://") {
        let imeta_mimes = extract_imeta_mimes(tags);
        for mat in URL_PATTERN.find_iter(content) {
            let raw_url = mat.as_str();
            let url = clean_url_trailing_punctuation(raw_url).to_string();
            let actual_end = mat.start() + url.len();
            let imeta_mime = imeta_mimes.get(&url).map(String::as_str);
            let token = if is_image_url(&url) || imeta_mime.is_some_and(|m| m.starts_with("image/"))
            {
                ContentToken::Image(url)
            } else if let Some(video_id) = extract_youtube_id(&url) {
                ContentToken::YouTube(video_id)
            } else if is_video_url(&url) || imeta_mime.is_some_and(|m| m.starts_with("video/")) {
                ContentToken::Video(url)
            } else if let Some(track_id) = extract_wavlake_track_id(&url) {
                ContentToken::WavlakeTrack(track_id)
            } else if let Some(album_id) = extract_wavlake_album_id(&url) {
                ContentToken::WavlakeAlbum(album_id)
            } else if let Some(artist_id) = extract_wavlake_artist_id(&url) {
                ContentToken::WavlakeArtist(artist_id)
            } else if let Some(playlist_id) = extract_wavlake_playlist_id(&url) {
                ContentToken::WavlakePlaylist(playlist_id)
            } else if let Some(tweet_id) = extract_twitter_tweet_id(&url) {
                ContentToken::TwitterTweet(tweet_id)
            } else if let Some(clip_slug) = extract_twitch_clip(&url) {
                ContentToken::TwitchClip(clip_slug)
            } else if let Some(vod_id) = extract_twitch_vod(&url) {
                ContentToken::TwitchVod(vod_id)
            } else if let Some(channel) = extract_twitch_channel(&url) {
                ContentToken::TwitchStream(channel)
            } else if let Some(channel) = extract_kick_channel(&url) {
                ContentToken::KickStream(channel)
            } else if let Some(spotify_token) = extract_spotify(&url) {
                spotify_token
            } else if let Some(soundcloud_url) = extract_soundcloud(&url) {
                ContentToken::SoundCloud(soundcloud_url)
            } else if let Some(apple_token) = extract_apple_music(&url) {
                apple_token
            } else if let Some((username, mix)) = extract_mixcloud(&url) {
                ContentToken::MixCloud(username, mix)
            } else if let Some(embed_url) = extract_rumble(&url) {
                ContentToken::Rumble(embed_url)
            } else if let Some(embed_url) = extract_tidal(&url) {
                ContentToken::Tidal(embed_url)
            } else if let Some(naddr) = extract_zapstream(&url) {
                ContentToken::ZapStream(naddr)
            } else if let Some(naddr) = extract_zapcooking(&url) {
                ContentToken::ZapCookingRecipe(naddr)
            } else if let Some(nostr_blue_token) = extract_nostr_blue(&url) {
                nostr_blue_token
            } else {
                ContentToken::Link(url)
            };
            matches.push((mat.start(), actual_end, token));
        }
    }
    if has_colon && has_one && contains_ascii_icase(bytes, b"nostr:") {
        for mat in NOSTR_URI_PATTERN.find_iter(content) {
            let uri = mat.as_str();
            let identifier = if uri.len() > 6 && uri[..6].eq_ignore_ascii_case("nostr:") {
                &uri[6..]
            } else {
                uri
            };
            let identifier_lower = identifier.to_lowercase();
            let content_token = if let Ok(nip19) = Nip19::from_bech32(&identifier_lower) {
                match nip19 {
                    Nip19::Pubkey(_) | Nip19::Profile(_) => {
                        Some(ContentToken::Mention(uri.to_string()))
                    }
                    Nip19::EventId(_) | Nip19::Event(_) | Nip19::Coordinate(_) => {
                        Some(ContentToken::EventMention(uri.to_string()))
                    }
                    Nip19::Secret(_) | Nip19::EncryptedSecret(_) => None,
                }
            } else if identifier_lower.starts_with("npub1")
                || identifier_lower.starts_with("nprofile1")
            {
                Some(ContentToken::Mention(uri.to_string()))
            } else if identifier_lower.starts_with("note1")
                || identifier_lower.starts_with("nevent1")
                || identifier_lower.starts_with("naddr1")
            {
                Some(ContentToken::EventMention(uri.to_string()))
            } else {
                None
            };
            if let Some(token) = content_token {
                matches.push((mat.start(), mat.end(), token));
            }
        }
    }
    if has_one
        && (contains_ascii_icase(bytes, b"npub1")
            || contains_ascii_icase(bytes, b"nprofile1")
            || contains_ascii_icase(bytes, b"note1")
            || contains_ascii_icase(bytes, b"nevent1")
            || contains_ascii_icase(bytes, b"naddr1"))
    {
        for mat in BARE_BECH32_PATTERN.find_iter(content) {
            let bech32_str = mat.as_str();
            let lower = bech32_str.to_lowercase();
            let content_token = if let Ok(nip19) = Nip19::from_bech32(&lower) {
                match nip19 {
                    Nip19::Pubkey(_) | Nip19::Profile(_) => {
                        Some(ContentToken::Mention(bech32_str.to_string()))
                    }
                    Nip19::EventId(_) | Nip19::Event(_) | Nip19::Coordinate(_) => {
                        Some(ContentToken::EventMention(bech32_str.to_string()))
                    }
                    Nip19::Secret(_) | Nip19::EncryptedSecret(_) => None,
                }
            } else if lower.starts_with("npub1") || lower.starts_with("nprofile1") {
                Some(ContentToken::Mention(bech32_str.to_string()))
            } else if lower.starts_with("note1")
                || lower.starts_with("nevent1")
                || lower.starts_with("naddr1")
            {
                Some(ContentToken::EventMention(bech32_str.to_string()))
            } else {
                None
            };
            if let Some(token) = content_token {
                matches.push((mat.start(), mat.end(), token));
            }
        }
    }
    if has_hash {
        for mat in HASHTAG_PATTERN.find_iter(content) {
            let leading_ok = content[..mat.start()]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_alphanumeric() && c != '&' && c != '_' && c != '#');
            if !leading_ok {
                continue;
            }
            let hashtag = mat.as_str()[1..].to_string();
            matches.push((mat.start(), mat.end(), ContentToken::Hashtag(hashtag)));
        }
    }
    #[cfg(feature = "cashu")]
    if content.contains("cashu") {
        for mat in CASHU_PATTERN.find_iter(content) {
            let token_str = mat.as_str();
            if token_str.len() > MAX_CASHU_TOKEN_MATCH_LEN {
                continue;
            }
            matches.push((
                mat.start(),
                mat.end(),
                ContentToken::CashuToken(token_str.to_string()),
            ));
        }
    }
    if content.contains("scashA") {
        for mat in SCRUPLE_TOKEN_PATTERN.find_iter(content) {
            let token_str = mat.as_str().to_string();
            matches.push((mat.start(), mat.end(), ContentToken::ScrupleToken(token_str)));
        }
    }
    if has_one && contains_ascii_icase(bytes, b"noffer1") {
        for mat in CLINK_OFFER_PATTERN.find_iter(content) {
            let raw_offer = mat.as_str();
            if crate::nips::clink::ClinkPointerParser::parse_offer(raw_offer).is_some() {
                matches.push((
                    mat.start(),
                    mat.end(),
                    ContentToken::ClinkOffer(raw_offer.to_string()),
                ));
            }
        }
    }
    if has_one && contains_ascii_icase(bytes, b"lnbc") {
        for cap in BOLT11_INVOICE_PATTERN.captures_iter(content) {
            let Some(full) = cap.get(0) else {
                continue;
            };
            let Some(inv_match) = cap.get(1) else {
                continue;
            };
            let raw_invoice = inv_match.as_str();
            if raw_invoice.len() > MAX_LIGHTNING_TOKEN_MATCH_LEN {
                continue;
            }
            if crate::nips::spark_uri::is_valid_bolt11_invoice(raw_invoice, false) {
                matches.push((
                    full.start(),
                    full.end(),
                    ContentToken::Bolt11Invoice(raw_invoice.to_ascii_lowercase()),
                ));
            }
        }
    }
    if has_one && contains_ascii_icase(bytes, b"lno1") {
        for cap in BOLT12_OFFER_PATTERN.captures_iter(content) {
            let Some(full) = cap.get(0) else {
                continue;
            };
            let Some(offer_match) = cap.get(1) else {
                continue;
            };
            let raw_offer = offer_match.as_str();
            if raw_offer.len() > MAX_LIGHTNING_TOKEN_MATCH_LEN {
                continue;
            }
            if let Ok(canonical) = crate::nips::bolt12::canonicalize_mainnet_bolt12_offer(raw_offer)
            {
                matches.push((
                    full.start(),
                    full.end(),
                    ContentToken::Bolt12Offer(canonical),
                ));
            }
        }
    }
    if has_colon {
        if content.contains("isbn:") {
            for mat in ISBN_PATTERN.find_iter(content) {
                let isbn = mat
                    .as_str()
                    .strip_prefix("isbn:")
                    .unwrap_or(mat.as_str())
                    .to_string();
                matches.push((mat.start(), mat.end(), ContentToken::Isbn(isbn)));
            }
        }
        if content.contains("doi:") {
            for mat in DOI_PATTERN.find_iter(content) {
                let doi = mat
                    .as_str()
                    .strip_prefix("doi:")
                    .unwrap_or(mat.as_str())
                    .to_string();
                matches.push((mat.start(), mat.end(), ContentToken::Doi(doi)));
            }
        }
        if content.contains("isan:") {
            for mat in ISAN_PATTERN.find_iter(content) {
                let isan = mat
                    .as_str()
                    .strip_prefix("isan:")
                    .unwrap_or(mat.as_str())
                    .to_string();
                matches.push((mat.start(), mat.end(), ContentToken::Isan(isan)));
            }
        }
        if content.contains("podcast:") {
            if content.contains("podcast:guid:") {
                for mat in PODCAST_FEED_PATTERN.find_iter(content) {
                    let guid = mat
                        .as_str()
                        .strip_prefix("podcast:guid:")
                        .unwrap_or(mat.as_str())
                        .to_string();
                    matches.push((mat.start(), mat.end(), ContentToken::PodcastFeed(guid)));
                }
            }
            if content.contains("podcast:item:guid:") {
                for mat in PODCAST_EPISODE_PATTERN.find_iter(content) {
                    let guid = mat
                        .as_str()
                        .strip_prefix("podcast:item:guid:")
                        .unwrap_or(mat.as_str())
                        .to_string();
                    matches.push((mat.start(), mat.end(), ContentToken::PodcastEpisode(guid)));
                }
            }
        }
        if content.contains("bitcoin:") {
            if content.contains("bitcoin:tx:") {
                for mat in BITCOIN_TX_PATTERN.find_iter(content) {
                    let txid = mat
                        .as_str()
                        .strip_prefix("bitcoin:tx:")
                        .unwrap_or(mat.as_str())
                        .to_string();
                    matches.push((mat.start(), mat.end(), ContentToken::BitcoinTx(txid)));
                }
            }
            if content.contains("bitcoin:address:") {
                for mat in BITCOIN_ADDRESS_PATTERN.find_iter(content) {
                    let address = mat
                        .as_str()
                        .strip_prefix("bitcoin:address:")
                        .unwrap_or(mat.as_str())
                        .to_string();
                    matches.push((
                        mat.start(),
                        mat.end(),
                        ContentToken::BitcoinAddress(address),
                    ));
                }
            }
        }
        if content.contains("geo:") {
            for mat in GEOHASH_PATTERN.find_iter(content) {
                let geohash = mat
                    .as_str()
                    .strip_prefix("geo:")
                    .unwrap_or(mat.as_str())
                    .to_string();
                matches.push((mat.start(), mat.end(), ContentToken::Geohash(geohash)));
            }
        }
        if content.contains("blossom:") {
            for mat in BLOSSOM_URI_PATTERN.find_iter(content) {
                // Trim trailing punctuation that was captured by the greedy query
                // matcher (same heuristic as plain URLs: "…sz=117475." etc.).
                let candidate = clean_url_trailing_punctuation(mat.as_str());
                // Strict re-validation via the vendored BUD-10 parser: falls back to
                // plain text when the match isn't a well-formed URI (bad params, bad
                // `as` pubkey, non-positive `sz`, …).
                if let Ok(uri) = candidate.parse::<nostr_blossom::bud10::BlossomUri>() {
                    matches.push((
                        mat.start(),
                        mat.start() + candidate.len(),
                        ContentToken::BlossomUri(uri),
                    ));
                }
            }
        }
    }
    if has_dollar {
        for span in crate::parsing::latex::extract_math_spans(content) {
            matches.push((
                span.start,
                span.end,
                ContentToken::Math {
                    tex: span.tex,
                    display: span.display,
                },
            ));
        }
    }
    if matches.len() > 1 {
        matches.sort_compact_by_key(|m| m.0);
    }
    for (start, end, token) in matches {
        if start < last_end {
            continue;
        }
        if start > last_end {
            let text = content[last_end..start].to_string();
            if !text.is_empty() {
                tokens.push(ContentToken::Text(text));
            }
        }
        tokens.push(token);
        last_end = end;
    }
    if last_end < content.len() {
        let text = content[last_end..].to_string();
        if !text.is_empty() {
            tokens.push(ContentToken::Text(text));
        }
    }
    // Append standalone NIP-18 `q` tags that are not already embedded inline in `content`.
    if tags.iter().any(|t| t.kind() == "q") {
        let mut inline_event_ids: std::collections::HashSet<EventId> =
            std::collections::HashSet::new();
        let mut inline_coords: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        for tok in &tokens {
            if let ContentToken::EventMention(raw) = tok {
                let lower = raw.to_lowercase();
                let ident = lower.strip_prefix("nostr:").unwrap_or(&lower);
                if let Ok(nip19) = Nip19::from_bech32(ident) {
                    match nip19 {
                        Nip19::EventId(id) => {
                            inline_event_ids.insert(id);
                        }
                        Nip19::Event(ev) => {
                            inline_event_ids.insert(ev.event_id);
                        }
                        Nip19::Coordinate(coord) => {
                            inline_coords.insert(format!(
                                "{}:{}:{}",
                                coord.kind.as_u16(),
                                coord.public_key.to_hex(),
                                coord.identifier
                            ));
                        }
                        _ => {}
                    }
                }
            }
        }
        for tag in tags {
            if tag.kind() != "q" {
                continue;
            }
            let slice = tag.as_slice();
            let Some(target) = slice.get(1).map(|s| s.trim()).filter(|s| !s.is_empty()) else {
                continue;
            };
            let relay_hint = slice
                .get(2)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .and_then(|s| RelayUrl::parse(s).ok());
            if let Ok(event_id) = EventId::from_hex(target) {
                if !inline_event_ids.insert(event_id) {
                    continue;
                }
                let mut nevent = Nip19Event::new(event_id);
                if let Some(relay) = relay_hint {
                    nevent = nevent.relays([relay]);
                }
                if let Some(author) = slice
                    .get(3)
                    .map(|s| s.trim())
                    .and_then(|s| PublicKey::from_hex(s).ok())
                {
                    nevent = nevent.author(author);
                }
                if let Ok(encoded) = nevent.to_bech32() {
                    tokens.push(ContentToken::EventMention(format!("nostr:{encoded}")));
                }
            } else if let Ok(coord) = Coordinate::from_kpi_format(target) {
                let canonical = format!(
                    "{}:{}:{}",
                    coord.kind.as_u16(),
                    coord.public_key.to_hex(),
                    coord.identifier
                );
                if !inline_coords.insert(canonical) {
                    continue;
                }
                let relays: Vec<RelayUrl> = relay_hint.into_iter().collect();
                let nip19_coord = Nip19Coordinate::new(coord, relays);
                if let Ok(encoded) = nip19_coord.to_bech32() {
                    tokens.push(ContentToken::EventMention(format!("nostr:{encoded}")));
                }
            }
        }
    }
    if tokens.is_empty() {
        tokens.push(ContentToken::Text(content.to_string()));
    }
    tokens
}
/// Check if a URL points to an image by explicit file extension (ignoring
/// query/fragment). Never matches arbitrary substrings like `"image"` or
/// `"/image/"` that false-positive on repo/article/video URLs.
pub fn is_image_url(url: &str) -> bool {
    let lower = url.to_lowercase();
    let path = lower.split('?').next().unwrap_or(&lower);
    let path = path.split('#').next().unwrap_or(path);
    path.ends_with(".jpg")
        || path.ends_with(".jpeg")
        || path.ends_with(".png")
        || path.ends_with(".gif")
        || path.ends_with(".webp")
        || path.ends_with(".svg")
        || path.ends_with(".bmp")
        || path.ends_with(".avif")
        || path.ends_with(".ico")
}
/// Extract a validated resource ID from an exact Wavlake URL:
/// `https://[www.]wavlake.com/{kind}/{id}`.
///
/// Strictly enforces an exact host allowlist (`wavlake.com`, `www.wavlake.com`),
/// HTTP(S) scheme, exact two-segment path, no raw path traversal or percent-encoding,
/// and safe slug/UUID characters (`[A-Za-z0-9_-]`, 1..=64).
fn extract_wavlake_resource_id(url: &str, expected_kind: &str) -> Option<String> {
    let authority_and_path = url.split_once("://")?.1;
    let raw_before_qf = authority_and_path.split(['?', '#']).next().unwrap_or("");
    if raw_before_qf.contains("..")
        || raw_before_qf.contains('\\')
        || raw_before_qf.contains('%')
    {
        return None;
    }
    let parsed = Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    if !matches!(host.as_str(), "wavlake.com" | "www.wavlake.com") {
        return None;
    }
    let segments: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
    if segments.len() != 2 || !segments[0].eq_ignore_ascii_case(expected_kind) {
        return None;
    }
    let id = segments[1];
    if !is_safe_embed_slug(id, 64) {
        return None;
    }
    Some(id.to_string())
}
/// Extract track ID from Wavlake URLs
/// Supports: https://wavlake.com/track/{id}
fn extract_wavlake_track_id(url: &str) -> Option<String> {
    extract_wavlake_resource_id(url, "track")
}
/// Extract album ID from Wavlake URLs
/// Supports: https://wavlake.com/album/{id}
fn extract_wavlake_album_id(url: &str) -> Option<String> {
    extract_wavlake_resource_id(url, "album")
}
/// Extract artist ID from Wavlake URLs
/// Supports: https://wavlake.com/artist/{id}
fn extract_wavlake_artist_id(url: &str) -> Option<String> {
    extract_wavlake_resource_id(url, "artist")
}
/// Extract playlist ID from Wavlake URLs
/// Supports: https://wavlake.com/playlist/{id}
fn extract_wavlake_playlist_id(url: &str) -> Option<String> {
    extract_wavlake_resource_id(url, "playlist")
}
/// Check if a URL points to a video file (not YouTube - handled separately)
fn is_video_url(url: &str) -> bool {
    let lower = url.to_lowercase();
    if lower.contains("youtube.com") || lower.contains("youtu.be") {
        return false;
    }
    let path = lower.split('?').next().unwrap_or(&lower);
    let path = path.split('#').next().unwrap_or(path);
    path.ends_with(".mp4")
        || path.ends_with(".m4v")
        || path.ends_with(".webm")
        || path.ends_with(".mov")
        || path.ends_with(".avi")
        || path.ends_with(".mkv")
        || path.ends_with(".ogg")
        || path.ends_with(".ogv")
        || path.ends_with(".3gp")
        || path.ends_with(".3gpp")
        || path.ends_with(".flv")
}
/// Extract tweet ID from Twitter/X URLs using strict host and path validation.
/// Supports: `(www.|mobile.)?(twitter|x).com/<user>/status/<digits>`
fn extract_twitter_tweet_id(url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    if !matches!(
        host.as_str(),
        "twitter.com"
            | "www.twitter.com"
            | "mobile.twitter.com"
            | "x.com"
            | "www.x.com"
            | "mobile.x.com"
    ) {
        return None;
    }
    let segs: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
    if segs.len() < 3 || !segs[1].eq_ignore_ascii_case("status") {
        return None;
    }
    let tweet_id = segs[2];
    if !tweet_id.is_empty()
        && tweet_id.len() <= 20
        && tweet_id.bytes().all(|b| b.is_ascii_digit())
    {
        return Some(tweet_id.to_string());
    }
    None
}
/// Check that an embed identifier/slug consists solely of safe URL path/query
/// characters (`[A-Za-z0-9_-]`) and is within a sane length bound.
fn is_safe_embed_slug(s: &str, max_len: usize) -> bool {
    !s.is_empty()
        && s.len() <= max_len
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Extract channel name from Twitch stream URLs
/// Supports: twitch.tv/{channel}
fn extract_twitch_channel(url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host != "twitch.tv" && host != "www.twitch.tv" && host != "m.twitch.tv" {
        return None;
    }
    let mut segs = parsed.path_segments()?.filter(|s| !s.is_empty());
    let channel = segs.next()?;
    let next = segs.next();
    if matches!(
        channel.to_ascii_lowercase().as_str(),
        "videos" | "directory" | "downloads" | "jobs" | "p" | "settings" | "subscriptions"
    ) {
        return None;
    }
    if next.is_some_and(|s| s.eq_ignore_ascii_case("clip")) {
        return None;
    }
    if channel.len() >= 4
        && channel.len() <= 25
        && channel
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Some(channel.to_string());
    }
    None
}
/// Extract clip slug from Twitch clip URLs
/// Supports: clips.twitch.tv/{slug}, twitch.tv/*/clip/{slug}
fn extract_twitch_clip(url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let segs: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
    if host == "clips.twitch.tv" {
        let slug = *segs.first()?;
        return is_safe_embed_slug(slug, 128).then(|| slug.to_string());
    }
    if (host == "twitch.tv" || host == "www.twitch.tv" || host == "m.twitch.tv")
        && segs.len() >= 3
        && segs[1].eq_ignore_ascii_case("clip")
    {
        let slug = segs[2];
        return is_safe_embed_slug(slug, 128).then(|| slug.to_string());
    }
    None
}
/// Extract video ID from Twitch VOD URLs
/// Supports: twitch.tv/videos/{id}
fn extract_twitch_vod(url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host != "twitch.tv" && host != "www.twitch.tv" && host != "m.twitch.tv" {
        return None;
    }
    let segs: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
    if segs.len() >= 2 && segs[0].eq_ignore_ascii_case("videos") {
        let vod_id = segs[1];
        if !vod_id.is_empty() && vod_id.len() <= 32 && vod_id.bytes().all(|b| b.is_ascii_digit()) {
            return Some(vod_id.to_string());
        }
    }
    None
}
/// The video-id segment of a path: everything up to the first `?`, `#` or `/`.
fn youtube_path_segment(s: &str) -> &str {
    s.split(['?', '#', '/']).next().unwrap_or(s)
}

/// True when `id` has the fixed 11-byte YouTube video-id length and safe charset.
fn is_youtube_video_id(id: &str) -> bool {
    id.len() == YOUTUBE_VIDEO_ID_LENGTH
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Extract YouTube video ID from various URL formats
/// Supports: youtube.com/watch?v=ID, youtu.be/ID, youtube.com/shorts/ID,
/// youtube.com/embed/ID, youtube.com/live/ID, youtube.com/v/ID
pub fn extract_youtube_id(url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let is_yt = host == "youtube.com"
        || host.ends_with(".youtube.com")
        || host == "youtube-nocookie.com"
        || host.ends_with(".youtube-nocookie.com");
    let is_short = host == "youtu.be" || host == "www.youtu.be";
    if !is_yt && !is_short {
        return None;
    }
    if is_short {
        let id = parsed
            .path_segments()?
            .find(|s| !s.is_empty())
            .map(youtube_path_segment)?;
        return is_youtube_video_id(id).then(|| id.to_string());
    }
    for (k, v) in parsed.query_pairs() {
        if k == "v" {
            let id = youtube_path_segment(&v);
            if is_youtube_video_id(id) {
                return Some(id.to_string());
            }
        }
    }
    let segs: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
    if segs.len() >= 2
        && matches!(
            segs[0].to_ascii_lowercase().as_str(),
            "shorts" | "embed" | "live" | "v"
        )
    {
        let id = youtube_path_segment(segs[1]);
        if is_youtube_video_id(id) {
            return Some(id.to_string());
        }
    }
    None
}
/// Check if URL host is a valid Spotify domain
fn is_spotify_host(url_str: &str) -> bool {
    Url::parse(url_str)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_lowercase()))
        .map(|h| h == "open.spotify.com" || h == "spotify.com" || h.ends_with(".spotify.com"))
        .unwrap_or(false)
}
/// Check if URL host is a valid Tidal domain
fn is_tidal_host(url_str: &str) -> bool {
    Url::parse(url_str)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_lowercase()))
        .map(|h| h == "tidal.com" || h == "embed.tidal.com" || h.ends_with(".tidal.com"))
        .unwrap_or(false)
}
/// Extract Spotify content from URL
/// Supports: open.spotify.com/track/ID, /album/ID, /playlist/ID, /episode/ID
fn extract_spotify(url: &str) -> Option<ContentToken> {
    if !is_spotify_host(url) {
        return None;
    }
    let parsed = Url::parse(url).ok()?;
    let segs: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
    for pair in segs.windows(2) {
        let kind = pair[0].to_ascii_lowercase();
        let id = pair[1];
        if !is_safe_embed_slug(id, 64) {
            continue;
        }
        match kind.as_str() {
            "track" => return Some(ContentToken::SpotifyTrack(id.to_string())),
            "album" => return Some(ContentToken::SpotifyAlbum(id.to_string())),
            "playlist" => return Some(ContentToken::SpotifyPlaylist(id.to_string())),
            "episode" => return Some(ContentToken::SpotifyEpisode(id.to_string())),
            _ => {}
        }
    }
    None
}
/// Check if URL host is a valid SoundCloud domain
fn is_soundcloud_host(url_str: &str) -> bool {
    Url::parse(url_str)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_lowercase()))
        .map(|h| h == "soundcloud.com" || h.ends_with(".soundcloud.com"))
        .unwrap_or(false)
}
/// Extract SoundCloud URL for widget embed
/// Supports: soundcloud.com/{user}/{track}
fn extract_soundcloud(url: &str) -> Option<String> {
    if !is_soundcloud_host(url) {
        return None;
    }
    let lower = url.to_lowercase();
    if !lower.contains("/live") {
        return Some(url.to_string());
    }
    None
}
/// Check if URL host is a valid Apple Music domain
fn is_apple_music_host(url_str: &str) -> bool {
    Url::parse(url_str)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_lowercase()))
        .map(|h| h == "music.apple.com")
        .unwrap_or(false)
}
/// Extract Apple Music content from URL
/// Supports: music.apple.com/{region}/album/{name}/{id}, /playlist/{name}/{id}
fn extract_apple_music(url: &str) -> Option<ContentToken> {
    if !is_apple_music_host(url) {
        return None;
    }
    let lower = url.to_lowercase();
    if lower.contains("?i=") {
        return Some(ContentToken::AppleMusicSong(url.to_string()));
    }
    if lower.contains("/album/") {
        return Some(ContentToken::AppleMusicAlbum(url.to_string()));
    }
    if lower.contains("/playlist/") {
        return Some(ContentToken::AppleMusicPlaylist(url.to_string()));
    }
    None
}
/// Extract MixCloud username and mix name from URL
/// Supports: mixcloud.com/{username}/{mix-name}
fn extract_mixcloud(url: &str) -> Option<(String, String)> {
    let parsed = Url::parse(url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host != "mixcloud.com" && host != "www.mixcloud.com" {
        return None;
    }
    let segs: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
    if segs.iter().any(|s| s.eq_ignore_ascii_case("live")) {
        return None;
    }
    if segs.len() >= 2
        && is_safe_embed_slug(segs[0], 128)
        && is_safe_embed_slug(segs[1], 160)
    {
        return Some((segs[0].to_string(), segs[1].to_string()));
    }
    None
}
/// Extract Rumble embed URL
/// Only supports: rumble.com/embed/{id}
/// Non-embed URLs are not supported as the renderer cannot convert them.
fn extract_rumble(url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    if parsed.scheme() != "https" && parsed.scheme() != "http" {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host != "rumble.com" && host != "www.rumble.com" {
        return None;
    }
    let segs: Vec<&str> = parsed.path_segments()?.filter(|s| !s.is_empty()).collect();
    if segs.len() >= 2 && segs[0].eq_ignore_ascii_case("embed") && is_safe_embed_slug(segs[1], 64) {
        return Some(format!("https://rumble.com/embed/{}/", segs[1]));
    }
    None
}
/// Extract Tidal embed URL
/// Supports: embed.tidal.com/{type}/{id}, tidal.com/browse/{type}/{id}
fn extract_tidal(url: &str) -> Option<String> {
    if is_tidal_host(url) {
        return Some(url.to_string());
    }
    None
}
/// Extract channel name from Kick stream URLs
/// Supports: kick.com/{channel}
fn extract_kick_channel(url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host != "kick.com" && host != "www.kick.com" {
        return None;
    }
    let mut segments = parsed.path_segments()?;
    let channel = segments.next()?.trim();
    if channel.is_empty()
        || segments.next().is_some_and(|s| !s.is_empty())
        || matches!(
            channel.to_ascii_lowercase().as_str(),
            "browse" | "categories" | "following" | "search" | "video" | "videos" | "clip"
        )
    {
        return None;
    }
    if channel.len() >= 3
        && channel.len() <= 30
        && channel
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        Some(channel.to_string())
    } else {
        None
    }
}
/// Check if URL host is a recognized NIP-53 live-stream web host carrying an `naddr1` path.
fn is_zapstream_host(url_str: &str) -> bool {
    Url::parse(url_str)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_lowercase()))
        .map(|h| {
            h == "zap.stream"
                || h.ends_with(".zap.stream")
                || h == "shosho.live"
                || h.ends_with(".shosho.live")
        })
        .unwrap_or(false)
}
/// Extract naddr from zap.stream URL
/// Supports: zap.stream/naddr1...
fn extract_zapstream(url: &str) -> Option<String> {
    if !is_zapstream_host(url) {
        return None;
    }
    if let Some(naddr_start) = url.find("naddr1") {
        let naddr = &url[naddr_start..];
        let naddr = naddr
            .split('?')
            .next()?
            .split('#')
            .next()?
            .split('/')
            .next()?;
        if naddr.starts_with("naddr1") && naddr.len() > MIN_NADDR_LENGTH {
            return Some(naddr.to_string());
        }
    }
    None
}
/// Check if URL host is a valid zap.cooking domain
fn is_zapcooking_host(url_str: &str) -> bool {
    Url::parse(url_str)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_lowercase()))
        .map(|h| h == "zap.cooking" || h.ends_with(".zap.cooking"))
        .unwrap_or(false)
}
/// Extract naddr from zap.cooking recipe URL
/// Supports: zap.cooking/recipe/naddr1...
fn extract_zapcooking(url: &str) -> Option<String> {
    if !is_zapcooking_host(url) {
        return None;
    }
    let lower = url.to_lowercase();
    if !lower.contains("/recipe/") {
        return None;
    }
    if let Some(naddr_start) = url.find("naddr1") {
        let naddr = &url[naddr_start..];
        let naddr = naddr
            .split('?')
            .next()?
            .split('#')
            .next()?
            .split('/')
            .next()?;
        if naddr.starts_with("naddr1") && naddr.len() > MIN_NADDR_LENGTH {
            return Some(naddr.to_string());
        }
    }
    None
}
/// Check if URL host is a valid nostr.blue domain (including localhost for development)
fn is_nostr_blue_host(url_str: &str) -> bool {
    Url::parse(url_str)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_lowercase()))
        .map(|h| {
            h == "nostr.blue" || h.ends_with(".nostr.blue") || h == "localhost" || h == "127.0.0.1"
        })
        .unwrap_or(false)
}
/// Extract content type and identifier from nostr.blue URLs
/// Returns appropriate ContentToken variant based on URL path
fn extract_nostr_blue(url: &str) -> Option<ContentToken> {
    if !is_nostr_blue_host(url) {
        return None;
    }
    let parsed = Url::parse(url).ok()?;
    let path = parsed.path();
    if path.starts_with("/videos/live/") {
        return extract_id_from_path(path, "/videos/live/").map(ContentToken::NostrBlueLiveStream);
    }
    if path.starts_with("/videos/")
        && !path.starts_with("/videos/live")
        && !path.starts_with("/videos/verts")
        && !path.starts_with("/videos/new")
    {
        return extract_id_from_path(path, "/videos/").map(ContentToken::NostrBlueVideo);
    }
    if path.starts_with("/photos/") && !path.starts_with("/photos/new") {
        return extract_id_from_path(path, "/photos/").map(ContentToken::NostrBluePhoto);
    }
    if path.starts_with("/voicemessages/") && !path.starts_with("/voicemessages/new") {
        return extract_id_from_path(path, "/voicemessages/").map(ContentToken::NostrBlueVoice);
    }
    if path.starts_with("/podcast/rss/episode/")
        && let Some(remainder) = path.strip_prefix("/podcast/rss/episode/") {
            let parts: Vec<&str> = remainder.split('/').collect();
            if parts.len() >= 2 && !parts[0].is_empty() && !parts[1].is_empty() {
                let podcast_id = parts[0].to_string();
                let episode_id = parts[1]
                    .split(['?', '#'])
                    .next()
                    .unwrap_or(parts[1])
                    .to_string();
                return Some(ContentToken::NostrBlueRssPodcastEpisode(
                    podcast_id, episode_id,
                ));
            }
        }
    if path.starts_with("/podcast/rss/") && !path.starts_with("/podcast/rss/episode/") {
        return extract_id_from_path(path, "/podcast/rss/")
            .map(ContentToken::NostrBlueRssPodcastShow);
    }
    if path.starts_with("/podcast/nostr/episode/") {
        return extract_id_from_path(path, "/podcast/nostr/episode/")
            .map(ContentToken::NostrBluePodcastEpisode);
    }
    if path.starts_with("/podcast/nostr/") {
        return extract_id_from_path(path, "/podcast/nostr/")
            .map(ContentToken::NostrBluePodcastShow);
    }
    if path.starts_with("/music/rss/album/") {
        if let Some(fragment) = parsed.fragment()
            && let Some(episode_id) = fragment.strip_prefix("track-")
                && let Some(feed_id) =
                    extract_id_from_path(path, "/music/rss/album/")
                {
                    return Some(ContentToken::NostrBlueTrack(format!(
                        "rss:{}:{}",
                        feed_id, episode_id
                    )));
                }
        return extract_id_from_path(path, "/music/rss/album/")
            .map(ContentToken::NostrBlueRssMusicAlbum);
    }
    if path.starts_with("/music/track/") && !path.starts_with("/music/track/new") {
        return extract_id_from_path(path, "/music/track/").map(ContentToken::NostrBlueTrack);
    }
    if path.starts_with("/music/album/") {
        return extract_id_from_path(path, "/music/album/").map(ContentToken::NostrBlueAlbum);
    }
    if path.starts_with("/music/artist/") {
        return extract_id_from_path(path, "/music/artist/")
            .map(ContentToken::NostrBlueArtist);
    }
    if path.starts_with("/music/playlist/") && !path.starts_with("/music/playlist/new") {
        return extract_id_from_path(path, "/music/playlist/")
            .map(ContentToken::NostrBlueMusicPlaylist);
    }
    if path.starts_with("/radio/") && !path.starts_with("/radio/new") {
        return extract_id_from_path(path, "/radio/").map(ContentToken::NostrBlueRadioStation);
    }
    if path.starts_with("/articles/") && !path.starts_with("/articles/new") {
        return extract_id_from_path(path, "/articles/").map(ContentToken::NostrBlueArticle);
    }
    if path.starts_with("/recipes/")
        && !path.starts_with("/recipes/new")
        && !path.starts_with("/recipes/fork")
        && !path.starts_with("/recipes/all")
        && !path.starts_with("/recipes/tag")
        && !path.starts_with("/recipes/chef")
    {
        return extract_id_from_path(path, "/recipes/").map(ContentToken::NostrBlueRecipe);
    }
    if path.starts_with("/note/") {
        return extract_id_from_path(path, "/note/").map(ContentToken::NostrBlueNote);
    }
    if path.starts_with("/profile/") {
        return extract_id_from_path(path, "/profile/").map(ContentToken::NostrBlueProfile);
    }
    if path.starts_with("/calendar/") && !path.starts_with("/calendar/new") && path != "/calendar" {
        return extract_id_from_path(path, "/calendar/").map(ContentToken::NostrBlueCalendarEvent);
    }
    if path.starts_with("/wiki/")
        && !path.starts_with("/wiki/new")
        && !path.starts_with("/wiki/author")
    {
        let rest = &path["/wiki/".len()..];
        if rest.starts_with("npub1")
            && let Some((npub_part, tail)) = rest.split_once('/')
        {
            use nostr::nips::nip19::FromBech32;
            let clean_id = tail.split(['?', '#', '/']).next().unwrap_or("");
            if !clean_id.is_empty() && nostr::key::PublicKey::from_bech32(npub_part).is_ok() {
                return Some(ContentToken::NostrBlueWiki(format!(
                    "{npub_part}/{clean_id}"
                )));
            }
        }
        return extract_id_from_path(path, "/wiki/").map(ContentToken::NostrBlueWiki);
    }
    if path.starts_with("/publications/")
        && !path.starts_with("/publications/new")
        && !path.starts_with("/publications/search")
    {
        return extract_id_from_path(path, "/publications/")
            .map(ContentToken::NostrBluePublication);
    }
    if path.starts_with("/nips/") && !path.starts_with("/nips/new") {
        return extract_id_from_path(path, "/nips/").map(ContentToken::NostrBlueNip);
    }
    if path.starts_with("/pinboards/")
        && !path.starts_with("/pinboards/new")
        && !path.starts_with("/pinboards/pin")
        && !path.starts_with("/pinboards/pins")
        && !path.contains("/edit")
    {
        return extract_id_from_path(path, "/pinboards/").map(ContentToken::NostrBluePinboard);
    }
    if path.starts_with("/badges/") && !path.starts_with("/badges/new") {
        return extract_id_from_path(path, "/badges/").map(ContentToken::NostrBlueBadge);
    }
    if path.starts_with("/marketplace/product/")
        && !path.starts_with("/marketplace/product/new")
        && !path.starts_with("/marketplace/product/edit")
    {
        return extract_id_from_path(path, "/marketplace/product/")
            .map(ContentToken::NostrBlueProduct);
    }
    if path.starts_with("/code/repo/") {
        let remainder = path.strip_prefix("/code/repo/")?;
        let naddr = remainder.split('/').next()?;
        if !naddr.is_empty() {
            return Some(ContentToken::NostrBlueCodeRepo(naddr.to_string()));
        }
    }
    if path.starts_with("/community/") {
        return extract_id_from_path(path, "/community/").map(ContentToken::NostrBlueCommunity);
    }
    if path.starts_with("/chats/") && !path.starts_with("/chats/new") {
        return extract_id_from_path(path, "/chats/").and_then(|id| {
            EventId::from_hex(&id)
                .ok()
                .map(|_| ContentToken::NostrBlueChannel(id))
        });
    }
    if path == "/maps" || path == "/map" {
        return Some(ContentToken::NostrBlueMap(
            parsed.query().unwrap_or_default().to_string(),
        ));
    }
    None
}
/// Helper to extract an identifier from URL path after a given prefix
fn extract_id_from_path(path: &str, prefix: &str) -> Option<String> {
    let remainder = path.strip_prefix(prefix)?;
    let id = remainder.split(['?', '#', '/']).next()?;
    if !id.is_empty() {
        Some(id.to_string())
    } else {
        None
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_parse_plain_text() {
        let tokens = parse_content("Hello, world!", &[]);
        assert_eq!(tokens.len(), 1);
        assert!(matches!(tokens[0], ContentToken::Text(_)));
    }
    #[test]
    fn test_extract_content_urls_trailing_punctuation() {
        // Sentence punctuation after a URL is not part of the token —
        // same cleaning rule as parse_content's Link/Image tokens.
        let urls = extract_content_urls(
            "see https://example.com/a.png, then https://example.com/b.jpg.",
        );
        assert_eq!(
            urls,
            vec![
                "https://example.com/a.png".to_string(),
                "https://example.com/b.jpg".to_string(),
            ]
        );
    }
    #[test]
    fn test_extract_content_urls_keeps_query_strings() {
        let urls = extract_content_urls("photo https://cdn.example/img.png?w=64&h=64 end");
        assert_eq!(
            urls,
            vec!["https://cdn.example/img.png?w=64&h=64".to_string()]
        );
    }
    #[test]
    fn test_extract_content_urls_no_urls() {
        // No scheme → no tokens, even with bech32 ids and hashtags around.
        let urls = extract_content_urls(
            "no links, just #tags and npub1drvpzev3syqt0kjrls50050uzf25gehpz9vgdw08hvex7e0vgfeq0eseet",
        );
        assert!(urls.is_empty());
    }
    #[test]
    fn test_parse_with_url() {
        let tokens = parse_content("Check out https://example.com for more info", &[]);
        assert_eq!(tokens.len(), 3);
        assert!(matches!(tokens[0], ContentToken::Text(_)));
        assert!(matches!(tokens[1], ContentToken::Link(_)));
        assert!(matches!(tokens[2], ContentToken::Text(_)));
    }
    #[test]
    fn test_parse_with_image() {
        let tokens = parse_content("Look at this https://example.com/image.jpg", &[]);
        assert!(tokens.iter().any(|t| matches!(t, ContentToken::Image(_))));
    }
    #[test]
    fn test_parse_with_hashtag() {
        let tokens = parse_content("This is #nostr content", &[]);
        assert!(tokens.iter().any(|t| matches!(t, ContentToken::Hashtag(_))));
    }
    #[test]
    fn test_parse_image_with_query_params() {
        let tokens = parse_content(
            "Check out https://example.com/photo.jpeg?timestamp=123456",
            &[],
        );
        assert!(tokens.iter().any(|t| matches!(t, ContentToken::Image(_))));
    }
    #[test]
    fn test_parse_multiple_images() {
        let content = "Look at these cats!\n\
            https://example.com/cat1.jpeg?1234\n\
            https://example.com/cat2.jpg?5678\n\
            https://example.com/cat3.png?9012";
        let tokens = parse_content(content, &[]);
        let image_count = tokens
            .iter()
            .filter(|t| matches!(t, ContentToken::Image(_)))
            .count();
        assert_eq!(image_count, 3);
    }
    #[test]
    #[cfg(feature = "cashu")]
    fn test_parse_cashu_token_v3() {
        let tokens = parse_content("cashuAeyJwYXlsb2FkIjp7fX0=", &[]);
        assert_eq!(tokens.len(), 1);
        assert!(matches!(&tokens[0], ContentToken::CashuToken(t) if t.starts_with("cashuA")),);
    }
    #[test]
    #[cfg(feature = "cashu")]
    fn test_parse_cashu_token_v4() {
        let tokens = parse_content("cashuBeyJwYXlsb2FkIjp7fX0=", &[]);
        assert_eq!(tokens.len(), 1);
        assert!(matches!(&tokens[0], ContentToken::CashuToken(t) if t.starts_with("cashuB")),);
    }
    #[test]
    #[cfg(feature = "cashu")]
    fn test_parse_cashu_token_in_content() {
        let tokens = parse_content(
            "Check this token cashuAeyJwYXlsb2FkIjp7fX0= for payment",
            &[],
        );
        assert_eq!(tokens.len(), 3);
        assert!(matches!(&tokens[0], ContentToken::Text(_)));
        assert!(matches!(&tokens[1], ContentToken::CashuToken(_)));
        assert!(matches!(&tokens[2], ContentToken::Text(_)));
    }
    #[test]
    fn test_parse_scruple_token() {
        let sample = "scashAAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        let tokens = parse_content(&format!("Here is a Scruple token {sample} for you"), &[]);
        assert_eq!(tokens.len(), 3);
        assert!(matches!(&tokens[0], ContentToken::Text(_)));
        assert!(matches!(&tokens[1], ContentToken::ScrupleToken(t) if t == sample));
        assert!(matches!(&tokens[2], ContentToken::Text(_)));
    }
    #[test]
    fn test_parse_isbn() {
        let tokens = parse_content("Check out isbn:9780765382030 for details", &[]);
        assert!(tokens
            .iter()
            .any(|t| { matches!(t, ContentToken::Isbn(isbn) if isbn == "9780765382030") }),);
    }
    #[test]
    fn test_parse_isbn_with_dashes() {
        let tokens = parse_content("isbn:978-0-7653-8203-0", &[]);
        assert!(tokens
            .iter()
            .any(|t| { matches!(t, ContentToken::Isbn(isbn) if isbn == "978-0-7653-8203-0") }),);
    }
    #[test]
    fn test_parse_doi() {
        let tokens = parse_content("Read the paper at doi:10.1000/182", &[]);
        assert!(tokens
            .iter()
            .any(|t| matches!(t, ContentToken::Doi(doi) if doi == "10.1000/182")),);
    }
    #[test]
    fn test_parse_isan() {
        let tokens = parse_content("Watch isan:0000-0000-401A-0000-7", &[]);
        assert!(tokens.iter().any(|t| matches!(t, ContentToken::Isan(_))));
    }
    #[test]
    fn test_parse_podcast_feed() {
        let tokens = parse_content("Listen to podcast:guid:abc123-def456", &[]);
        assert!(tokens.iter().any(|t| {
            matches!(
                t,
                ContentToken::PodcastFeed(guid)
                if guid == "abc123-def456"
            )
        }),);
    }
    #[test]
    fn test_parse_podcast_episode() {
        let tokens = parse_content("podcast:item:guid:ep-001-intro", &[]);
        assert!(tokens.iter().any(|t| {
            matches!(
                t,
                ContentToken::PodcastEpisode(guid)
                if guid == "ep-001-intro"
            )
        }),);
    }
    #[test]
    fn test_parse_bitcoin_tx() {
        let txid = "a1075db55d416d3ca199f55b6084e2115b9345e16c5cf302fc80e9d5fbf5d48d";
        let content = format!("Check tx bitcoin:tx:{}", txid);
        let tokens = parse_content(&content, &[]);
        assert!(tokens
            .iter()
            .any(|t| matches!(t, ContentToken::BitcoinTx(id) if id == txid)),);
    }
    #[test]
    fn test_parse_bitcoin_address_legacy() {
        let tokens = parse_content(
            "Send to bitcoin:address:1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa",
            &[],
        );
        assert!(tokens
            .iter()
            .any(|t| matches!(t, ContentToken::BitcoinAddress(_))));
    }
    #[test]
    fn test_parse_bitcoin_address_segwit() {
        let tokens = parse_content(
            "bitcoin:address:bc1qar0srrr7xfkvy5l643lydnw9re59gtzzwf5mdq",
            &[],
        );
        assert!(tokens
            .iter()
            .any(|t| matches!(t, ContentToken::BitcoinAddress(_))));
    }
    #[test]
    fn test_parse_geohash() {
        let tokens = parse_content("Meet at geo:u4pruydqqvj", &[]);
        assert!(tokens
            .iter()
            .any(|t| { matches!(t, ContentToken::Geohash(hash) if hash == "u4pruydqqvj") }),);
    }
    #[test]
    fn test_parse_blossom_uri_minimal() {
        let tokens = parse_content(
            "blossom:b1674191a88ec5cdd733e4240a81803105dc412d6c6708d53ab94fc248f4f553.pdf",
            &[],
        );
        assert!(matches!(
            tokens.as_slice(),
            [ContentToken::BlossomUri(uri)] if uri.extension == "pdf" && uri.size.is_none()
        ));
    }
    #[test]
    fn test_parse_blossom_uri_full_featured_bud_10() {
        // "Full Featured URI" example from BUD-10 §Examples.
        let content = "blossom:b1674191a88ec5cdd733e4240a81803105dc412d6c6708d53ab94fc248f4f553.pdf?xs=cdn.satellite.earth&xs=blossom.primal.net&as=ec4425ff5e9446080d2f70440188e3ca5d6da8713db7bdeef73d0ed54d9093f0&sz=184292";
        let tokens = parse_content(content, &[]);
        match tokens.as_slice() {
            [ContentToken::BlossomUri(uri)] => {
                assert_eq!(
                    uri.sha256.to_string(),
                    "b1674191a88ec5cdd733e4240a81803105dc412d6c6708d53ab94fc248f4f553"
                );
                assert_eq!(uri.extension, "pdf");
                assert_eq!(
                    uri.servers,
                    ["cdn.satellite.earth".to_string(), "blossom.primal.net".to_string()]
                );
                assert_eq!(uri.authors.len(), 1);
                assert_eq!(
                    uri.authors[0].to_hex(),
                    "ec4425ff5e9446080d2f70440188e3ca5d6da8713db7bdeef73d0ed54d9093f0"
                );
                assert_eq!(uri.size, Some(184292));
            }
            other => panic!("expected single BlossomUri token, got {other:?}"),
        }
    }
    #[test]
    fn test_parse_blossom_uri_from_bud_10_test_note() {
        // Exact URI from the note that motivated BUD-10 support
        // (nevent …gzyq0vg4rnfh9ldlj5jqwwyhqv034u5hka39zrg9nkr7kuxgwn3hcnjqcyqqqqqqg).
        let content = "This is a test of BUD-10. Can you see this image? What client are you using?\nblossom:d819b922fbbf3a47e606dab12a6c316b9a0445ff4aa69d749d638ce83884cf1c.jpg?xs=blossom.laantungir.net&xs=cdn.satellite.earth&xs=blossom.primal.net&as=1ec454734dcbf6fe54901ce25c0c7c6bca5edd89443416761fadc321d38df139&sz=117475";
        let tokens = parse_content(content, &[]);
        assert!(tokens.iter().any(|t| matches!(
            t,
            ContentToken::BlossomUri(uri)
                if uri.extension == "jpg"
                    && uri.servers.len() == 3
                    && uri.servers[0] == "blossom.laantungir.net"
                    && uri.size == Some(117_475)
        )));
        // The prose before the URI must stay plain text.
        assert!(tokens.iter().any(|t| matches!(
            t,
            ContentToken::Text(t) if t.starts_with("This is a test of BUD-10")
        )));
    }
    #[test]
    fn test_parse_blossom_uri_trailing_punctuation_stripped() {
        let tokens = parse_content(
            "see blossom:b1674191a88ec5cdd733e4240a81803105dc412d6c6708d53ab94fc248f4f553.png?sz=10.",
            &[],
        );
        // The trailing period is not part of the URI (it stays as text).
        assert!(matches!(
            tokens.as_slice(),
            [ContentToken::Text(_), ContentToken::BlossomUri(uri), ContentToken::Text(t)]
                if uri.size == Some(10) && t == "."
        ));
    }
    #[test]
    fn test_parse_blossom_uri_rejects_short_hash() {
        // 63 hex chars: not a valid content address — must stay plain text.
        let tokens = parse_content(
            "blossom:b1674191a88ec5cdd733e4240a81803105dc412d6c6708d53ab94fc248f4f55.pdf",
            &[],
        );
        assert!(matches!(tokens.as_slice(), [ContentToken::Text(_)]));
    }
    #[test]
    fn test_parse_blossom_uri_bad_param_falls_back_to_text() {
        // `as` is not a valid pubkey: the vendored parser rejects the whole URI.
        let tokens = parse_content(
            "blossom:b1674191a88ec5cdd733e4240a81803105dc412d6c6708d53ab94fc248f4f553.pdf?as=notapubkey",
            &[],
        );
        assert!(matches!(tokens.as_slice(), [ContentToken::Text(_)]));
    }
    #[test]
    fn test_parse_multiple_nip73() {
        let content = "Book: isbn:9780765382030 Paper: doi:10.1000/182";
        let tokens = parse_content(content, &[]);
        assert!(tokens.iter().any(|t| matches!(t, ContentToken::Isbn(_))));
        assert!(tokens.iter().any(|t| matches!(t, ContentToken::Doi(_))));
    }
    #[test]
    fn test_parse_bare_nevent() {
        let nevent = "nevent1qgsgklx5nq0rpmfd666778upva352weg9vlyfaq7723a5alltmudzsgqyzgz8948chn6tp0zdv2fpq6z4j9ftgf6s5v43skz9m227r0npkum6j0fqj4";
        let content = format!("You:\n{}\n\nThe other guy:\n{}", nevent, nevent);
        let tokens = parse_content(&content, &[]);
        let event_mentions: Vec<_> = tokens
            .iter()
            .filter(|t| matches!(t, ContentToken::EventMention(_)))
            .collect();
        assert_eq!(event_mentions.len(), 2);
    }
    #[test]
    fn test_parse_bare_nevent_nostr_prefix_still_works() {
        let nevent = "nevent1qgsgklx5nq0rpmfd666778upva352weg9vlyfaq7723a5alltmudzsgqyzgz8948chn6tp0zdv2fpq6z4j9ftgf6s5v43skz9m227r0npkum6j0fqj4";
        let content = format!("nostr:{}", nevent);
        let tokens = parse_content(&content, &[]);
        assert!(tokens
            .iter()
            .any(|t| matches!(t, ContentToken::EventMention(_))));
    }
    #[test]
    fn test_parse_bare_npub() {
        let npub = "npub1drvpzev3syqt0kjrls50050uzf25gehpz9vgdw08hvex7e0vgfeq0eseet";
        let content = format!("Hello {} how are you?", npub);
        let tokens = parse_content(&content, &[]);
        assert!(tokens.iter().any(|t| matches!(t, ContentToken::Mention(_))));
        assert!(tokens.iter().any(|t| matches!(t, ContentToken::Text(t) if t == "Hello ")));
    }
    #[test]
    fn test_parse_bare_bech32_not_matched_inside_word() {
        let content = "xyznevent1qgsgklx5nq0rpmfd666778upva352weg9vlyfaq7723a5alltmudzsgqyzgz8948chn6tp0zdv2fpq6z4j9ftgf6s5v43skz9m227r0npkum6j0fqj4";
        let tokens = parse_content(content, &[]);
        assert!(!tokens
            .iter()
            .any(|t| matches!(t, ContentToken::EventMention(_))));
    }
    #[test]
    fn test_parse_bare_bech32_after_colon() {
        let nevent = "nevent1qgsgklx5nq0rpmfd666778upva352weg9vlyfaq7723a5alltmudzsgqyzgz8948chn6tp0zdv2fpq6z4j9ftgf6s5v43skz9m227r0npkum6j0fqj4";
        let content = format!("You:{}\nThe guy:{}", nevent, nevent);
        let tokens = parse_content(&content, &[]);
        let event_mentions: Vec<_> = tokens
            .iter()
            .filter(|t| matches!(t, ContentToken::EventMention(_)))
            .collect();
        assert_eq!(event_mentions.len(), 2);
    }

    #[test]
    fn test_extract_youtube_id_preserves_case_across_url_shapes() {
        let id = "dQw4w9WgXcQ";
        for url in [
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=10s",
            "https://youtu.be/dQw4w9WgXcQ",
            "https://www.youtube.com/shorts/dQw4w9WgXcQ",
            "https://www.youtube.com/embed/dQw4w9WgXcQ?start=5",
            "https://www.youtube.com/live/dQw4w9WgXcQ",
            "https://www.youtube.com/v/dQw4w9WgXcQ/extra",
        ] {
            assert_eq!(extract_youtube_id(url).as_deref(), Some(id), "{url}");
        }
        // Markers are matched case-insensitively; the id keeps its case.
        assert_eq!(
            extract_youtube_id("https://YOUTU.BE/dQw4w9WgXcQ").as_deref(),
            Some(id)
        );
    }

    #[test]
    fn test_extract_youtube_id_rejects_non_youtube_and_wrong_length() {
        assert_eq!(extract_youtube_id("https://example.com/shorts/dQw4w9WgXcQ"), None);
        assert_eq!(extract_youtube_id("https://www.youtube.com/shorts/short"), None);
        assert_eq!(extract_youtube_id("not a url"), None);
    }

    #[test]
    fn test_extract_youtube_id_does_not_panic_on_multibyte_input() {
        // U+0130 lowercases to two code points (3 bytes from 2), so an offset
        // taken from a `to_lowercase()` copy lands inside the emoji below
        // when used to slice the original. Matching must be byte-stable.
        let crafted = "https://İ.youtube.com/shorts/🌍dQw4w9WgXcQ";
        // The segment is 15 bytes, not 11, so it is not a valid id — but the
        // call must not panic.
        assert_eq!(extract_youtube_id(crafted), None);
        // Same shape with an ASCII id after the length-changing char: the
        // id is still found because offsets come from the original.
        assert_eq!(
            extract_youtube_id("https://İ.youtube.com/shorts/dQw4w9WgXcQ").as_deref(),
            Some("dQw4w9WgXcQ")
        );
    }

    #[test]
    fn test_is_image_url_avoids_substring_false_positives() {
        assert!(!is_image_url("https://github.com/image-rs/image"));
        assert!(!is_image_url("https://example.com/docker-images.mp4"));
        assert!(!is_image_url("https://example.com/image/gallery"));
        assert!(is_image_url("https://cdn.example.com/pic.webp?w=800#top"));
        assert!(is_image_url("https://cdn.example.com/PHOTO.AVIF"));

        let tokens = parse_content("Check https://github.com/image-rs/image and https://example.com/docker-images.mp4", &[]);
        assert!(tokens.iter().any(|t| matches!(t, ContentToken::Link(u) if u == "https://github.com/image-rs/image")));
        assert!(tokens.iter().any(|t| matches!(t, ContentToken::Video(u) if u == "https://example.com/docker-images.mp4")));
    }

    #[test]
    fn test_nostr_blue_maps_links_parse_internally() {
        let tokens = parse_content(
            "Meet at https://nostr.blue/maps?lat=40.7&lon=-74.0&label=Cafe and https://nostr.blue/map?g=9q8yy",
            &[],
        );
        assert!(tokens.iter().any(|t| matches!(
            t,
            ContentToken::NostrBlueMap(q) if q == "lat=40.7&lon=-74.0&label=Cafe"
        )));
        assert!(tokens.iter().any(|t| matches!(
            t,
            ContentToken::NostrBlueMap(q) if q == "g=9q8yy"
        )));
    }

    #[test]
    fn test_standalone_nip18_q_tags_append_event_and_coord_mentions_without_duplicating_inline() {
        let keys = Keys::generate();
        let eid = EventId::from_slice(&[0x11; 32]).unwrap();
        let eid2 = EventId::from_slice(&[0x22; 32]).unwrap();
        let inline_nevent = Nip19Event::new(eid).to_bech32().unwrap();
        let coord = Coordinate::new(Kind::LongFormTextNote, keys.public_key()).identifier("essay");
        let tags = vec![
            Tag::custom("q", [eid.to_hex(), "wss://relay.example".to_string()]),
            Tag::custom(
                "q",
                [
                    eid2.to_hex(),
                    "wss://relay2.example".to_string(),
                    keys.public_key().to_hex(),
                ],
            ),
            Tag::custom("q", [coord.to_string(), "wss://relay3.example".to_string()]),
        ];
        let content = format!("Look at nostr:{inline_nevent}!");
        let tokens = parse_content(&content, &tags);
        let mentions: Vec<&String> = tokens
            .iter()
            .filter_map(|t| match t {
                ContentToken::EventMention(s) => Some(s),
                _ => None,
            })
            .collect();
        // 1 inline (eid) + 1 standalone event q-tag (eid2) + 1 standalone coord q-tag = 3 (eid not duplicated!)
        assert_eq!(mentions.len(), 3, "mentions: {mentions:?}");
        assert!(mentions[0].contains(&inline_nevent));
        assert!(mentions[1].starts_with("nostr:nevent1"));
        assert!(mentions[2].starts_with("nostr:naddr1"));
    }

    #[test]
    fn test_wavlake_extractors_enforce_host_allowlist_and_reject_path_traversal() {
        let uuid = "12345678-1234-5678-9abc-123456789abc";
        assert_eq!(
            extract_wavlake_track_id(&format!("https://wavlake.com/track/{uuid}")).as_deref(),
            Some(uuid)
        );
        assert_eq!(
            extract_wavlake_album_id(&format!("https://www.wavlake.com/album/{uuid}?ref=share#top"))
                .as_deref(),
            Some(uuid)
        );
        assert_eq!(
            extract_wavlake_artist_id(&format!("https://wavlake.com/artist/{uuid}/")).as_deref(),
            Some(uuid)
        );
        assert_eq!(
            extract_wavlake_playlist_id(&format!("https://www.wavlake.com/playlist/{uuid}"))
                .as_deref(),
            Some(uuid)
        );

        // Host spoofing and path traversal / encoding injections must all be rejected.
        for bad in [
            "https://evil.com/wavlake.com/track/12345678-1234-5678-9abc-123456789abc",
            "https://evil-wavlake.com/track/12345678-1234-5678-9abc-123456789abc",
            "https://wavlake.com.evil.com/track/12345678-1234-5678-9abc-123456789abc",
            "https://wavlake.com@evil.com/track/12345678-1234-5678-9abc-123456789abc",
            "https://wavlake.com/track/../../lnurl",
            "https://wavlake.com/track/..%2F..%2Flnurl",
            "https://wavlake.com/track/abc/def",
            "https://wavlake.com/track/abc%23evil",
            "https://wavlake.com/track/abc..def",
        ] {
            assert_eq!(extract_wavlake_track_id(bad), None, "must reject {bad}");
            let tokens = parse_content(bad, &[]);
            assert!(
                !tokens.iter().any(|t| matches!(t, ContentToken::WavlakeTrack(_))),
                "must not emit WavlakeTrack for {bad}"
            );
        }
    }

    #[test]
    fn test_nostr_blue_wiki_npub_identifier_url_recognition() {
        let keys = Keys::generate();
        let npub = keys.public_key().to_bech32().unwrap();
        let author_wiki_url = format!("https://nostr.blue/wiki/{npub}/bitcoin-whitepaper?ref=1#intro");
        let tokens = parse_content(&format!("Read {author_wiki_url}"), &[]);
        assert!(
            tokens.iter().any(|t| matches!(
                t,
                ContentToken::NostrBlueWiki(v) if *v == format!("{npub}/bitcoin-whitepaper")
            )),
            "expected NostrBlueWiki({npub}/bitcoin-whitepaper), got: {tokens:?}"
        );

        let slug_tokens = parse_content("See https://nostr.blue/wiki/nip-54", &[]);
        assert!(slug_tokens.iter().any(|t| matches!(
            t,
            ContentToken::NostrBlueWiki(v) if v == "nip-54"
        )));
    }

    #[test]
    fn test_twitter_tweet_extractor_enforces_exact_hosts_and_ascii_digits() {
        for valid in [
            "https://twitter.com/jack/status/20",
            "https://www.twitter.com/jack/status/20?s=20",
            "https://mobile.twitter.com/jack/STATUS/1234567890123456789",
            "https://x.com/user/status/9876543210",
            "https://www.x.com/user/status/9876543210/photo/1",
            "https://mobile.x.com/i/status/42",
        ] {
            assert!(
                extract_twitter_tweet_id(valid).is_some(),
                "expected valid tweet URL: {valid}"
            );
            let tokens = parse_content(valid, &[]);
            assert!(
                tokens
                    .iter()
                    .any(|t| matches!(t, ContentToken::TwitterTweet(_))),
                "expected TwitterTweet token for {valid}, got {tokens:?}"
            );
        }

        for invalid in [
            "https://linux.com/project/status/12345",
            "https://matrix.com/a/status/999",
            "https://notx.com/u/status/123",
            "https://evil.com/x.com/u/status/123",
            "https://x.com/u/status/١٢٣",
            "https://x.com/u/status/123456789012345678901",
            "https://x.com/status/12345",
        ] {
            assert_eq!(
                extract_twitter_tweet_id(invalid),
                None,
                "must reject non-Twitter/invalid URL: {invalid}"
            );
            let tokens = parse_content(invalid, &[]);
            assert!(
                !tokens
                    .iter()
                    .any(|t| matches!(t, ContentToken::TwitterTweet(_))),
                "must remain plain Link for {invalid}, got {tokens:?}"
            );
        }
    }

    #[test]
    fn parses_inline_and_display_math_without_currency_false_positives() {
        let math_tokens = parse_content("Energy $E = mc^2$ and $$\\frac{1}{2}$$ done", &[]);
        assert!(
            math_tokens.iter().any(|t| matches!(
                t,
                ContentToken::Math { tex, display: false } if tex == "E = mc^2"
            )),
            "expected inline math token, got {math_tokens:?}"
        );
        assert!(
            math_tokens.iter().any(|t| matches!(
                t,
                ContentToken::Math { tex, display: true } if tex == r"\frac{1}{2}"
            )),
            "expected display math token, got {math_tokens:?}"
        );

        let currency_tokens = parse_content("Costs $5 and $10 ($100/mo in $USD)", &[]);
        assert!(
            !currency_tokens
                .iter()
                .any(|t| matches!(t, ContentToken::Math { .. })),
            "currency text must not emit math tokens: {currency_tokens:?}"
        );
    }

    #[test]
    fn fast_path_guards_preserve_case_insensitive_and_special_tokens() {
        // Plain text without any sigils returns a single Text token.
        assert_eq!(
            parse_content("Good morning everyone!", &[]),
            vec![ContentToken::Text("Good morning everyone!".to_string())]
        );

        // Uppercase/mixed-case NOSTR: URI and bare bech32 still parse.
        let pk = Keys::generate().public_key();
        let npub_upper = pk.to_bech32().unwrap().to_uppercase();
        let mixed = format!("Hey NOSTR:{npub_upper} check #Nostr geo:u4pruydqqvj isbn:978-0-13-110362-7 doi:10.1000/182");
        let tokens = parse_content(&mixed, &[]);
        assert!(tokens.iter().any(|t| matches!(t, ContentToken::Mention(_))));
        assert!(tokens.iter().any(|t| matches!(t, ContentToken::Hashtag(h) if h == "Nostr")));
        assert!(tokens.iter().any(|t| matches!(t, ContentToken::Geohash(g) if g == "u4pruydqqvj")));
        assert!(tokens.iter().any(|t| matches!(t, ContentToken::Isbn(i) if i == "978-0-13-110362-7")));
        assert!(tokens.iter().any(|t| matches!(t, ContentToken::Doi(d) if d == "10.1000/182")));
    }

    #[cfg(feature = "cashu")]
    #[test]
    fn oversized_cashu_token_is_not_tokenized() {
        let normal = format!("Here is a token: cashuB{}", "A".repeat(128));
        let normal_tokens = parse_content(&normal, &[]);
        assert!(normal_tokens
            .iter()
            .any(|t| matches!(t, ContentToken::CashuToken(_))));

        let oversized = format!("Spam token: cashuB{}", "A".repeat(MAX_CASHU_TOKEN_MATCH_LEN + 1));
        let oversized_tokens = parse_content(&oversized, &[]);
        assert!(
            !oversized_tokens
                .iter()
                .any(|t| matches!(t, ContentToken::CashuToken(_))),
            "oversized Cashu token must remain plain text"
        );
    }

    #[test]
    fn parses_mainnet_bolt11_invoice_and_rejects_testnet_or_invalid() {
        let mainnet_inv = bech32::encode::<bech32::Bech32>(
            bech32::Hrp::parse("lnbc2100n").unwrap(),
            &[0x11u8; 75],
        )
        .unwrap();
        let tokens = parse_content(&format!("Pay me {mainnet_inv} thanks!"), &[]);
        assert!(
            tokens
                .iter()
                .any(|t| matches!(t, ContentToken::Bolt11Invoice(inv) if inv == &mainnet_inv)),
            "expected Bolt11Invoice token, got {tokens:?}"
        );

        // `lightning:` prefix is absorbed cleanly into the token span.
        let prefixed = parse_content(&format!("lightning:{}", mainnet_inv.to_ascii_uppercase()), &[]);
        assert_eq!(prefixed, vec![ContentToken::Bolt11Invoice(mainnet_inv.clone())]);

        // Inside an HTTPS URL, URL token takes precedence.
        let url_note = format!("https://example.com/pay/{mainnet_inv}");
        let url_tokens = parse_content(&url_note, &[]);
        assert!(url_tokens.iter().any(|t| matches!(t, ContentToken::Link(_))));
        assert!(
            !url_tokens
                .iter()
                .any(|t| matches!(t, ContentToken::Bolt11Invoice(_))),
            "invoice inside URL must stay Link"
        );

        // Testnet / regtest / corrupted checksum / truncated strings stay plain text.
        let testnet_inv = bech32::encode::<bech32::Bech32>(
            bech32::Hrp::parse("lntb2100n").unwrap(),
            &[0x11u8; 75],
        )
        .unwrap();
        let regtest_inv = bech32::encode::<bech32::Bech32>(
            bech32::Hrp::parse("lnbcrt2100n").unwrap(),
            &[0x11u8; 75],
        )
        .unwrap();
        let mut tampered = mainnet_inv.clone();
        let replacement = if tampered.ends_with('q') { 'p' } else { 'q' };
        tampered.pop();
        tampered.push(replacement);
        for rejected in [
            testnet_inv.as_str(),
            regtest_inv.as_str(),
            tampered.as_str(),
            "lnbc1qqqqqqqqqqqqqqqqqqqq",
            "not an invoice lnbc2100n",
        ] {
            let rej_tokens = parse_content(rejected, &[]);
            assert!(
                !rej_tokens
                    .iter()
                    .any(|t| matches!(t, ContentToken::Bolt11Invoice(_))),
                "must reject {rejected}, got {rej_tokens:?}"
            );
        }
    }

    #[test]
    fn parses_mainnet_bolt12_offer_and_rejects_invalid_or_testnet() {
        let fixed_offer =
            "lno1pqpzwyq2p32x2um5ypmx2cm5dae8x93pqthvwfzadd7jejes8q9lhc4rvjxd022zv5l44g6qah82ru5rdpnpj";
        let amountless_offer =
            "lno1pgx9getnwss8vetrw3hhyuckyypwa3eyt44h6txtxquqh7lz5djge4afgfjn7k4rgrkuag0jsd5xvxg";

        let tokens = parse_content(&format!("Tip jar: {fixed_offer} or {amountless_offer}"), &[]);
        let offers: Vec<&str> = tokens
            .iter()
            .filter_map(|t| match t {
                ContentToken::Bolt12Offer(o) => Some(o.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(offers, vec![fixed_offer, amountless_offer]);

        // Uppercase + lightning: prefix normalizes to canonical lowercase lno1…
        let prefixed = parse_content(
            &format!("LIGHTNING:{}", amountless_offer.to_ascii_uppercase()),
            &[],
        );
        assert_eq!(
            prefixed,
            vec![ContentToken::Bolt12Offer(amountless_offer.to_string())]
        );

        // Explicit non-mainnet BOLT12 offer (testnet chain hash) must be rejected.
        let pk_g: [u8; 33] = [
            0x02, 0x79, 0xbe, 0x66, 0x7e, 0xf9, 0xdc, 0xbb, 0xac, 0x55, 0xa0, 0x62, 0x95, 0xce,
            0x87, 0x0b, 0x07, 0x02, 0x9b, 0xfc, 0xdb, 0x2d, 0xce, 0x28, 0xd9, 0x59, 0xf2, 0x81,
            0x5b, 0x16, 0xf8, 0x17, 0x98,
        ];
        let mut testnet_tlv = vec![2, 32];
        testnet_tlv.extend_from_slice(&[0x43u8; 32]);
        testnet_tlv.extend_from_slice(&[22, 33]);
        testnet_tlv.extend_from_slice(&pk_g);
        let testnet_offer =
            crate::nips::bolt12::encode_bolt12_bech32_with_hrp("lno", &testnet_tlv);

        for rejected in [
            testnet_offer.as_str(),
            "lno1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqq",
            "lno1short",
        ] {
            let rej_tokens = parse_content(rejected, &[]);
            assert!(
                !rej_tokens
                    .iter()
                    .any(|t| matches!(t, ContentToken::Bolt12Offer(_))),
                "must reject {rejected}, got {rej_tokens:?}"
            );
        }
    }
}
