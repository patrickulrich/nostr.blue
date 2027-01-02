mod blossom_renderer;
pub(crate) mod embeds;
mod math_render;
pub(crate) mod mentions;
mod minicards;
mod nostr_blue_renderers;

pub use blossom_renderer::BlossomUriRenderer;
use math_render::MathRenderer;

use crate::components::media::ImageGrid;
use crate::components::ResilientImage;
use embeds::{
    AppleMusicRenderer, BitcoinAddressRenderer, BitcoinTxRenderer, Bolt11InvoiceCard,
    Bolt12OfferCard, DoiRenderer, GeohashRenderer, IsanRenderer, IsbnRenderer, KickStreamRenderer,
    MixCloudRenderer, PodcastEpisodeRenderer, PodcastFeedRenderer, RumbleRenderer,
    SoundCloudRenderer, SpotifyRenderer, TidalRenderer, TwitchClipRenderer, TwitchStreamRenderer,
    TwitchVodRenderer, TwitterTweetRenderer, WavlakeAlbumRenderer, WavlakeArtistRenderer,
    WavlakePlaylistRenderer, WavlakeTrackRenderer, YouTubeRenderer, ZapCookingRecipeRenderer,
    ZapStreamRenderer,
};
#[allow(unused_imports)]
use mentions::{EventMentionRenderer, MentionRenderer, TextLinkMention};
use nostr_blue_renderers::{
    NostrBlueAlbumRenderer, NostrBlueArtistRenderer, NostrBlueArticleRenderer,
    NostrBlueBadgeRenderer, NostrBlueCalendarEventRenderer, NostrBlueChannelRenderer,
    NostrBlueCodeRepoRenderer, NostrBlueCommunityRenderer, NostrBlueLiveStreamRenderer,
    NostrBlueMapRenderer, NostrBlueMusicPlaylistRenderer, NostrBlueNipRenderer,
    NostrBlueNoteRenderer, NostrBluePhotoRenderer,
    NostrBluePinboardRenderer, NostrBluePodcastEpisodeRenderer, NostrBluePodcastShowRenderer,
    NostrBlueProductRenderer, NostrBlueProfileRenderer, NostrBluePublicationRenderer,
    NostrBlueRadioStationRenderer, NostrBlueRecipeRenderer, NostrBlueRssMusicAlbumRenderer,
    NostrBlueRssPodcastEpisodeRenderer, NostrBlueRssPodcastShowRenderer, NostrBlueTrackRenderer,
    NostrBlueVideoRenderer, NostrBlueVoiceRenderer, NostrBlueWikiRenderer,
};

use crate::components::ScrupleTokenCard;
use crate::routes::Route;
use crate::stores::media::{self, ImetaEntry, LightboxImage};
use crate::utils::content_parser::{parse_content, ContentToken};
use crate::utils::custom_emoji::render_custom_emoji_text;
use dioxus::prelude::*;
use nostr::event::Tag;
use nostr::nips::nip30::Nip30Tag;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::num::NonZeroUsize;
use std::sync::{Arc, LazyLock, Mutex};

const PARSED_RICH_CONTENT_CACHE_CAPACITY: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct RichContentCacheKey {
    hash_a: u64,
    hash_b: u64,
    content_len: usize,
    tags_len: usize,
    collapsible: bool,
}

impl RichContentCacheKey {
    fn compute(content: &str, tags: &[Tag], collapsible: bool) -> Self {
        let mut h1 = DefaultHasher::new();
        content.hash(&mut h1);
        for tag in tags {
            for item in tag.as_slice() {
                item.hash(&mut h1);
                0xffu8.hash(&mut h1);
            }
            0xfeu8.hash(&mut h1);
        }
        collapsible.hash(&mut h1);
        let hash_a = h1.finish();

        // Independent 64-bit FNV-1a pass over content + tag items so key
        // collisions are practically impossible without duplicating Strings.
        let mut hash_b: u64 = 0xcbf29ce484222325;
        let mix = |h: &mut u64, bytes: &[u8]| {
            for &b in bytes {
                *h ^= u64::from(b);
                *h = h.wrapping_mul(0x100000001b3);
            }
        };
        mix(&mut hash_b, content.as_bytes());
        mix(&mut hash_b, &[0xff]);
        for tag in tags {
            for item in tag.as_slice() {
                mix(&mut hash_b, item.as_bytes());
                mix(&mut hash_b, &[0xfe]);
            }
            mix(&mut hash_b, &[0xfd]);
        }
        mix(&mut hash_b, &[u8::from(collapsible)]);

        Self {
            hash_a,
            hash_b,
            content_len: content.len(),
            tags_len: tags.len(),
            collapsible,
        }
    }
}

static PARSED_RICH_CONTENT_CACHE: LazyLock<
    Mutex<lru::LruCache<RichContentCacheKey, Arc<ParsedRichContent>>>,
> = LazyLock::new(|| {
    Mutex::new(lru::LruCache::new(
        NonZeroUsize::new(PARSED_RICH_CONTENT_CACHE_CAPACITY).expect("capacity > 0"),
    ))
});

/// Trim or clear the parsed rich-content cache under memory pressure.
pub fn trim_rich_content_cache(max_entries: usize) {
    let mut cache = PARSED_RICH_CONTENT_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if max_entries == 0 {
        cache.clear();
    } else {
        while cache.len() > max_entries {
            cache.pop_lru();
        }
    }
}

#[derive(Clone, PartialEq)]
struct ParsedRichContent {
    tokens: Vec<ContentToken>,
    emoji_map: HashMap<String, String>,
    imeta_map: HashMap<String, ImetaEntry>,
    is_long_content: bool,
    first_preview_url: Option<String>,
}

fn is_direct_audio_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    let path = lower.split('?').next().unwrap_or(&lower);
    let path = path.split('#').next().unwrap_or(path);
    path.ends_with(".mp3")
        || path.ends_with(".wav")
        || path.ends_with(".flac")
        || path.ends_with(".m4a")
        || path.ends_with(".aac")
        || path.ends_with(".opus")
        || path.ends_with(".ogg")
}

/// Select the first safe `http(s)` [`ContentToken::Link`] eligible for a single
/// [`crate::components::LinkPreview`] below the note body, skipping URLs that
/// are direct media/audio files or already rendered as embedded media cards.
fn first_previewable_link_url(tokens: &[ContentToken]) -> Option<String> {
    let mut embedded_urls: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for tok in tokens {
        match tok {
            ContentToken::Image(u)
            | ContentToken::Video(u)
            | ContentToken::SoundCloud(u)
            | ContentToken::Rumble(u)
            | ContentToken::Tidal(u) => {
                embedded_urls.insert(u.as_str());
            }
            _ => {}
        }
    }
    for tok in tokens {
        if let ContentToken::Link(url) = tok {
            if !crate::utils::validation::is_valid_http_url(url) {
                continue;
            }
            if is_direct_audio_url(url) || embedded_urls.contains(url.as_str()) {
                continue;
            }
            return Some(url.clone());
        }
    }
    None
}

