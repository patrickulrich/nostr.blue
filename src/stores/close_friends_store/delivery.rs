//! E2E-encrypted Close Friends media upload and NIP-59 gift-wrap delivery.
//!
//! Fail-closed privacy pipeline:
//! 1. Strip EXIF/XMP/IPTC/MP4 identifying metadata (`strip_media_metadata`).
//! 2. Compute `dim` / `blurhash` / `thumbhash` locally from stripped plaintext.
//! 3. Encrypt with fresh random AES-256-GCM key + 12-byte nonce (`encrypt_nip17_file`).
//! 4. Upload ciphertext with an ephemeral throw-away Blossom keypair
//!    (`blossom_store::upload_encrypted_blob_ephemeral`). Never falls back to plaintext.
//! 5. Construct unsigned rumor (`kind 20` photo, `kind 20`/`22` story, `kind 7` reaction,
//!    or `kind 1111` NIP-22 comment).
//! 6. Gift-wrap per recipient + self-copy via `signer::gift_wrap` and enqueue
//!    strictly to each recipient's `kind 10050` inbox (or NIP-65 read fallback) relays.

use std::collections::HashMap;

use dioxus::prelude::ReadableExt;
use nostr::event::EventId;
use nostr::key::PublicKey;
use nostr::types::Timestamp;
use nostrblue_protocol::close_friends::{
    build_close_friends_photo_rumor, build_close_friends_story_rumor, build_encrypted_imeta_tag,
    build_private_comment_rumor, build_private_reaction_rumor, sanitize_encrypted_media_mime,
    CloseFriendsPhotoRumorParams, CloseFriendsStoryRumorParams, EncryptedImetaBuild,
    EncryptedPreviewBuild,
};
use nostrblue_protocol::event::parse_dimensions;
use nostrblue_protocol::media_strip::strip_media_metadata_strict;
use nostrblue_protocol::nip17_media::encrypt_nip17_file;
use nostrblue_protocol::nip68::{PhotoPost, KIND_PICTURE};
use nostrblue_protocol::stories::{StoryText, STORY_WINDOW_SECS};

use super::{
    ingest_private_story_rumor, ingest_unwrapped_interaction, CloseFriendsSyncState,
    CLOSE_FRIENDS_MEMBERS, CLOSE_FRIENDS_POSTS, CLOSE_FRIENDS_REVISION, CLOSE_FRIENDS_SYNC_STATE,
};
use crate::stores::entity_store::EntityStoreExt;
use crate::stores::media::blossom_store;
use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::dms::{
    own_inbox_or_write_relay_urls, recipient_inbox_or_read_relays, relay_urls,
};
use crate::stores::{auth_store, nostr_client, publish_queue, signer};

/// Raw media input ready for metadata stripping, AES-256-GCM encryption, and
/// ephemeral Blossom upload.
#[derive(Clone, Debug)]
pub struct CloseFriendsMediaPayload {
    pub bytes: Vec<u8>,
    pub mime_type: String,
    pub alt: Option<String>,
    /// Optional JPEG/WebP cover frame bytes for video stories.
    pub preview_bytes: Option<Vec<u8>>,
    pub dim_hint: Option<(u32, u32)>,
}

/// Phase reported during Close Friends encryption and fan-out delivery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeliveryPhase {
    StrippingAndEncrypting,
    UploadingBlobs,
    WrappingAndSending,
    Done,
}

/// Live progress update emitted to composer UIs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliveryProgress {
    pub phase: DeliveryPhase,
    pub done: usize,
    pub total: usize,
}

/// Result of publishing a Close Friends photo or story.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliveryReport {
    pub rumor_id: String,
    pub delivered: usize,
    pub skipped_unreachable: Vec<String>,
    pub failed: Vec<(String, String)>,
}

/// Parameters for publishing a Close Friends photo moment (`kind 20`).
#[derive(Clone, Debug)]
pub struct PublishCloseFriendsPhotoParams {
    pub title: Option<String>,
    pub caption: String,
    pub media: Vec<CloseFriendsMediaPayload>,
    pub hashtags: Vec<String>,
    pub location: Option<String>,
    pub geohash: Option<String>,
    pub content_warning: Option<String>,
}

/// Parameters for publishing a Close Friends story (`kind 20`/`22`).
#[derive(Clone, Debug)]
pub struct PublishCloseFriendsStoryParams {
    pub caption: String,
    pub media: CloseFriendsMediaPayload,
    pub is_video: bool,
    pub overlays: Vec<StoryText>,
    pub hashtags: Vec<String>,
    pub content_warning: Option<String>,
}

