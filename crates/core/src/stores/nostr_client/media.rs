//! Picture/video/voice
//!
//! Functions for publishing media content (NIP-68, NIP-71, NIP-A0).
use super::fetching::get_client;
use super::signals::HAS_SIGNER;
use super::types::{detect_mime_type, detect_video_mime_type, PublishResult};
use crate::utils::video_kinds::{
    VideoSegment, VIDEO_HORIZONTAL, VIDEO_HORIZONTAL_ADDR, VIDEO_VERTICAL, VIDEO_VERTICAL_ADDR,
};
use dioxus::prelude::ReadableExt;
use nostr_sdk::prelude::*;
/// Extract root event information from a reply event (NIP-10/NIP-22)
/// Returns (root_event_id, root_pubkey, root_relay_url)
/// Note: Kind is not available from standard e-tags, so caller should use parent's kind as fallback
fn extract_root_from_event(
    event: &nostr::event::Event,
) -> (Option<String>, Option<PublicKey>, Option<RelayUrl>) {
    if let Some(result) = event.tags.iter().find_map(|tag| {
        if let Ok(Nip10Tag::Event {
            id,
            relay_hint,
            marker,
            public_key,
        }) = Nip10Tag::try_from(tag)
            && marker == Some(nostr::nips::nip10::Marker::Root) {
                return Some((Some(id.to_hex()), public_key, relay_hint.clone()));
            }
        None
    }) {
        return result;
    }
    if let Some(result) = event.tags.iter().find_map(|tag| {
        if let Ok(Nip10Tag::Event {
            id,
            relay_hint,
            marker,
            public_key,
        }) = Nip10Tag::try_from(tag)
            && marker.is_none() {
                return Some((Some(id.to_hex()), public_key, relay_hint.clone()));
            }
        None
    }) {
        return result;
    }
    let uppercase_e_tags: Vec<_> = event
        .tags
        .iter()
        .filter_map(|tag| {
            let tag_slice = tag.as_slice();
            if tag_slice.len() >= 2 && tag_slice[0] == "E" {
                let relay = tag_slice
                    .get(2)
                    .filter(|r| !r.is_empty())
                    .and_then(|r| RelayUrl::parse(r).ok());
                Some((tag_slice[1].to_string(), relay))
            } else {
                None
            }
        })
        .collect();
    if let Some((root_id, relay)) = uppercase_e_tags.first() {
        let root_pubkey = event.tags.iter().find_map(|tag| {
            let v = tag.as_slice();
            if v.len() >= 2 && v[0] == "P" {
                PublicKey::from_hex(&v[1]).ok()
            } else {
                None
            }
        });
        return (Some(root_id.clone()), root_pubkey, relay.clone());
    }
    (None, None, None)
}
/// Maximum waveform samples (256 is reasonable for display)
const MAX_WAVEFORM_LEN: usize = 256;
/// Validate voice message parameters (Dioxus pattern: early returns, single responsibility)
///
/// Returns (duration_u64, capped_waveform) on success.
fn validate_voice_params(duration: f64, waveform: &[u8]) -> Result<(u64, Vec<u8>), String> {
    if duration.is_nan() {
        return Err("Duration must be a valid number".to_string());
    }
    if !duration.is_finite() {
        return Err("Duration must be finite".to_string());
    }
    if duration < 0.0 {
        return Err("Duration must be non-negative".to_string());
    }
    const MAX_SAFE_DURATION: f64 = (u64::MAX as f64) - 0.5;
    if duration > MAX_SAFE_DURATION {
        return Err("Duration too large".to_string());
    }
    let duration_u64 = duration.round() as u64;
    let capped_waveform = if waveform.len() > MAX_WAVEFORM_LEN {
        log::warn!(
            "Waveform truncated from {} to {} samples",
            waveform.len(),
            MAX_WAVEFORM_LEN
        );
        waveform[..MAX_WAVEFORM_LEN].to_vec()
    } else {
        waveform.to_vec()
    };
    Ok((duration_u64, capped_waveform))
}
/// Parameters for publishing a public NIP-68 picture post (`kind 20`).
#[derive(Clone, Debug, Default)]
pub struct PicturePublishParams {
    /// Optional title (omitted from tags when blank — NIP-68 does not require a title).
    pub title: Option<String>,
    pub caption: String,
    pub image_urls: Vec<String>,
    pub hashtags: Vec<String>,
    pub location: Option<String>,
    /// Optional coarse geohash (prefix pyramid up to 6 chars emitted as `g` tags).
    pub geohash: Option<String>,
    /// Optional tagged people (`p` tags, 64-char hex pubkeys).
    pub tagged_pubkeys: Vec<String>,
    /// Optional per-image `annotate-user` coordinate pins keyed by image URL.
    pub image_annotations:
        std::collections::HashMap<String, Vec<crate::utils::nip68::PhotoUserAnnotation>>,
    /// Optional media host service identifier (emitted as `service <name>` in `imeta`).
    pub image_service: Option<String>,
    pub options: super::publish_options::PublishOptions,
}

/// Publish a public NIP-68 picture moment (`kind 20`) with optional title,
/// multi-image `imeta`, coarse geohash pyramid, tagged people, and full
/// [`PublishOptions`]. Drains consumed `imeta` registry entries after enqueue.
pub async fn publish_picture_moment(
    params: PicturePublishParams,
) -> std::result::Result<PublishResult, String> {
    let _client = get_client().ok_or("Client not initialized")?;
    if !*HAS_SIGNER.read() {
        return Err("No signer attached. Cannot publish events.".to_string());
    }
    if params.image_urls.is_empty() {
        return Err("At least one image is required".to_string());
    }

    let trimmed_title = params
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let display_title = trimmed_title
        .clone()
        .or_else(|| crate::utils::nip68::derive_photo_title("", &params.caption))
        .unwrap_or_else(|| "Photo".to_string());
    log::info!("Publishing picture moment: {}", display_title);

    use nostr::event::Tag;
    let mut tags: Vec<Tag> = Vec::new();
    if let Some(ref title) = trimmed_title {
        tags.push(Tag::custom("title", vec![title.clone()]));
    }
    let (cleaned_urls, media_tags) = build_picture_moment_media_tags_with_extras(
        &params.image_urls,
        crate::stores::media::imeta::peek_imeta_fields_for,
        &params.image_annotations,
        params.image_service.as_deref(),
    )?;
    tags.extend(media_tags);
    if let Some(loc) = params
        .location
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        tags.push(Tag::custom("location", vec![loc.to_string()]));
    }
    if let Some(ref gh) = params.geohash {
        tags.extend(crate::utils::nip68::geohash_prefix_tags(gh));
    }
    for pk_hex in &params.tagged_pubkeys {
        if let Ok(pk) = PublicKey::parse(pk_hex) {
            tags.push(Tag::public_key(pk));
        }
    }
    for anns in params.image_annotations.values() {
        for ann in anns {
            if let Ok(pk) = PublicKey::parse(&ann.pubkey) {
                tags.push(Tag::public_key(pk));
            }
        }
    }
    for hashtag in super::publish_options::normalize_hashtags(params.hashtags.clone()) {
        tags.push(Tag::hashtag(hashtag));
    }
    tags.extend(super::publish_options::extract_text_enrichment_tags(
        &params.caption,
    ));
    tags.extend(params.options.to_nostr_tags());
    super::publish_options::dedupe_p_tags(&mut tags);

    let builder =
        nostr::event::EventBuilder::new(nostr::event::Kind::from(20), params.caption).tags(tags);
    let (queue_id, event) = crate::stores::publish_queue::enqueue_builder_tracked(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Media,
    )
    .await
    .map_err(|e| format!("Failed to sign picture: {}", e))?;

    // Drain consumed imeta registry entries only after the event is safely enqueued.
    crate::stores::media::imeta::clear_attachments_except(&cleaned_urls.join(" "));

    let event_id = event.id.to_hex();
    if params.options.promote_to_feed
        && let Ok(bech) = nostr::nips::nip19::Nip19Event::new(event.id)
            .author(event.pubkey)
            .to_bech32()
    {
        let _ = super::publish_options::promote_event_to_feed(
            &display_title,
            &bech,
            &params.hashtags,
            params.options.content_warning.clone(),
        )
        .await;
    }
    let result = PublishResult::queued_with_event(queue_id, event);
    log::info!("Picture '{}' queued: {}", display_title, event_id);
    Ok(result)
}

