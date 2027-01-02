//! Close Friends private photos, stories, and encrypted list wire protocol.
//!
//! Pure protocol module (zero Dioxus, platform, or store dependencies):
//!
//! 1. **Private Close Friends List** (NIP-51 Follow Set, `kind 30000`, `d="close-friends"`):
//!    Encrypted to self via NIP-44 with JSON `[["p", "<64-hex-pubkey>"], ...]`,
//!    never exposing friends in public tags.
//! 2. **Encrypted Media (`imeta`)**:
//!    Each image/video is encrypted locally with AES-256-GCM (via `nip17_media`),
//!    uploaded to Blossom as opaque ciphertext, and described inside an `imeta`
//!    tag carrying `url`, `m`, `x`, `ox`, `size`, `dim`, `blurhash`, `thumbhash`,
//!    `alt`, `encryption-algorithm aes-gcm`, `decryption-key`, `decryption-nonce`
//!    (plus optional encrypted preview cover fields for videos).
//! 3. **Private Rumors (NIP-59 Gift-Wrapped)**:
//!    - Photo rumor: `kind 20` with `["audience", "close-friends"]`, recipient `p` tags,
//!      and encrypted `imeta` tags.
//!    - Story rumor: `kind 20`/`22` with `["audience", "close-friends"]`, story
//!      `L`/`l` labels, `expiration`, optional `story-text`, and encrypted `imeta`.
//!    - Private reaction rumor: `kind 7` with `["audience", "close-friends"]`, `e`, `p`, `k`.
//!    - Private comment rumor: NIP-22 `kind 1111` with `["audience", "close-friends"]`,
//!      `E`/`K`/`P`/`e`/`k`/`p`.

use std::collections::HashSet;

use nostr::event::{EventId, Kind, Tag, UnsignedEvent};
use nostr::key::PublicKey;
use nostr::types::Timestamp;

use crate::event::{first_tag_value, imeta_fields, parse_dimensions};
use crate::nips::nip17_media::{EncryptedNip17File, Nip17FileAttachment};
use crate::stories::{self, StoryText, KIND_PICTURE, KIND_SHORT_VIDEO, STORY_TEXT_MAX_COUNT};
use crate::validation::is_public_media_url;

/// NIP-51 Follow Set kind used to store the private Close Friends list.
pub const KIND_FOLLOW_SET: u16 = 30_000;
/// NIP-51 `d` identifier for the Close Friends follow set.
pub const CLOSE_FRIENDS_D_TAG: &str = "close-friends";
/// Tag name marking a private audience on unwrapped rumors.
pub const AUDIENCE_TAG: &str = "audience";
/// Tag value identifying Close Friends private posts, stories, and replies.
pub const CLOSE_FRIENDS_AUDIENCE: &str = "close-friends";
/// Hard cap on Close Friends list size so NIP-59 fan-out stays fast and intimate.
pub const MAX_CLOSE_FRIENDS: usize = 60;
/// Kind used for NIP-59 gift-wrapped story view receipts.
pub const KIND_STORY_VIEW_RECEIPT: u16 = 1417;

/// AES-256-GCM encryption parameters attached to an encrypted media URL.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MediaEncryption {
    /// Encryption algorithm (currently `"aes-gcm"`).
    pub algorithm: String,
    /// Hex-encoded 32-byte AES-256 key (64 hex chars).
    pub key_hex: String,
    /// Hex-encoded 12-byte (or legacy 16-byte) AES-GCM nonce (24 or 32 hex chars).
    pub nonce_hex: String,
}

impl MediaEncryption {
    /// Validate algorithm and key/nonce lengths before use or storage.
    pub fn is_valid(&self) -> bool {
        if !self.algorithm.eq_ignore_ascii_case("aes-gcm") {
            return false;
        }
        let key_ok = self.key_hex.len() == 64 && self.key_hex.bytes().all(|b| b.is_ascii_hexdigit());
        let nonce_ok = (self.nonce_hex.len() == 24 || self.nonce_hex.len() == 32)
            && self.nonce_hex.bytes().all(|b| b.is_ascii_hexdigit());
        key_ok && nonce_ok
    }

    /// Strict validation requiring the standard 12-byte (96-bit / 24-hex-char)
    /// AES-GCM nonce used on all outgoing Close Friends media encryptions.
    pub fn has_strict_12byte_nonce(&self) -> bool {
        self.algorithm.eq_ignore_ascii_case("aes-gcm")
            && self.key_hex.len() == 64
            && self.key_hex.bytes().all(|b| b.is_ascii_hexdigit())
            && self.nonce_hex.len() == 24
            && self.nonce_hex.bytes().all(|b| b.is_ascii_hexdigit())
    }