/// Enforce strict 12-byte (96-bit / 24-hex-char) AES-GCM nonces on all outgoing
/// Close Friends media encryptions (NIST SP 800-38D standard).
fn verify_strict_12byte_nonce(nonce_hex: &str) -> Result<(), String> {
    if nonce_hex.len() == 24 && nonce_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(format!(
            "Close Friends media encryption requires a 12-byte (24 hex char) AES-GCM nonce, got {} chars",
            nonce_hex.len()
        ))
    }
}

async fn encrypt_and_upload_media(
    payload: &CloseFriendsMediaPayload,
) -> Result<nostr::event::Tag, String> {
    let safe_mime = sanitize_encrypted_media_mime(Some(&payload.mime_type)).ok_or_else(|| {
        format!(
            "Unsupported media type '{}' for encrypted Close Friends upload",
            payload.mime_type
        )
    })?;
    if payload.bytes.is_empty() {
        return Err("Media file is empty".to_string());
    }

    // 1. Strip identifying EXIF/XMP/IPTC/MP4 metadata locally (fail-closed).
    let stripped = strip_media_metadata_strict(&payload.bytes, safe_mime, false)?;

    // 2. Compute dim / blurhash / thumbhash from stripped plaintext before encryption.
    let (dim_str, blurhash, thumbhash) =
        blossom_store::extract_image_placeholder_meta(&stripped, safe_mime).await;
    let dim = dim_str
        .as_deref()
        .and_then(parse_dimensions)
        .and_then(|(w, h)| u32::try_from(w).ok().zip(u32::try_from(h).ok()))
        .or(payload.dim_hint);

    // 3. Encrypt with fresh AES-256-GCM key + strict 12-byte nonce.
    let encrypted = encrypt_nip17_file(&stripped)?;
    verify_strict_12byte_nonce(&encrypted.decryption_nonce_hex)?;

    // 4. Upload ciphertext with ephemeral throw-away Blossom auth (fail-closed).
    let blob_url =
        blossom_store::upload_encrypted_blob_ephemeral(encrypted.ciphertext.clone(), None).await?;

    // Optional encrypted cover frame for video stories (magic-byte dispatch handles JPEG/PNG/WebP).
    let preview_uploaded = if let Some(ref preview_raw) = payload.preview_bytes {
        let preview_stripped =
            strip_media_metadata_strict(preview_raw, "application/octet-stream", false)?;
        let preview_enc = encrypt_nip17_file(&preview_stripped)?;
        verify_strict_12byte_nonce(&preview_enc.decryption_nonce_hex)?;
        let preview_url =
            blossom_store::upload_encrypted_blob_ephemeral(preview_enc.ciphertext.clone(), None)
                .await?;
        Some((preview_url, preview_enc))
    } else {
        None
    };

    let tag = build_encrypted_imeta_tag(&EncryptedImetaBuild {
        url: &blob_url,
        mime: safe_mime,
        encrypted: &encrypted,
        dim,
        blurhash: blurhash.as_deref(),
        thumbhash: thumbhash.as_deref(),
        alt: payload.alt.as_deref(),
        preview: preview_uploaded
            .as_ref()
            .map(|(url, enc)| EncryptedPreviewBuild { url, encrypted: enc }),
    });
    Ok(tag)
}

async fn resolve_members_and_context() -> Result<
    (
        std::sync::Arc<nostr_sdk::client::Client>,
        PublicKey,
        Vec<PublicKey>,
    ),
    String,
> {
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("Sign in with a signer to share with Close Friends".to_string());
    }
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let our_hex = auth_store::get_pubkey().ok_or("Not signed in")?;
    let our_pk = PublicKey::parse(&our_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;

    if !matches!(*CLOSE_FRIENDS_SYNC_STATE.peek(), CloseFriendsSyncState::Ready) {
        let _ = super::list::ensure_close_friends_loaded().await;
    }

    let member_hexes = CLOSE_FRIENDS_MEMBERS.peek().clone();
    let recipients: Vec<PublicKey> = member_hexes
        .iter()
        .filter_map(|hex| PublicKey::parse(hex).ok())
        .filter(|pk| *pk != our_pk)
        .collect();
    if recipients.is_empty() {
        return Err("Add at least one person to Close Friends first".to_string());
    }
    Ok((client, our_pk, recipients))
}

