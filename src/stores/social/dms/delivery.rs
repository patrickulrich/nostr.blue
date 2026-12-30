use super::*;
use crate::stores::nostr_client::PublishResult;
use crate::stores::nostr_client;
use dioxus::signals::ReadableExt;
use nostr::prelude::{EventId, Kind, PublicKey, UnsignedEvent};
use std::collections::HashMap;

/// Send an encrypted DM to a recipient (NIP-17 compliant with sender copy)
/// Returns PublishResult with combined relay statistics from both gift wraps
///
/// Per NIP-17, this sends to inbox relays (Kind 10050) for privacy:
/// - Receiver's gift wrap -> recipient's NIP-17 relays (via SDK gossip routing)
/// - Sender's copy -> sender's NIP-17 relays (via SDK gossip routing)
///
/// The SDK's gossip feature automatically routes gift wraps to the correct
/// NIP-17 relays based on the p-tag, eliminating the need for manual relay fetching.
/// Build a clean NIP-17 kind-14 rumor without NIP-89 client fingerprinting tags,
/// optionally attaching NIP-17 reply (`e`), NIP-14 group `subject`, and NIP-40
/// disappearing-message `expiration` (`now + expiration_secs`).
pub(crate) fn build_nip17_rumor(
    sender_pk: PublicKey,
    recipients: &[PublicKey],
    content: String,
    reply_to: Option<EventId>,
    subject: Option<&str>,
) -> UnsignedEvent {
    build_nip17_rumor_with_expiration(sender_pk, recipients, content, reply_to, subject, None)
}

pub(crate) fn build_nip17_rumor_with_expiration(
    sender_pk: PublicKey,
    recipients: &[PublicKey],
    content: String,
    reply_to: Option<EventId>,
    subject: Option<&str>,
    expiration_secs: Option<u64>,
) -> UnsignedEvent {
    build_nip17_rumor_full(
        sender_pk,
        recipients,
        content,
        reply_to,
        subject,
        expiration_secs,
        None,
    )
}

pub(crate) fn build_nip17_rumor_full(
    sender_pk: PublicKey,
    recipients: &[PublicKey],
    content: String,
    reply_to: Option<EventId>,
    subject: Option<&str>,
    expiration_secs: Option<u64>,
    content_warning: Option<&str>,
) -> UnsignedEvent {
    use nostr::event::{EventBuilder, FinalizeUnsignedEvent, Tag};
    let mut tags: Vec<Tag> = recipients.iter().map(|pk| Tag::public_key(*pk)).collect();
    if let Some(reply_id) = reply_to {
        tags.push(Tag::event(reply_id));
    }
    if let Some(subj) = subject.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("subject", [subj.to_string()]));
    }
    if let Some(ttl) = expiration_secs.filter(|&s| s > 0) {
        let expires_at = crate::platform::timestamp::now_secs().saturating_add(ttl);
        tags.push(Tag::custom("expiration", [expires_at.to_string()]));
    }
    if let Some(cw) = content_warning {
        let trimmed = cw.trim();
        if trimmed.is_empty() {
            tags.push(Tag::custom("content-warning", Vec::<String>::new()));
        } else {
            tags.push(Tag::custom("content-warning", [trimmed.to_string()]));
        }
    }
    let mut rumor = EventBuilder::new(Kind::PrivateDirectMessage, content)
        .tags(tags)
        .finalize_unsigned(sender_pk);
    rumor.ensure_id();
    rumor
}

/// Send an encrypted NIP-17 DM to a 1:1 recipient OR comma-separated multi-party
/// conversation key, optionally with a reply target (`e` tag) and group `subject`.
pub async fn send_dm(recipient_pubkey: String, content: String) -> Result<PublishResult, String> {
    let subject = get_conversation(&recipient_pubkey).and_then(|c| c.subject);
    send_dm_full(recipient_pubkey, content, None, subject, None).await
}

pub(super) struct ResolvedNip17Delivery {
    sender_pk: PublicKey,
    recipient_pks: Vec<PublicKey>,
    recipient_targets: Vec<(PublicKey, Vec<String>)>,
    /// Group DM recipients with no `kind 10050` inbox relays (tracked so
    /// delivery reports honest `Partial { ok, total }` rather than `Sent`).
    unreachable_recipients: Vec<PublicKey>,
    own_urls: Vec<String>,
    signer_arc: std::sync::Arc<dyn crate::stores::signer::BlueSigner>,
}