    /// Convert to [`Nip17FileAttachment`] for decryption with `nip17_media::decrypt_nip17_file`.
    pub fn to_nip17_attachment(
        &self,
        url: &str,
        mime: &str,
        ciphertext_sha256: Option<String>,
        plaintext_sha256: Option<String>,
    ) -> Nip17FileAttachment {
        Nip17FileAttachment {
            url: url.to_string(),
            file_type: mime.to_string(),
            encryption_algorithm: self.algorithm.clone(),
            decryption_key: self.key_hex.clone(),
            decryption_nonce: self.nonce_hex.clone(),
            ciphertext_sha256,
            plaintext_sha256,
            size: None,
            dim: None,
            blurhash: None,
            thumbhash: None,
            ..Default::default()
        }
    }
}

/// Parsed encrypted `imeta` entry from a Close Friends photo or story rumor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncryptedImeta {
    pub url: String,
    pub mime: String,
    pub encryption: MediaEncryption,
    pub ciphertext_sha256: Option<String>,
    pub plaintext_sha256: Option<String>,
    pub size: Option<u64>,
    pub dim: Option<(u32, u32)>,
    pub blurhash: Option<String>,
    pub thumbhash: Option<String>,
    pub alt: Option<String>,
    pub fallbacks: Vec<String>,
    pub preview_url: Option<String>,
    pub preview_encryption: Option<MediaEncryption>,
    pub preview_ciphertext_sha256: Option<String>,
    pub preview_plaintext_sha256: Option<String>,
}

/// Input parameters for constructing an encrypted `imeta` tag.
#[derive(Clone, Debug)]
pub struct EncryptedImetaBuild<'a> {
    pub url: &'a str,
    pub mime: &'a str,
    pub encrypted: &'a EncryptedNip17File,
    pub dim: Option<(u32, u32)>,
    pub blurhash: Option<&'a str>,
    pub thumbhash: Option<&'a str>,
    pub alt: Option<&'a str>,
    pub preview: Option<EncryptedPreviewBuild<'a>>,
}

/// Optional encrypted preview/cover frame for encrypted video stories.
#[derive(Clone, Debug)]
pub struct EncryptedPreviewBuild<'a> {
    pub url: &'a str,
    pub encrypted: &'a EncryptedNip17File,
}

/// Allowlist safe raster image and video MIME types for decrypted Blob/ObjectURLs.
///
/// Explicitly rejects active or scriptable types (`image/svg+xml`, `text/html`, etc.).
pub fn sanitize_encrypted_media_mime(raw: Option<&str>) -> Option<&'static str> {
    let normalized = raw?
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match normalized.as_str() {
        "image/jpeg" | "image/jpg" => Some("image/jpeg"),
        "image/png" => Some("image/png"),
        "image/webp" => Some("image/webp"),
        "image/gif" => Some("image/gif"),
        "image/avif" => Some("image/avif"),
        "video/mp4" => Some("video/mp4"),
        "video/webm" => Some("video/webm"),
        "video/quicktime" => Some("video/quicktime"),
        _ => None,
    }
}

/// Validate a 64-character lowercase hex pubkey string and normalize it.
pub fn normalize_hex_pubkey(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(trimmed.to_ascii_lowercase())
}

/// Encode Close Friends pubkeys into the NIP-51 private-tags JSON array:
/// `[["p", "<hex>"], ...]`. Deduplicates, validates, lowercases, and caps at
/// [`MAX_CLOSE_FRIENDS`].
pub fn encode_close_friends_list(pubkeys: &[String]) -> String {
    let mut seen = HashSet::new();
    let mut rows: Vec<[String; 2]> = Vec::new();
    for pk in pubkeys {
        if rows.len() >= MAX_CLOSE_FRIENDS {
            break;
        }
        if let Some(norm) = normalize_hex_pubkey(pk)
            && seen.insert(norm.clone())
        {
            rows.push(["p".to_string(), norm]);
        }
    }
    serde_json::to_string(&rows).unwrap_or_else(|_| "[]".to_string())
}

/// Decode a NIP-51 decrypted JSON tag array `[["p", "<hex>"], ...]` into
/// deduplicated, validated lowercase hex pubkeys capped at [`MAX_CLOSE_FRIENDS`].
pub fn decode_close_friends_list(json_str: &str) -> Vec<String> {
    let Ok(rows) = serde_json::from_str::<Vec<Vec<String>>>(json_str) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for row in rows {
        if out.len() >= MAX_CLOSE_FRIENDS {
            break;
        }
        if row.first().map(String::as_str) == Some("p")
            && let Some(raw_pk) = row.get(1)
            && let Some(norm) = normalize_hex_pubkey(raw_pk)
            && seen.insert(norm.clone())
        {
            out.push(norm);
        }
    }
    out
}

/// Whether `tags` carry `["audience", "close-friends"]`.
pub fn has_close_friends_audience(tags: &[Tag]) -> bool {
    first_tag_value(tags, AUDIENCE_TAG).as_deref() == Some(CLOSE_FRIENDS_AUDIENCE)
}