fn get_or_parse_rich_content(
    content: &str,
    tags: &[Tag],
    collapsible: bool,
) -> Arc<ParsedRichContent> {
    let key = RichContentCacheKey::compute(content, tags, collapsible);
    {
        let mut cache = PARSED_RICH_CONTENT_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = cache.get(&key) {
            return Arc::clone(hit);
        }
    }
    let tokens = parse_content(content, tags);
    let emoji_map = custom_emoji_map(tags);
    let imeta_map = media::parse_imeta_map(tags);
    let is_long_content = if collapsible {
        let char_count = content.chars().count();
        let media_count = tokens
            .iter()
            .filter(|t| {
                matches!(
                    t,
                    ContentToken::Image(_)
                        | ContentToken::Video(_)
                        | ContentToken::BlossomUri(_)
                        | ContentToken::WavlakeTrack(_)
                        | ContentToken::WavlakeAlbum(_)
                        | ContentToken::TwitterTweet(_)
                        | ContentToken::TwitchStream(_)
                        | ContentToken::TwitchClip(_)
                        | ContentToken::TwitchVod(_)
                        | ContentToken::KickStream(_)
                        | ContentToken::ZapStream(_)
                        | ContentToken::EventMention(_)
                        | ContentToken::CashuToken(_)
                        | ContentToken::ScrupleToken(_)
                        | ContentToken::ClinkOffer(_)
                        | ContentToken::Bolt11Invoice(_)
                        | ContentToken::Bolt12Offer(_)
                        | ContentToken::NostrBlueLiveStream(_)
                        | ContentToken::NostrBlueVideo(_)
                        | ContentToken::NostrBluePhoto(_)
                        | ContentToken::NostrBluePodcastShow(_)
                        | ContentToken::NostrBluePodcastEpisode(_)
                        | ContentToken::NostrBlueArticle(_)
                        | ContentToken::NostrBlueRecipe(_)
                        | ContentToken::NostrBlueWiki(_)
                        | ContentToken::NostrBluePublication(_)
                        | ContentToken::NostrBlueNip(_)
                        | ContentToken::NostrBluePinboard(_)
                        | ContentToken::NostrBlueProduct(_)
                        | ContentToken::NostrBlueCodeRepo(_)
                        | ContentToken::NostrBlueVoice(_)
                        | ContentToken::NostrBlueMusicPlaylist(_)
                        | ContentToken::NostrBlueRadioStation(_)
                        | ContentToken::NostrBlueNote(_)
                        | ContentToken::NostrBlueProfile(_)
                        | ContentToken::NostrBlueCalendarEvent(_)
                        | ContentToken::NostrBlueBadge(_)
                        | ContentToken::NostrBlueChannel(_)
                        | ContentToken::NostrBlueRssPodcastEpisode(_, _)
                        | ContentToken::NostrBlueRssPodcastShow(_)
                        | ContentToken::NostrBlueRssMusicAlbum(_)
                        | ContentToken::NostrBlueTrack(_)
                        | ContentToken::NostrBlueAlbum(_)
                        | ContentToken::NostrBlueArtist(_)
                        | ContentToken::NostrBlueMap(_)
                )
            })
            .count();
        char_count > 800 || (media_count > 0 && char_count > 200)
    } else {
        false
    };
    let first_preview_url = first_previewable_link_url(&tokens);
    let parsed = Arc::new(ParsedRichContent {
        tokens,
        emoji_map,
        imeta_map,
        is_long_content,
        first_preview_url,
    });
    PARSED_RICH_CONTENT_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(key, Arc::clone(&parsed));
    parsed
}

#[component]
pub fn RichContent(
    content: String,
    tags: Vec<Tag>,
    #[props(default = false)] collapsible: bool,
    #[props(default = false)] interactive_media: bool,
    #[props(default)] author_pubkey: Option<String>,
    #[props(default = 0)] quote_depth: u8,
    #[props(default)] ancestor_event_ids: Vec<String>,
    #[props(default = true)] show_link_preview: bool,
) -> Element {
    let mut is_expanded = use_signal(|| false);
    let parsed = get_or_parse_rich_content(&content, &tags, collapsible);
    let groups = group_tokens(&parsed.tokens, interactive_media);
    let preview_url = if show_link_preview && quote_depth == 0 {
        parsed.first_preview_url.clone()
    } else {
        None
    };
    let render_ctx = TokenRenderCtx {
        emoji_map: &parsed.emoji_map,
        imeta_map: &parsed.imeta_map,
        author_pubkey: author_pubkey.as_deref(),
        quote_depth,
        ancestor_event_ids: &ancestor_event_ids,
    };
    if collapsible && parsed.is_long_content {
        rsx! {
            div { class: "relative",
                div { class: if *is_expanded.read() { "whitespace-pre-wrap break-words" } else { "whitespace-pre-wrap break-words max-h-[24em] overflow-hidden" },
                    for group in groups.iter() {
                        match group {
                            TokenGroup::Inline(items) => rsx! {
                                span { key: "inline-{items.first().map(|(i, _)| *i).unwrap_or(0)}",
                                    for (idx, token) in items.iter() {
                                        span { key: "{token_key(token, *idx)}",
                                            {render_token(token, &render_ctx)}
                                        }
                                    }
                                }
                            },
                            TokenGroup::Block(idx, token) => rsx! {
                                div { key: "{token_key(token, *idx)}",
                                    crate::components::CardErrorBoundary {
                                        {render_token(token, &render_ctx)}
                                    }
                                }
                            },
                            TokenGroup::ImageGallery(items) => rsx! {
                                div { key: "{image_gallery_key(items)}",
                                    crate::components::CardErrorBoundary {
                                        {render_image_gallery(items, &parsed.imeta_map, author_pubkey.as_deref())}
                                    }
                                }
                            },
                        }
                    }
                    if let Some(url) = preview_url {
                        div { class: "whitespace-normal",
                            crate::components::CardErrorBoundary {
                                crate::components::LinkPreview {
                                    url,
                                    author_pubkey: author_pubkey.clone(),
                                }
                            }
                        }
                    }
                }
                if !*is_expanded.read() {
                    div { class: "absolute bottom-0 left-0 right-0 h-12 bg-gradient-to-t from-background via-background/95 to-transparent flex items-end justify-center pb-1",
                        button {
                            class: "px-4 py-1.5 text-sm font-medium text-primary border border-border rounded-md bg-background hover:bg-accent transition",
                            onclick: move |e: MouseEvent| {
                                e.stop_propagation();
                                is_expanded.set(true);
                            },
                            "Show More"
                        }
                    }
                }
            }
        }
    } else {
        rsx! {
            div { class: "whitespace-pre-wrap break-words",
                for group in groups.iter() {
                    match group {
                        TokenGroup::Inline(items) => rsx! {
                                span { key: "inline-{items.first().map(|(i, _)| *i).unwrap_or(0)}",
                                    for (idx, token) in items.iter() {
                                        span { key: "{token_key(token, *idx)}",
                                            {render_token(token, &render_ctx)}
                                        }
                                    }
                                }
                            },
                            TokenGroup::Block(idx, token) => rsx! {
                                div { key: "{token_key(token, *idx)}",
                                    crate::components::CardErrorBoundary {
                                        {render_token(token, &render_ctx)}
                                    }
                                }
                            },
                            TokenGroup::ImageGallery(items) => rsx! {
                                div { key: "{image_gallery_key(items)}",
                                    crate::components::CardErrorBoundary {
                                        {render_image_gallery(items, &parsed.imeta_map, author_pubkey.as_deref())}
                                    }
                                }
                            },
                        }
                    }
                if let Some(url) = preview_url {
                    div { class: "whitespace-normal",
                        crate::components::CardErrorBoundary {
                            crate::components::LinkPreview {
                                url,
                                author_pubkey: author_pubkey.clone(),
                            }
                        }
                    }
                }
            }
        }
    }
}
fn custom_emoji_map(tags: &[Tag]) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for tag in tags {
        if let Ok(Nip30Tag::Emoji {
            shortcode,
            image_url,
            ..
        }) = Nip30Tag::try_from(tag)
        {
            let url_str = image_url.to_string();
            if crate::utils::validation::is_public_media_url(&url_str) {
                map.insert(shortcode.to_string(), url_str);
            }
        }
    }
    map
}
/// Simple hash function for generating stable keys (avoids external dependencies)
fn hash_str(s: &str) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    s.hash(&mut hasher);
    hasher.finish()
}
/// Check if a token should be rendered inline (flows with text)
/// vs block-level (renders on its own line with spacing)
fn is_inline_token(token: &ContentToken) -> bool {
    matches!(
        token,
        ContentToken::Text(_)
            | ContentToken::Link(_)
            | ContentToken::Mention(_)
            | ContentToken::Hashtag(_)
            | ContentToken::Math { display: false, .. }
    )
}