/// Publish a NIP-22 comment (`kind 1111`) on a non-kind-1 event (such as a NIP-68
/// picture `kind 20` or another comment in its thread). Uses `nostr::nips::nip22::CommentBuilder`
/// so uppercase `E`/`K`/`P` always point to `root_event` and lowercase `e`/`k`/`p`
/// point to `parent_event` (or `root_event` for top-level comments).
pub async fn publish_nip22_comment_tracked(
    root_event: &nostr::event::Event,
    content: String,
    parent_event: Option<&nostr::event::Event>,
) -> std::result::Result<PublishResult, String> {
    let _client = get_client().ok_or("Client not initialized")?;
    if !*HAS_SIGNER.read() {
        return Err("No signer attached. Cannot publish comments.".to_string());
    }
    let trimmed = content.trim().to_string();
    if trimmed.is_empty() {
        return Err("Comment cannot be empty".to_string());
    }
    let comment_to = parent_event.unwrap_or(root_event);
    let mut builder = nostr::nips::nip22::CommentBuilder::new(trimmed.clone(), comment_to)
        .root(root_event)
        .into_event_builder();
    // NIP-22 requires both `A` and `E` for addressable roots (and both `a` and `e`
    // for addressable parents); `nostr 0.45` `CommentTarget::Coordinate` omits `E`/`e`.
    if root_event.coordinate().is_some()
        && !builder.tags.iter().any(|t| t.kind() == "E")
    {
        let root_hint = crate::stores::relay::hint_index::hints_for_event(&root_event.id)
            .into_iter()
            .find_map(|u| nostr::types::url::RelayUrl::parse(&u).ok());
        builder = builder.tag(nostr::event::Tag::from(nostr::nips::nip22::Nip22Tag::Event {
            id: root_event.id,
            relay_hint: root_hint,
            public_key: Some(root_event.pubkey),
            uppercase: true,
        }));
    }
    if comment_to.coordinate().is_some()
        && !builder.tags.iter().any(|t| t.kind() == "e")
    {
        let parent_hint = crate::stores::relay::hint_index::hints_for_event(&comment_to.id)
            .into_iter()
            .find_map(|u| nostr::types::url::RelayUrl::parse(&u).ok());
        builder = builder.tag(nostr::event::Tag::from(nostr::nips::nip22::Nip22Tag::Event {
            id: comment_to.id,
            relay_hint: parent_hint,
            public_key: Some(comment_to.pubkey),
            uppercase: false,
        }));
    }
    let enrichment = super::publish_options::extract_text_enrichment_tags(&trimmed);
    if !enrichment.is_empty() {
        builder = builder.tags(enrichment);
    }
    let (queue_id, event) = crate::stores::publish_queue::enqueue_builder_tracked(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Note,
    )
    .await
    .map_err(|e| format!("Failed to sign comment: {e}"))?;
    Ok(PublishResult::queued_with_event(queue_id, event))
}

/// Publish a public story with optional NIP-36 content warning and custom alt text.
pub async fn publish_story_with_options(
    caption: String,
    media_url: String,
    is_video: bool,
    dim: Option<(u32, u32)>,
    overlays: Vec<crate::utils::stories::StoryText>,
    content_warning: Option<String>,
    alt_override: Option<String>,
) -> std::result::Result<PublishResult, String> {
    use crate::stores::media::imeta;
    use crate::utils::stories as wire;
    let _client = get_client().ok_or("Client not initialized")?;
    if !*HAS_SIGNER.read() {
        return Err("No signer attached. Cannot publish events.".to_string());
    }
    let media_url = media_url.trim().to_string();
    if media_url.is_empty() {
        return Err("A picture or video is required".to_string());
    }
    Url::parse(&media_url).map_err(|e| format!("Invalid media URL '{media_url}': {e}"))?;
    log::info!("Publishing story ({} media)", if is_video { "video" } else { "picture" });

    // Read the upload's descriptor without draining it: a dismissed signer
    // prompt must not lose the registry entry.
    let imeta_fields = imeta::peek_imeta_fields_for(&media_url);
    let mime = imeta_fields.as_deref().and_then(|fields| {
        fields
            .iter()
            .find_map(|f| f.strip_prefix("m "))
            .map(str::to_string)
    });

    let now = crate::platform::timestamp::now_secs();
    let mut tags = story_tags(
        &caption,
        &media_url,
        imeta_fields,
        mime.as_deref(),
        dim,
        is_video,
        &overlays,
        now,
    );
    if let Some(alt_text) = alt_override.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
        tags.retain(|t| t.kind() != "alt");
        tags.push(Tag::custom("alt", vec![alt_text]));
    }
    if let Some(cw) = content_warning {
        let trimmed = cw.trim();
        if trimmed.is_empty() {
            tags.push(Tag::custom("content-warning", Vec::<String>::new()));
        } else {
            tags.push(Tag::custom("content-warning", vec![trimmed.to_string()]));
        }
    }

    let builder =
        nostr::event::EventBuilder::new(wire::story_kind(is_video), caption.clone())
            .tags(tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign story: {e}"))?;
    let event_id = event.id.to_hex();
    log::info!("Story '{}' queued", story_title(&caption));
    let queue_id = crate::stores::publish_queue::enqueue(
        event.clone(),
        crate::stores::publish_queue::types::QueueEventType::Media,
        None,
        std::collections::HashMap::new(),
    )
    .await;
    // Enqueued: now drain the registry entry. Should it carry a field the
    // event lacks, say so — the event is not rewritten.
    if let Some(tag) = imeta::take_imeta_tags_for(&media_url).into_iter().next() {
        let event_has = |field: &str| {
            event
                .tags
                .iter()
                .filter(|t| t.kind() == "imeta")
                .any(|t| t.as_slice().iter().skip(1).any(|x| x == field))
        };
        for field in tag.iter().skip(1) {
            if !event_has(field) {
                log::info!("Story imeta: registry field '{field}' is not in the enqueued event");
            }
        }
    }
    let result = PublishResult::queued_with_event(queue_id, event);
    log::info!("Story published: {event_id}");
    Ok(result)
}