pub(super) async fn resolve_nip17_delivery(
    conversation_key: &str,
) -> Result<ResolvedNip17Delivery, String> {
    let client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    let mut recipient_pks: Vec<PublicKey> = Vec::new();
    for raw in conversation_key.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let pk = PublicKey::parse(raw)
            .map_err(|e| format!("Invalid recipient pubkey '{}': {}", raw, e))?;
        if !recipient_pks.contains(&pk) {
            recipient_pks.push(pk);
        }
    }
    if recipient_pks.is_empty() {
        return Err("At least one recipient pubkey is required".to_string());
    }
    let signer_type = crate::stores::signer::get_signer()
        .ok_or("Failed to get signer: no signer available")?;
    let sender_pk = crate::stores::nostr_client::get_cached_pubkey()
        .map_err(|e| format!("Failed to get sender pubkey: {}", e))?;
    nostr_client::ensure_relays_ready(&client).await;

    // Resolve each recipient's kind-10050 inbox relays (NIP-17: never broadcast
    // private messages to public write relays).
    let mut recipient_targets: Vec<(PublicKey, Vec<String>)> = Vec::new();
    let mut unreachable_recipients: Vec<PublicKey> = Vec::new();
    for &r_pk in &recipient_pks {
        // Never duplicate sender self-wrap: the sender's own copy is always
        // delivered to `own_urls` below (including for note-to-self DMs).
        if r_pk == sender_pk {
            continue;
        }
        let urls = relay_urls(&recipient_inbox_relays(&client, r_pk).await);
        if urls.is_empty() {
            if recipient_pks.len() == 1 {
                return Err(
                    "Recipient has no inbox relays configured (NIP-17 kind 10050). \
                     They may not be able to receive private messages. \
                     Ask them to set up inbox relays in their Nostr client."
                        .to_string(),
                );
            }
            log::warn!(
                "Group DM participant {} has no kind-10050 inbox relays; marking unreachable",
                r_pk.to_hex()
            );
            unreachable_recipients.push(r_pk);
            continue;
        }
        recipient_targets.push((r_pk, urls));
    }
    let is_self_dm = recipient_pks.iter().all(|pk| *pk == sender_pk);
    if !is_self_dm && recipient_targets.is_empty() {
        return Err(
            "No recipients have NIP-17 inbox relays configured (kind 10050).".to_string(),
        );
    }

    let own_urls = own_inbox_relay_urls(&client).await;
    if own_urls.is_empty() {
        return Err(
            "You have no inbox relays configured (NIP-17 kind 10050), so your copy of \
             the message cannot be stored. Set inbox relays in Settings → Relays."
                .to_string(),
        );
    }

    Ok(ResolvedNip17Delivery {
        sender_pk,
        recipient_pks,
        recipient_targets,
        unreachable_recipients,
        own_urls,
        signer_arc: signer_type.as_nostr_signer(),
    })
}