/// Media tokens eligible for the interactive image gallery: plain image
/// URLs and image-classified BUD-10 `blossom:` URIs (video/audio/file blobs
/// keep their dedicated renderers).
fn is_gallery_image(token: &ContentToken) -> bool {
    match token {
        ContentToken::Image(_) => true,
        ContentToken::BlossomUri(uri) => {
            crate::stores::media::blossom_uri::classify_extension(&uri.extension)
                == crate::stores::media::blossom_uri::BlossomMediaKind::Image
        }
        _ => false,
    }
}
/// Represents a group of tokens for rendering purposes
enum TokenGroup<'a> {
    /// Consecutive inline tokens that should flow together
    Inline(Vec<(usize, &'a ContentToken)>),
    /// A single block-level token that needs its own line
    Block(usize, &'a ContentToken),
    /// Consecutive image tokens grouped into a gallery
    ImageGallery(Vec<(usize, &'a ContentToken)>),
}
/// Group consecutive inline tokens together for proper text flow
fn group_tokens(tokens: &[ContentToken], interactive_media: bool) -> Vec<TokenGroup<'_>> {
    let mut groups = Vec::new();
    let mut inline_group: Vec<(usize, &ContentToken)> = Vec::new();
    let mut idx = 0usize;
    while idx < tokens.len() {
        let token = &tokens[idx];
        if is_inline_token(token) {
            inline_group.push((idx, token));
            idx += 1;
            continue;
        }

        if !inline_group.is_empty() {
            groups.push(TokenGroup::Inline(std::mem::take(&mut inline_group)));
        }

        if interactive_media && is_gallery_image(token) {
            let start = idx;
            let mut gallery = vec![(idx, token)];
            idx += 1;
            while idx < tokens.len() {
                if is_gallery_image(&tokens[idx]) {
                    gallery.push((idx, &tokens[idx]));
                    idx += 1;
                } else if matches!(&tokens[idx], ContentToken::Text(t) if t.trim().is_empty()) {
                    // Look ahead past consecutive whitespace-only text tokens:
                    // absorb them ONLY if another gallery image follows (never
                    // swallowing trailing whitespace or non-image content).
                    let mut lookahead = idx + 1;
                    while lookahead < tokens.len()
                        && matches!(&tokens[lookahead], ContentToken::Text(t) if t.trim().is_empty())
                    {
                        lookahead += 1;
                    }
                    if lookahead < tokens.len() && is_gallery_image(&tokens[lookahead]) {
                        gallery.push((lookahead, &tokens[lookahead]));
                        idx = lookahead + 1;
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }
            // A lone blossom image keeps the standalone renderer (full
            // multi-server failover chain); the gallery tiles cannot
            // fail over. Only multi-image notes use the grid for it.
            if gallery.len() == 1 && matches!(tokens[start], ContentToken::BlossomUri(_)) {
                groups.push(TokenGroup::Block(start, &tokens[start]));
            } else {
                groups.push(TokenGroup::ImageGallery(gallery));
            }
        } else {
            groups.push(TokenGroup::Block(idx, token));
            idx += 1;
        }
    }
    if !inline_group.is_empty() {
        groups.push(TokenGroup::Inline(inline_group));
    }
    groups
}

fn image_gallery_key(items: &[(usize, &ContentToken)]) -> String {
    let first_idx = items.first().map(|(idx, _)| *idx).unwrap_or_default();
    let urls = items
        .iter()
        .map(|(_, token)| match token {
            ContentToken::Image(url) => url.as_str().to_string(),
            ContentToken::BlossomUri(uri) => format!("blossom:{}", uri.sha256),
            _ => String::new(),
        })
        .collect::<Vec<_>>()
        .join("|");
    format!("gallery-{}-{:x}", first_idx, hash_str(&urls))
}

#[component]
pub fn NostrUriRenderer(uri: String) -> Element {
    let lower = uri.to_lowercase();
    let identifier = lower.strip_prefix("nostr:").unwrap_or(&lower);
    if identifier.starts_with("npub1") || identifier.starts_with("nprofile1") {
        rsx! { MentionRenderer { mention: uri } }
    } else {
        rsx! { EventMentionRenderer { mention: uri } }
    }
}

struct TokenRenderCtx<'a> {
    emoji_map: &'a HashMap<String, String>,
    imeta_map: &'a HashMap<String, ImetaEntry>,
    author_pubkey: Option<&'a str>,
    quote_depth: u8,
    ancestor_event_ids: &'a [String],
}

fn render_image_gallery(
    items: &[(usize, &ContentToken)],
    imeta_map: &HashMap<String, ImetaEntry>,
    author_pubkey: Option<&str>,
) -> Element {
    let images: Vec<LightboxImage> = items
        .iter()
        .filter_map(|(_, token)| match token {
            ContentToken::Image(url) => Some(LightboxImage::from_imeta(
                url.clone(),
                imeta_map.get(url),
                author_pubkey.map(ToOwned::to_owned),
            )),
            ContentToken::BlossomUri(uri) => {
                // Prefer a verified URL from the resolution cache (reading
                // the cache signal here keeps the gallery reactive — it
                // re-renders when a resolution lands); otherwise fall back
                // to the first `xs` hint, which is the author's own server
                // and almost always correct.
                let sha = uri.sha256.to_string();
                let url = crate::stores::media::blossom_uri::cached_url(&sha).or_else(|| {
                    crate::stores::media::blossom_uri::initial_candidates(uri)
                        .into_iter()
                        .next()
                })?;
                let mut img = LightboxImage::from_imeta(
                    url,
                    imeta_map.get(&sha),
                    author_pubkey.map(ToOwned::to_owned),
                );
                if img.sha256.is_none() {
                    img.sha256 = Some(sha);
                }
                Some(img)
            }
            _ => None,
        })
        .collect();

    let images_for_open = images.clone();
    rsx! {
        ImageGrid {
            images,
            on_open: move |index| {
                media::open_lightbox(images_for_open.clone(), index);
            },
        }
    }
}
/// Generate a stable key for a ContentToken to avoid DOM reuse bugs from index-based keys.
/// Combines variant name with content identifiers for uniqueness.
fn token_key(token: &ContentToken, idx: usize) -> String {
    match token {
        ContentToken::Text(text) => {
            let preview: String = text.chars().take(32).collect();
            format!("text-{}-{:x}", idx, hash_str(&preview))
        }
        ContentToken::Link(url) => format!("link-{}-{:x}", idx, hash_str(url)),
        ContentToken::Image(url) => format!("img-{}-{:x}", idx, hash_str(url)),
        ContentToken::Video(url) => format!("vid-{}-{:x}", idx, hash_str(url)),
        ContentToken::Mention(m) => format!("mention-{}-{:x}", idx, hash_str(m)),
        ContentToken::EventMention(m) => format!("event-{}-{:x}", idx, hash_str(m)),
        ContentToken::Hashtag(tag) => format!("tag-{}-{}", idx, tag),
        ContentToken::WavlakeTrack(id) => format!("wavlake-track-{}-{}", idx, id),
        ContentToken::WavlakeAlbum(id) => format!("wavlake-album-{}-{}", idx, id),
        ContentToken::WavlakeArtist(id) => format!("wavlake-artist-{}-{}", idx, id),
        ContentToken::WavlakePlaylist(id) => format!("wavlake-playlist-{}-{}", idx, id),
        ContentToken::TwitterTweet(id) => format!("tweet-{}-{}", idx, id),
        ContentToken::TwitchStream(ch) => format!("twitch-stream-{}-{}", idx, ch),
        ContentToken::TwitchClip(slug) => format!("twitch-clip-{}-{}", idx, slug),
        ContentToken::TwitchVod(id) => format!("twitch-vod-{}-{}", idx, id),
        ContentToken::KickStream(ch) => format!("kick-stream-{}-{}", idx, ch),
        ContentToken::YouTube(id) => format!("yt-{}-{}", idx, id),
        ContentToken::SpotifyTrack(id) => format!("spotify-track-{}-{}", idx, id),
        ContentToken::SpotifyAlbum(id) => format!("spotify-album-{}-{}", idx, id),
        ContentToken::SpotifyPlaylist(id) => format!("spotify-playlist-{}-{}", idx, id),
        ContentToken::SpotifyEpisode(id) => format!("spotify-ep-{}-{}", idx, id),
        ContentToken::SoundCloud(url) => {
            format!("soundcloud-{}-{:x}", idx, hash_str(url))
        }
        ContentToken::AppleMusicAlbum(url) => {
            format!("apple-album-{}-{:x}", idx, hash_str(url))
        }
        ContentToken::AppleMusicPlaylist(url) => {
            format!("apple-playlist-{}-{:x}", idx, hash_str(url))
        }
        ContentToken::AppleMusicSong(url) => {
            format!("apple-song-{}-{:x}", idx, hash_str(url))
        }
        ContentToken::MixCloud(user, mix) => format!("mixcloud-{}-{}-{}", idx, user, mix),
        ContentToken::Rumble(url) => format!("rumble-{}-{:x}", idx, hash_str(url)),
        ContentToken::Tidal(url) => format!("tidal-{}-{:x}", idx, hash_str(url)),
        ContentToken::ZapStream(naddr) => {
            format!("zapstream-{}-{:x}", idx, hash_str(naddr))
        }
        ContentToken::ZapCookingRecipe(naddr) => {
            format!("zapcooking-{}-{:x}", idx, hash_str(naddr))
        }
        #[cfg(feature = "cashu")]
        ContentToken::CashuToken(token) => format!("cashu-{}-{:x}", idx, hash_str(token)),
        #[cfg(not(feature = "cashu"))]
        ContentToken::CashuToken(token) => format!("token-{}-{:x}", idx, hash_str(token)),
        ContentToken::ScrupleToken(token) => format!("scruple-{}-{:x}", idx, hash_str(token)),
        ContentToken::ClinkOffer(offer) => format!("clink-offer-{}-{:x}", idx, hash_str(offer)),
        ContentToken::Bolt11Invoice(inv) => format!("bolt11-{}-{:x}", idx, hash_str(inv)),
        ContentToken::Bolt12Offer(offer) => format!("bolt12-{}-{:x}", idx, hash_str(offer)),
        ContentToken::Isbn(isbn) => format!("isbn-{}-{}", idx, isbn),
        ContentToken::Doi(doi) => format!("doi-{}-{:x}", idx, hash_str(doi)),
        ContentToken::Isan(isan) => format!("isan-{}-{}", idx, isan),
        ContentToken::PodcastFeed(guid) => {
            format!("podcast-feed-{}-{:x}", idx, hash_str(guid))
        }
        ContentToken::PodcastEpisode(guid) => {
            format!("podcast-ep-{}-{:x}", idx, hash_str(guid))
        }
        ContentToken::BitcoinTx(txid) => format!("btc-tx-{}-{}", idx, txid),
        ContentToken::BitcoinAddress(addr) => format!("btc-addr-{}-{}", idx, addr),
        ContentToken::Geohash(hash) => format!("geo-{}-{}", idx, hash),
        ContentToken::BlossomUri(uri) => {
            format!("blossom-{}-{}-{}", idx, uri.sha256, uri.extension)
        }
        ContentToken::NostrBlueLiveStream(id) => {
            format!("nb-live-{}-{:x}", idx, hash_str(id))
        }
        ContentToken::NostrBlueVideo(id) => {
            format!("nb-video-{}-{:x}", idx, hash_str(id))
        }
        ContentToken::NostrBluePhoto(id) => {
            format!("nb-photo-{}-{:x}", idx, hash_str(id))
        }
        ContentToken::NostrBlueVoice(id) => {
            format!("nb-voice-{}-{:x}", idx, hash_str(id))
        }
        ContentToken::NostrBluePodcastShow(id) => {
            format!("nb-podcast-{}-{:x}", idx, hash_str(id))
        }
        ContentToken::NostrBluePodcastEpisode(id) => {
            format!("nb-podcast-ep-{}-{:x}", idx, hash_str(id))
        }
        ContentToken::NostrBlueMusicPlaylist(id) => {
            format!("nb-playlist-{}-{:x}", idx, hash_str(id))
        }
        ContentToken::NostrBlueRadioStation(id) => {
            format!("nb-radio-{}-{:x}", idx, hash_str(id))
        }
        ContentToken::NostrBlueArticle(id) => {
            format!("nb-article-{}-{:x}", idx, hash_str(id))
        }
        ContentToken::NostrBlueRecipe(id) => {
            format!("nb-recipe-{}-{:x}", idx, hash_str(id))
        }
        ContentToken::NostrBlueNote(id) => format!("nb-note-{}-{:x}", idx, hash_str(id)),
        ContentToken::NostrBlueProfile(id) => {
            format!("nb-profile-{}-{:x}", idx, hash_str(id))
        }
        ContentToken::NostrBlueCalendarEvent(id) => {
            format!("nb-calendar-{}-{:x}", idx, hash_str(id))
        }
        ContentToken::NostrBlueWiki(id) => format!("nb-wiki-{}-{:x}", idx, hash_str(id)),
        ContentToken::NostrBluePublication(id) => {
            format!("nb-pub-{}-{:x}", idx, hash_str(id))
        }
        ContentToken::NostrBlueNip(id) => {
            format!("nb-nip-{}-{:x}", idx, hash_str(id))
        }
        ContentToken::NostrBluePinboard(id) => {
            format!("nb-pinboard-{}-{:x}", idx, hash_str(id))
        }
        ContentToken::NostrBlueBadge(id) => {
            format!("nb-badge-{}-{:x}", idx, hash_str(id))
        }
        ContentToken::NostrBlueProduct(id) => {
            format!("nb-product-{}-{:x}", idx, hash_str(id))
        }
        ContentToken::NostrBlueCodeRepo(id) => {
            format!("nb-repo-{}-{:x}", idx, hash_str(id))
        }
        ContentToken::NostrBlueCommunity(id) => {
            format!("nb-community-{}-{:x}", idx, hash_str(id))
        }
        ContentToken::NostrBlueChannel(id) => {
            format!("nb-channel-{}-{:x}", idx, hash_str(id))
        }
        ContentToken::NostrBlueRssPodcastEpisode(pid, eid) => {
            format!("nb-rss-ep-{}-{:x}-{:x}", idx, hash_str(pid), hash_str(eid))
        }
        ContentToken::NostrBlueRssPodcastShow(id) => {
            format!("nb-rss-show-{}-{:x}", idx, hash_str(id))
        }
        ContentToken::NostrBlueRssMusicAlbum(id) => {
            format!("nb-rss-album-{}-{:x}", idx, hash_str(id))
        }
        ContentToken::NostrBlueTrack(id) => {
            format!("nb-track-{}-{:x}", idx, hash_str(id))
        }
        ContentToken::NostrBlueAlbum(id) => {
            format!("nb-album-{}-{:x}", idx, hash_str(id))
        }
        ContentToken::NostrBlueArtist(id) => {
            format!("nb-artist-{}-{:x}", idx, hash_str(id))
        }
        ContentToken::NostrBlueMap(query) => {
            format!("nb-map-{}-{:x}", idx, hash_str(query))
        }
        ContentToken::Math { tex, display } => {
            format!(
                "math-{}-{}-{:x}",
                idx,
                if *display { "b" } else { "i" },
                hash_str(tex)
            )
        }
    }
}
#[cfg(feature = "cashu")]
fn render_cashu_token(token: &str) -> Element {
    if let Some(el) = nostrblue_shared_ui::render_cashu_token_card(token.to_string()) {
        return el;
    }
    rsx! { crate::routes::wallets_split::CashuTokenCardLazy { token: token.to_string() } }
}

#[cfg(not(feature = "cashu"))]
fn render_cashu_token(token: &str) -> Element {
    if let Some(el) = nostrblue_shared_ui::render_cashu_token_card(token.to_string()) {
        return el;
    }
    rsx! { span { class: "text-xs text-muted-foreground font-mono break-all", "{token}" } }
}

#[component]
fn ClinkOfferFallbackChip(offer: String) -> Element {
    #[cfg(any(
        feature = "cashu",
        feature = "scruple",
        feature = "bch",
        feature = "spark"
    ))]
    let mut sheet_open = use_signal(|| false);

    let summary = match nostrblue_protocol::clink::ClinkPointerParser::parse_offer(&offer) {
        Some(parsed) => match (parsed.price_type, parsed.price_sats) {
            (nostrblue_protocol::clink::OfferPriceType::Fixed, Some(sats)) => {
                format!("CLINK Offer · {sats} sats")
            }
            (nostrblue_protocol::clink::OfferPriceType::Variable, _) => {
                "CLINK Offer · Variable amount".to_string()
            }
            _ => "CLINK Offer · Lightning tip".to_string(),
        },
        None => "CLINK Offer".to_string(),
    };
    let short_offer: String = if offer.len() > 28 {
        format!("{}…{}", &offer[..14], &offer[offer.len() - 8..])
    } else {
        offer.clone()
    };

    rsx! {
        div {
            class: "my-2 flex flex-wrap items-center justify-between gap-3 rounded-xl border border-orange-500/25 bg-card/70 px-3.5 py-2.5",
            onclick: move |evt| evt.stop_propagation(),
            div { class: "min-w-0",
                div { class: "text-sm font-semibold text-foreground", "{summary}" }
                div { class: "text-xs font-mono text-muted-foreground truncate", "{short_offer}" }
            }
            div { class: "flex items-center gap-1.5 shrink-0",
                crate::components::CopyButton {
                    value: offer.clone(),
                    label: Some("Copy".to_string()),
                    class: "px-2.5 py-1 text-xs rounded-lg border border-border bg-background hover:bg-accent transition".to_string(),
                }
                {
                    #[cfg(any(
                        feature = "cashu",
                        feature = "scruple",
                        feature = "bch",
                        feature = "spark"
                    ))]
                    {
                        rsx! {
                            button {
                                r#type: "button",
                                class: "px-3 py-1 text-xs font-semibold rounded-lg bg-orange-600 hover:bg-orange-500 text-white transition cursor-pointer",
                                onclick: move |_| sheet_open.set(true),
                                "Pay Offer"
                            }
                        }
                    }
                    #[cfg(not(any(
                        feature = "cashu",
                        feature = "scruple",
                        feature = "bch",
                        feature = "spark"
                    )))]
                    {
                        rsx! {}
                    }
                }
            }
            {
                #[cfg(any(
                    feature = "cashu",
                    feature = "scruple",
                    feature = "bch",
                    feature = "spark"
                ))]
                {
                    if *sheet_open.read() {
                        rsx! {
                            crate::routes::wallets_split::ClinkOfferPaySheetLazy {
                                open: sheet_open,
                                offer_bech32: offer.clone(),
                                on_close: move |_| sheet_open.set(false),
                            }
                        }
                    } else {
                        rsx! {}
                    }
                }
                #[cfg(not(any(
                    feature = "cashu",
                    feature = "scruple",
                    feature = "bch",
                    feature = "spark"
                )))]
                {
                    rsx! {}
                }
            }
        }
    }
}