/// The tags of a story event. Pure — built from its inputs alone, so it is
/// testable without a client or a signer.
///
/// `imeta_fields` are the upload registry's descriptor fields (`url …`
/// first, no leading `imeta`); `None` falls back to `url` alone. `m` is
/// always written for video: the given mime, else the URL extension, else
/// `video/mp4`; pictures get the given mime or the extension-derived type.
/// `dim` and `x` are added when known and not already present; with no
/// registry fields `x` comes from the URL (BUD-08 content addressing).
#[allow(clippy::too_many_arguments)]
pub fn story_tags(
    caption: &str,
    media_url: &str,
    imeta_fields: Option<Vec<String>>,
    mime: Option<&str>,
    dim: Option<(u32, u32)>,
    is_video: bool,
    overlays: &[crate::utils::stories::StoryText],
    now: u64,
) -> Vec<Tag> {
    use crate::utils::stories as wire;
    fn has(fields: &[String], key: &str) -> bool {
        fields.iter().any(|f| f.starts_with(&format!("{key} ")))
    }
    let mut fields = imeta_fields.unwrap_or_else(|| vec![format!("url {media_url}")]);
    if !has(&fields, "m") {
        let m = mime
            .map(str::to_string)
            .or_else(|| {
                if is_video {
                    detect_video_mime_type(media_url)
                } else {
                    detect_mime_type(media_url)
                }
            })
            .or_else(|| is_video.then(|| "video/mp4".to_string()));
        if let Some(m) = m {
            fields.push(format!("m {m}"));
        }
    }
    if let Some((w, h)) = dim
        && !has(&fields, "dim") {
            fields.push(format!("dim {w}x{h}"));
        }
    if !has(&fields, "x")
        && let Some(hash) = nostr_blossom::bud03::extract_sha256(media_url) {
            fields.push(format!("x {hash}"));
        }

    let alt = if is_video { "24-hour story video" } else { "24-hour story photo" };
    let mut tags: Vec<Tag> = vec![
        Tag::custom("title", vec![story_title(caption)]),
        Tag::custom("imeta", fields),
    ];
    tags.extend(wire::label_tags());
    // The stickers that travel: at most eight, and their hashtags are the
    // only sticker hashtags published — a `t` tag for text nobody can see
    // would be a dangling one.
    let carried: Vec<&crate::utils::stories::StoryText> =
        overlays.iter().take(wire::STORY_TEXT_MAX_COUNT).collect();
    for overlay in &carried {
        tags.push(overlay.to_tag());
    }
    let mut texts: Vec<&str> = vec![caption];
    texts.extend(carried.iter().map(|o| o.text.as_str()));
    for hashtag in wire::extract_hashtags(&texts) {
        tags.push(Tag::hashtag(hashtag));
    }
    tags.push(Tag::custom("alt", vec![alt.to_string()]));
    tags.push(Tag::expiration(Timestamp::from(
        now.saturating_add(wire::STORY_WINDOW_SECS),
    )));
    tags
}

/// Short title for a story: the first line of the caption without its
/// hashtags, capped, with a plain fallback.
fn story_title(caption: &str) -> String {
    for line in caption.lines() {
        let cleaned: String = line
            .split_whitespace()
            .filter(|word| !word.starts_with('#'))
            .collect::<Vec<_>>()
            .join(" ");
        if !cleaned.is_empty() {
            return if cleaned.chars().count() > 80 {
                format!("{}…", cleaned.chars().take(79).collect::<String>())
            } else {
                cleaned
            };
        }
    }
    "Story".to_string()
}
/// Format a positive video duration as a clean float string for NIP-71 `imeta`
/// `duration <secs>` (always retaining at least one decimal place, e.g. `"6.0"`, `"14.5"`).
fn format_video_imeta_duration(secs: f64) -> String {
    let rounded = (secs * 1000.0).round() / 1000.0;
    let formatted = format!("{rounded:.3}");
    let trimmed = formatted.trim_end_matches('0');
    if trimmed.ends_with('.') {
        format!("{trimmed}0")
    } else {
        trimmed.to_string()
    }
}

/// Build the kind, optional `d`-tag identifier, and full tag list for a NIP-71
/// video publish. Pure helper so regular (`21`/`22`) vs addressable (`34235`/`34236`),
/// float `imeta` duration, NIP-31 `alt`, and `segment` chapters are directly unit-testable.
#[allow(clippy::too_many_arguments)]
fn build_video_publish_tags(
    title: &str,
    description: &str,
    video_url: &str,
    thumbnail_url: &str,
    hashtags: &[String],
    is_portrait: bool,
    addressable: bool,
    segments: &[VideoSegment],
    options: &super::publish_options::PublishOptions,
    registered_duration: Option<f64>,
    registered_imeta_fields: Option<Vec<String>>,
    published_secs: u64,
    timestamp_ms: u64,
    existing_d_tag: Option<&str>,
) -> (u16, Option<String>, Vec<nostr::event::Tag>) {
    use nostr::event::Tag;

    let kind = match (is_portrait, addressable) {
        (true, false) => VIDEO_VERTICAL,
        (false, false) => VIDEO_HORIZONTAL,
        (true, true) => VIDEO_VERTICAL_ADDR,
        (false, true) => VIDEO_HORIZONTAL_ADDR,
    };

    let mut tags: Vec<Tag> = Vec::new();
    let identifier = if addressable {
        let id = existing_d_tag
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| {
                let slug = crate::utils::slugify(title);
                format!("{slug}-{timestamp_ms}")
            });
        tags.push(Tag::identifier(id.clone()));
        Some(id)
    } else {
        None
    };

    tags.push(Tag::custom("title", vec![title.to_string()]));
    tags.push(Tag::custom("published_at", vec![published_secs.to_string()]));

    let valid_duration = registered_duration.filter(|d| d.is_finite() && *d > 0.0);
    if let Some(dur) = valid_duration {
        tags.push(Tag::custom("duration", vec![format!("{}", dur.round() as u64)]));
    }

    // NIP-31 human-readable `alt` summary tag for clients that do not render NIP-71 kinds.
    let alt_prefix = if is_portrait { "Short video" } else { "Video" };
    let alt_summary = {
        let trimmed = title.trim();
        if trimmed.is_empty() {
            alt_prefix.to_string()
        } else {
            format!("{alt_prefix}: {trimmed}")
        }
    };
    tags.push(Tag::custom("alt", vec![alt_summary]));

    let mut imeta_fields =
        registered_imeta_fields.unwrap_or_else(|| vec![format!("url {}", video_url)]);
    let has_field = |fields: &[String], key: &str| {
        let prefix = format!("{key} ");
        fields.iter().any(|f| f.starts_with(&prefix))
    };
    let video_mime: Option<&str> = {
        let url_lower = video_url.to_lowercase();
        let path = url_lower
            .split('#')
            .next()
            .unwrap_or(&url_lower)
            .split('?')
            .next()
            .unwrap_or(&url_lower);
        let ext = path.split('.').next_back().unwrap_or("");
        match ext {
            "mp4" | "m4v" => Some("video/mp4"),
            "webm" => Some("video/webm"),
            "mov" => Some("video/quicktime"),
            "avi" => Some("video/x-msvideo"),
            "mkv" => Some("video/x-matroska"),
            "m3u8" => Some("application/x-mpegURL"),
            "ts" => Some("video/MP2T"),
            _ => None,
        }
    };
    if !has_field(&imeta_fields, "m")
        && let Some(mime) = video_mime
    {
        imeta_fields.push(format!("m {}", mime));
    }
    if !has_field(&imeta_fields, "x")
        && let Some(hash) = nostr_blossom::bud03::extract_sha256(video_url)
    {
        imeta_fields.push(format!("x {}", hash));
    }
    if let Some(dur) = valid_duration {
        imeta_fields.retain(|f| !f.starts_with("duration "));
        imeta_fields.push(format!("duration {}", format_video_imeta_duration(dur)));
    }
    // Reconcile cover thumbnail with user's final `thumbnail_url` choice.
    imeta_fields.retain(|f| !f.starts_with("image "));
    if !thumbnail_url.is_empty() {
        imeta_fields.push(format!("image {}", thumbnail_url));
    }
    tags.push(Tag::custom("imeta", imeta_fields));

    for seg in segments {
        if seg.start_secs.is_finite()
            && seg.end_secs.is_finite()
            && seg.start_secs >= 0.0
            && seg.end_secs >= seg.start_secs
            && !seg.title.trim().is_empty()
        {
            tags.push(seg.to_tag());
        }
    }

    for hashtag in super::publish_options::normalize_hashtags(hashtags.to_vec()) {
        tags.push(Tag::hashtag(hashtag));
    }
    tags.extend(super::publish_options::extract_text_enrichment_tags(
        description,
    ));
    tags.extend(options.to_nostr_tags());
    super::publish_options::dedupe_p_tags(&mut tags);

    (kind, identifier, tags)
}