/// Whether an unwrapped rumor is a Close Friends photo or story post (`kind 20 | 22`).
pub fn is_close_friends_post_rumor(rumor: &UnsignedEvent) -> bool {
    let kind = rumor.kind.as_u16();
    (kind == KIND_PICTURE || kind == KIND_SHORT_VIDEO) && has_close_friends_audience(&rumor.tags)
}

/// Whether an unwrapped rumor is specifically a Close Friends story.
pub fn is_close_friends_story_rumor(rumor: &UnsignedEvent) -> bool {
    is_close_friends_post_rumor(rumor)
        && stories::is_story_tags(rumor.kind.as_u16(), &rumor.tags)
}

/// Whether an unwrapped rumor is a private reaction (`kind 7`) targeting a
/// Close Friends photo or story (so DM sync routes it out of DM conversations).
///
/// Strictly requires `["audience", "close-friends"]` when no known Close Friends
/// post/story IDs are supplied, so ordinary DM reactions carrying `k=20`/`22`
/// cannot be misrouted or abused to inject Close Friends interactions.
pub fn is_private_media_reaction_rumor(rumor: &UnsignedEvent) -> bool {
    if rumor.kind != Kind::Reaction {
        return false;
    }
    let has_target = rumor
        .tags
        .iter()
        .any(|t| t.kind() == "e" && t.content().and_then(|s| EventId::from_hex(s).ok()).is_some());
    has_target && has_close_friends_audience(&rumor.tags)
}

/// Whether an unwrapped `kind 7` reaction rumor targets a Close Friends post or
/// story — admitted when `["audience", "close-friends"]` is present **OR** any
/// `e`/`E` tag matches a known local Close Friends post/story [`EventId`].
pub fn is_private_media_reaction_rumor_for(
    rumor: &UnsignedEvent,
    known_cf_ids: &HashSet<EventId>,
) -> bool {
    if rumor.kind != Kind::Reaction {
        return false;
    }
    let has_cf_audience = has_close_friends_audience(&rumor.tags);
    rumor.tags.iter().any(|t| {
        (t.kind() == "e" || t.kind() == "E")
            && t.content()
                .and_then(|s| EventId::from_hex(s).ok())
                .is_some_and(|id| has_cf_audience || known_cf_ids.contains(&id))
    })
}

/// Whether an unwrapped rumor is a private NIP-22 comment (`kind 1111`) on a
/// Close Friends photo or story.
///
/// Strictly requires `["audience", "close-friends"]` when called without known
/// local Close Friends IDs.
pub fn is_private_media_comment_rumor(rumor: &UnsignedEvent) -> bool {
    if rumor.kind != Kind::Comment {
        return false;
    }
    let has_target = rumor.tags.iter().any(|t| {
        (t.kind() == "E" || t.kind() == "e")
            && t.content().and_then(|s| EventId::from_hex(s).ok()).is_some()
    });
    has_target && has_close_friends_audience(&rumor.tags)
}

/// Whether an unwrapped NIP-22 comment (`kind 1111`) rumor targets a Close
/// Friends post or story — admitted when `["audience", "close-friends"]` is
/// present **OR** any `E`/`e` tag matches a known local Close Friends post/story
/// [`EventId`].
pub fn is_private_media_comment_rumor_for(
    rumor: &UnsignedEvent,
    known_cf_ids: &HashSet<EventId>,
) -> bool {
    if rumor.kind != Kind::Comment {
        return false;
    }
    let has_cf_audience = has_close_friends_audience(&rumor.tags);
    rumor.tags.iter().any(|t| {
        (t.kind() == "E" || t.kind() == "e")
            && t.content()
                .and_then(|s| EventId::from_hex(s).ok())
                .is_some_and(|id| has_cf_audience || known_cf_ids.contains(&id))
    })
}

/// Whether an unwrapped NIP-59 `Kind::Reaction` (`7`) or `Kind::Comment` (`1111`)
/// rumor is a Close Friends engagement — admitted when `has_close_friends_audience`
/// holds **OR** an `e`/`E` tag matches a known local Close Friends post/story ID.
pub fn is_close_friends_engagement_for(
    rumor: &UnsignedEvent,
    known_cf_ids: &HashSet<EventId>,
) -> bool {
    is_private_media_reaction_rumor_for(rumor, known_cf_ids)
        || is_private_media_comment_rumor_for(rumor, known_cf_ids)
}

/// Whether an unwrapped rumor is a NIP-59 story view receipt (`kind 1417`).
pub fn is_story_view_receipt_rumor(rumor: &UnsignedEvent) -> bool {
    rumor.kind.as_u16() == KIND_STORY_VIEW_RECEIPT
}