fn render_clink_offer(offer: &str) -> Element {
    if let Some(el) = nostrblue_shared_ui::render_clink_offer_card(offer.to_string()) {
        return el;
    }
    rsx! { ClinkOfferFallbackChip { offer: offer.to_string() } }
}

#[component]
fn InlineVideoPlayer(
    url: String,
    #[props(default)] imeta: Option<ImetaEntry>,
) -> Element {
    let video_src = format!("{}#t=0.1", url);
    let video_id = use_hook(|| format!("iv-{}", uuid::Uuid::new_v4().simple()));
    let effective_dim = imeta
        .as_ref()
        .and_then(|m| m.dim)
        .or_else(|| media::get_cached_aspect_tracked(&url));
    let is_tall_from_imeta = effective_dim.map(|(w, h)| h > w);
    #[cfg_attr(not(feature = "web"), allow(unused_mut))]
    let mut is_tall: Signal<bool> = use_signal(|| is_tall_from_imeta.unwrap_or(false));
    let mut expanded = use_signal(|| false);
    let mut metadata_loaded = use_signal(|| false);

    // Pure-Rust BlurHash / ThumbHash placeholder background via synchronous
    // thread-local LRU (zero `use_memo` task overhead, zero CLS).
    let bg_url = crate::components::resilient_image::cached_placeholder_data_url(
        imeta.as_ref().and_then(|m| m.thumbhash.as_deref()),
        imeta.as_ref().and_then(|m| m.blurhash.as_deref()),
    );

    let mut prev_url = use_signal(|| url.clone());
    let vid_for_url_change = video_id.clone();
    // Reset state ONLY when reused for a different video URL in scrolling feeds.
    use_effect(use_reactive!(|url| {
        if *prev_url.peek() == url {
            return;
        }
        prev_url.set(url);
        expanded.set(false);
        metadata_loaded.set(false);
        is_tall.set(is_tall_from_imeta.unwrap_or(false));
        media::register_inline_video(&vid_for_url_change);
    }));

    let vid_for_drop = video_id.clone();
    use_drop(move || {
        media::unregister_inline_video(&vid_for_drop);
    });

    let has_exact_dim = effective_dim.is_some_and(|(w, h)| w > 0 && h > 0);
    let aspect_style = effective_dim
        .filter(|&(w, h)| w > 0 && h > 0)
        .map(|(w, h)| format!("aspect-ratio: {w} / {h};"))
        .unwrap_or_default();
    let container_sizing_class = if *is_tall.read() && !*expanded.read() {
        "relative max-h-[24em] overflow-hidden"
    } else if has_exact_dim {
        "relative"
    } else {
        // Reserve a stable fallback aspect box when NIP-92 `imeta` `dim` is
        // absent so lazy `preload="none"` hydration never causes CLS.
        "relative aspect-video min-h-[12rem]"
    };
    let vid_for_mount = video_id.clone();
    #[cfg(feature = "web")]
    let url_for_meta = url.clone();

    rsx! {
        div {
            class: "my-2 rounded-lg overflow-hidden border border-border relative bg-black",
            onclick: move |e: MouseEvent| e.stop_propagation(),
            div {
                class: "{container_sizing_class}",
                style: "{aspect_style}",
                if let Some(ref bg) = bg_url {
                    if !*metadata_loaded.read() {
                        img {
                            src: "{bg}",
                            alt: "",
                            aria_hidden: "true",
                            class: "absolute inset-0 w-full h-full object-cover scale-105 blur-sm pointer-events-none select-none",
                        }
                    }
                }
                video {
                    id: "{video_id}",
                    "data-nb-inline-video": "true",
                    "data-nb-video-src": "{video_src}",
                    controls: true,
                    muted: true,
                    playsinline: true,
                    preload: "none",
                    class: "relative w-full h-full max-w-full object-contain",
                    onmounted: move |_| {
                        media::register_inline_video(&vid_for_mount);
                    },
                    onloadedmetadata: move |_evt| {
                        metadata_loaded.set(true);
                        #[cfg(feature = "web")]
                        {
                            use dioxus::web::WebEventExt;
                            use wasm_bindgen::JsCast;
                            if let Some(target) =
                                _evt.data.try_as_web_event().and_then(|e| e.target())
                                && let Some(video_el) = target.dyn_ref::<web_sys::HtmlVideoElement>() {
                                    let w = video_el.video_width();
                                    let h = video_el.video_height();
                                    if w > 0 && h > 0 {
                                        media::record_aspect_ratio(&url_for_meta, w, h);
                                        if is_tall_from_imeta.is_none() {
                                            is_tall.set(h > w);
                                        }
                                    }
                                }
                        }
                    },
                    "Your browser does not support the video tag."
                }
            }
            if *is_tall.read() && !*expanded.read() {
                div {
                    class: "absolute bottom-0 left-0 right-0 h-12 bg-gradient-to-t from-background via-background/95 to-transparent flex items-end justify-center pb-1",
                    button {
                        class: "px-4 py-1.5 text-sm font-medium text-primary border border-border rounded-md bg-background hover:bg-accent transition",
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            expanded.set(true);
                        },
                        "Show More"
                    }
                }
            }
        }
    }
}