/// Publish a NIP-71 video post: regular Kind `21` (landscape) / Kind `22` (portrait)
/// by default, or opt-in addressable Kind `34235` / `34236` when `addressable` is `true`,
/// with float `duration` in `imeta`, NIP-31 `alt`, optional `segment` chapters, and full
/// [`PublishOptions`] support (NIP-36 CW, NIP-70 protected, NIP-57 zap splits, promote-to-feed).
#[allow(clippy::too_many_arguments)]
pub async fn publish_video_with_options(
    title: String,
    description: String,
    video_url: String,
    thumbnail_url: String,
    hashtags: Vec<String>,
    is_portrait: bool,
    addressable: bool,
    segments: Vec<VideoSegment>,
    options: super::publish_options::PublishOptions,
) -> std::result::Result<PublishResult, String> {
    publish_video_with_d_tag(
        title,
        description,
        video_url,
        thumbnail_url,
        hashtags,
        is_portrait,
        addressable,
        segments,
        options,
        None,
    )
    .await
}

/// Publish or update a NIP-71 video post, preserving `existing_d_tag` when
/// editing an addressable `34235`/`34236` event so relays replace the prior revision.
#[allow(clippy::too_many_arguments)]
pub async fn publish_video_with_d_tag(
    title: String,
    description: String,
    video_url: String,
    thumbnail_url: String,
    hashtags: Vec<String>,
    is_portrait: bool,
    addressable: bool,
    segments: Vec<VideoSegment>,
    options: super::publish_options::PublishOptions,
    existing_d_tag: Option<String>,
) -> std::result::Result<PublishResult, String> {
    let _client = get_client().ok_or("Client not initialized")?;
    if !*HAS_SIGNER.read() {
        return Err("No signer attached. Cannot publish events.".to_string());
    }
    let video_url = video_url.trim();
    if video_url.is_empty() {
        return Err("Video URL is required".to_string());
    }
    nostr::types::url::Url::parse(video_url).map_err(|e| format!("Invalid video URL: {}", e))?;
    let thumbnail_url = thumbnail_url.trim();
    if !thumbnail_url.is_empty() {
        nostr::types::url::Url::parse(thumbnail_url)
            .map_err(|e| format!("Invalid thumbnail URL: {}", e))?;
    }
    if title.trim().is_empty() {
        return Err("Title is required".to_string());
    }

    let timestamp_ms = crate::platform::timestamp::now_millis();
    let published_secs = crate::platform::timestamp::now_secs();
    let registered_meta = crate::stores::media::imeta::peek_attachment(video_url);
    let registered_duration = registered_meta.as_ref().and_then(|m| m.duration);
    let registered_imeta = crate::stores::media::imeta::peek_imeta_fields_for(video_url);

    let (kind, identifier, tags) = build_video_publish_tags(
        &title,
        &description,
        video_url,
        thumbnail_url,
        &hashtags,
        is_portrait,
        addressable,
        &segments,
        &options,
        registered_duration,
        registered_imeta,
        published_secs,
        timestamp_ms,
        existing_d_tag.as_deref(),
    );
    log::info!("Publishing NIP-71 video (kind {}): {}", kind, title);

    let builder =
        nostr::event::EventBuilder::new(nostr::event::Kind::from(kind), description).tags(tags);
    let (queue_id, event) = crate::stores::publish_queue::enqueue_builder_tracked(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Media,
    )
    .await
    .map_err(|e| format!("Failed to sign video: {}", e))?;
    crate::stores::media::imeta::clear_attachments_except(video_url);
    let event_id = event.id.to_hex();
    if options.promote_to_feed {
        let bech_opt = if let Some(ref d_id) = identifier {
            let coord =
                nostr::nips::nip01::Coordinate::new(nostr::event::Kind::from(kind), event.pubkey)
                    .identifier(d_id.clone());
            nostr::nips::nip19::Nip19Coordinate::new(coord, Vec::<RelayUrl>::new())
                .to_bech32()
                .ok()
        } else {
            nostr::nips::nip19::Nip19Event::new(event.id)
                .author(event.pubkey)
                .to_bech32()
                .ok()
        };
        if let Some(bech) = bech_opt {
            let _ = super::publish_options::promote_event_to_feed(
                &title,
                &bech,
                &hashtags,
                options.content_warning.clone(),
            )
            .await;
        }
    }
    let result = PublishResult::queued_with_event(queue_id, event);
    if let Some(ref d_id) = identifier {
        log::info!(
            "Video '{}' queued: {} (kind {}, d-tag: {})",
            title,
            event_id,
            kind,
            d_id
        );
    } else {
        log::info!("Video '{}' queued: {} (kind {})", title, event_id, kind);
    }
    Ok(result)
}
/// Publish a voice message (Kind 1222) with optional Nostr metadata
/// (NIP-36 CW, NIP-70 protected, NIP-57 zap splits, promote-to-feed).
pub async fn publish_voice_message_with_options(
    audio_url: String,
    duration: f64,
    waveform: Vec<u8>,
    hashtags: Vec<String>,
    mime_type: Option<String>,
    options: super::publish_options::PublishOptions,
) -> std::result::Result<PublishResult, String> {
    let _client = get_client().ok_or("Client not initialized")?;
    if !*HAS_SIGNER.read() {
        return Err("No signer attached. Cannot publish events.".to_string());
    }
    log::info!("Publishing voice message: {}", audio_url);
    let (duration_u64, waveform) = validate_voice_params(duration, &waveform)?;
    let url = nostr::types::url::Url::parse(&audio_url).map_err(|e| format!("Invalid audio URL: {}", e))?;
    let mut builder =
        nostr::event::EventBuilder::new(nostr::event::Kind::VoiceMessage, url.to_string());
    use nostr::event::Tag;
    let mut tags = Vec::new();
    let waveform_str = waveform
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join(" ");
    let mut imeta_fields = vec![
        format!("url {}", audio_url),
        format!("duration {}", duration_u64),
        format!("waveform {}", waveform_str),
    ];
    let final_mime_type = mime_type
        .or_else(|| detect_mime_type(&audio_url))
        .unwrap_or_else(|| "audio/webm".to_string());
    imeta_fields.push(format!("m {}", final_mime_type));
    tags.push(Tag::custom("imeta", imeta_fields));
    for hashtag in super::publish_options::normalize_hashtags(hashtags.clone()) {
        tags.push(Tag::hashtag(hashtag));
    }
    tags.extend(options.to_nostr_tags());
    super::publish_options::dedupe_p_tags(&mut tags);
    builder = builder.tags(tags);
    let (queue_id, event) = crate::stores::publish_queue::enqueue_builder_tracked(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Media,
    )
    .await
    .map_err(|e| format!("Failed to sign voice message: {}", e))?;
    let event_id = event.id.to_hex();
    if options.promote_to_feed
        && let Ok(bech) = nostr::nips::nip19::Nip19Event::new(event.id)
            .author(event.pubkey)
            .to_bech32()
    {
        let _ = super::publish_options::promote_event_to_feed(
            "New voice message",
            &bech,
            &hashtags,
            options.content_warning.clone(),
        )
        .await;
    }
    let result = PublishResult::queued_with_event(queue_id, event);
    log::info!("Voice message queued: {}", event_id);
    Ok(result)
}
fn build_voice_message_reply_builder(
    audio_url: &str,
    duration: f64,
    waveform: &[u8],
    reply_to: &nostr::event::Event,
    mime_type: Option<String>,
) -> std::result::Result<nostr::event::EventBuilder, String> {
    use nostr::prelude::*;
    use std::borrow::Cow;
    use std::collections::HashSet;

    let (duration_u64, waveform) = validate_voice_params(duration, waveform)?;
    let url = nostr::types::url::Url::parse(audio_url)
        .map_err(|e| format!("Invalid audio URL: {}", e))?;

    let parent_pubkey = reply_to.pubkey;
    let parent_kind = reply_to.kind;
    if parent_kind != Kind::VoiceMessage && parent_kind != Kind::VoiceMessageReply {
        return Err("Can only reply to voice messages (Kind 1222 or 1244)".to_string());
    }

    let parent_target = CommentTarget::event(reply_to.id, parent_kind, Some(parent_pubkey), None);

    // NIP-22 / NIP-A0: ALWAYS emit uppercase root tags (`E`/`P`/`K`).
    // - Direct reply to kind 1222 (`VoiceMessage`): root == parent (`K = 1222`).
    // - Nested reply to kind 1244 (`VoiceMessageReply`): prefer `nip22::extract_root`
    //   (preserving original root `E`/`P`/`K`, defaulting `K = 1222` when absent),
    //   falling back to legacy NIP-10/raw `E` extraction, and finally `reply_to` itself.
    let (root_target, root_pubkey): (CommentTarget<'static>, Option<PublicKey>) =
        if parent_kind == Kind::VoiceMessage {
            (
                CommentTarget::event(reply_to.id, Kind::VoiceMessage, Some(parent_pubkey), None),
                Some(parent_pubkey),
            )
        } else if let Some(extracted) = nostr::nips::nip22::extract_root(reply_to) {
            match extracted {
                CommentTarget::Event {
                    id,
                    relay_hint,
                    pubkey_hint,
                    kind,
                } => {
                    let root_kind = match kind {
                        Some(k) if k != Kind::VoiceMessageReply => k,
                        _ => Kind::VoiceMessage,
                    };
                    (
                        CommentTarget::event(
                            id,
                            root_kind,
                            pubkey_hint,
                            relay_hint.map(|r| Cow::Owned(r.into_owned())),
                        ),
                        pubkey_hint,
                    )
                }
                CommentTarget::Coordinate {
                    address,
                    relay_hint,
                } => {
                    let pk = address.public_key;
                    (
                        CommentTarget::coordinate(
                            Cow::Owned(address.into_owned()),
                            relay_hint.map(|r| Cow::Owned(r.into_owned())),
                        ),
                        Some(pk),
                    )
                }
                CommentTarget::External { content, hint } => (
                    CommentTarget::external(
                        Cow::Owned(content.into_owned()),
                        hint.map(|h| Cow::Owned(h.into_owned())),
                    ),
                    None,
                ),
            }
        } else {
            let (root_event_id, root_pk, root_relay_url) = extract_root_from_event(reply_to);
            if let Some(root_id_str) = root_event_id
                && let Ok(root_eid) = EventId::parse(&root_id_str)
            {
                (
                    CommentTarget::event(
                        root_eid,
                        Kind::VoiceMessage,
                        root_pk,
                        root_relay_url.map(Cow::Owned),
                    ),
                    root_pk,
                )
            } else {
                (
                    CommentTarget::event(
                        reply_to.id,
                        Kind::VoiceMessage,
                        Some(parent_pubkey),
                        None,
                    ),
                    Some(parent_pubkey),
                )
            }
        };

    let voice_builder =
        nostr::nips::nipa0::VoiceMessageReplyBuilder::new(url, parent_target).root(root_target);
    let mut builder = voice_builder.into_event_builder();

    let mut tags = Vec::new();
    let waveform_str = waveform
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join(" ");
    let mut imeta_fields = vec![
        format!("url {}", audio_url),
        format!("duration {}", duration_u64),
        format!("waveform {}", waveform_str),
    ];
    let final_mime_type = mime_type
        .or_else(|| detect_mime_type(audio_url))
        .unwrap_or_else(|| "audio/webm".to_string());
    imeta_fields.push(format!("m {}", final_mime_type));
    tags.push(Tag::custom("imeta", imeta_fields));

    // `parent_target.as_vec(false)` already emitted `["p", parent_pubkey]`, so seed
    // `seen_p` with `parent_pubkey` and deduplicate all additional `p` tags.
    let mut seen_p: HashSet<PublicKey> = HashSet::new();
    seen_p.insert(parent_pubkey);
    if let Some(root_pk) = root_pubkey
        && seen_p.insert(root_pk)
    {
        tags.push(Tag::public_key(root_pk));
    }
    for public_key in reply_to.tags.public_keys() {
        if seen_p.insert(public_key) {
            tags.push(Tag::public_key(public_key));
        }
    }
    builder = builder.tags(tags);
    Ok(builder)
}

/// Publish a voice message reply (Kind 1244) with relay feedback
/// NIP-A0: https://github.com/nostr-protocol/nips/blob/master/A0.md
/// NIP-22: https://github.com/nostr-protocol/nips/blob/master/22.md
pub async fn publish_voice_message_reply_tracked(
    audio_url: String,
    duration: f64,
    waveform: Vec<u8>,
    reply_to: nostr::event::Event,
    mime_type: Option<String>,
) -> std::result::Result<PublishResult, String> {
    let _client = get_client().ok_or("Client not initialized")?;
    if !*HAS_SIGNER.read() {
        return Err("No signer attached. Cannot publish events.".to_string());
    }
    log::info!(
        "Publishing voice message reply to: {}",
        reply_to.id.to_hex()
    );
    let builder =
        build_voice_message_reply_builder(&audio_url, duration, &waveform, &reply_to, mime_type)?;
    let (queue_id, event) = crate::stores::publish_queue::enqueue_builder_tracked(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Media,
    )
    .await
    .map_err(|e| format!("Failed to sign voice message reply: {}", e))?;
    let event_id = event.id.to_hex();
    let result = PublishResult::queued(queue_id, event_id);
    log::info!("Voice message reply queued: {}", result.event_id);
    Ok(result)
}
/// Publish a voice message reply (Kind 1244) following NIP-22
/// For relay feedback, use publish_voice_message_reply_tracked instead
pub async fn publish_voice_message_reply(
    audio_url: String,
    duration: f64,
    waveform: Vec<u8>,
    reply_to: nostr::event::Event,
    mime_type: Option<String>,
) -> std::result::Result<String, String> {
    publish_voice_message_reply_tracked(audio_url, duration, waveform, reply_to, mime_type)
        .await
        .map(|result| result.event_id)
}

fn is_valid_http_media_url(candidate: &str) -> bool {
    nostr::types::url::Url::parse(candidate.trim()).is_ok_and(|parsed| {
        matches!(parsed.scheme(), "http" | "https") && parsed.host_str().is_some()
    })
}

/// Build validated NIP-68 `imeta` tags plus top-level `["m", mime]` and
/// `["x", sha256]` tags for a kind-20 picture event.
///
/// Refuses invalid/non-HTTP(S) URLs, `imeta` tags lacking a valid `url` field,
/// and bare NIP-92 `imeta` tags that carry only a `url` with no metadata.
#[cfg(test)]
fn build_picture_moment_media_tags<F>(
    image_urls: &[String],
    lookup_imeta: F,
) -> std::result::Result<(Vec<String>, Vec<nostr::event::Tag>), String>
where
    F: Fn(&str) -> Option<Vec<String>>,
{
    let empty_anns = std::collections::HashMap::new();
    build_picture_moment_media_tags_with_extras(image_urls, lookup_imeta, &empty_anns, None)
}

fn build_picture_moment_media_tags_with_extras<F>(
    image_urls: &[String],
    lookup_imeta: F,
    image_annotations: &std::collections::HashMap<
        String,
        Vec<crate::utils::nip68::PhotoUserAnnotation>,
    >,
    image_service: Option<&str>,
) -> std::result::Result<(Vec<String>, Vec<nostr::event::Tag>), String>
where
    F: Fn(&str) -> Option<Vec<String>>,
{
    use nostr::event::Tag;

    let mut cleaned_urls: Vec<String> = Vec::with_capacity(image_urls.len());
    let mut tags: Vec<Tag> = Vec::new();
    let mut seen_mimes: Vec<String> = Vec::new();
    let mut seen_hashes: Vec<String> = Vec::new();
    let clean_service = image_service.map(str::trim).filter(|s| !s.is_empty());

    for raw_url in image_urls {
        let url = raw_url.trim();
        if url.is_empty() {
            return Err("Image URLs cannot be empty".to_string());
        }
        if !is_valid_http_media_url(url) {
            return Err(format!("Invalid image URL '{}'", url));
        }
        cleaned_urls.push(url.to_string());

        let mut imeta_fields = lookup_imeta(url).unwrap_or_else(|| vec![format!("url {}", url)]);
        let has_valid_url_field = imeta_fields
            .iter()
            .filter_map(|f| f.strip_prefix("url "))
            .any(is_valid_http_media_url);
        if !has_valid_url_field {
            return Err(format!("Invalid imeta tag lacking a valid URL for '{}'", url));
        }

        let field_value = |fields: &[String], key: &str| -> Option<String> {
            let prefix = format!("{key} ");
            fields
                .iter()
                .find_map(|f| f.strip_prefix(&prefix))
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_string)
        };

        if field_value(&imeta_fields, "m").is_none()
            && let Some(mime_type) = detect_mime_type(url)
        {
            imeta_fields.push(format!("m {}", mime_type));
        }
        if field_value(&imeta_fields, "x").is_none()
            && let Some(hash) = nostr_blossom::bud03::extract_sha256(url)
        {
            imeta_fields.push(format!("x {}", hash));
        }
        if field_value(&imeta_fields, "service").is_none()
            && let Some(svc) = clean_service
        {
            imeta_fields.push(format!("service {}", svc));
        }
        if let Some(anns) = image_annotations.get(url) {
            for ann in anns {
                if let Some(encoded) = ann.to_imeta_value() {
                    let field = format!("annotate-user {}", encoded);
                    if !imeta_fields.contains(&field) {
                        imeta_fields.push(field);
                    }
                }
            }
        }

        let has_metadata_field = imeta_fields.iter().any(|f| {
            !f.starts_with("url ")
                && f.split_once(' ')
                    .is_some_and(|(k, v)| !k.trim().is_empty() && !v.trim().is_empty())
        });
        if !has_metadata_field {
            return Err(format!(
                "Image '{}' is missing required NIP-92/NIP-68 metadata (MIME type, hash, dimensions, or alt text)",
                url
            ));
        }

        if let Some(mime) = field_value(&imeta_fields, "m")
            && !seen_mimes.contains(&mime)
        {
            seen_mimes.push(mime);
        }
        if let Some(hash) = field_value(&imeta_fields, "x")
            && !seen_hashes.contains(&hash)
        {
            seen_hashes.push(hash);
        }

        tags.push(Tag::custom("imeta", imeta_fields));
    }

    for mime in seen_mimes {
        tags.push(Tag::custom("m", vec![mime]));
    }
    for hash in seen_hashes {
        tags.push(Tag::custom("x", vec![hash]));
    }

    Ok((cleaned_urls, tags))
}