async fn deliver_rumor_to_recipients<F>(
    client: &nostr_sdk::client::Client,
    our_pk: PublicKey,
    recipients: &[PublicKey],
    rumor: &nostr::event::UnsignedEvent,
    mut on_progress: F,
) -> Result<DeliveryReport, String>
where
    F: FnMut(DeliveryProgress),
{
    let active_signer = signer::get_signer().ok_or("No signer available")?;
    let nostr_signer = active_signer.as_nostr_signer();
    let rumor_id = rumor.id.unwrap_or_else(|| rumor.compute_id()).to_hex();

    let total = recipients.len() + 1; // +1 for self-copy
    let mut done = 0usize;
    let mut delivered = 0usize;
    let mut skipped_unreachable = Vec::new();
    let mut failed = Vec::new();

    on_progress(DeliveryProgress {
        phase: DeliveryPhase::WrappingAndSending,
        done: 0,
        total,
    });

    // `signer::gift_wrap` automatically propagates `["expiration", "<ts>"]` from
    // expiring Close Friends story rumors onto each outer `kind:1059` wrap
    // (with privacy-preserving jitter/bucketing) so relays prune ephemeral wraps.
    for &recipient_pk in recipients {
        let target_relays = recipient_inbox_or_read_relays(client, recipient_pk).await;
        if target_relays.is_empty() {
            skipped_unreachable.push(recipient_pk.to_hex());
            done += 1;
            on_progress(DeliveryProgress {
                phase: DeliveryPhase::WrappingAndSending,
                done,
                total,
            });
            continue;
        }
        match signer::gift_wrap(&*nostr_signer, recipient_pk, rumor.clone()).await {
            Ok(wrap) => {
                let urls = relay_urls(&target_relays);
                match publish_queue::enqueue_targeted(
                    wrap,
                    QueueEventType::DirectMessage,
                    urls,
                    HashMap::new(),
                )
                .await
                {
                    Ok(_) => delivered += 1,
                    Err(e) => failed.push((recipient_pk.to_hex(), e)),
                }
            }
            Err(e) => failed.push((recipient_pk.to_hex(), e)),
        }
        done += 1;
        on_progress(DeliveryProgress {
            phase: DeliveryPhase::WrappingAndSending,
            done,
            total,
        });
    }

    // Self-copy to our own inbox/write relays so our other devices stay in sync.
    let self_relays = own_inbox_or_write_relay_urls(client).await;
    if !self_relays.is_empty()
        && let Ok(self_wrap) = signer::gift_wrap(&*nostr_signer, our_pk, rumor.clone()).await
    {
        let _ = publish_queue::enqueue_targeted(
            self_wrap,
            QueueEventType::DirectMessage,
            self_relays,
            HashMap::new(),
        )
        .await;
    }

    on_progress(DeliveryProgress {
        phase: DeliveryPhase::Done,
        done: total,
        total,
    });

    Ok(DeliveryReport {
        rumor_id,
        delivered,
        skipped_unreachable,
        failed,
    })
}

/// Encrypt, upload (ephemerally), optimistically ingest, and NIP-59 deliver a
/// Close Friends photo moment (`kind 20`).
pub async fn publish_close_friends_photo<F>(
    params: PublishCloseFriendsPhotoParams,
    mut on_progress: F,
) -> Result<DeliveryReport, String>
where
    F: FnMut(DeliveryProgress),
{
    if params.media.is_empty() {
        return Err("Select at least one photo".to_string());
    }
    let (client, our_pk, recipients) = resolve_members_and_context().await?;

    let media_total = params.media.len();
    on_progress(DeliveryProgress {
        phase: DeliveryPhase::StrippingAndEncrypting,
        done: 0,
        total: media_total,
    });

    let mut imeta_tags = Vec::with_capacity(media_total);
    for (idx, item) in params.media.iter().enumerate() {
        on_progress(DeliveryProgress {
            phase: DeliveryPhase::UploadingBlobs,
            done: idx,
            total: media_total,
        });
        let tag = encrypt_and_upload_media(item).await?;
        imeta_tags.push(tag);
        on_progress(DeliveryProgress {
            phase: DeliveryPhase::UploadingBlobs,
            done: idx + 1,
            total: media_total,
        });
    }

    let now = Timestamp::from_secs(crate::platform::timestamp::now_secs());
    let rumor = build_close_friends_photo_rumor(CloseFriendsPhotoRumorParams {
        author: our_pk,
        created_at: now,
        caption: params.caption,
        title: params.title,
        imeta_tags,
        recipients: recipients.clone(),
        hashtags: params.hashtags,
        location: params.location,
        geohash: params.geohash,
        content_warning: params.content_warning,
    });

    // Optimistic local ingest so the author sees their own private moment immediately.
    if let Some(post) = PhotoPost::parse_private(&rumor, our_pk) {
        CLOSE_FRIENDS_POSTS
            .resolve()
            .insert_entry(post.id.clone(), post);
        CLOSE_FRIENDS_REVISION.with_mut(|r| *r = r.wrapping_add(1));
    }

    deliver_rumor_to_recipients(&client, our_pk, &recipients, &rumor, on_progress).await
}