pub(super) async fn deliver_nip17_rumor(
    delivery: ResolvedNip17Delivery,
    conversation_key: String,
    rumor: UnsignedEvent,
    display_content: String,
    reply_to: Option<EventId>,
    subject: Option<String>,
    expiration_secs: Option<u64>,
) -> Result<PublishResult, String> {
    if rumor.pubkey != delivery.sender_pk {
        return Err(
            "Cannot deliver DM rumor authored by a different pubkey than active signer".to_string(),
        );
    }
    let rumor_id = rumor.id;
    let mut unique_relays: Vec<String> = Vec::new();
    for (_, urls) in &delivery.recipient_targets {
        for u in urls {
            if !unique_relays.contains(u) {
                unique_relays.push(u.clone());
            }
        }
    }
    for u in &delivery.own_urls {
        if !unique_relays.contains(u) {
            unique_relays.push(u.clone());
        }
    }
    let expected_recipient_wraps =
        delivery.recipient_targets.len() + delivery.unreachable_recipients.len();
    let mut initial_outcomes: HashMap<String, bool> = HashMap::new();
    for pk in &delivery.unreachable_recipients {
        initial_outcomes.insert(format!("unreachable-{}", pk.to_hex()), false);
    }
    if let Some(rid) = rumor_id {
        use crate::stores::entity_store::EntityStoreExt;
        DM_DELIVERY_STATUS.resolve().insert_entry(
            rid,
            DmDeliveryRecord {
                status: DmDeliveryStatus::Sending,
                relays: unique_relays.clone(),
                conversation_key: conversation_key.clone(),
                content: display_content.clone(),
                reply_to,
                subject: subject.clone(),
                expiration_secs,
                rumor: Some(rumor.clone()),
                expected_recipient_wraps,
                expected_wrap_ids: std::collections::HashSet::new(),
                expected_self_wrap_id: None,
                recipient_wrap_outcomes: initial_outcomes,
                self_wrap_succeeded: None,
                accepted_relays: Vec::new(),
            },
        );
    }

    let total_wraps = expected_recipient_wraps + 1;
    let mut enqueued_wraps = 0usize;
    let mut enqueued_recipient_wraps = 0usize;
    let mut enqueued_self_wrap = false;
    let mut local_failed_recipients: Vec<String> = Vec::new();
    let mut last_err: Option<String> = None;
    let mut first_event_id = String::new();

    for (idx, (r_pk, urls)) in delivery.recipient_targets.into_iter().enumerate() {
        match crate::stores::signer::gift_wrap(&*delivery.signer_arc, r_pk, rumor.clone()).await {
            Ok(wrap) => {
                let wrap_hex = wrap.id.to_hex();
                if first_event_id.is_empty() {
                    first_event_id = wrap_hex.clone();
                }
                // Register wrap ID BEFORE enqueueing so even an immediate
                // relay callback recognizes this wrap as belonging to the
                // current send/retry attempt.
                if let Some(rid) = rumor_id {
                    use crate::stores::entity_store::EntityStoreExt;
                    let store = DM_DELIVERY_STATUS.resolve();
                    if let Some(mut rec) = store.peek_entry(&rid) {
                        rec.expected_wrap_ids.insert(wrap_hex.clone());
                        store.insert_entry(rid, rec);
                    }
                }
                let mut meta = std::collections::HashMap::new();
                if let Some(rid) = rumor_id {
                    meta.insert("dm_rumor_id".to_string(), rid.to_hex());
                    meta.insert("dm_wrap_role".to_string(), "recipient".to_string());
                }
                match crate::stores::publish_queue::enqueue_targeted(
                    wrap,
                    crate::stores::publish_queue::types::QueueEventType::DirectMessage,
                    urls,
                    meta,
                )
                .await
                {
                    Ok(_) => {
                        enqueued_wraps += 1;
                        enqueued_recipient_wraps += 1;
                    }
                    Err(e) => {
                        local_failed_recipients.push(wrap_hex);
                        last_err = Some(format!(
                            "Could not queue the message for recipient {}: {e}",
                            r_pk.to_hex()
                        ));
                    }
                }
            }
            Err(e) => {
                local_failed_recipients.push(format!("local-rcpt-wrap-{idx}"));
                last_err = Some(format!("Failed to create receiver gift wrap: {e}"));
            }
        }
    }

    // Sender's own copy -> sender's kind-10050 inbox relays.
    let sender_gift_wrap =
        match crate::stores::signer::gift_wrap(&*delivery.signer_arc, delivery.sender_pk, rumor.clone()).await {
            Ok(wrap) => Some(wrap),
            Err(e) => {
                last_err = Some(format!("Failed to create sender gift wrap: {e}"));
                None
            }
        };
    let optimistic = sender_gift_wrap.as_ref().and_then(|wrap| {
        build_sent_dm_multi(
            &rumor,
            wrap.clone(),
            delivery.sender_pk,
            &delivery.recipient_pks,
        )
    });
    if let Some(wrap) = sender_gift_wrap {
        let self_wrap_hex = wrap.id.to_hex();
        if first_event_id.is_empty() {
            first_event_id = self_wrap_hex.clone();
        }
        if let Some(rid) = rumor_id {
            use crate::stores::entity_store::EntityStoreExt;
            let store = DM_DELIVERY_STATUS.resolve();
            if let Some(mut rec) = store.peek_entry(&rid) {
                rec.expected_self_wrap_id = Some(self_wrap_hex);
                store.insert_entry(rid, rec);
            }
        }
        let mut meta = std::collections::HashMap::new();
        if let Some(rid) = rumor_id {
            meta.insert("dm_rumor_id".to_string(), rid.to_hex());
            meta.insert("dm_wrap_role".to_string(), "self".to_string());
        }
        match crate::stores::publish_queue::enqueue_targeted(
            wrap,
            crate::stores::publish_queue::types::QueueEventType::DirectMessage,
            delivery.own_urls,
            meta,
        )
        .await
        {
            Ok(_) => {
                enqueued_wraps += 1;
                enqueued_self_wrap = true;
            }
            Err(e) => {
                last_err = Some(format!("Could not queue your copy of the message: {e}"));
            }
        }
    }

    // Keep status as `Sending` while queued wraps are in flight on relays (`A6`).
    // Only record immediate local wrap/enqueue failures here; real relay `OK`
    // transitions happen via `record_wrap_delivery_outcome` in `publish_queue`.
    if let Some(rid) = rumor_id {
        use crate::stores::entity_store::EntityStoreExt;
        let store = DM_DELIVERY_STATUS.resolve();
        if let Some(mut rec) = store.peek_entry(&rid) {
            for key in local_failed_recipients {
                rec.recipient_wrap_outcomes.insert(key, false);
            }
            let all_required_failed_locally = if expected_recipient_wraps == 0 {
                !enqueued_self_wrap
            } else {
                enqueued_recipient_wraps == 0
            };
            if all_required_failed_locally {
                rec.status = DmDeliveryStatus::Failed(
                    last_err
                        .clone()
                        .unwrap_or_else(|| "Failed to queue encrypted DM".to_string()),
                );
            }
            store.insert_entry(rid, rec);
        }
    }

    match optimistic {
        Some((message, key)) => {
            let participants: Vec<String> = delivery
                .recipient_pks
                .iter()
                .map(|p| p.to_hex())
                .collect();
            upsert_message_with_meta(message.clone(), key.clone(), participants, subject);
            upsert_decrypted(key, message, display_content);
        }
        None if enqueued_wraps > 0 => {
            if let Err(e) = init_dms().await {
                log::error!(
                    "Failed to refresh DM conversations after sending message: {}",
                    e
                );
            }
        }
        None => {}
    }

    if enqueued_wraps == 0 {
        return Err(last_err.unwrap_or_else(|| "Failed to send DM".to_string()));
    }
    log::info!(
        "NIP-17 DM enqueued ({enqueued_wraps}/{total_wraps} wraps): {}",
        first_event_id
    );
    Ok(PublishResult {
        event_id: first_event_id,
        queued: true,
        successful_relays: unique_relays,
        failed_relays: vec![],
        event: None,
    })
}