#[cfg(test)]
mod picture_moment_tag_tests {
    use super::build_picture_moment_media_tags;

    #[test]
    fn emits_imeta_plus_top_level_m_and_x_tags() {
        let hash = "ab".repeat(32);
        let url = format!("https://cdn.example/{hash}.jpg");
        let (urls, tags) = build_picture_moment_media_tags(std::slice::from_ref(&url), |u| {
            Some(vec![
                format!("url {u}"),
                "m image/jpeg".to_string(),
                format!("x {hash}"),
                "dim 1200x800".to_string(),
            ])
        })
        .expect("valid picture tags");

        assert_eq!(urls, vec![url]);
        assert!(tags.iter().any(|t| t.kind() == "imeta"));
        assert_eq!(
            tags.iter().find(|t| t.kind() == "m").and_then(|t| t.content()),
            Some("image/jpeg")
        );
        assert_eq!(
            tags.iter().find(|t| t.kind() == "x").and_then(|t| t.content()),
            Some(hash.as_str())
        );
    }

    #[test]
    fn refuses_bare_imeta_and_invalid_urls() {
        let bare = vec!["https://cdn.example/extensionless".to_string()];
        assert!(
            build_picture_moment_media_tags(&bare, |_| None).is_err(),
            "bare imeta lacking any metadata besides url must be rejected"
        );

        let missing_url = vec!["https://cdn.example/pic.jpg".to_string()];
        assert!(
            build_picture_moment_media_tags(&missing_url, |_| {
                Some(vec!["m image/jpeg".to_string()])
            })
            .is_err(),
            "imeta lacking a valid url field must be rejected"
        );

        let bad_scheme = vec!["javascript:alert(1)".to_string()];
        assert!(build_picture_moment_media_tags(&bad_scheme, |_| None).is_err());
    }