/// Encrypt, upload (ephemerally), optimistically ingest, and NIP-59 deliver a
/// Close Friends 24-hour story (`kind 20`/`22`).
pub async fn publish_close_friends_story<F>(
    params: PublishCloseFriendsStoryParams,
    mut on_progress: F,
) -> Result<DeliveryReport, String>
where
    F: FnMut(DeliveryProgress),
{
    let (client, our_pk, recipients) = resolve_members_and_context().await?;

    on_progress(DeliveryProgress {
        phase: DeliveryPhase::UploadingBlobs,
        done: 0,
        total: 1,
    });
    let imeta_tag = encrypt_and_upload_media(&params.media).await?;
    on_progress(DeliveryProgress {
        phase: DeliveryPhase::UploadingBlobs,
        done: 1,
        total: 1,
    });

    let now_secs = crate::platform::timestamp::now_secs();
    let rumor = build_close_friends_story_rumor(CloseFriendsStoryRumorParams {
        author: our_pk,
        created_at: Timestamp::from_secs(now_secs),
        expires_at: Timestamp::from_secs(now_secs.saturating_add(STORY_WINDOW_SECS)),
        is_video: params.is_video,
        caption: params.caption,
        imeta_tag,
        overlays: params.overlays,
        recipients: recipients.clone(),
        hashtags: params.hashtags,
        content_warning: params.content_warning,
    });

    // Optimistic local ingest so our own Close Friends story shows in the rail immediately.
    ingest_private_story_rumor(&rumor, our_pk);

    deliver_rumor_to_recipients(&client, our_pk, &recipients, &rumor, on_progress).await
}

fn own_post_fanout_targets(extra_recipients: &[String], our_pk: PublicKey) -> Vec<PublicKey> {
    let active_members: std::collections::HashSet<String> = CLOSE_FRIENDS_MEMBERS
        .peek()
        .iter()
        .map(|m| m.to_ascii_lowercase())
        .collect();
    let mut targets = Vec::new();
    if extra_recipients.is_empty() {
        // New privacy-preserving rumors omit peer `p` tags; fan out to current Close Friends.
        for hex in &active_members {
            if let Ok(pk) = PublicKey::parse(hex)
                && pk != our_pk
                && !targets.contains(&pk)
            {
                targets.push(pk);
            }
        }
    } else {
        // Legacy posts with embedded `p` tags: intersect with current Close Friends so
        // removed members never receive subsequent interactions.
        for hex in extra_recipients {
            if let Ok(pk) = PublicKey::parse(hex)
                && pk != our_pk
                && active_members.contains(&pk.to_hex())
                && !targets.contains(&pk)
            {
                targets.push(pk);
            }
        }
    }
    targets
}

fn interaction_targets(post: &PhotoPost, our_pk: PublicKey) -> Vec<PublicKey> {
    if let Ok(author_pk) = PublicKey::parse(&post.author)
        && author_pk != our_pk
    {
        return vec![author_pk];
    }
    own_post_fanout_targets(&post.recipients, our_pk)
}

/// Send an E2E-encrypted reaction (`kind 7` rumor) on a Close Friends photo or story.
pub async fn send_private_reaction(
    target_id_hex: &str,
    target_author_hex: &str,
    target_kind: u16,
    extra_recipients: &[String],
    emoji: &str,
) -> Result<(), String> {
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("No signer available".to_string());
    }
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let our_hex = auth_store::get_pubkey().ok_or("Not signed in")?;
    let our_pk = PublicKey::parse(&our_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let target_id =
        EventId::from_hex(target_id_hex).map_err(|e| format!("Invalid target event ID: {e}"))?;
    let target_author =
        PublicKey::parse(target_author_hex).map_err(|e| format!("Invalid author pubkey: {e}"))?;

    let now = Timestamp::from_secs(crate::platform::timestamp::now_secs());
    let rumor = build_private_reaction_rumor(our_pk, now, target_id, target_author, target_kind, emoji);

    // Optimistic local ingest
    ingest_unwrapped_interaction(&nostr::nips::nip59::UnwrappedGift {
        sender: our_pk,
        rumor: rumor.clone(),
    });

    let recipients = if target_author != our_pk {
        vec![target_author]
    } else {
        own_post_fanout_targets(extra_recipients, our_pk)
    };
    let _ = deliver_rumor_to_recipients(&client, our_pk, &recipients, &rumor, |_| {}).await?;
    Ok(())
}