/// Build an encrypted `["imeta", ...]` tag for a Close Friends photo or story.
pub fn build_encrypted_imeta_tag(input: &EncryptedImetaBuild<'_>) -> Tag {
    let mut fields: Vec<String> = vec![
        format!("url {}", input.url),
        format!("m {}", input.mime),
        format!("x {}", input.encrypted.ciphertext_sha256_hex),
        format!("ox {}", input.encrypted.plaintext_sha256_hex),
        format!("size {}", input.encrypted.size),
    ];
    if let Some((w, h)) = input.dim
        && w > 0
        && h > 0
    {
        fields.push(format!("dim {w}x{h}"));
    }
    if let Some(bh) = input.blurhash.map(str::trim).filter(|s| !s.is_empty()) {
        fields.push(format!("blurhash {bh}"));
    }
    if let Some(th) = input.thumbhash.map(str::trim).filter(|s| !s.is_empty()) {
        fields.push(format!("thumbhash {th}"));
    }
    if let Some(alt) = input.alt.map(str::trim).filter(|s| !s.is_empty()) {
        fields.push(format!("alt {alt}"));
    }
    fields.push("encryption-algorithm aes-gcm".to_string());
    fields.push(format!("decryption-key {}", input.encrypted.decryption_key_hex));
    fields.push(format!(
        "decryption-nonce {}",
        input.encrypted.decryption_nonce_hex
    ));
    if let Some(ref preview) = input.preview {
        fields.push(format!("image {}", preview.url));
        fields.push(format!("image-x {}", preview.encrypted.ciphertext_sha256_hex));
        fields.push(format!(
            "image-ox {}",
            preview.encrypted.plaintext_sha256_hex
        ));
        fields.push(format!(
            "image-decryption-key {}",
            preview.encrypted.decryption_key_hex
        ));
        fields.push(format!(
            "image-decryption-nonce {}",
            preview.encrypted.decryption_nonce_hex
        ));
    }
    Tag::custom("imeta", fields)
}

/// Parse an encrypted `imeta` tag. Fail-closed: rejects tags missing a public
/// HTTPS URL, unsupported/scriptable MIME types, or invalid AES-256-GCM params.
pub fn parse_encrypted_imeta_tag(tag: &Tag) -> Option<EncryptedImeta> {
    if tag.kind() != "imeta" {
        return None;
    }
    let mut url: Option<String> = None;
    let mut mime: Option<String> = None;
    let mut alg: Option<String> = None;
    let mut key: Option<String> = None;
    let mut nonce: Option<String> = None;
    let mut x: Option<String> = None;
    let mut ox: Option<String> = None;
    let mut size: Option<u64> = None;
    let mut dim: Option<(u32, u32)> = None;
    let mut blurhash: Option<String> = None;
    let mut thumbhash: Option<String> = None;
    let mut alt: Option<String> = None;
    let mut fallbacks: Vec<String> = Vec::new();
    let mut preview_url: Option<String> = None;
    let mut preview_key: Option<String> = None;
    let mut preview_nonce: Option<String> = None;
    let mut preview_x: Option<String> = None;
    let mut preview_ox: Option<String> = None;

    for (k, raw_v) in imeta_fields(tag) {
        let v = raw_v.trim();
        if v.is_empty() {
            continue;
        }
        match k {
            "url" => url = Some(v.to_string()),
            "m" => mime = Some(v.to_string()),
            "encryption-algorithm" => alg = Some(v.to_string()),
            "decryption-key" => key = Some(v.to_ascii_lowercase()),
            "decryption-nonce" => nonce = Some(v.to_ascii_lowercase()),
            "x" => x = Some(v.to_ascii_lowercase()),
            "ox" => ox = Some(v.to_ascii_lowercase()),
            "size" => size = v.parse::<u64>().ok(),
            "dim" => {
                dim = parse_dimensions(v).and_then(|(w, h)| {
                    let w32 = u32::try_from(w).ok().filter(|&n| n > 0)?;
                    let h32 = u32::try_from(h).ok().filter(|&n| n > 0)?;
                    Some((w32, h32))
                });
            }
            "blurhash" => blurhash = Some(v.to_string()),
            "thumbhash" => thumbhash = Some(v.to_string()),
            "alt" => alt = Some(v.to_string()),
            "fallback" => {
                if is_public_media_url(v) && !fallbacks.iter().any(|existing| existing == v) {
                    fallbacks.push(v.to_string());
                }
            }
            "image" => preview_url = Some(v.to_string()),
            "image-decryption-key" => preview_key = Some(v.to_ascii_lowercase()),
            "image-decryption-nonce" => preview_nonce = Some(v.to_ascii_lowercase()),
            "image-x" => preview_x = Some(v.to_ascii_lowercase()),
            "image-ox" => preview_ox = Some(v.to_ascii_lowercase()),
            _ => {}
        }
    }

    let url = url.filter(|u| is_public_media_url(u))?;
    let safe_mime = sanitize_encrypted_media_mime(mime.as_deref())?.to_string();
    let encryption = MediaEncryption {
        algorithm: alg?,
        key_hex: key?,
        nonce_hex: nonce?,
    };
    if !encryption.is_valid() {
        return None;
    }

    let (valid_preview_url, valid_preview_enc) = match (preview_url, preview_key, preview_nonce) {
        (Some(pu), Some(pk), Some(pn)) if is_public_media_url(&pu) => {
            let pe = MediaEncryption {
                algorithm: "aes-gcm".to_string(),
                key_hex: pk,
                nonce_hex: pn,
            };
            if pe.is_valid() {
                (Some(pu), Some(pe))
            } else {
                (None, None)
            }
        }
        _ => (None, None),
    };

    Some(EncryptedImeta {
        url,
        mime: safe_mime,
        encryption,
        ciphertext_sha256: x,
        plaintext_sha256: ox,
        size,
        dim,
        blurhash,
        thumbhash,
        alt,
        fallbacks,
        preview_url: valid_preview_url,
        preview_encryption: valid_preview_enc,
        preview_ciphertext_sha256: preview_x,
        preview_plaintext_sha256: preview_ox,
    })
}