/// Full-featured NIP-17 send supporting multi-participant group fan-out,
/// reply-to `e` tag, and optional group `subject`.
pub async fn send_dm_with_options(
    conversation_key: String,
    content: String,
    reply_to: Option<EventId>,
    subject: Option<String>,
) -> Result<PublishResult, String> {
    send_dm_full(conversation_key, content, reply_to, subject, None).await
}

/// Full-featured NIP-17 send with optional NIP-40 disappearing-message
/// `expiration_secs` TTL.
pub async fn send_dm_full(
    conversation_key: String,
    content: String,
    reply_to: Option<EventId>,
    subject: Option<String>,
    expiration_secs: Option<u64>,
) -> Result<PublishResult, String> {
    send_dm_full_with_cw(
        conversation_key,
        content,
        reply_to,
        subject,
        expiration_secs,
        None,
    )
    .await
}

/// Full-featured NIP-17 send with optional NIP-40 `expiration_secs` TTL and
/// optional NIP-36 `content_warning` (`Some("")` = generic warning,
/// `Some(reason)` = warning with reason).
pub async fn send_dm_full_with_cw(
    conversation_key: String,
    content: String,
    reply_to: Option<EventId>,
    subject: Option<String>,
    expiration_secs: Option<u64>,
    content_warning: Option<String>,
) -> Result<PublishResult, String> {
    let delivery = resolve_nip17_delivery(&conversation_key).await?;
    log::info!(
        "Sending NIP-17 DM from {} to {} recipient(s)",
        delivery.sender_pk.to_hex(),
        delivery.recipient_pks.len()
    );
    let rumor = build_nip17_rumor_full(
        delivery.sender_pk,
        &delivery.recipient_pks,
        content.clone(),
        reply_to,
        subject.as_deref(),
        expiration_secs,
        content_warning.as_deref(),
    );
    deliver_nip17_rumor(
        delivery,
        conversation_key,
        rumor,
        content,
        reply_to,
        subject,
        expiration_secs,
    )
    .await
}

/// Retry sending a previously failed or partial outgoing DM rumor, preserving
/// original rumor kind & tags (including NIP-17 kind-15 encrypted media).
pub async fn retry_dm(rumor_id: EventId) -> Result<PublishResult, String> {
    use crate::stores::entity_store::EntityStoreExt;
    let rec = DM_DELIVERY_STATUS
        .resolve()
        .peek_entry(&rumor_id)
        .ok_or_else(|| "Original message delivery record not found".to_string())?;
    if let Some(saved_rumor) = rec.rumor {
        let delivery = resolve_nip17_delivery(&rec.conversation_key).await?;
        return deliver_nip17_rumor(
            delivery,
            rec.conversation_key,
            saved_rumor,
            rec.content,
            rec.reply_to,
            rec.subject,
            rec.expiration_secs,
        )
        .await;
    }
    send_dm_full(
        rec.conversation_key,
        rec.content,
        rec.reply_to,
        rec.subject,
        rec.expiration_secs,
    )
    .await
}

/// Update a NIP-17 group DM's NIP-14 `subject` locally and broadcast a short
/// subject-change message carrying the updated `["subject", ...]` tag so all
/// participants adopt the new group title.
pub async fn update_group_subject(
    conversation_key: String,
    new_subject: String,
) -> Result<(), String> {
    let trimmed = new_subject.trim().to_string();
    if trimmed.is_empty() {
        return Err("Group subject cannot be empty".to_string());
    }
    if let Some(mut convo) = CONVERSATIONS.resolve().peek_entry(&conversation_key) {
        convo.subject = Some(trimmed.clone());
        CONVERSATIONS
            .resolve()
            .insert_entry(conversation_key.clone(), convo);
        bump_conversations_revision();
    }
    send_dm_full(
        conversation_key,
        format!("Updated group name to \"{trimmed}\""),
        None,
        Some(trimmed),
        None,
    )
    .await?;
    Ok(())
}

