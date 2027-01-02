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
        tags.push(Tag::expiration(Timestamp::from(expires_at)));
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

static LAST_SEND_WARNING: std::sync::LazyLock<std::sync::Mutex<Option<String>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(None));

/// Consume any non-blocking warning produced by the most recent DM send (e.g.,
/// sent to recipient's inbox relays while own self-copy relays are unconfigured).
pub fn take_last_send_warning() -> Option<String> {
    LAST_SEND_WARNING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
}

pub(super) fn clear_last_send_warning() {
    *LAST_SEND_WARNING.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

fn set_last_send_warning(warning: Option<String>) {
    *LAST_SEND_WARNING.lock().unwrap_or_else(|e| e.into_inner()) = warning;
}

pub(super) struct ResolvedNip17Delivery {
    sender_pk: PublicKey,
    recipient_pks: Vec<PublicKey>,
    recipient_targets: Vec<(PublicKey, Vec<String>)>,
    /// Group DM recipients with no `kind 10050` inbox relays (tracked so
    /// delivery reports honest `Partial { ok, total }` rather than `Sent`).
    unreachable_recipients: Vec<PublicKey>,
    own_urls: Vec<String>,
    /// Non-blocking warning surfaced when recipient delivery proceeds without
    /// configured own self-copy inbox relays.
    self_copy_warning: Option<String>,
    signer_arc: std::sync::Arc<dyn crate::stores::signer::BlueSigner>,
}

pub(super) async fn resolve_nip17_delivery(
    conversation_key: &str,
) -> Result<ResolvedNip17Delivery, String> {
    let client = nostr_client::NOSTR_CLIENT
        .peek()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    if !*nostr_client::HAS_SIGNER.peek() {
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

    // Resolve each recipient's kind-10050 inbox relays via unauthenticated
    // discovery queries (NIP-17: never broadcast private messages to public write relays).
    let mut recipient_targets: Vec<(PublicKey, Vec<String>)> = Vec::new();
    let mut unreachable_recipients: Vec<PublicKey> = Vec::new();
    let mut last_discovery_err: Option<String> = None;
    for &r_pk in &recipient_pks {
        // Never duplicate sender self-wrap: the sender's own copy is always
        // delivered to `own_urls` below (including for note-to-self DMs).
        if r_pk == sender_pk {
            continue;
        }
        match lookup_recipient_inbox_relays(&client, r_pk).await {
            InboxRelayLookup::Found(urls) if !urls.is_empty() => {
                recipient_targets.push((r_pk, relay_urls(&urls)));
            }
            InboxRelayLookup::DiscoveryUnavailable(reason) => {
                if recipient_pks.len() == 1 {
                    return Err(format!(
                        "Could not reach discovery relays to look up recipient's NIP-17 inbox relays ({reason}). \
                         Check your connection and try again."
                    ));
                }
                log::warn!(
                    "Group DM discovery lookup failed for {}: {}",
                    r_pk.to_hex(),
                    reason
                );
                last_discovery_err = Some(reason);
                unreachable_recipients.push(r_pk);
            }
            InboxRelayLookup::Found(_) | InboxRelayLookup::NotConfigured => {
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
            }
        }
    }
    let is_self_dm = recipient_pks.iter().all(|pk| *pk == sender_pk);
    if !is_self_dm && recipient_targets.is_empty() {
        if let Some(reason) = last_discovery_err {
            return Err(format!(
                "Could not resolve recipient NIP-17 inbox relays ({reason})."
            ));
        }
        return Err(
            "No recipients have NIP-17 inbox relays configured (kind 10050).".to_string(),
        );
    }

    let own_urls = own_inbox_relay_urls(&client).await;
    let self_copy_warning = if own_urls.is_empty() {
        if is_self_dm {
            return Err(
                "You have no inbox relays configured (NIP-17 kind 10050), so your note to self \
                 cannot be stored. Set inbox relays in Settings → Relays."
                    .to_string(),
            );
        }
        Some(
            "Message delivered to recipient's inbox relays, but your own inbox relays (kind 10050) \
             are not configured so your sent copy will not sync to other devices. Configure DM relays \
             in Settings → Relays."
                .to_string(),
        )
    } else {
        None
    };

    Ok(ResolvedNip17Delivery {
        sender_pk,
        recipient_pks,
        recipient_targets,
        unreachable_recipients,
        own_urls,
        self_copy_warning,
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
    let mut initial_recipient_statuses: Vec<RecipientDeliveryInfo> =
        Vec::with_capacity(expected_recipient_wraps);
    for (r_pk, urls) in &delivery.recipient_targets {
        initial_recipient_statuses.push(RecipientDeliveryInfo {
            pubkey_hex: r_pk.to_hex(),
            status: RecipientDeliveryStatus::Sending,
            relays: urls.clone(),
            wrap_event_id: None,
        });
    }
    for pk in &delivery.unreachable_recipients {
        let hex = pk.to_hex();
        initial_outcomes.insert(format!("unreachable-{hex}"), false);
        initial_recipient_statuses.push(RecipientDeliveryInfo {
            pubkey_hex: hex,
            status: RecipientDeliveryStatus::NoInboxRelays,
            relays: Vec::new(),
            wrap_event_id: None,
        });
    }
    if let Some(rid) = rumor_id {
        set_recipient_delivery_snapshot(rid, initial_recipient_statuses);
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

    let has_own_relays = !delivery.own_urls.is_empty();
    let total_wraps = expected_recipient_wraps + usize::from(has_own_relays);
    let mut enqueued_wraps = 0usize;
    let mut enqueued_self_wrap = false;
    let mut local_failed_recipients: Vec<String> = Vec::new();
    let mut last_err: Option<String> = None;
    let mut first_event_id = String::new();
    let mut first_recipient_wrap: Option<nostr::event::Event> = None;
    clear_last_send_warning();

    for (idx, (r_pk, urls)) in delivery.recipient_targets.into_iter().enumerate() {
        let r_hex = r_pk.to_hex();
        match crate::stores::signer::gift_wrap(&*delivery.signer_arc, r_pk, rumor.clone()).await {
            Ok(wrap) => {
                let wrap_hex = wrap.id.to_hex();
                if first_event_id.is_empty() {
                    first_event_id = wrap_hex.clone();
                }
                if first_recipient_wrap.is_none() {
                    first_recipient_wrap = Some(wrap.clone());
                }
                // Register wrap ID BEFORE enqueueing so even an immediate
                // relay callback recognizes this wrap as belonging to the
                // current send/retry attempt.
                if let Some(rid) = rumor_id {
                    bind_recipient_wrap_id(rid, &r_hex, wrap_hex.clone());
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
                    }
                    Err(e) => {
                        if let Some(rid) = rumor_id {
                            mark_recipient_local_failure(rid, &r_hex, e.clone());
                        }
                        local_failed_recipients.push(wrap_hex);
                        last_err = Some(format!(
                            "Could not queue the message for recipient {r_hex}: {e}"
                        ));
                    }
                }
            }
            Err(e) => {
                if let Some(rid) = rumor_id {
                    mark_recipient_local_failure(
                        rid,
                        &r_hex,
                        format!("Failed to create receiver gift wrap: {e}"),
                    );
                }
                local_failed_recipients.push(format!("local-rcpt-wrap-{idx}"));
                last_err = Some(format!("Failed to create receiver gift wrap: {e}"));
            }
        }
    }

    // Sender's own copy -> sender's kind-10050 inbox relays (skipped with a
    // non-blocking warning when own relays are unconfigured on non-self DMs).
    let sender_gift_wrap = if has_own_relays {
        match crate::stores::signer::gift_wrap(&*delivery.signer_arc, delivery.sender_pk, rumor.clone()).await {
            Ok(wrap) => Some(wrap),
            Err(e) => {
                last_err = Some(format!("Failed to create sender gift wrap: {e}"));
                None
            }
        }
    } else {
        None
    };
    let optimistic_wrap = sender_gift_wrap.as_ref().or(first_recipient_wrap.as_ref());
    let optimistic = optimistic_wrap.and_then(|wrap| {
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

    // Record immediate local wrap/enqueue failures and recompute aggregate
    // status so multi-recipient DMs never stick in `Sending` when earlier wraps
    // already resolved before a later recipient failed locally (`P3-05`).
    if let Some(rid) = rumor_id {
        apply_local_delivery_failures(
            rid,
            local_failed_recipients,
            expected_recipient_wraps == 0 && !enqueued_self_wrap,
            last_err.clone(),
        );
    }

    if enqueued_wraps > 0 && delivery.self_copy_warning.is_some() {
        set_last_send_warning(delivery.self_copy_warning);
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
        tags.push(Tag::expiration(Timestamp::from(expires_at)));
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

    // Strip EXIF/container metadata fail-closed and compute placeholders before encrypting.
    let cleaned =
        nostrblue_protocol::media_strip::strip_media_metadata_strict(&bytes, &clean_mime, false)?;
    let (dim, blurhash, thumbhash) =
        crate::stores::blossom_store::extract_image_placeholder_meta(&cleaned, &clean_mime).await;

    let encrypted = nostrblue_protocol::nip17_media::encrypt_nip17_file(&cleaned)?;
    let uploaded_url = crate::stores::blossom_store::upload_encrypted_blob_ephemeral(
        encrypted.ciphertext.clone(),
        None,
    )
    .await
    .map_err(|e| format!("Encrypted attachment upload failed (not sent unencrypted): {e}"))?;

    let file_tags = nostrblue_protocol::nip17_media::build_nip17_file_tags_with_options(
        &clean_mime,
        &encrypted,
        &nostrblue_protocol::nip17_media::Nip17FileTagOptions {
            dim: dim.as_deref(),
            blurhash: blurhash.as_deref(),
            thumbhash: thumbhash.as_deref(),
            filename: (!filename.trim().is_empty()).then_some(filename.trim()),
            ..Default::default()
        },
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

/// Build a clean NIP-17 kind-7 private reaction rumor (without NIP-89 client
/// tags), preserving optional NIP-30 `["emoji", shortcode, url]` tags for
/// custom emoji reactions.
pub(crate) fn build_nip17_reaction_rumor(
    sender_pk: PublicKey,
    recipients: &[PublicKey],
    target_rumor_id: EventId,
    emoji: &str,
    custom_emoji: Option<(&str, &str)>,
) -> UnsignedEvent {
    use nostr::event::{EventBuilder, FinalizeUnsignedEvent, Tag};
    let content = {
        let trimmed = emoji.trim();
        if trimmed.is_empty() {
            "+".to_string()
        } else {
            trimmed.to_string()
        }
    };
    let mut tags: Vec<Tag> = recipients.iter().map(|pk| Tag::public_key(*pk)).collect();
    tags.push(Tag::event(target_rumor_id));
    if let Some((shortcode, url_str)) = custom_emoji {
        let sc = shortcode.trim();
        let url = url_str.trim();
        if crate::utils::custom_emoji::is_valid_shortcode(sc)
            && nostrblue_protocol::validation::is_public_media_url(url)
        {
            tags.push(Tag::custom("emoji", [sc.to_string(), url.to_string()]));
        }
    }
    let mut rumor = EventBuilder::new(Kind::Reaction, content)
        .tags(tags)
        .finalize_unsigned(sender_pk);
    rumor.ensure_id();
    rumor
}

/// Build a clean NIP-17 gift-wrapped private NIP-09 (`kind:5`) deletion rumor
/// carrying recipient `p` tags, target rumor `e` tags, and optional `k` kind tag.
pub(crate) fn build_nip17_deletion_rumor(
    sender_pk: PublicKey,
    recipients: &[PublicKey],
    target_rumor_ids: &[EventId],
    target_kind: Option<Kind>,
    reason: Option<&str>,
) -> UnsignedEvent {
    use nostr::event::{EventBuilder, FinalizeUnsignedEvent, Tag};
    let mut tags: Vec<Tag> = recipients.iter().map(|pk| Tag::public_key(*pk)).collect();
    for id in target_rumor_ids {
        tags.push(Tag::event(*id));
    }
    if let Some(kind) = target_kind {
        tags.push(Tag::custom("k", [kind.as_u16().to_string()]));
    }
    let content = reason.map(str::trim).unwrap_or("").to_string();
    let mut rumor = EventBuilder::new(Kind::EventDeletion, content)
        .tags(tags)
        .finalize_unsigned(sender_pk);
    rumor.ensure_id();
    rumor
}

fn parse_conversation_recipients(conversation_key: &str) -> Result<Vec<PublicKey>, String> {
    let mut recipient_pks: Vec<PublicKey> = conversation_key
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter_map(|s| PublicKey::parse(s).ok())
        .collect();
    recipient_pks.sort();
    recipient_pks.dedup();
    if recipient_pks.is_empty() {
        return Err("No valid recipients in conversation".to_string());
    }
    Ok(recipient_pks)
}

/// Wrap an identical private control rumor (`kind:7` reaction or `kind:5`
/// deletion) for every conversation peer's `10050` inbox relays AND our own
/// `10050` inbox relays. Returns `Ok(partial_warning)` once required delivery
/// succeeds, or `Err(reason)` if required delivery fails completely.
async fn deliver_private_control_rumor(
    client: &nostr_sdk::client::Client,
    signer_arc: &std::sync::Arc<dyn crate::stores::signer::BlueSigner>,
    sender_pk: PublicKey,
    recipient_pks: &[PublicKey],
    rumor: UnsignedEvent,
    action_label: &str,
) -> Result<Option<String>, String> {
    let is_self_dm = recipient_pks.iter().all(|pk| *pk == sender_pk);
    let mut enqueued_recipients = 0usize;
    let mut enqueued_self = false;
    let mut errors: Vec<String> = Vec::new();

    for &r_pk in recipient_pks {
        if r_pk == sender_pk {
            // Self copy is wrapped once below via `own_inbox_relay_urls`.
            continue;
        }
        let urls = match lookup_recipient_inbox_relays(client, r_pk).await {
            InboxRelayLookup::Found(found) if !found.is_empty() => relay_urls(&found),
            InboxRelayLookup::DiscoveryUnavailable(reason) => {
                errors.push(format!(
                    "Discovery relays unavailable while routing {action_label} ({reason})"
                ));
                continue;
            }
            InboxRelayLookup::Found(_) | InboxRelayLookup::NotConfigured => {
                errors.push(
                    "Recipient has no NIP-17 inbox relays configured (kind 10050)".to_string(),
                );
                continue;
            }
        };
        match crate::stores::signer::gift_wrap(&**signer_arc, r_pk, rumor.clone()).await {
            Ok(wrap) => {
                match crate::stores::publish_queue::enqueue_targeted(
                    wrap,
                    crate::stores::publish_queue::types::QueueEventType::DirectMessage,
                    urls,
                    std::collections::HashMap::new(),
                )
                .await
                {
                    Ok(_) => enqueued_recipients += 1,
                    Err(e) => errors.push(format!("Failed to queue {action_label}: {e}")),
                }
            }
            Err(e) => errors.push(format!("Failed to wrap {action_label}: {e}")),
        }
    }

    let own_urls = own_inbox_relay_urls(client).await;
    if !own_urls.is_empty() {
        match crate::stores::signer::gift_wrap(&**signer_arc, sender_pk, rumor).await {
            Ok(wrap) => {
                match crate::stores::publish_queue::enqueue_targeted(
                    wrap,
                    crate::stores::publish_queue::types::QueueEventType::DirectMessage,
                    own_urls,
                    std::collections::HashMap::new(),
                )
                .await
                {
                    Ok(_) => enqueued_self = true,
                    Err(e) => errors.push(format!("Failed to queue your copy of {action_label}: {e}")),
                }
            }
            Err(e) => errors.push(format!("Failed to wrap your copy of {action_label}: {e}")),
        }
    } else if is_self_dm {
        errors.push("You have no NIP-17 inbox relays configured (kind 10050)".to_string());
    }

    let delivered_required = if is_self_dm {
        enqueued_self
    } else {
        enqueued_recipients > 0
    };
    if !delivered_required {
        return Err(errors
            .into_iter()
            .next()
            .unwrap_or_else(|| format!("Failed to send private DM {action_label}")));
    }
    if !errors.is_empty() {
        return Ok(Some(format!(
            "{action_label} sent with partial delivery issues: {}",
            errors.join("; ")
        )));
    }
    Ok(None)
}

/// Send a gift-wrapped private NIP-17 reaction (kind 7 rumor) to a DM message,
/// returning the reaction rumor `EventId` so callers can target it for unreact.
pub async fn send_dm_reaction(
    conversation_key: String,
    target_rumor_id: EventId,
    emoji: String,
) -> Result<EventId, String> {
    send_dm_reaction_with_custom_emoji(conversation_key, target_rumor_id, emoji, None).await
}

/// Send a gift-wrapped private NIP-17 reaction (kind 7 rumor) supporting
/// multi-emoji reactions per sender and optional NIP-30 custom emoji tags
/// (`["emoji", shortcode, url]`).
pub async fn send_dm_reaction_with_custom_emoji(
    conversation_key: String,
    target_rumor_id: EventId,
    emoji: String,
    custom_emoji: Option<(String, String)>,
) -> Result<EventId, String> {
    let client = nostr_client::NOSTR_CLIENT
        .peek()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("No signer attached".to_string());
    }
    let signer_type = crate::stores::signer::get_signer()
        .ok_or("Failed to get signer: no signer available")?;
    let sender_pk = crate::stores::nostr_client::get_cached_pubkey()
        .map_err(|e| format!("Failed to get sender pubkey: {}", e))?;
    let recipient_pks = parse_conversation_recipients(&conversation_key)?;

    // Resolve installed NIP-30 custom emoji URL synchronously before awaiting
    // when the caller passed a `:shortcode:` string without an explicit tag.
    let resolved_custom: Option<(String, String)> = match custom_emoji {
        Some((sc, url))
            if crate::utils::custom_emoji::is_valid_shortcode(sc.trim())
                && nostrblue_protocol::validation::is_public_media_url(url.trim()) =>
        {
            Some((sc.trim().to_string(), url.trim().to_string()))
        }
        _ => {
            let trimmed = emoji.trim();
            if let Some(sc) = trimmed
                .strip_prefix(':')
                .and_then(|s| s.strip_suffix(':'))
                .filter(|s| crate::utils::custom_emoji::is_valid_shortcode(s))
                && dioxus::core::Runtime::try_current().is_some()
            {
                let map = crate::utils::custom_emoji::installed_custom_emoji_with_set();
                map.get(sc).and_then(|(url, _)| {
                    nostrblue_protocol::validation::is_public_media_url(url.trim())
                        .then(|| (sc.to_string(), url.trim().to_string()))
                })
            } else {
                None
            }
        }
    };

    let rumor = build_nip17_reaction_rumor(
        sender_pk,
        &recipient_pks,
        target_rumor_id,
        &emoji,
        resolved_custom
            .as_ref()
            .map(|(sc, url)| (sc.as_str(), url.as_str())),
    );
    let reaction_rumor_id = rumor
        .id
        .ok_or_else(|| "Failed to compute reaction rumor ID".to_string())?;
    let created_at = rumor.created_at.as_secs();
    let emoji_url = resolved_custom.as_ref().map(|(_, url)| url.clone());
    let norm_emoji = normalize_dm_reaction_emoji(&emoji);

    let signer_arc = signer_type.as_nostr_signer();
    let partial_warning = deliver_private_control_rumor(
        &client,
        &signer_arc,
        sender_pk,
        &recipient_pks,
        rumor,
        "reaction",
    )
    .await?;

    let participants: Vec<String> = recipient_pks.iter().map(|p| p.to_hex()).collect();
    upsert_dm_reaction(
        conversation_key,
        participants,
        target_rumor_id,
        DmReaction {
            rumor_id: reaction_rumor_id,
            sender: sender_pk,
            emoji: norm_emoji,
            emoji_url,
            created_at,
        },
    );

    if let Some(warn) = partial_warning {
        return Err(warn);
    }
    Ok(reaction_rumor_id)
}

/// Remove one of the signed-in user's reactions on a DM message by sending a
/// gift-wrapped private NIP-09 (`kind:5`) deletion targeting `reaction_rumor_id`.
pub async fn unreact_dm_message(
    conversation_id: String,
    target_msg_id: EventId,
    reaction_rumor_id: EventId,
) -> Result<(), String> {
    let client = nostr_client::NOSTR_CLIENT
        .peek()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("No signer attached".to_string());
    }
    let signer_type = crate::stores::signer::get_signer()
        .ok_or("Failed to get signer: no signer available")?;
    let sender_pk = crate::stores::nostr_client::get_cached_pubkey()
        .map_err(|e| format!("Failed to get sender pubkey: {}", e))?;

    if let Some(convo) = CONVERSATIONS.resolve().peek_entry(&conversation_id)
        && let Some(list) = convo.reactions.get(&target_msg_id)
        && let Some(rx) = list.iter().find(|r| r.rumor_id == reaction_rumor_id)
        && rx.sender != sender_pk
    {
        return Err("You can only remove your own reactions".to_string());
    }

    let recipient_pks = parse_conversation_recipients(&conversation_id)?;
    let rumor = build_nip17_deletion_rumor(
        sender_pk,
        &recipient_pks,
        &[reaction_rumor_id],
        Some(Kind::Reaction),
        None,
    );
    let signer_arc = signer_type.as_nostr_signer();
    let partial_warning = deliver_private_control_rumor(
        &client,
        &signer_arc,
        sender_pk,
        &recipient_pks,
        rumor,
        "unreact",
    )
    .await?;

    let participants: Vec<String> = recipient_pks.iter().map(|p| p.to_hex()).collect();
    apply_dm_deletion_tombstones(
        Some(conversation_id),
        participants,
        sender_pk,
        &[reaction_rumor_id],
    );

    if let Some(warn) = partial_warning {
        return Err(warn);
    }
    Ok(())
}

/// Delete one of the signed-in user's own NIP-17 DM messages by sending a
/// gift-wrapped private NIP-09 (`kind:5`) deletion rumor wrapped identically to
/// every peer's `10050` inbox relays and our own `10050` inbox relays.
pub async fn delete_dm_message(
    conversation_key: String,
    target_rumor_id: EventId,
) -> Result<(), String> {
    let client = nostr_client::NOSTR_CLIENT
        .peek()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("No signer attached".to_string());
    }
    let signer_type = crate::stores::signer::get_signer()
        .ok_or("Failed to get signer: no signer available")?;
    let sender_pk = crate::stores::nostr_client::get_cached_pubkey()
        .map_err(|e| format!("Failed to get sender pubkey: {}", e))?;

    let mut target_kind = Some(Kind::PrivateDirectMessage);
    if let Some(convo) = CONVERSATIONS.resolve().peek_entry(&conversation_key)
        && let Some(msg) = convo.messages.iter().find(|m| m.id() == target_rumor_id)
    {
        if msg.sender() != sender_pk {
            return Err("You can only delete your own messages".to_string());
        }
        match msg {
            ConversationMessage::Nip04 { .. } => {
                return Err(
                    "Legacy NIP-04 messages do not support NIP-17 private deletion".to_string(),
                );
            }
            ConversationMessage::Nip17 { rumor, .. } => {
                target_kind = Some(rumor.kind);
            }
        }
    }

    let recipient_pks = parse_conversation_recipients(&conversation_key)?;
    let rumor = build_nip17_deletion_rumor(
        sender_pk,
        &recipient_pks,
        &[target_rumor_id],
        target_kind,
        None,
    );
    let signer_arc = signer_type.as_nostr_signer();
    let partial_warning = deliver_private_control_rumor(
        &client,
        &signer_arc,
        sender_pk,
        &recipient_pks,
        rumor,
        "message deletion",
    )
    .await?;

    let participants: Vec<String> = recipient_pks.iter().map(|p| p.to_hex()).collect();
    apply_dm_deletion_tombstones(
        Some(conversation_key),
        participants,
        sender_pk,
        &[target_rumor_id],
    );

    if let Some(warn) = partial_warning {
        return Err(warn);
    }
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

/// Build ordered, deduplicated public HTTPS candidate URLs (primary +
/// validated `fallback` mirrors) for fetching a NIP-17 kind-15 ciphertext blob.
pub(crate) fn nip17_media_candidate_urls(
    attachment: &nostrblue_protocol::nip17_media::Nip17FileAttachment,
) -> Vec<String> {
    let mut urls = Vec::new();
    let primary = attachment.url.trim();
    if nostrblue_protocol::validation::is_public_media_url(primary) {
        urls.push(primary.to_string());
    }
    for fb in &attachment.fallback {
        let trimmed = fb.trim();
        if nostrblue_protocol::validation::is_public_media_url(trimmed)
            && !urls.iter().any(|u| u == trimmed)
        {
            urls.push(trimmed.to_string());
        }
    }
    urls
}

async fn fetch_and_decrypt_nip17_media_bounded(
    attachment: &nostrblue_protocol::nip17_media::Nip17FileAttachment,
    max_ciphertext_bytes: usize,
) -> Result<String, String> {
    use base64::engine::general_purpose::STANDARD as BASE64_STD;
    use base64::Engine;
    let candidate_urls = nip17_media_candidate_urls(attachment);
    if candidate_urls.is_empty() {
        return Err("Encrypted attachment URL is not a valid public HTTPS URL".to_string());
    }
    let http = crate::platform::http::http_client()
        .map_err(|e| format!("HTTP client error: {e}"))?;
    let mut last_err = "Failed to download encrypted media".to_string();

    for (idx, url) in candidate_urls.iter().enumerate() {
        let resp = match http.get(url).send().await {
            Ok(r) => r,
            Err(e) => {
                last_err = format!("Failed to download encrypted media: {e}");
                if idx + 1 < candidate_urls.len() {
                    log::debug!(
                        "NIP-17 encrypted media download failed on {url}, trying fallback mirror: {e}"
                    );
                }
                continue;
            }
        };
        if !resp.status().is_success() {
            last_err = format!("Attachment server returned HTTP {}", resp.status());
            if idx + 1 < candidate_urls.len() {
                log::debug!(
                    "NIP-17 encrypted media returned HTTP {} on {url}, trying fallback mirror",
                    resp.status()
                );
            }
            continue;
        }
        let ciphertext = match crate::platform::http::read_response_bytes_bounded(
            resp,
            max_ciphertext_bytes,
        )
        .await
        {
            Ok(bytes) => bytes,
            Err(e) => {
                last_err = e;
                continue;
            }
        };
        match nostrblue_protocol::nip17_media::decrypt_nip17_file(&ciphertext, attachment) {
            Ok(plaintext) => {
                let safe_mime =
                    crate::stores::social::marmot_store::sanitize_encrypted_media_mime(
                        &attachment.file_type,
                    );
                if let Some(blob_url) =
                    crate::platform::download::create_object_url(&plaintext, safe_mime)
                {
                    return Ok(blob_url);
                }
                return Ok(format!(
                    "data:{};base64,{}",
                    safe_mime,
                    BASE64_STD.encode(&plaintext)
                ));
            }
            Err(e) => {
                last_err = e;
                if idx + 1 < candidate_urls.len() {
                    log::debug!(
                        "NIP-17 encrypted media decrypt/hash failed on {url}, trying fallback mirror: {last_err}"
                    );
                }
            }
        }
    }

    Err(last_err)
}

/// Return hex pubkeys of recipients in `conversation_key` who have not
/// published NIP-17 kind-`10050` DM inbox relays.
pub async fn recipients_missing_dm_relays(conversation_key: &str) -> Vec<String> {
    check_recipients_missing_inbox_relays(conversation_key).await
}

/// Return hex pubkeys of recipients in `conversation_key` who have not
/// published NIP-17 kind-`10050` DM inbox relays.
pub async fn check_recipients_missing_inbox_relays(conversation_key: &str) -> Vec<String> {
    let Some(client) = nostr_client::NOSTR_CLIENT.peek().as_ref().cloned() else {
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
        if matches!(
            lookup_recipient_inbox_relays(&client, *pk).await,
            InboxRelayLookup::NotConfigured
        ) {
            missing.push(hex);
        }
    }
    missing
}

/// Look up cached/fetched `kind:10050` inbox relay URLs for each participant pubkey.
/// Returns `Some(relays)` when configured (`!relays.is_empty()`), `Some(vec![])` when
/// explicitly unconfigured (`NotConfigured`), or `None` when discovery was unavailable.
pub async fn fetch_participants_inbox_readiness(
    pubkeys: &[String],
) -> HashMap<String, Option<Vec<String>>> {
    let mut out = HashMap::with_capacity(pubkeys.len());
    let Some(client) = nostr_client::NOSTR_CLIENT.peek().as_ref().cloned() else {
        return out;
    };
    for raw in pubkeys {
        let Ok(pk) = PublicKey::parse(raw.trim()) else {
            continue;
        };
        let hex = pk.to_hex();
        let entry = match lookup_recipient_inbox_relays(&client, pk).await {
            InboxRelayLookup::Found(urls) => Some(relay_urls(&urls)),
            InboxRelayLookup::NotConfigured => Some(Vec::new()),
            InboxRelayLookup::DiscoveryUnavailable(_) => None,
        };
        out.insert(hex, entry);
    }
    out
}

/// Send an encrypted DM using a temporary generated key instead of the current
/// app signer. This is useful for one-off contact/reporting flows that should
/// work even when the user is not signed in.
pub async fn send_dm_with_temporary_keys(
    recipient_pubkey: String,
    content: String,
) -> Result<PublishResult, String> {
    use nostr::key::Keys;

    let client_opt = nostr_client::NOSTR_CLIENT.peek().clone();
    let recipient_pk = PublicKey::parse(&recipient_pubkey)
        .map_err(|e| format!("Invalid recipient pubkey: {}", e))?;

    let receiver_urls = match fetch_recipient_inbox_relays_unauthenticated(
        client_opt.as_deref(),
        recipient_pk,
    )
    .await
    {
        InboxRelayLookup::Found(urls) if !urls.is_empty() => relay_urls(&urls),
        InboxRelayLookup::DiscoveryUnavailable(reason) => {
            return Err(format!(
                "Could not reach discovery relays to look up recipient's NIP-17 inbox relays ({reason}). \
                 Check your connection and try again."
            ));
        }
        InboxRelayLookup::Found(_) | InboxRelayLookup::NotConfigured => {
            return Err(
                "Recipient has no inbox relays configured (NIP-17 kind 10050). \
                 They may not be able to receive private messages."
                    .to_string(),
            );
        }
    };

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

    #[test]
    fn build_nip17_deletion_rumor_emits_kind5_e_k_and_p_tags_without_client_tag() {
        let sender = Keys::generate();
        let peer_a = Keys::generate();
        let peer_b = Keys::generate();
        let target_id = EventId::from_byte_array([0x55; 32]);

        let rumor = build_nip17_deletion_rumor(
            sender.public_key(),
            &[peer_a.public_key(), peer_b.public_key()],
            &[target_id],
            Some(Kind::PrivateDirectMessage),
            None,
        );
        assert_eq!(rumor.kind, Kind::EventDeletion);
        assert!(rumor.id.is_some());
        assert!(rumor.tags.iter().all(|t| t.kind() != "client"));
        let p_tags: Vec<&str> = rumor
            .tags
            .iter()
            .filter(|t| t.kind() == "p")
            .filter_map(|t| t.content())
            .collect();
        assert_eq!(p_tags.len(), 2);
        let e_tag = rumor
            .tags
            .iter()
            .find(|t| t.kind() == "e")
            .and_then(|t| t.content());
        assert_eq!(e_tag, Some(target_id.to_hex().as_str()));
        let k_tag = rumor
            .tags
            .iter()
            .find(|t| t.kind() == "k")
            .and_then(|t| t.content());
        assert_eq!(k_tag, Some("14"));
    }

    #[test]
    fn build_nip17_reaction_rumor_preserves_valid_nip30_emoji_tag_and_rejects_unsafe_url() {
        let sender = Keys::generate();
        let peer = Keys::generate();
        let target_id = EventId::from_byte_array([0x66; 32]);

        let rumor = build_nip17_reaction_rumor(
            sender.public_key(),
            &[peer.public_key()],
            target_id,
            ":nostr:",
            Some(("nostr", "https://cdn.example.com/nostr.webp")),
        );
        assert_eq!(rumor.kind, Kind::Reaction);
        assert_eq!(rumor.content, ":nostr:");
        assert!(rumor.id.is_some());
        let emoji_tag = rumor
            .tags
            .iter()
            .find(|t| t.kind() == "emoji")
            .expect("valid NIP-30 emoji tag must be attached");
        assert_eq!(
            emoji_tag.as_slice(),
            &["emoji", "nostr", "https://cdn.example.com/nostr.webp"]
        );
        assert_eq!(
            extract_nip30_reaction_emoji_url(&rumor.content, &rumor.tags).as_deref(),
            Some("https://cdn.example.com/nostr.webp")
        );

        let unsafe_rumor = build_nip17_reaction_rumor(
            sender.public_key(),
            &[peer.public_key()],
            target_id,
            ":bad:",
            Some(("bad", "http://127.0.0.1/evil.png")),
        );
        assert!(
            unsafe_rumor.tags.iter().all(|t| t.kind() != "emoji"),
            "non-HTTPS or loopback custom emoji URLs must be rejected"
        );
    }

    #[test]
    fn nip17_media_candidate_urls_includes_validated_fallbacks_and_filters_unsafe() {
        let att = nostrblue_protocol::nip17_media::Nip17FileAttachment {
            url: "https://primary.example/blob".to_string(),
            fallback: vec![
                "https://primary.example/blob".to_string(),
                "http://insecure.example/blob".to_string(),
                "https://127.0.0.1/blob".to_string(),
                "https://mirror1.example/blob".to_string(),
                "https://mirror2.example/blob".to_string(),
            ],
            ..Default::default()
        };
        assert_eq!(
            nip17_media_candidate_urls(&att),
            vec![
                "https://primary.example/blob".to_string(),
                "https://mirror1.example/blob".to_string(),
                "https://mirror2.example/blob".to_string(),
            ]
        );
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