/// Parameters for building a Close Friends photo rumor (`kind 20`).
#[derive(Clone, Debug)]
pub struct CloseFriendsPhotoRumorParams {
    pub author: PublicKey,
    pub created_at: Timestamp,
    pub caption: String,
    pub title: Option<String>,
    pub imeta_tags: Vec<Tag>,
    pub recipients: Vec<PublicKey>,
    pub hashtags: Vec<String>,
    pub location: Option<String>,
    pub geohash: Option<String>,
    pub content_warning: Option<String>,
}

/// Build an unsigned `kind 20` Close Friends photo rumor with deterministic ID computed.
///
/// Peer recipient `p` tags are intentionally omitted from the shared wire rumor
/// so recipients cannot enumerate the author's private Close Friends list.
pub fn build_close_friends_photo_rumor(params: CloseFriendsPhotoRumorParams) -> UnsignedEvent {
    let mut tags: Vec<Tag> = Vec::new();
    tags.push(Tag::custom(AUDIENCE_TAG, [CLOSE_FRIENDS_AUDIENCE]));
    if let Some(title) = params.title.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("title", [title]));
    }
    tags.extend(params.imeta_tags);
    let _ = &params.recipients;
    let mut seen_t = HashSet::new();
    for hashtag in params.hashtags {
        let clean = hashtag.trim().trim_start_matches('#').to_ascii_lowercase();
        if !clean.is_empty() && seen_t.insert(clean.clone()) {
            tags.push(Tag::hashtag(clean));
        }
    }
    if let Some(loc) = params.location.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("location", [loc]));
    }
    if let Some(g) = params.geohash.map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty())
    {
        tags.push(Tag::custom("g", [g]));
    }
    if let Some(cw) = params.content_warning {
        let trimmed = cw.trim();
        if trimmed.is_empty() {
            tags.push(Tag::custom("content-warning", Vec::<String>::new()));
        } else {
            tags.push(Tag::custom("content-warning", [trimmed.to_string()]));
        }
    }

    let mut rumor = UnsignedEvent::new(
        params.author,
        params.created_at,
        Kind::Custom(KIND_PICTURE),
        tags,
        params.caption,
    );
    rumor.ensure_id();
    rumor
}

/// Parameters for building a Close Friends story rumor (`kind 20` or `kind 22`).
#[derive(Clone, Debug)]
pub struct CloseFriendsStoryRumorParams {
    pub author: PublicKey,
    pub created_at: Timestamp,
    pub expires_at: Timestamp,
    pub is_video: bool,
    pub caption: String,
    pub imeta_tag: Tag,
    pub overlays: Vec<StoryText>,
    pub recipients: Vec<PublicKey>,
    pub hashtags: Vec<String>,
    pub content_warning: Option<String>,
}

/// Build an unsigned Close Friends story rumor (`kind 20`/`22`) with deterministic ID.
///
/// Peer recipient `p` tags are intentionally omitted from the shared wire rumor
/// so recipients cannot enumerate the author's private Close Friends list.
pub fn build_close_friends_story_rumor(params: CloseFriendsStoryRumorParams) -> UnsignedEvent {
    let mut tags: Vec<Tag> = Vec::new();
    tags.push(Tag::custom(AUDIENCE_TAG, [CLOSE_FRIENDS_AUDIENCE]));
    tags.extend(stories::label_tags());
    tags.push(Tag::expiration(params.expires_at));
    tags.push(params.imeta_tag);

    let _ = &params.recipients;
    for overlay in params.overlays.iter().take(STORY_TEXT_MAX_COUNT) {
        if !StoryText::clean_text(&overlay.text).is_empty() {
            tags.push(overlay.to_tag());
        }
    }
    let mut seen_t = HashSet::new();
    for hashtag in params.hashtags {
        let clean = hashtag.trim().trim_start_matches('#').to_ascii_lowercase();
        if !clean.is_empty() && seen_t.insert(clean.clone()) {
            tags.push(Tag::hashtag(clean));
        }
    }
    if let Some(cw) = params.content_warning {
        let trimmed = cw.trim();
        if trimmed.is_empty() {
            tags.push(Tag::custom("content-warning", Vec::<String>::new()));
        } else {
            tags.push(Tag::custom("content-warning", [trimmed.to_string()]));
        }
    }

    let mut rumor = UnsignedEvent::new(
        params.author,
        params.created_at,
        stories::story_kind(params.is_video),
        tags,
        params.caption,
    );
    rumor.ensure_id();
    rumor
}