/// Build a clean NIP-17 kind-15 encrypted file rumor without NIP-89 client
/// fingerprinting tags, attaching recipient `p` tags, optional reply (`e`),
/// optional group `subject`, optional NIP-40 `expiration` (`now + expiration_secs`),
/// optional NIP-36 `content-warning`, and the encrypted file metadata tags.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_nip17_file_rumor(
    sender_pk: PublicKey,
    recipients: &[PublicKey],
    uploaded_url: String,
    reply_to: Option<EventId>,
    subject: Option<&str>,
    expiration_secs: Option<u64>,
    content_warning: Option<&str>,
    file_tags: Vec<nostr::event::Tag>,
) -> UnsignedEvent {
    use nostr::event::{EventBuilder, FinalizeUnsignedEvent, Tag};
    let mut tags: Vec<Tag> = recipients.iter().map(|pk| Tag::public_key(*pk)).collect();
    if let Some(reply_id) = reply_to {
        tags.push(Tag::event(reply_id));
    }
    if let Some(subj) = subject.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("subject", [subj.to_string()]));
    }
    if let Some(ttl) = expiration_secs.filter(|&s| s > 0) {
        let expires_at = crate::platform::timestamp::now_secs().saturating_add(ttl);
        tags.push(Tag::custom("expiration", [expires_at.to_string()]));
    }
    if let Some(cw) = content_warning {
        let trimmed = cw.trim();
        if trimmed.is_empty() {
            tags.push(Tag::custom("content-warning", Vec::<String>::new()));
        } else {
            tags.push(Tag::custom("content-warning", [trimmed.to_string()]));
        }
    }
    tags.extend(file_tags);
    let mut rumor = EventBuilder::new(
        Kind::Custom(nostrblue_protocol::nip17_media::KIND_ENCRYPTED_FILE_MESSAGE),
        uploaded_url,
    )
    .tags(tags)
    .finalize_unsigned(sender_pk);
    rumor.ensure_id();
    rumor
}

/// Encrypt a file locally with AES-256-GCM (NIP-17 `kind 15`), upload ONLY the
/// ciphertext to the user's Blossom server (failing fast on error — never
/// falling back to unencrypted upload), and gift-wrap the `kind 15` rumor to
/// each recipient's `kind 10050` inbox relays plus a self copy.
pub async fn send_dm_media(
    conversation_key: String,
    bytes: Vec<u8>,
    filename: String,
    mime_type: String,
    reply_to: Option<EventId>,
    subject: Option<String>,
) -> Result<PublishResult, String> {
    send_dm_media_with_options(
        conversation_key,
        bytes,
        filename,
        mime_type,
        reply_to,
        subject,
        None,
        None,
    )
    .await
}

/// Full-featured NIP-17 `kind 15` encrypted attachment send supporting optional
/// NIP-40 `expiration_secs` TTL (which also attaches the jittered outer
/// gift-wrap expiration via `signer::gift_wrap_with_seal`) and optional NIP-36
/// `content_warning` (`Some("")` = generic warning, `Some(reason)` = warning
/// with reason).
#[allow(clippy::too_many_arguments)]
pub async fn send_dm_media_with_options(
    conversation_key: String,
    bytes: Vec<u8>,
    filename: String,
    mime_type: String,
    reply_to: Option<EventId>,
    subject: Option<String>,
    expiration_secs: Option<u64>,
    content_warning: Option<String>,
) -> Result<PublishResult, String> {
    if bytes.is_empty() {
        return Err("Cannot send an empty attachment".to_string());
    }
    if bytes.len() > nostrblue_protocol::marmot_media::MAX_ENCRYPTED_MEDIA_BYTES {
        return Err("Attachment exceeds the 25 MiB limit".to_string());
    }
    let clean_mime = if mime_type.trim().is_empty() {
        "application/octet-stream".to_string()
    } else {
        mime_type.trim().to_ascii_lowercase()
    };

    // Resolve kind-10050 inbox relays BEFORE uploading ciphertext to Blossom.
    let delivery = resolve_nip17_delivery(&conversation_key).await?;

    // Strip EXIF/container metadata and compute placeholders before encrypting.
    let cleaned = nostrblue_protocol::media_strip::strip_media_metadata(&bytes, &clean_mime);
    let (dim, blurhash, thumbhash) =
        crate::stores::blossom_store::extract_image_placeholder_meta(&cleaned, &clean_mime).await;

    let encrypted = nostrblue_protocol::nip17_media::encrypt_nip17_file(&cleaned)?;
    let uploaded_url =
        crate::stores::blossom_store::upload_encrypted_blob(encrypted.ciphertext.clone(), None)
            .await
            .map_err(|e| format!("Encrypted attachment upload failed (not sent unencrypted): {e}"))?;

    let file_tags = nostrblue_protocol::nip17_media::build_nip17_file_tags_with_thumbhash(
        &clean_mime,
        &encrypted,
        dim.as_deref(),
        blurhash.as_deref(),
        thumbhash.as_deref(),
    );
    let rumor = build_nip17_file_rumor(
        delivery.sender_pk,
        &delivery.recipient_pks,
        uploaded_url,
        reply_to,
        subject.as_deref(),
        expiration_secs,
        content_warning.as_deref(),
        file_tags,
    );

    let preview = if filename.trim().is_empty() {
        format!("[Encrypted {clean_mime}]")
    } else {
        format!("[Encrypted {clean_mime}: {}]", filename.trim())
    };
    deliver_nip17_rumor(
        delivery,
        conversation_key,
        rumor,
        preview,
        reply_to,
        subject,
        expiration_secs,
    )
    .await
}