/// Send an E2E-encrypted NIP-22 comment (`kind 1111` rumor) on a Close Friends photo.
pub async fn send_private_comment(post: &PhotoPost, content: &str) -> Result<(), String> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return Err("Comment cannot be empty".to_string());
    }
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("No signer available".to_string());
    }
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let our_hex = auth_store::get_pubkey().ok_or("Not signed in")?;
    let our_pk = PublicKey::parse(&our_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let root_id = EventId::from_hex(&post.id).map_err(|e| format!("Invalid post ID: {e}"))?;
    let root_author =
        PublicKey::parse(&post.author).map_err(|e| format!("Invalid author pubkey: {e}"))?;

    let now = Timestamp::from_secs(crate::platform::timestamp::now_secs());
    let rumor = build_private_comment_rumor(our_pk, now, root_id, root_author, KIND_PICTURE, trimmed);

    // Optimistic local ingest
    ingest_unwrapped_interaction(&nostr::nips::nip59::UnwrappedGift {
        sender: our_pk,
        rumor: rumor.clone(),
    });

    let recipients = interaction_targets(post, our_pk);
    let _ = deliver_rumor_to_recipients(&client, our_pk, &recipients, &rumor, |_| {}).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::prelude::Keys;

    #[test]
    fn enforces_strict_12byte_aes_gcm_nonce() {
        let enc = encrypt_nip17_file(b"close friends photo payload").expect("encrypts");
        assert!(verify_strict_12byte_nonce(&enc.decryption_nonce_hex).is_ok());
        assert_eq!(enc.decryption_nonce_hex.len(), 24);
        // Reject legacy 16-byte (32-hex) or malformed nonces on outgoing encryption.
        assert!(verify_strict_12byte_nonce(&"ab".repeat(16)).is_err());
        assert!(verify_strict_12byte_nonce("short").is_err());
        assert!(verify_strict_12byte_nonce(&"zz".repeat(12)).is_err());
    }

    #[tokio::test]
    async fn wrapping_close_friends_story_propagates_expiration_to_outer_gift_wrap() {
        let alice = Keys::generate();
        let bob = Keys::generate();
        let enc = encrypt_nip17_file(b"ephemeral story").expect("encrypts");
        let imeta = build_encrypted_imeta_tag(&EncryptedImetaBuild {
            url: "https://blossom.example/storyblob",
            mime: "image/jpeg",
            encrypted: &enc,
            dim: Some((1080, 1920)),
            blurhash: None,
            thumbhash: None,
            alt: None,
            preview: None,
        });
        let now_secs = 1_750_000_000u64;
        let expires_at = now_secs + STORY_WINDOW_SECS;
        let story_rumor = build_close_friends_story_rumor(CloseFriendsStoryRumorParams {
            author: alice.public_key(),
            created_at: Timestamp::from_secs(now_secs),
            expires_at: Timestamp::from_secs(expires_at),
            is_video: false,
            caption: "Tonight".to_string(),
            imeta_tag: imeta.clone(),
            overlays: vec![],
            recipients: vec![bob.public_key()],
            hashtags: vec![],
            content_warning: None,
        });

        let wrap = signer::gift_wrap(&alice, bob.public_key(), story_rumor)
            .await
            .expect("wraps story");
        assert_eq!(wrap.kind, nostr::event::Kind::GiftWrap);
        let outer_exp = wrap
            .tags
            .iter()
            .find(|t| t.kind() == "expiration")
            .and_then(|t| t.content())
            .and_then(|s| s.parse::<u64>().ok())
            .expect("outer kind:1059 story wrap must carry expiration tag");
        assert!(
            outer_exp >= expires_at,
            "outer wrap expiration ({outer_exp}) must not expire before the story ({expires_at})"
        );

        // Non-expiring Close Friends photo rumors must not attach an outer expiration tag.
        let photo_rumor = build_close_friends_photo_rumor(CloseFriendsPhotoRumorParams {
            author: alice.public_key(),
            created_at: Timestamp::from_secs(now_secs),
            caption: "Keep forever".to_string(),
            title: None,
            imeta_tags: vec![imeta],
            recipients: vec![bob.public_key()],
            hashtags: vec![],
            location: None,
            geohash: None,
            content_warning: None,
        });
        let photo_wrap = signer::gift_wrap(&alice, bob.public_key(), photo_rumor)
            .await
            .expect("wraps photo");
        assert!(
            !photo_wrap.tags.iter().any(|t| t.kind() == "expiration"),
            "non-expiring photo wrap should not carry an expiration tag"
        );
    }
}