/// Build a private reaction rumor (`kind 7`) targeting a Close Friends photo or story.
pub fn build_private_reaction_rumor(
    author: PublicKey,
    created_at: Timestamp,
    target_id: EventId,
    target_author: PublicKey,
    target_kind: u16,
    emoji: &str,
) -> UnsignedEvent {
    let content = if emoji.trim().is_empty() {
        "+".to_string()
    } else {
        emoji.trim().to_string()
    };
    let tags = vec![
        Tag::custom(AUDIENCE_TAG, [CLOSE_FRIENDS_AUDIENCE]),
        Tag::event(target_id),
        Tag::public_key(target_author),
        Tag::custom("k", [target_kind.to_string()]),
    ];
    let mut rumor = UnsignedEvent::new(author, created_at, Kind::Reaction, tags, content);
    rumor.ensure_id();
    rumor
}

/// Build a private NIP-22 comment rumor (`kind 1111`) targeting a Close Friends photo or story.
pub fn build_private_comment_rumor(
    author: PublicKey,
    created_at: Timestamp,
    root_id: EventId,
    root_author: PublicKey,
    root_kind: u16,
    content: &str,
) -> UnsignedEvent {
    let tags = vec![
        Tag::custom(AUDIENCE_TAG, [CLOSE_FRIENDS_AUDIENCE]),
        Tag::custom("E", [root_id.to_hex(), String::new(), root_author.to_hex()]),
        Tag::custom("K", [root_kind.to_string()]),
        Tag::custom("P", [root_author.to_hex()]),
        Tag::custom("e", [root_id.to_hex(), String::new(), root_author.to_hex()]),
        Tag::custom("k", [root_kind.to_string()]),
        Tag::custom("p", [root_author.to_hex()]),
    ];
    let mut rumor = UnsignedEvent::new(
        author,
        created_at,
        Kind::Comment,
        tags,
        content.trim().to_string(),
    );
    rumor.ensure_id();
    rumor
}

/// Extract the root target event ID referenced by a private reaction (`kind 7`)
/// or private NIP-22 comment (`kind 1111`) rumor.
pub fn private_interaction_target_id(rumor: &UnsignedEvent) -> Option<String> {
    if let Some(hex) = first_tag_value(&rumor.tags, "E")
        && EventId::from_hex(&hex).is_ok()
    {
        return Some(hex.to_ascii_lowercase());
    }
    first_tag_value(&rumor.tags, "e")
        .filter(|hex| EventId::from_hex(hex).is_ok())
        .map(|hex| hex.to_ascii_lowercase())
}