/// Send a gift-wrapped private NIP-17 reaction (kind 7 rumor) to a DM message.
pub async fn send_dm_reaction(
    conversation_key: String,
    target_rumor_id: EventId,
    emoji: String,
) -> Result<(), String> {
    use nostr::event::{EventBuilder, FinalizeUnsignedEvent, Tag};
    let client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    let signer_type = crate::stores::signer::get_signer()
        .ok_or("Failed to get signer: no signer available")?;
    let sender_pk = crate::stores::nostr_client::get_cached_pubkey()
        .map_err(|e| format!("Failed to get sender pubkey: {}", e))?;
    let mut recipient_pks: Vec<PublicKey> = conversation_key
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter_map(|s| PublicKey::parse(s).ok())
        .collect();
    recipient_pks.sort();
    recipient_pks.dedup();
    if recipient_pks.is_empty() {
        return Err("No valid recipients for DM reaction".to_string());
    }
    let mut tags: Vec<Tag> = recipient_pks.iter().map(|pk| Tag::public_key(*pk)).collect();
    tags.push(Tag::event(target_rumor_id));
    let mut rumor = EventBuilder::new(Kind::Reaction, emoji.clone())
        .tags(tags)
        .finalize_unsigned(sender_pk);
    rumor.ensure_id();

    let signer_arc = signer_type.as_nostr_signer();
    for &r_pk in &recipient_pks {
        if r_pk == sender_pk {
            // Self-DM copy is wrapped once below via `own_inbox_relay_urls`.
            continue;
        }
        let urls = relay_urls(&recipient_inbox_relays(&client, r_pk).await);
        if urls.is_empty() {
            continue;
        }
        if let Ok(wrap) = crate::stores::signer::gift_wrap(&*signer_arc, r_pk, rumor.clone()).await {
            let _ = crate::stores::publish_queue::enqueue_targeted(
                wrap,
                crate::stores::publish_queue::types::QueueEventType::DirectMessage,
                urls,
                std::collections::HashMap::new(),
            )
            .await;
        }
    }
    let own_urls = own_inbox_relay_urls(&client).await;
    if !own_urls.is_empty()
        && let Ok(wrap) =
            crate::stores::signer::gift_wrap(&*signer_arc, sender_pk, rumor).await
        {
            let _ = crate::stores::publish_queue::enqueue_targeted(
                wrap,
                crate::stores::publish_queue::types::QueueEventType::DirectMessage,
                own_urls,
                std::collections::HashMap::new(),
            )
            .await;
        }
    let participants: Vec<String> = recipient_pks.iter().map(|p| p.to_hex()).collect();
    upsert_dm_reaction(
        conversation_key,
        participants,
        target_rumor_id,
        sender_pk,
        emoji,
        crate::platform::timestamp::now_secs(),
    );
    Ok(())
}

/// Maximum plaintext size eligible for automatic background decryption (10 MiB).
/// Larger attachments remain click-to-decrypt to prevent mobile/WASM memory spikes.
pub const MAX_AUTO_DECRYPT_MEDIA_BYTES: usize = 10 * 1024 * 1024;

/// Concurrency cap for background auto-decryption of NIP-17 media attachments.
static AUTO_DECRYPT_MEDIA_SEMAPHORE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