    #[test]
    fn emits_annotate_user_size_and_service_in_picture_imeta() {
        use super::build_picture_moment_media_tags_with_extras;
        use crate::utils::nip68::PhotoUserAnnotation;
        let url = "https://cdn.example/portrait.jpg".to_string();
        let pk = "11".repeat(32);
        let mut anns = std::collections::HashMap::new();
        anns.insert(
            url.clone(),
            vec![PhotoUserAnnotation {
                pubkey: pk.clone(),
                x: 0.4,
                y: 0.6,
            }],
        );
        let (_, tags) = build_picture_moment_media_tags_with_extras(
            std::slice::from_ref(&url),
            |u| {
                Some(vec![
                    format!("url {u}"),
                    "m image/jpeg".to_string(),
                    "size 204800".to_string(),
                ])
            },
            &anns,
            Some("blossom"),
        )
        .expect("valid tags");
        let imeta = tags
            .iter()
            .find(|t| t.kind() == "imeta")
            .expect("imeta tag")
            .as_slice();
        assert!(imeta.iter().any(|f| f == "size 204800"));
        assert!(imeta.iter().any(|f| f == "service blossom"));
        assert!(imeta
            .iter()
            .any(|f| f == &format!("annotate-user {pk}:0.4:0.6")));
    }