/// Extract the target Close Friends event ID referenced by a private reaction
/// or comment rumor, preferring any `E`/`e` tag matching `known_cf_ids` before
/// falling back to [`private_interaction_target_id`].
pub fn private_interaction_target_id_for(
    rumor: &UnsignedEvent,
    known_cf_ids: &HashSet<EventId>,
) -> Option<String> {
    for tag_name in ["E", "e"] {
        for tag in rumor.tags.iter().filter(|t| t.kind() == tag_name) {
            if let Some(hex) = tag.content()
                && let Ok(id) = EventId::from_hex(hex)
                && known_cf_ids.contains(&id)
            {
                return Some(id.to_hex());
            }
        }
    }
    private_interaction_target_id(rumor)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nips::nip17_media::{decrypt_nip17_file, encrypt_nip17_file};
    use nostr::prelude::Keys;

    #[test]
    fn close_friends_list_round_trips_dedups_validates_and_caps() {
        let mut pks: Vec<String> = (0..MAX_CLOSE_FRIENDS + 10)
            .map(|_| Keys::generate().public_key().to_hex())
            .collect();
        // Inject uppercase duplicate and invalid entries
        pks.insert(0, pks[0].to_ascii_uppercase());
        pks.insert(0, "not-a-pubkey".to_string());
        pks.insert(0, "ab".repeat(31)); // 62 chars

        let encoded = encode_close_friends_list(&pks);
        let decoded = decode_close_friends_list(&encoded);
        assert_eq!(decoded.len(), MAX_CLOSE_FRIENDS);
        assert!(decoded.iter().all(|p| p.len() == 64 && p == &p.to_ascii_lowercase()));

        // Non-p tags and invalid JSON are ignored cleanly
        let raw = format!(
            r#"[["e","{}"],["p","INVALID"],["p","{}"]]"#,
            "aa".repeat(32),
            "BB".repeat(32)
        );
        assert_eq!(decode_close_friends_list(&raw), vec!["bb".repeat(32)]);
        assert!(decode_close_friends_list("not json").is_empty());
    }

    #[test]
    fn encrypted_imeta_tag_round_trips_and_decrypts() {
        let plaintext = b"private family picnic jpeg bytes";
        let enc = encrypt_nip17_file(plaintext).expect("encrypts");
        let preview_enc = encrypt_nip17_file(b"preview bytes").expect("encrypts preview");

        let tag = build_encrypted_imeta_tag(&EncryptedImetaBuild {
            url: "https://blossom.example/blob123",
            mime: "image/jpeg",
            encrypted: &enc,
            dim: Some((1200, 1500)),
            blurhash: Some("LEHV6nWB2yk8pyo0adR*.7kCMdnj"),
            thumbhash: Some("1QcSHQRnh493V4dIh4eXh1h4kJUI"),
            alt: Some("Picnic in the park"),
            preview: Some(EncryptedPreviewBuild {
                url: "https://blossom.example/preview456",
                encrypted: &preview_enc,
            }),
        });

        let parsed = parse_encrypted_imeta_tag(&tag).expect("parses encrypted imeta");
        assert_eq!(parsed.url, "https://blossom.example/blob123");
        assert_eq!(parsed.mime, "image/jpeg");
        assert_eq!(parsed.dim, Some((1200, 1500)));
        assert_eq!(parsed.alt.as_deref(), Some("Picnic in the park"));
        assert_eq!(
            parsed.preview_url.as_deref(),
            Some("https://blossom.example/preview456")
        );
        assert!(parsed.preview_encryption.is_some());

        let attachment = parsed.encryption.to_nip17_attachment(
            &parsed.url,
            &parsed.mime,
            parsed.ciphertext_sha256.clone(),
            parsed.plaintext_sha256.clone(),
        );
        let decrypted = decrypt_nip17_file(&enc.ciphertext, &attachment).expect("decrypts");
        assert_eq!(decrypted, plaintext);
    }

    #[test]
    fn encrypted_imeta_rejects_svg_http_private_hosts_and_bad_keys() {
        let enc = encrypt_nip17_file(b"x").unwrap();

        let svg_tag = build_encrypted_imeta_tag(&EncryptedImetaBuild {
            url: "https://blossom.example/a",
            mime: "image/svg+xml",
            encrypted: &enc,
            dim: None,
            blurhash: None,
            thumbhash: None,
            alt: None,
            preview: None,
        });
        assert!(parse_encrypted_imeta_tag(&svg_tag).is_none());

        let private_host_tag = build_encrypted_imeta_tag(&EncryptedImetaBuild {
            url: "https://127.0.0.1/a",
            mime: "image/jpeg",
            encrypted: &enc,
            dim: None,
            blurhash: None,
            thumbhash: None,
            alt: None,
            preview: None,
        });
        assert!(parse_encrypted_imeta_tag(&private_host_tag).is_none());

        let short_key_tag = Tag::custom(
            "imeta",
            vec![
                "url https://blossom.example/a",
                "m image/jpeg",
                "encryption-algorithm aes-gcm",
                "decryption-key deadbeef",
                "decryption-nonce 00112233445566778899aabb",
            ],
        );
        assert!(parse_encrypted_imeta_tag(&short_key_tag).is_none());
    }

    #[test]
    fn rumor_classifiers_distinguish_photos_stories_reactions_comments_and_dms() {
        let alice = Keys::generate().public_key();
        let bob = Keys::generate().public_key();
        let ts = Timestamp::from_secs(1_700_000_000);
        let enc = encrypt_nip17_file(b"img").unwrap();
        let imeta = build_encrypted_imeta_tag(&EncryptedImetaBuild {
            url: "https://blossom.example/blob",
            mime: "image/jpeg",
            encrypted: &enc,
            dim: Some((800, 800)),
            blurhash: None,
            thumbhash: None,
            alt: None,
            preview: None,
        });

        let photo = build_close_friends_photo_rumor(CloseFriendsPhotoRumorParams {
            author: alice,
            created_at: ts,
            caption: "Weekend hike".to_string(),
            title: None,
            imeta_tags: vec![imeta.clone()],
            recipients: vec![bob],
            hashtags: vec!["hike".to_string()],
            location: Some("Alps".to_string()),
            geohash: Some("u0m70".to_string()),
            content_warning: None,
        });
        assert!(photo.id.is_some());
        assert!(is_close_friends_post_rumor(&photo));
        assert!(!is_close_friends_story_rumor(&photo));
        assert!(!is_private_media_reaction_rumor(&photo));
        // Close Friends photo rumors must not leak peer pubkeys in `p` tags.
        assert!(!photo.tags.iter().any(|t| t.kind() == "p"));

        let story = build_close_friends_story_rumor(CloseFriendsStoryRumorParams {
            author: alice,
            created_at: ts,
            expires_at: Timestamp::from_secs(1_700_086_400),
            is_video: false,
            caption: String::new(),
            imeta_tag: imeta,
            overlays: vec![],
            recipients: vec![bob],
            hashtags: vec![],
            content_warning: None,
        });
        assert!(is_close_friends_post_rumor(&story));
        assert!(is_close_friends_story_rumor(&story));
        assert!(!story.tags.iter().any(|t| t.kind() == "p"));

        let photo_id = photo.id.unwrap();
        let reaction = build_private_reaction_rumor(bob, ts, photo_id, alice, KIND_PICTURE, "❤️");
        assert!(is_private_media_reaction_rumor(&reaction));
        assert_eq!(
            private_interaction_target_id(&reaction).as_deref(),
            Some(photo_id.to_hex().as_str())
        );

        let comment = build_private_comment_rumor(bob, ts, photo_id, alice, KIND_PICTURE, "Great shot!");
        assert!(is_private_media_comment_rumor(&comment));
        assert_eq!(
            private_interaction_target_id(&comment).as_deref(),
            Some(photo_id.to_hex().as_str())
        );

        // Reactions/comments without `audience=close-friends` are rejected even with `k=20`/`K=20`.
        let dm_reaction = UnsignedEvent::new(
            bob,
            ts,
            Kind::Reaction,
            vec![
                Tag::event(photo_id),
                Tag::public_key(alice),
                Tag::custom("k", ["20"]),
            ],
            "👍",
        );
        assert!(!is_private_media_reaction_rumor(&dm_reaction));

        let non_cf_comment = UnsignedEvent::new(
            bob,
            ts,
            Kind::Comment,
            vec![
                Tag::custom("E", [photo_id.to_hex()]),
                Tag::custom("K", ["20"]),
            ],
            "hi",
        );
        assert!(!is_private_media_comment_rumor(&non_cf_comment));

        // When `known_cf_ids` contains the target post/story ID, reactions and
        // comments without `audience=close-friends` ARE admitted cleanly.
        let mut known_cf_ids = HashSet::new();
        known_cf_ids.insert(photo_id);
        let story_id = story.id.unwrap();
        known_cf_ids.insert(story_id);

        assert!(is_close_friends_engagement_for(&dm_reaction, &known_cf_ids));
        assert!(is_private_media_reaction_rumor_for(
            &dm_reaction,
            &known_cf_ids
        ));
        assert!(is_close_friends_engagement_for(
            &non_cf_comment,
            &known_cf_ids
        ));
        assert!(is_private_media_comment_rumor_for(
            &non_cf_comment,
            &known_cf_ids
        ));

        // A lowercase `e`-only comment targeting a known Close Friends story is also admitted.
        let reply_to_story = UnsignedEvent::new(
            bob,
            ts,
            Kind::Comment,
            vec![Tag::event(story_id)],
            "Love this story!",
        );
        assert!(is_close_friends_engagement_for(
            &reply_to_story,
            &known_cf_ids
        ));
        assert_eq!(
            private_interaction_target_id_for(&reply_to_story, &known_cf_ids).as_deref(),
            Some(story_id.to_hex().as_str())
        );

        // Reactions/comments targeting an UNKNOWN event ID without `audience=close-friends`
        // stay rejected so normal DM interactions are never misrouted.
        let unknown_id = EventId::from_slice(&[0x99u8; 32]).unwrap();
        let unrelated_dm_reaction = UnsignedEvent::new(
            bob,
            ts,
            Kind::Reaction,
            vec![Tag::event(unknown_id)],
            "👍",
        );
        assert!(!is_close_friends_engagement_for(
            &unrelated_dm_reaction,
            &known_cf_ids
        ));

        // Non-engagement rumors (e.g. kind 14 DM) targeting a known CF ID are never admitted.
        let dm_message = UnsignedEvent::new(
            bob,
            ts,
            Kind::PrivateDirectMessage,
            vec![Tag::event(photo_id)],
            "hello",
        );
        assert!(!is_close_friends_engagement_for(&dm_message, &known_cf_ids));

        // Strict 12-byte AES-GCM nonce check accepts 24-hex nonces and rejects 32-hex legacy nonces.
        let strict_enc = MediaEncryption {
            algorithm: "aes-gcm".to_string(),
            key_hex: "aa".repeat(32),
            nonce_hex: "bb".repeat(12),
        };
        assert!(strict_enc.is_valid());
        assert!(strict_enc.has_strict_12byte_nonce());

        let legacy_16_enc = MediaEncryption {
            algorithm: "aes-gcm".to_string(),
            key_hex: "aa".repeat(32),
            nonce_hex: "bb".repeat(16),
        };
        assert!(legacy_16_enc.is_valid());
        assert!(!legacy_16_enc.has_strict_12byte_nonce());
    }
}