fn render_token(token: &ContentToken, ctx: &TokenRenderCtx<'_>) -> Element {
    let emoji_map = ctx.emoji_map;
    match token {
        ContentToken::Text(text) => {
            rsx! { span { {render_custom_emoji_text(text, emoji_map, "inline-block h-6 w-6 align-text-bottom mx-0.5 object-contain")} } }
        }
        ContentToken::Link(url) => {
            let is_safe = url.starts_with("http://")
                || url.starts_with("https://")
                || url.starts_with("nostr:");
            if is_safe {
                rsx! {
                    a {
                        href: "{url}",
                        target: "_blank",
                        rel: "noopener noreferrer",
                        class: "text-foreground hover:text-muted-foreground underline",
                        onclick: move |e: MouseEvent| e.stop_propagation(),
                        "{url}"
                    }
                }
            } else {
                rsx! {
                    span { class: "text-muted-foreground break-all", "{url}" }
                }
            }
        }
        ContentToken::Image(url) => {
            let imeta = ctx.imeta_map.get(url);
            rsx! {
                div {
                    class: "my-2 rounded-lg overflow-hidden border border-border",
                    onclick: move |e: MouseEvent| e.stop_propagation(),
                    ResilientImage {
                        url: url.clone(),
                        alt: imeta.and_then(|m| m.alt.clone()).unwrap_or_else(|| "Image".to_string()),
                        class: "w-full h-full max-h-[36rem] object-contain".to_string(),
                        container_class: "w-full max-h-[36rem] flex items-center justify-center".to_string(),
                        dim: imeta.and_then(|m| m.dim),
                        blurhash: imeta.and_then(|m| m.blurhash.clone()),
                        thumbhash: imeta.and_then(|m| m.thumbhash.clone()),
                        fallbacks: imeta.map(|m| m.fallbacks.clone()).unwrap_or_default(),
                        sha256: imeta.and_then(|m| m.sha256.clone()),
                        author_pubkey: ctx.author_pubkey.map(ToOwned::to_owned),
                    }
                }
            }
        }
        ContentToken::Video(url) => {
            rsx! {
                InlineVideoPlayer {
                    url: url.clone(),
                    imeta: ctx.imeta_map.get(url).cloned(),
                }
            }
        }
        ContentToken::Mention(mention) => {
            rsx! {
                MentionRenderer { mention: mention.clone() }
            }
        }
        ContentToken::EventMention(mention) => {
            rsx! {
                EventMentionRenderer {
                    mention: mention.clone(),
                    quote_depth: ctx.quote_depth,
                    ancestor_event_ids: ctx.ancestor_event_ids.to_vec(),
                }
            }
        }
        ContentToken::Hashtag(tag) => {
            rsx! {
                Link {
                    to: Route::Hashtag { tag: tag.clone() },
                    class: "text-foreground hover:text-muted-foreground font-medium hover:underline",
                    onclick: move |e: MouseEvent| e.stop_propagation(),
                    "#{tag}"
                }
            }
        }
        ContentToken::WavlakeTrack(track_id) => {
            rsx! {
                WavlakeTrackRenderer { track_id: track_id.clone() }
            }
        }
        ContentToken::WavlakeAlbum(album_id) => {
            rsx! {
                WavlakeAlbumRenderer { album_id: album_id.clone() }
            }
        }
        ContentToken::WavlakeArtist(artist_id) => {
            rsx! {
                WavlakeArtistRenderer { artist_id: artist_id.clone() }
            }
        }
        ContentToken::WavlakePlaylist(playlist_id) => {
            rsx! {
                WavlakePlaylistRenderer { playlist_id: playlist_id.clone() }
            }
        }
        ContentToken::TwitterTweet(tweet_id) => {
            rsx! {
                TwitterTweetRenderer { tweet_id: tweet_id.clone() }
            }
        }
        ContentToken::TwitchStream(channel) => {
            rsx! {
                TwitchStreamRenderer { channel: channel.clone() }
            }
        }
        ContentToken::TwitchClip(clip_slug) => {
            rsx! {
                TwitchClipRenderer { clip_slug: clip_slug.clone() }
            }
        }
        ContentToken::TwitchVod(vod_id) => {
            rsx! {
                TwitchVodRenderer { vod_id: vod_id.clone() }
            }
        }
        ContentToken::KickStream(channel) => {
            rsx! {
                KickStreamRenderer { channel: channel.clone() }
            }
        }
        ContentToken::YouTube(video_id) => {
            rsx! {
                YouTubeRenderer { video_id: video_id.clone() }
            }
        }
        ContentToken::SpotifyTrack(track_id) => {
            rsx! {
                SpotifyRenderer {
                    content_type: "track".to_string(),
                    content_id: track_id.clone(),
                }
            }
        }
        ContentToken::SpotifyAlbum(album_id) => {
            rsx! {
                SpotifyRenderer {
                    content_type: "album".to_string(),
                    content_id: album_id.clone(),
                }
            }
        }
        ContentToken::SpotifyPlaylist(playlist_id) => {
            rsx! {
                SpotifyRenderer {
                    content_type: "playlist".to_string(),
                    content_id: playlist_id.clone(),
                }
            }
        }
        ContentToken::SpotifyEpisode(episode_id) => {
            rsx! {
                SpotifyRenderer {
                    content_type: "episode".to_string(),
                    content_id: episode_id.clone(),
                }
            }
        }
        ContentToken::SoundCloud(url) => {
            rsx! {
                SoundCloudRenderer { url: url.clone() }
            }
        }
        ContentToken::AppleMusicAlbum(url) | ContentToken::AppleMusicPlaylist(url) => {
            rsx! {
                AppleMusicRenderer { embed_url: url.clone(), is_song: false }
            }
        }
        ContentToken::AppleMusicSong(url) => {
            rsx! {
                AppleMusicRenderer { embed_url: url.clone(), is_song: true }
            }
        }
        ContentToken::MixCloud(username, mix_name) => {
            rsx! {
                MixCloudRenderer { username: username.clone(), mix_name: mix_name.clone() }
            }
        }
        ContentToken::Rumble(embed_url) => {
            rsx! {
                RumbleRenderer { embed_url: embed_url.clone() }
            }
        }
        ContentToken::Tidal(embed_url) => {
            rsx! {
                TidalRenderer { embed_url: embed_url.clone() }
            }
        }
        ContentToken::ZapStream(naddr) => {
            rsx! {
                ZapStreamRenderer { naddr: naddr.clone() }
            }
        }
        ContentToken::ZapCookingRecipe(naddr) => {
            rsx! {
                ZapCookingRecipeRenderer { naddr: naddr.clone() }
            }
        }
        ContentToken::CashuToken(token) => render_cashu_token(token),
        ContentToken::ScrupleToken(token) => {
            if let Some(el) = nostrblue_shared_ui::render_scruple_token_card(token.clone()) {
                el
            } else {
                rsx! { ScrupleTokenCard { token: token.clone() } }
            }
        }
        ContentToken::ClinkOffer(offer) => render_clink_offer(offer),
        ContentToken::Bolt11Invoice(invoice) => {
            rsx! {
                Bolt11InvoiceCard { invoice: invoice.clone() }
            }
        }
        ContentToken::Bolt12Offer(offer) => {
            rsx! {
                Bolt12OfferCard { offer: offer.clone() }
            }
        }
        ContentToken::Isbn(isbn) => {
            rsx! {
                IsbnRenderer { isbn: isbn.clone() }
            }
        }
        ContentToken::Doi(doi) => {
            rsx! {
                DoiRenderer { doi: doi.clone() }
            }
        }
        ContentToken::Isan(isan) => {
            rsx! {
                IsanRenderer { isan: isan.clone() }
            }
        }
        ContentToken::PodcastFeed(guid) => {
            rsx! {
                PodcastFeedRenderer { guid: guid.clone() }
            }
        }
        ContentToken::PodcastEpisode(guid) => {
            rsx! {
                PodcastEpisodeRenderer { guid: guid.clone() }
            }
        }
        ContentToken::BitcoinTx(txid) => {
            rsx! {
                BitcoinTxRenderer { txid: txid.clone() }
            }
        }
        ContentToken::BitcoinAddress(address) => {
            rsx! {
                BitcoinAddressRenderer { address: address.clone() }
            }
        }
        ContentToken::Geohash(hash) => {
            rsx! {
                GeohashRenderer { hash: hash.clone() }
            }
        }
        ContentToken::BlossomUri(uri) => {
            rsx! {
                BlossomUriRenderer { uri: uri.clone() }
            }
        }
        ContentToken::NostrBlueLiveStream(id) => {
            rsx! {
                NostrBlueLiveStreamRenderer { id: id.clone() }
            }
        }
        ContentToken::NostrBlueVideo(id) => {
            rsx! {
                NostrBlueVideoRenderer { id: id.clone() }
            }
        }
        ContentToken::NostrBluePhoto(id) => {
            rsx! {
                NostrBluePhotoRenderer { id: id.clone() }
            }
        }
        ContentToken::NostrBlueVoice(id) => {
            rsx! {
                NostrBlueVoiceRenderer { id: id.clone() }
            }
        }
        ContentToken::NostrBluePodcastShow(id) => {
            rsx! {
                NostrBluePodcastShowRenderer { id: id.clone() }
            }
        }
        ContentToken::NostrBluePodcastEpisode(id) => {
            rsx! {
                NostrBluePodcastEpisodeRenderer { id: id.clone() }
            }
        }
        ContentToken::NostrBlueMusicPlaylist(id) => {
            rsx! {
                NostrBlueMusicPlaylistRenderer { id: id.clone() }
            }
        }
        ContentToken::NostrBlueRadioStation(id) => {
            rsx! {
                NostrBlueRadioStationRenderer { id: id.clone() }
            }
        }
        ContentToken::NostrBlueArticle(id) => {
            rsx! {
                NostrBlueArticleRenderer { id: id.clone() }
            }
        }
        ContentToken::NostrBlueRecipe(id) => {
            rsx! {
                NostrBlueRecipeRenderer { id: id.clone() }
            }
        }
        ContentToken::NostrBlueNote(id) => {
            rsx! {
                NostrBlueNoteRenderer { id: id.clone() }
            }
        }
        ContentToken::NostrBlueProfile(id) => {
            rsx! {
                NostrBlueProfileRenderer { id: id.clone() }
            }
        }
        ContentToken::NostrBlueCalendarEvent(id) => {
            rsx! {
                NostrBlueCalendarEventRenderer { id: id.clone() }
            }
        }
        ContentToken::NostrBlueWiki(id) => {
            rsx! {
                NostrBlueWikiRenderer { id: id.clone() }
            }
        }
        ContentToken::NostrBluePublication(id) => {
            rsx! {
                NostrBluePublicationRenderer { id: id.clone() }
            }
        }
        ContentToken::NostrBlueNip(id) => {
            rsx! {
                NostrBlueNipRenderer { id: id.clone() }
            }
        }
        ContentToken::NostrBluePinboard(id) => {
            rsx! {
                NostrBluePinboardRenderer { id: id.clone() }
            }
        }
        ContentToken::NostrBlueBadge(id) => {
            rsx! {
                NostrBlueBadgeRenderer { id: id.clone() }
            }
        }
        ContentToken::NostrBlueProduct(id) => {
            rsx! {
                NostrBlueProductRenderer { id: id.clone() }
            }
        }
        ContentToken::NostrBlueCodeRepo(id) => {
            rsx! {
                NostrBlueCodeRepoRenderer { id: id.clone() }
            }
        }
        ContentToken::NostrBlueCommunity(id) => {
            rsx! {
                NostrBlueCommunityRenderer { id: id.clone() }
            }
        }
        ContentToken::NostrBlueChannel(id) => {
            rsx! {
                NostrBlueChannelRenderer { id: id.clone() }
            }
        }
        ContentToken::NostrBlueRssPodcastEpisode(podcast_id, episode_id) => {
            rsx! {
                NostrBlueRssPodcastEpisodeRenderer {
                    podcast_id: podcast_id.clone(),
                    episode_id: episode_id.clone(),
                }
            }
        }
        ContentToken::NostrBlueRssPodcastShow(podcast_id) => {
            rsx! {
                NostrBlueRssPodcastShowRenderer { podcast_id: podcast_id.clone() }
            }
        }
        ContentToken::NostrBlueRssMusicAlbum(feed_id) => {
            rsx! {
                NostrBlueRssMusicAlbumRenderer { feed_id: feed_id.clone() }
            }
        }
        ContentToken::NostrBlueTrack(track_id) => {
            rsx! {
                NostrBlueTrackRenderer { track_id: track_id.clone() }
            }
        }
        ContentToken::NostrBlueAlbum(album_id) => {
            rsx! {
                NostrBlueAlbumRenderer { album_id: album_id.clone() }
            }
        }
        ContentToken::NostrBlueArtist(artist_id) => {
            rsx! {
                NostrBlueArtistRenderer { artist_id: artist_id.clone() }
            }
        }
        ContentToken::NostrBlueMap(query) => {
            rsx! {
                NostrBlueMapRenderer { query: query.clone() }
            }
        }
        ContentToken::Math { tex, display } => {
            rsx! {
                MathRenderer { tex: tex.clone(), display: *display }
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::content_parser::ContentToken;
    /// Test that all ContentToken variants produce non-empty keys via token_key()
    /// This ensures parser↔renderer parity - if a new variant is added to ContentToken,
    /// adding it to this test will catch any missing token_key() handling at compile time.
    #[test]
    fn test_token_key_handles_all_variants() {
        let test_cases: Vec<ContentToken> = vec![
            ContentToken::Text("test".to_string()),
            ContentToken::Link("https://example.com".to_string()),
            ContentToken::Image("https://example.com/img.jpg".to_string()),
            ContentToken::Video("https://example.com/vid.mp4".to_string()),
            ContentToken::WavlakeTrack("abc123".to_string()),
            ContentToken::WavlakeAlbum("def456".to_string()),
            ContentToken::WavlakeArtist("ghi789".to_string()),
            ContentToken::WavlakePlaylist("jkl012".to_string()),
            ContentToken::TwitterTweet("123456789".to_string()),
            ContentToken::TwitchStream("channel".to_string()),
            ContentToken::TwitchClip("slug".to_string()),
            ContentToken::TwitchVod("12345".to_string()),
            ContentToken::KickStream("kickchan".to_string()),
            ContentToken::Mention("npub1test".to_string()),
            ContentToken::EventMention("note1test".to_string()),
            ContentToken::Hashtag("nostr".to_string()),
            ContentToken::YouTube("dQw4w9WgXcQ".to_string()),
            ContentToken::SpotifyTrack("track123".to_string()),
            ContentToken::SpotifyAlbum("album123".to_string()),
            ContentToken::SpotifyPlaylist("playlist123".to_string()),
            ContentToken::SpotifyEpisode("ep123".to_string()),
            ContentToken::SoundCloud("https://soundcloud.com/test".to_string()),
            ContentToken::AppleMusicAlbum("us/album/test/123".to_string()),
            ContentToken::AppleMusicPlaylist("us/playlist/test/123".to_string()),
            ContentToken::AppleMusicSong("us/album/test/123?i=456".to_string()),
            ContentToken::MixCloud("user".to_string(), "mix".to_string()),
            ContentToken::Rumble("https://rumble.com/embed/123".to_string()),
            ContentToken::Tidal("https://embed.tidal.com/track/123".to_string()),
            ContentToken::ZapStream("naddr1test".to_string()),
            ContentToken::ZapCookingRecipe("naddr1test".to_string()),
            #[cfg(feature = "cashu")]
            ContentToken::CashuToken("cashuAtest".to_string()),
            ContentToken::Bolt11Invoice("lnbc1test".to_string()),
            ContentToken::Bolt12Offer("lno1test".to_string()),
            ContentToken::Isbn("9780765382030".to_string()),
            ContentToken::Doi("10.1000/182".to_string()),
            ContentToken::Isan("0000-0000-401A-0000-7".to_string()),
            ContentToken::PodcastFeed("guid123".to_string()),
            ContentToken::PodcastEpisode("ep-guid".to_string()),
            ContentToken::BitcoinTx(
                "a1075db55d416d3ca199f55b6084e2115b9345e16c5cf302fc80e9d5fbf5d48d".to_string(),
            ),
            ContentToken::BitcoinAddress("bc1qtest".to_string()),
            ContentToken::Geohash("u4pruydqqvj".to_string()),
            ContentToken::BlossomUri(
                "blossom:b1674191a88ec5cdd733e4240a81803105dc412d6c6708d53ab94fc248f4f553.png?xs=cdn.example"
                    .parse()
                    .unwrap(),
            ),
            ContentToken::NostrBlueLiveStream("naddr1test".to_string()),
            ContentToken::NostrBlueVideo("note1test".to_string()),
            ContentToken::NostrBluePhoto("note1test".to_string()),
            ContentToken::NostrBlueVoice("note1test".to_string()),
            ContentToken::NostrBluePodcastShow("naddr1test".to_string()),
            ContentToken::NostrBluePodcastEpisode("naddr1test".to_string()),
            ContentToken::NostrBlueMusicPlaylist("naddr1test".to_string()),
            ContentToken::NostrBlueRadioStation("naddr1test".to_string()),
            ContentToken::NostrBlueArticle("naddr1test".to_string()),
            ContentToken::NostrBlueRecipe("naddr1test".to_string()),
            ContentToken::NostrBlueNote("note1test".to_string()),
            ContentToken::NostrBlueProfile("npub1test".to_string()),
            ContentToken::NostrBlueCalendarEvent("naddr1test".to_string()),
            ContentToken::NostrBlueWiki("article-title".to_string()),
            ContentToken::NostrBluePublication("naddr1test".to_string()),
            ContentToken::NostrBluePinboard("naddr1test".to_string()),
            ContentToken::NostrBlueBadge("naddr1test".to_string()),
            ContentToken::NostrBlueProduct("naddr1test".to_string()),
            ContentToken::NostrBlueCodeRepo("naddr1test".to_string()),
            ContentToken::NostrBlueCommunity("34550:pubkey:community-name".to_string()),
            ContentToken::NostrBlueChannel("channel-id".to_string()),
            ContentToken::NostrBlueRssPodcastEpisode("podcast123".to_string(), "ep456".to_string()),
            ContentToken::NostrBlueRssPodcastShow("podcast123".to_string()),
            ContentToken::NostrBlueRssMusicAlbum("7808481".to_string()),
            ContentToken::NostrBlueTrack("rss:7808481:12345".to_string()),
            ContentToken::NostrBlueAlbum("wavlake-uuid".to_string()),
            ContentToken::NostrBlueArtist("artist-id".to_string()),
            ContentToken::NostrBlueMap("lat=40.7&lon=-74.0".to_string()),
            ContentToken::Math {
                tex: "E = mc^2".to_string(),
                display: false,
            },
        ];
        #[cfg(feature = "cashu")]
        assert_eq!(
            test_cases.len(),
            71,
            "Test cases should cover all ContentToken variants. If you added a new variant, add it to this test.",
        );
        #[cfg(not(feature = "cashu"))]
        assert_eq!(
            test_cases.len(),
            70,
            "Test cases should cover all ContentToken variants. If you added a new variant, add it to this test.",
        );
        for (idx, token) in test_cases.iter().enumerate() {
            let key = token_key(token, idx);
            assert!(
                !key.is_empty(),
                "token_key should return non-empty string for {:?}",
                token,
            );
        }
    }
    /// Test that duplicate URLs at different positions get unique keys (Issue 10 fix verification)
    #[test]
    fn test_token_key_uniqueness_for_duplicates() {
        let url = "https://example.com/test.jpg";
        let token1 = ContentToken::Image(url.to_string());
        let token2 = ContentToken::Image(url.to_string());
        let key1 = token_key(&token1, 0);
        let key2 = token_key(&token2, 1);
        assert_ne!(
            key1, key2,
            "Same Image URL at different positions should have unique keys",
        );
        let hashtag = "nostr";
        let token3 = ContentToken::Hashtag(hashtag.to_string());
        let token4 = ContentToken::Hashtag(hashtag.to_string());
        let key3 = token_key(&token3, 0);
        let key4 = token_key(&token4, 1);
        assert_ne!(
            key3, key4,
            "Same Hashtag at different positions should have unique keys",
        );
        let youtube_url = "https://youtube.com/watch?v=abc123";
        let token5 = ContentToken::YouTube(youtube_url.to_string());
        let token6 = ContentToken::YouTube(youtube_url.to_string());
        let key5 = token_key(&token5, 0);
        let key6 = token_key(&token6, 1);
        assert_ne!(
            key5, key6,
            "Same YouTube URL at different positions should have unique keys",
        );
        let note_id = "note1abc123def456";
        let token7 = ContentToken::NostrBlueNote(note_id.to_string());
        let token8 = ContentToken::NostrBlueNote(note_id.to_string());
        let key7 = token_key(&token7, 0);
        let key8 = token_key(&token8, 1);
        assert_ne!(
            key7, key8,
            "Same NostrBlueNote at different positions should have unique keys",
        );
        let feed_url = "https://example.com/feed.xml";
        let guid = "episode-123";
        let token9 =
            ContentToken::NostrBlueRssPodcastEpisode(feed_url.to_string(), guid.to_string());
        let token10 =
            ContentToken::NostrBlueRssPodcastEpisode(feed_url.to_string(), guid.to_string());
        let key9 = token_key(&token9, 0);
        let key10 = token_key(&token10, 1);
        assert_ne!(
            key9, key10,
            "Same NostrBlueRssPodcastEpisode at different positions should have unique keys",
        );
    }

    #[test]
    fn test_group_tokens_merges_consecutive_images_only_when_interactive() {
        let tokens = vec![
            ContentToken::Text("hello".to_string()),
            ContentToken::Image("https://example.com/1.jpg".to_string()),
            ContentToken::Image("https://example.com/2.jpg".to_string()),
            ContentToken::Text("world".to_string()),
            ContentToken::Image("https://example.com/3.jpg".to_string()),
        ];

        let groups = group_tokens(&tokens, true);
        assert!(matches!(groups[0], TokenGroup::Inline(_)));
        assert!(matches!(groups[1], TokenGroup::ImageGallery(_)));
        assert!(matches!(groups[2], TokenGroup::Inline(_)));
        assert!(matches!(groups[3], TokenGroup::ImageGallery(_)));

        let groups_without_media = group_tokens(&tokens, false);
        assert!(matches!(groups_without_media[1], TokenGroup::Block(_, _)));
        assert!(matches!(groups_without_media[2], TokenGroup::Block(_, _)));
    }

    fn blossom_image(ext: &str) -> ContentToken {
        let uri: nostr_blossom::bud10::BlossomUri =
            format!("blossom:b1674191a88ec5cdd733e4240a81803105dc412d6c6708d53ab94fc248f4f553.{ext}?xs=cdn.example")
                .parse()
                .unwrap();
        ContentToken::BlossomUri(uri)
    }

    #[test]
    fn test_group_tokens_mixed_image_and_blossom_gallery() {
        let blossom = blossom_image("png");
        let tokens = vec![
            ContentToken::Image("https://example.com/1.jpg".to_string()),
            blossom,
            ContentToken::Image("https://example.com/2.jpg".to_string()),
        ];
        // A run of Image + BlossomUri(image) + Image forms ONE gallery.
        let groups = group_tokens(&tokens, true);
        assert_eq!(groups.len(), 1);
        match &groups[0] {
            TokenGroup::ImageGallery(items) => assert_eq!(items.len(), 3),
            _ => panic!("expected gallery of 3 items"),
        }
    }

    #[test]
    fn test_group_tokens_lone_blossom_stays_standalone() {
        // Lone blossom image keeps the standalone failover renderer.
        let tokens = vec![blossom_image("png")];
        let groups = group_tokens(&tokens, true);
        assert!(matches!(groups[0], TokenGroup::Block(_, _)));

        // A lone plain image still uses the gallery (unchanged behavior).
        let tokens = vec![ContentToken::Image("https://example.com/1.jpg".to_string())];
        let groups = group_tokens(&tokens, true);
        assert!(matches!(groups[0], TokenGroup::ImageGallery(_)));

        // Two blossom images DO group.
        let tokens = vec![blossom_image("png"), blossom_image("png")];
        let groups = group_tokens(&tokens, true);
        assert!(matches!(groups[0], TokenGroup::ImageGallery(_)));
    }

    #[test]
    fn test_group_tokens_non_image_blossom_not_galleried() {
        // Video/audio/pdf blobs keep their dedicated renderers.
        for ext in ["mp4", "mp3", "pdf"] {
            let tokens = vec![
                ContentToken::Image("https://example.com/1.jpg".to_string()),
                blossom_image(ext),
                ContentToken::Image("https://example.com/2.jpg".to_string()),
            ];
            let groups = group_tokens(&tokens, true);
            // 1.jpg alone would gallery, but the non-image blossom breaks
            // the run: gallery(1), block(blossom), gallery(1) — and the
            // lone image keeps gallery behavior.
            assert_eq!(groups.len(), 3, "ext {ext}: expected 3 groups");
            assert!(matches!(groups[0], TokenGroup::ImageGallery(_)));
            assert!(matches!(groups[1], TokenGroup::Block(_, _)));
            assert!(matches!(groups[2], TokenGroup::ImageGallery(_)));
        }
    }

    #[test]
    fn test_is_gallery_image_classification() {
        assert!(is_gallery_image(&ContentToken::Image(
            "https://example.com/a.png".to_string()
        )));
        assert!(is_gallery_image(&blossom_image("png")));
        assert!(!is_gallery_image(&blossom_image("mp4")));
        assert!(!is_gallery_image(&blossom_image("pdf")));
        assert!(!is_gallery_image(&ContentToken::Video(
            "https://example.com/a.mp4".to_string()
        )));
        assert!(!is_gallery_image(&ContentToken::Text("hi".to_string())));
    }

    #[test]
    fn test_gallery_key_includes_blossom_hash() {
        let blossom = match blossom_image("png") {
            ContentToken::BlossomUri(uri) => uri,
            _ => unreachable!(),
        };
        let image = ContentToken::Image("https://example.com/1.jpg".to_string());
        let key = image_gallery_key(&[(0, &image), (1, &ContentToken::BlossomUri(blossom))]);
        assert!(key.starts_with("gallery-0-"));
        // Stable across calls with identical content.
        let image2 = ContentToken::Image("https://example.com/1.jpg".to_string());
        let blossom2 = blossom_image("png");
        let key2 = image_gallery_key(&[(0, &image2), (1, &blossom2)]);
        assert_eq!(key, key2);
    }

    #[test]
    fn test_first_previewable_link_url_skips_media_audio_and_invalid_urls() {
        let tokens = vec![
            ContentToken::Image("https://cdn.example.com/pic.png".to_string()),
            ContentToken::Video("https://cdn.example.com/clip.mp4".to_string()),
            ContentToken::Link("https://cdn.example.com/song.mp3?token=1".to_string()),
            ContentToken::Link("javascript:alert(1)".to_string()),
            ContentToken::Link("https://cdn.example.com/pic.png".to_string()),
            ContentToken::Link("https://example.com/articles/nostr".to_string()),
            ContentToken::Link("https://second.example.com/other".to_string()),
        ];
        assert_eq!(
            first_previewable_link_url(&tokens).as_deref(),
            Some("https://example.com/articles/nostr")
        );

        let media_only = vec![
            ContentToken::Image("https://cdn.example.com/pic.png".to_string()),
            ContentToken::EventMention("nostr:nevent1abc".to_string()),
            ContentToken::Bolt11Invoice("lnbc1test".to_string()),
            ContentToken::Bolt12Offer("lno1test".to_string()),
        ];
        assert_eq!(first_previewable_link_url(&media_only), None);
    }
}