    #[test]
    fn video_publish_tags_default_to_regular_kinds_and_support_addressable_and_chapters() {
        use dioxus::prelude::*;
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let runtime = vdom.runtime();
        let _rt_guard = dioxus::core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(dioxus::core::ScopeId::ROOT, || {
        use super::build_video_publish_tags;
        use crate::stores::nostr_client::PublishOptions;
        use crate::utils::video_kinds::{
            VideoSegment, VIDEO_HORIZONTAL, VIDEO_HORIZONTAL_ADDR, VIDEO_VERTICAL,
            VIDEO_VERTICAL_ADDR,
        };

        let segs = vec![
            VideoSegment {
                start_secs: 0.0,
                end_secs: 30.0,
                title: "Intro".to_string(),
                thumbnail: None,
            },
            VideoSegment {
                start_secs: 30.0,
                end_secs: 95.5,
                title: "Demo".to_string(),
                thumbnail: Some("https://cdn.example/ch2.jpg".to_string()),
            },
        ];

        // Default regular landscape (kind 21): no `d` tag, float duration in imeta, NIP-31 alt, chapters.
        let (kind, id, tags) = build_video_publish_tags(
            "Nostr Demo",
            "Walkthrough",
            "https://cdn.example/demo.mp4",
            "https://cdn.example/thumb.jpg",
            &["nostr".to_string()],
            false,
            false,
            &segs,
            &PublishOptions::default(),
            Some(95.5),
            None,
            1_750_000_000,
            1_750_000_000_123,
            None,
        );
        assert_eq!(kind, VIDEO_HORIZONTAL);
        assert!(id.is_none());
        assert!(!tags.iter().any(|t| t.kind() == "d"));
        assert_eq!(
            tags.iter().find(|t| t.kind() == "duration").and_then(|t| t.content()),
            Some("96")
        );
        assert_eq!(
            tags.iter().find(|t| t.kind() == "alt").and_then(|t| t.content()),
            Some("Video: Nostr Demo")
        );
        let imeta = tags
            .iter()
            .find(|t| t.kind() == "imeta")
            .expect("imeta")
            .as_slice();
        assert!(imeta.iter().any(|f| f == "duration 95.5"));
        let seg_tags: Vec<&[String]> = tags
            .iter()
            .filter(|t| t.kind() == "segment")
            .map(|t| t.as_slice())
            .collect();
        assert_eq!(seg_tags.len(), 2);
        assert_eq!(seg_tags[0], &["segment", "00:00:00.000", "00:00:30.000", "Intro"]);
        assert_eq!(
            seg_tags[1],
            &[
                "segment",
                "00:00:30.000",
                "00:01:35.500",
                "Demo",
                "https://cdn.example/ch2.jpg",
            ]
        );

        // Default regular short/vertical (kind 22)
        let (short_kind, short_id, short_tags) = build_video_publish_tags(
            "Quick Clip",
            "",
            "https://cdn.example/short.mp4",
            "",
            &[],
            true,
            false,
            &[],
            &PublishOptions::default(),
            Some(6.0),
            None,
            1_750_000_000,
            1_750_000_000_456,
            None,
        );
        assert_eq!(short_kind, VIDEO_VERTICAL);
        assert!(short_id.is_none());
        assert!(!short_tags.iter().any(|t| t.kind() == "d"));
        assert_eq!(
            short_tags.iter().find(|t| t.kind() == "alt").and_then(|t| t.content()),
            Some("Short video: Quick Clip")
        );
        let short_imeta = short_tags
            .iter()
            .find(|t| t.kind() == "imeta")
            .expect("imeta")
            .as_slice();
        assert!(short_imeta.iter().any(|f| f == "duration 6.0"));

        // Opt-in addressable (kind 34235 / 34236) includes `d` tag.
        let (addr_h_kind, addr_h_id, addr_h_tags) = build_video_publish_tags(
            "Editable Talk",
            "",
            "https://cdn.example/talk.mp4",
            "",
            &[],
            false,
            true,
            &[],
            &PublishOptions::default(),
            None,
            None,
            1_750_000_000,
            1_750_000_000_789,
            None,
        );
        assert_eq!(addr_h_kind, VIDEO_HORIZONTAL_ADDR);
        assert!(addr_h_id.is_some());
        assert!(addr_h_tags.iter().any(|t| t.kind() == "d"));

        let (addr_v_kind, addr_v_id, addr_v_tags) = build_video_publish_tags(
            "Editable Short",
            "",
            "https://cdn.example/clip.mp4",
            "",
            &[],
            true,
            true,
            &[],
            &PublishOptions::default(),
            None,
            None,
            1_750_000_000,
            1_750_000_000_999,
            Some("existing-short-d-tag"),
        );
        assert_eq!(addr_v_kind, VIDEO_VERTICAL_ADDR);
        assert_eq!(addr_v_id.as_deref(), Some("existing-short-d-tag"));
        assert!(addr_v_tags
            .iter()
            .any(|t| t.kind() == "d" && t.content() == Some("existing-short-d-tag")));
        });
    }
}

#[cfg(test)]
mod story_tag_tests {
    use super::story_tags;
    use crate::utils::stories::{self as wire, StoryText};
    use nostr::event::Tag;

    /// The `imeta` tag's fields, without the leading `imeta` marker.
    fn imeta_fields(tags: &[Tag]) -> Vec<String> {
        tags.iter()
            .find(|t| t.kind() == "imeta")
            .map(|t| t.as_slice()[1..].to_vec())
            .expect("an imeta tag")
    }

    fn field<'a>(fields: &'a [String], key: &str) -> Option<&'a str> {
        fields
            .iter()
            .find_map(|f| f.strip_prefix(&format!("{key} ")))
    }

    fn stickers(n: usize) -> Vec<StoryText> {
        (0..n)
            .map(|i| StoryText {
                text: format!("sticker {i} #tag{i}"),
                ..Default::default()
            })
            .collect()
    }

    #[test]
    fn a_video_story_always_carries_a_video_mime() {
        // Registry knows the MIME.
        let url = "https://cdn.example/abc123";
        let tags = story_tags(
            "",
            url,
            Some(vec![format!("url {url}"), "m video/webm".to_string()]),
            Some("video/webm"),
            None,
            true,
            &[],
            1_000,
        );
        assert_eq!(field(&imeta_fields(&tags), "m"), Some("video/webm"));

        // No registry, extension-less URL: the fallback is video/mp4.
        let tags = story_tags("", url, None, None, None, true, &[], 1_000);
        assert_eq!(field(&imeta_fields(&tags), "m"), Some("video/mp4"));

        // No registry, extension in the URL: derived from it.
        let tags = story_tags(
            "",
            "https://cdn.example/clip.mov",
            None,
            None,
            None,
            true,
            &[],
            1_000,
        );
        assert_eq!(field(&imeta_fields(&tags), "m"), Some("video/quicktime"));

        // A picture gets the extension-derived type, and nothing when there
        // is no extension to derive from.
        let tags = story_tags("", "https://cdn.example/p.JPG", None, None, None, false, &[], 1_000);
        assert_eq!(field(&imeta_fields(&tags), "m"), Some("image/jpeg"));
        let tags = story_tags("", url, None, None, None, false, &[], 1_000);
        assert_eq!(field(&imeta_fields(&tags), "m"), None);
    }

    #[test]
    fn dim_is_written_when_known_and_never_duplicated() {
        let url = "https://cdn.example/abc123";
        let tags = story_tags("", url, None, None, Some((1080, 1920)), false, &[], 1_000);
        assert_eq!(field(&imeta_fields(&tags), "dim"), Some("1080x1920"));

        let tags = story_tags("", url, None, None, None, false, &[], 1_000);
        assert_eq!(field(&imeta_fields(&tags), "dim"), None);

        // The registry's dim wins over the composer's measurement.
        let tags = story_tags(
            "",
            url,
            Some(vec![format!("url {url}"), "dim 800x600".to_string()]),
            None,
            Some((1080, 1920)),
            false,
            &[],
            1_000,
        );
        let fields = imeta_fields(&tags);
        assert_eq!(field(&fields, "dim"), Some("800x600"));
        assert_eq!(fields.iter().filter(|f| f.starts_with("dim ")).count(), 1);
    }

    #[test]
    fn x_comes_from_the_registry_or_the_url() {
        // BUD-08 content-addressed URL: x is derived from it.
        let hash = "ab".repeat(32);
        let url = format!("https://cdn.example/{hash}.jpg");
        let tags = story_tags("", &url, None, None, None, false, &[], 1_000);
        assert_eq!(field(&imeta_fields(&tags), "x"), Some(hash.as_str()));

        // Registry x is kept as-is and not duplicated.
        let url = "https://cdn.example/plain";
        let tags = story_tags(
            "",
            url,
            Some(vec![format!("url {url}"), format!("x {hash}")]),
            None,
            None,
            false,
            &[],
            1_000,
        );
        let fields = imeta_fields(&tags);
        assert_eq!(field(&fields, "x"), Some(hash.as_str()));
        assert_eq!(fields.iter().filter(|f| f.starts_with("x ")).count(), 1);
    }

    #[test]
    fn overlay_hashtags_become_t_tags_and_stickers_are_capped() {
        let tags = story_tags(
            "Cap #Caption",
            "https://cdn.example/x.jpg",
            None,
            None,
            None,
            false,
            &stickers(10),
            1_000,
        );
        let hashtags: Vec<String> = tags
            .iter()
            .filter(|t| t.kind() == "t")
            .filter_map(|t| t.content().map(str::to_string))
            .collect();
        assert!(hashtags.contains(&"caption".to_string()));
        assert!(hashtags.contains(&"tag0".to_string()));
        assert!(hashtags.contains(&"tag7".to_string()));
        // Only the first eight stickers travel, so their hashtags too.
        assert!(!hashtags.contains(&"tag8".to_string()));
        assert_eq!(
            tags.iter().filter(|t| t.kind() == wire::STORY_TEXT_TAG).count(),
            wire::STORY_TEXT_MAX_COUNT
        );
    }

    #[test]
    fn labels_alt_title_and_expiration_are_always_present() {
        let now = 5_000_000u64;
        let tags = story_tags(
            "Hello #there",
            "https://cdn.example/x.jpg",
            None,
            None,
            None,
            true,
            &[],
            now,
        );
        let labels: Vec<String> = tags
            .iter()
            .filter(|t| t.kind() == "L")
            .filter_map(|t| t.content().map(str::to_string))
            .collect();
        assert!(labels.contains(&wire::STORY_LABEL.to_string()));
        assert!(labels.contains(&wire::STORY_LABEL_SHARED.to_string()));
        assert_eq!(
            tags.iter().find(|t| t.kind() == "alt").and_then(|t| t.content()),
            Some("24-hour story video")
        );
        assert_eq!(
            tags.iter().find(|t| t.kind() == "title").and_then(|t| t.content()),
            Some("Hello")
        );
        let expiration = tags
            .iter()
            .find(|t| t.kind() == "expiration")
            .and_then(|t| t.content())
            .and_then(|v| v.parse::<u64>().ok());
        assert_eq!(expiration, Some(now + wire::STORY_WINDOW_SECS));
    }
}