/// Auto-decrypt variant enforcing a concurrency limit (`<= 2`) and size cap (`<= 10 MiB`).
pub async fn fetch_and_decrypt_nip17_media_auto(
    attachment: &nostrblue_protocol::nip17_media::Nip17FileAttachment,
) -> Result<String, String> {
    if attachment
        .size
        .is_some_and(|sz| sz > MAX_AUTO_DECRYPT_MEDIA_BYTES as u64)
    {
        return Err("Attachment exceeds 10 MiB auto-decrypt cap; tap to decrypt".to_string());
    }
    let _permit = AUTO_DECRYPT_MEDIA_SEMAPHORE
        .acquire()
        .await
        .map_err(|_| "Auto-decrypt queue unavailable".to_string())?;
    fetch_and_decrypt_nip17_media_bounded(attachment, MAX_AUTO_DECRYPT_MEDIA_BYTES + 16).await
}

/// Download and AES-256-GCM decrypt a NIP-17 kind-15 encrypted media attachment,
/// enforcing a 25 MiB + 16B AEAD tag streaming download cap and strict MIME
/// allowlist (excluding active `image/svg+xml`), returning an Object URL on Web
/// (revoked by the caller on unmount) or `data:<mime>;base64,...` fallback off-Web.
pub async fn fetch_and_decrypt_nip17_media(
    attachment: &nostrblue_protocol::nip17_media::Nip17FileAttachment,
) -> Result<String, String> {
    fetch_and_decrypt_nip17_media_bounded(
        attachment,
        nostrblue_protocol::marmot_media::MAX_ENCRYPTED_MEDIA_CIPHERTEXT_BYTES,
    )
    .await
}

async fn fetch_and_decrypt_nip17_media_bounded(
    attachment: &nostrblue_protocol::nip17_media::Nip17FileAttachment,
    max_ciphertext_bytes: usize,
) -> Result<String, String> {
    use base64::engine::general_purpose::STANDARD as BASE64_STD;
    use base64::Engine;
    if !nostrblue_protocol::validation::is_public_media_url(&attachment.url) {
        return Err("Encrypted attachment URL is not a valid public HTTPS URL".to_string());
    }
    let resp = crate::platform::http::http_client()
        .map_err(|e| format!("HTTP client error: {e}"))?
        .get(&attachment.url)
        .send()
        .await
        .map_err(|e| format!("Failed to download encrypted media: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Attachment server returned HTTP {}", resp.status()));
    }
    let ciphertext =
        crate::platform::http::read_response_bytes_bounded(resp, max_ciphertext_bytes).await?;
    let plaintext = nostrblue_protocol::nip17_media::decrypt_nip17_file(&ciphertext, attachment)?;
    let safe_mime =
        crate::stores::social::marmot_store::sanitize_encrypted_media_mime(&attachment.file_type);
    if let Some(blob_url) = crate::platform::download::create_object_url(&plaintext, safe_mime) {
        return Ok(blob_url);
    }
    Ok(format!(
        "data:{};base64,{}",
        safe_mime,
        BASE64_STD.encode(&plaintext)
    ))
}

/// Return hex pubkeys of recipients in `conversation_key` who have not
/// published NIP-17 kind-`10050` DM inbox relays.
pub async fn check_recipients_missing_inbox_relays(conversation_key: &str) -> Vec<String> {
    let Some(client) = nostr_client::NOSTR_CLIENT.read().as_ref().cloned() else {
        return Vec::new();
    };
    let sender_hex = nostr_client::get_cached_pubkey()
        .ok()
        .map(|p| p.to_hex());
    let mut missing = Vec::new();
    let tokens: Vec<PublicKey> = conversation_key
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter_map(|s| PublicKey::parse(s).ok())
        .collect();
    for pk in &tokens {
        let hex = pk.to_hex();
        if tokens.len() > 1 && sender_hex.as_deref() == Some(hex.as_str()) {
            continue;
        }
        if recipient_inbox_relays(&client, *pk).await.is_empty() {
            missing.push(hex);
        }
    }
    missing
}