#[cfg(test)]
mod voice_reply_tests {
    use super::build_voice_message_reply_builder;
    use nostr::nips::nip22::{self, CommentTarget};
    use nostr::prelude::*;

    #[test]
    fn direct_reply_to_voice_message_emits_nip22_root_and_deduped_p_tags() {
        let root_keys = Keys::generate();
        let replier_keys = Keys::generate();
        let root_voice = EventBuilder::new(Kind::VoiceMessage, "https://cdn.example/root.ogg")
            .finalize(&root_keys)
            .unwrap();

        let reply = build_voice_message_reply_builder(
            "https://cdn.example/reply1.ogg",
            4.2,
            &[10, 40, 80],
            &root_voice,
            Some("audio/ogg".to_string()),
        )
        .unwrap()
        .finalize(&replier_keys)
        .unwrap();

        assert_eq!(reply.kind, Kind::VoiceMessageReply);
        let Some(CommentTarget::Event { id, kind, pubkey_hint, .. }) = nip22::extract_root(&reply)
        else {
            panic!("expected NIP-22 Event root target on direct voice reply");
        };
        assert_eq!(id, root_voice.id);
        assert_eq!(kind, Some(Kind::VoiceMessage));
        assert_eq!(pubkey_hint, Some(root_voice.pubkey));

        let Some(CommentTarget::Event {
            id: p_id,
            kind: p_kind,
            pubkey_hint: p_pk,
            ..
        }) = nip22::extract_parent(&reply)
        else {
            panic!("expected NIP-22 Event parent target on direct voice reply");
        };
        assert_eq!(p_id, root_voice.id);
        assert_eq!(p_kind, Some(Kind::VoiceMessage));
        assert_eq!(p_pk, Some(root_voice.pubkey));

        // Lowercase `p` tag must appear exactly once for `root_voice.pubkey`.
        let lower_p: Vec<String> = reply
            .tags
            .iter()
            .filter_map(|t| {
                let s = t.as_slice();
                (s.first().map(String::as_str) == Some("p")).then(|| s[1].clone())
            })
            .collect();
        assert_eq!(lower_p, vec![root_voice.pubkey.to_hex()]);
    }

    #[test]
    fn nested_reply_preserves_original_root_kind_1222_and_dedups_participants() {
        let root_keys = Keys::generate();
        let first_replier = Keys::generate();
        let second_replier = Keys::generate();
        let mentioned_keys = Keys::generate();

        let root_voice = EventBuilder::new(Kind::VoiceMessage, "https://cdn.example/root.ogg")
            .tag(Tag::public_key(mentioned_keys.public_key()))
            .finalize(&root_keys)
            .unwrap();

        // First reply carries `E`/`P`/`K=1222`, `e`/`p`/`k=1222`, and duplicate participant tags.
        let first_reply = build_voice_message_reply_builder(
            "https://cdn.example/reply1.ogg",
            3.0,
            &[12, 24],
            &root_voice,
            None,
        )
        .unwrap()
        .tag(Tag::public_key(mentioned_keys.public_key()))
        .finalize(&first_replier)
        .unwrap();

        let nested_reply = build_voice_message_reply_builder(
            "https://cdn.example/reply2.ogg",
            5.0,
            &[50, 90],
            &first_reply,
            Some("audio/webm".to_string()),
        )
        .unwrap()
        .finalize(&second_replier)
        .unwrap();

        // Root MUST stay the original kind-1222 voice message (not 1244).
        let Some(CommentTarget::Event { id, kind, pubkey_hint, .. }) =
            nip22::extract_root(&nested_reply)
        else {
            panic!("expected NIP-22 Event root target on nested voice reply");
        };
        assert_eq!(id, root_voice.id);
        assert_eq!(kind, Some(Kind::VoiceMessage));
        assert_eq!(pubkey_hint, Some(root_voice.pubkey));

        // Parent MUST point to `first_reply` with `k=1244`.
        let Some(CommentTarget::Event {
            id: p_id,
            kind: p_kind,
            pubkey_hint: p_pk,
            ..
        }) = nip22::extract_parent(&nested_reply)
        else {
            panic!("expected NIP-22 Event parent target on nested voice reply");
        };
        assert_eq!(p_id, first_reply.id);
        assert_eq!(p_kind, Some(Kind::VoiceMessageReply));
        assert_eq!(p_pk, Some(first_reply.pubkey));

        // Lowercase `p` tags must contain each participant strictly once.
        let lower_p: Vec<String> = nested_reply
            .tags
            .iter()
            .filter_map(|t| {
                let s = t.as_slice();
                (s.first().map(String::as_str) == Some("p")).then(|| s[1].clone())
            })
            .collect();
        let unique: std::collections::HashSet<&String> = lower_p.iter().collect();
        assert_eq!(lower_p.len(), unique.len(), "duplicate p tags: {lower_p:?}");
        assert!(unique.contains(&first_reply.pubkey.to_hex()));
        assert!(unique.contains(&root_voice.pubkey.to_hex()));
        assert!(unique.contains(&mentioned_keys.public_key().to_hex()));
    }
}