/// Send an encrypted DM using a temporary generated key instead of the current
/// app signer. This is useful for one-off contact/reporting flows that should
/// work even when the user is not signed in.
pub async fn send_dm_with_temporary_keys(
    recipient_pubkey: String,
    content: String,
) -> Result<PublishResult, String> {
    use nostr::key::Keys;

    let client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    let recipient_pk = PublicKey::parse(&recipient_pubkey)
        .map_err(|e| format!("Invalid recipient pubkey: {}", e))?;

    nostr_client::ensure_relays_ready(&client).await;
    let receiver_urls = relay_urls(&recipient_inbox_relays(&client, recipient_pk).await);
    if receiver_urls.is_empty() {
        return Err(
            "Recipient has no inbox relays configured (NIP-17 kind 10050). \
                   They may not be able to receive private messages."
                .to_string(),
        );
    }

    let temp_keys = Keys::generate();
    let sender_pk = temp_keys.public_key();
    log::info!(
        "Sending DM from temporary key {} to {}",
        sender_pk.to_hex(),
        recipient_pubkey
    );

    let rumor = build_nip17_rumor(sender_pk, &[recipient_pk], content, None, None);
    let receiver_gift_wrap = {
                use nostr::event::FinalizeEvent;
                use nostr::nips::nip59::GiftWrapBuilder;
        GiftWrapBuilder::new(recipient_pk, rumor)
            .finalize(&temp_keys)
            .map_err(|e| format!("Failed to create receiver gift wrap: {}", e))?
    };

    let receiver_event_id = receiver_gift_wrap.id.to_hex();
    crate::stores::publish_queue::enqueue_targeted(
        receiver_gift_wrap,
        crate::stores::publish_queue::types::QueueEventType::DirectMessage,
        receiver_urls,
        std::collections::HashMap::new(),
    )
    .await
    .map_err(|e| format!("Could not queue the message: {e}"))?;
    log::info!("Temporary-key DM enqueued to inbox relays: {}", receiver_event_id);
    Ok(PublishResult {
        event_id: receiver_event_id,
        queued: true,
        successful_relays: vec![],
        failed_relays: vec![],
        event: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::key::Keys;

    #[test]
    fn build_nip17_file_rumor_attaches_expiration_and_content_warning() {
        let sender = Keys::generate();
        let recipient = Keys::generate();
        let before = crate::platform::timestamp::now_secs();
        let rumor = build_nip17_file_rumor(
            sender.public_key(),
            &[recipient.public_key()],
            "https://blossom.example.com/deadbeef".to_string(),
            None,
            Some("Secret Chat"),
            Some(3600),
            Some("Spoilers"),
            Vec::new(),
        );
        let after = crate::platform::timestamp::now_secs();

        assert_eq!(
            rumor.kind,
            Kind::Custom(nostrblue_protocol::nip17_media::KIND_ENCRYPTED_FILE_MESSAGE)
        );
        assert!(rumor.id.is_some());

        let exp = rumor
            .tags
            .iter()
            .find(|t| t.kind() == "expiration")
            .and_then(|t| t.content())
            .and_then(|s| s.parse::<u64>().ok())
            .expect("expiration tag must be set");
        assert!(exp >= before + 3600 && exp <= after + 3600);

        let cw = rumor
            .tags
            .iter()
            .find(|t| t.kind() == "content-warning")
            .expect("content-warning tag must be set");
        assert_eq!(cw.as_slice(), &["content-warning", "Spoilers"]);

        // Empty content warning string produces a bare `["content-warning"]` tag;
        // zero TTL omits `expiration`.
        let bare = build_nip17_file_rumor(
            sender.public_key(),
            &[recipient.public_key()],
            "https://blossom.example.com/deadbeef".to_string(),
            None,
            None,
            Some(0),
            Some("   "),
            Vec::new(),
        );
        assert!(bare.tags.iter().all(|t| t.kind() != "expiration"));
        let bare_cw = bare
            .tags
            .iter()
            .find(|t| t.kind() == "content-warning")
            .expect("bare content-warning tag must be set");
        assert_eq!(bare_cw.as_slice(), &["content-warning"]);
    }
}

#[cfg(all(test, not(target_arch = "wasm32"), not(feature = "web")))]
mod async_tests {
    use super::*;
    use nostr::key::Keys;

    #[tokio::test]
    async fn file_rumor_gift_wrap_preserves_custom_outer_expiration() {
        let sender = Keys::generate();
        let receiver = Keys::generate();
        let rumor = build_nip17_file_rumor(
            sender.public_key(),
            &[receiver.public_key()],
            "https://blossom.example.com/deadbeef".to_string(),
            None,
            None,
            Some(3600),
            Some("Sensitive"),
            Vec::new(),
        );
        let rumor_exp = rumor
            .tags
            .iter()
            .find(|t| t.kind() == "expiration")
            .and_then(|t| t.content())
            .and_then(|s| s.parse::<u64>().ok())
            .expect("rumor expiration");

        let (wrap, _seal) = crate::stores::signer::gift_wrap_with_seal(
            &sender,
            receiver.public_key(),
            rumor,
        )
        .await
        .expect("gift_wrap_with_seal succeeds");
        let outer_exp = wrap
            .tags
            .iter()
            .find(|t| t.kind() == "expiration")
            .and_then(|t| t.content())
            .and_then(|s| s.parse::<u64>().ok())
            .expect("outer gift wrap expiration must be set");
        assert!(outer_exp >= rumor_exp + 48 * 60 * 60);
        assert_eq!(outer_exp % (6 * 60 * 60), 0);
    }
}
