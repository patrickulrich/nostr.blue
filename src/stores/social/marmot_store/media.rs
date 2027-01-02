use super::*;

/// Encrypt one or more attachments under Marmot `encrypted-media-v2` (or V1
/// fallback) bound to the group's exact [`EpochPin`] and member roster
/// (`only_to_members`), upload each ciphertext via a fresh throw-away ephemeral
/// Blossom keypair, and send ONE inner `kind 9` carrying all `imeta` tags.
pub async fn send_group_media_batch(
    mls_group_id_hex: &str,
    items: Vec<(Vec<u8>, String, String)>,
    caption: String,
    reply_to: Option<String>,
) -> Result<DecryptedMarmotMessage, String> {
    use nostrblue_protocol::marmot_media::{
        BLOSSOM_LOCATOR_KIND_V1, MarmotMediaAttachment, encrypt_marmot_media_v1,
        encrypt_marmot_media_v2, v1_blossom_locator_matches_hash,
    };

    if items.is_empty() {
        return Err("No attachments provided".to_string());
    }

    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }

    // Prepare stripped bytes + image placeholder metadata once across retries.
    struct PreparedGroupMediaItem {
        cleaned: Vec<u8>,
        clean_name: String,
        clean_mime: String,
        dim: Option<String>,
        thumbhash: Option<String>,
    }
    let mut prepared: Vec<PreparedGroupMediaItem> = Vec::with_capacity(items.len());
    for (bytes, filename, mime_type) in items {
        let clean_name = if filename.trim().is_empty() {
            "attachment.bin".to_string()
        } else {
            filename.trim().to_string()
        };
        let clean_mime = if mime_type.trim().is_empty() {
            "application/octet-stream".to_string()
        } else {
            mime_type.trim().to_string()
        };
        let cleaned = nostrblue_protocol::media_strip::strip_media_metadata_strict(
            &bytes,
            &clean_mime,
            false,
        )?;
        let (dim, _blurhash_omitted, thumbhash) =
            crate::stores::blossom_store::extract_image_placeholder_meta(&cleaned, &clean_mime)
                .await;
        prepared.push(PreparedGroupMediaItem {
            cleaned,
            clean_name,
            clean_mime,
            dim,
            thumbhash,
        });
    }

    let group_blossom_endpoints: Vec<String> = MARMOT_GROUPS
        .peek()
        .iter()
        .find(|g| g.mls_group_id_hex == mls_group_id_hex)
        .map(|g| g.blossom_endpoints.clone())
        .unwrap_or_default();

    // Bounded retry (up to 3 attempts) if a concurrent commit advances or
    // unsettles the epoch between `GetEpochPin` + Blossom upload and MLS send.
    const MAX_EPOCH_PIN_ATTEMPTS: usize = 3;
    let mut last_err = String::new();
    for attempt in 0..MAX_EPOCH_PIN_ATTEMPTS {
        if !auth_store::session_current(session_gen) {
            return Err("Account session changed".to_string());
        }
        let pin = match call_marmot_engine(MarmotWorkerRequest::GetEpochPin {
            mls_group_id_hex: mls_group_id_hex.to_string(),
        })
        .await?
        {
            MarmotWorkerResponse::EpochPin(p) => p,
            _ => return Err("Unexpected response from Marmot GetEpochPin".to_string()),
        };

        let mut media_secret = zeroize::Zeroizing::new([0u8; 32]);
        let decoded = hex::decode(&pin.media_secret_hex)
            .map_err(|e| format!("Invalid MLS media secret hex: {e}"))?;
        if decoded.len() != 32 {
            return Err("Invalid MLS media secret length".to_string());
        }
        media_secret.copy_from_slice(&decoded);

        let mut tags: Vec<Vec<String>> = Vec::with_capacity(prepared.len() + 3);
        for PreparedGroupMediaItem {
            cleaned,
            clean_name,
            clean_mime,
            dim,
            thumbhash,
        } in &prepared
        {
            let encrypted = {
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let sec = *media_secret;
                    let pt = cleaned.clone();
                    let mime = clean_mime.clone();
                    let name = clean_name.clone();
                    let use_v2 = pin.encrypted_media_v2;
                    tokio::task::spawn_blocking(move || {
                        if use_v2 {
                            encrypt_marmot_media_v2(&sec, &pt, &mime, &name)
                        } else {
                            encrypt_marmot_media_v1(&sec, &pt, &mime, &name)
                        }
                    })
                    .await
                    .map_err(|e| format!("Encrypted media worker failed: {e}"))??
                }
                #[cfg(target_arch = "wasm32")]
                {
                    crate::platform::timer::sleep_ms(0).await;
                    if pin.encrypted_media_v2 {
                        encrypt_marmot_media_v2(&media_secret, cleaned, clean_mime, clean_name)?
                    } else {
                        encrypt_marmot_media_v1(&media_secret, cleaned, clean_mime, clean_name)?
                    }
                }
            };

            let mut uploaded_url: Option<String> = None;
            let mut upload_err = String::new();
            let ephemeral_keys = Keys::generate();
            for ep in &group_blossom_endpoints {
                match crate::stores::blossom_store::upload_raw_blob_with_signer(
                    encrypted.ciphertext.clone(),
                    "application/octet-stream".to_string(),
                    Some(ep.clone()),
                    &ephemeral_keys,
                )
                .await
                {
                    Ok(url) if nostrblue_protocol::validation::is_public_media_url(&url) => {
                        uploaded_url = Some(url);
                        break;
                    }
                    Ok(bad) => upload_err = format!("Non-public Blossom URL returned: {bad}"),
                    Err(e) => upload_err = e,
                }
            }
            let uploaded_url = match uploaded_url {
                Some(url) => url,
                None => crate::stores::blossom_store::upload_encrypted_blob_ephemeral(
                    encrypted.ciphertext,
                    group_blossom_endpoints.first().cloned(),
                )
                .await
                .map_err(|e| {
                    format!(
                        "Encrypted attachment upload failed (not sent unencrypted): {upload_err}; {e}"
                    )
                })?,
            };

            if !pin.encrypted_media_v2
                && !v1_blossom_locator_matches_hash(&uploaded_url, &encrypted.ciphertext_sha256_hex)
            {
                return Err(format!(
                    "Blossom upload URL does not carry matching encrypted-media-v1 SHA-256 hash: {uploaded_url}"
                ));
            }

            let attachment = MarmotMediaAttachment {
                version: encrypted.version,
                locators: vec![(BLOSSOM_LOCATOR_KIND_V1.to_string(), uploaded_url)],
                ciphertext_sha256: encrypted.ciphertext_sha256_hex,
                plaintext_sha256: encrypted.plaintext_sha256_hex,
                nonce_hex: encrypted.nonce_hex,
                media_type: encrypted.canonical_mime,
                filename: encrypted.filename,
                dim: dim.clone(),
                thumbhash: thumbhash.clone(),
            };
            tags.push(attachment.build_imeta_tag());
        }

        if let Some(ref reply_id) = reply_to
            && !reply_id.trim().is_empty()
        {
            tags.extend(nostrblue_protocol::marmot_types::build_marmot_reply_tags(
                reply_id,
            ));
        }

        match send_app_event_pinned(
            mls_group_id_hex,
            KIND_INNER_CHAT_RUMOR,
            caption.trim(),
            tags,
            Some(pin.epoch),
            Some(pin.identity_hex),
            Some(pin.member_pubkeys),
        )
        .await
        {
            Ok(msg) => return Ok(msg),
            Err(err)
                if attempt + 1 < MAX_EPOCH_PIN_ATTEMPTS
                    && (err.contains("app_message_epoch_mismatch")
                        || err.contains("app_message_epoch_unsettled")
                        || err.contains("MLS epoch changed")) =>
            {
                log::info!(
                    "Marmot media send hit epoch pin mismatch on attempt {}; re-pinning and retrying",
                    attempt + 1
                );
                last_err = err;
                crate::platform::timer::sleep(Duration::from_millis(250)).await;
            }
            Err(err) => return Err(err),
        }
    }
    Err(last_err)
}

/// Encrypt an attachment under Marmot `encrypted-media-v2` bound to the group's
/// exact [`EpochPin`] and member roster (`only_to_members`), upload ciphertext
/// via throw-away ephemeral Blossom auth, and send an inner `kind 9` with `imeta`.
pub async fn send_group_media(
    mls_group_id_hex: &str,
    bytes: Vec<u8>,
    filename: String,
    mime_type: String,
    caption: String,
    reply_to: Option<String>,
) -> Result<DecryptedMarmotMessage, String> {
    send_group_media_batch(
        mls_group_id_hex,
        vec![(bytes, filename, mime_type)],
        caption,
        reply_to,
    )
    .await
}

const MAX_CUSTOM_EMOJI_BYTES: usize = 2 * 1024 * 1024;

fn sniff_custom_emoji_image_mime(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(("image/png", "png"))
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(("image/jpeg", "jpg"))
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(("image/gif", "gif"))
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(("image/webp", "webp"))
    } else {
        None
    }
}

/// Encrypt a custom emoji reaction artwork under MIP-04 `encrypted-media-v2`
/// (after strict metadata stripping + ephemeral Blossom upload) and emit a
/// canonical inner `kind 7` reaction carrying `content = ":<shortcode>:"`,
/// `["e", target_event_id]`, `["imeta", ...]`, AND `["emoji", shortcode, encrypted_blossom_locator_url]`
/// matching the `imeta` locator so MDK classifies it as `AttachmentRole::InlineEmoji` (`Phase 0.4`).
pub async fn send_group_custom_reaction(
    mls_group_id_hex: &str,
    target_event_id: &str,
    shortcode: &str,
    emoji_url: &str,
) -> Result<DecryptedMarmotMessage, String> {
    use nostrblue_protocol::marmot_media::{
        BLOSSOM_LOCATOR_KIND_V1, MarmotMediaAttachment, encrypt_marmot_media_v1,
        encrypt_marmot_media_v2, v1_blossom_locator_matches_hash,
    };

    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let clean_shortcode = shortcode.trim().trim_matches(':');
    if clean_shortcode.is_empty()
        || clean_shortcode.len() > 64
        || !clean_shortcode
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err("Invalid custom emoji shortcode".to_string());
    }
    let clean_target = target_event_id.trim();
    if clean_target.is_empty() {
        return Err("Missing reaction target event ID".to_string());
    }
    let clean_url = emoji_url.trim();
    if !nostrblue_protocol::validation::is_public_media_url(clean_url) {
        return Err("Custom emoji URL must be a public HTTPS media URL".to_string());
    }

    let raw_bytes =
        crate::stores::blossom_store::download_public_blob_unauthenticated(clean_url, None)
            .await
            .map_err(|e| format!("Failed downloading custom emoji artwork: {e}"))?;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    if raw_bytes.is_empty() || raw_bytes.len() > MAX_CUSTOM_EMOJI_BYTES {
        return Err("Custom emoji artwork exceeds 2 MiB limit or is empty".to_string());
    }
    let (mime_type, ext) = sniff_custom_emoji_image_mime(&raw_bytes).ok_or_else(|| {
        "Unsupported custom emoji format (only PNG, JPEG, GIF, and WebP are permitted)".to_string()
    })?;
    let cleaned =
        nostrblue_protocol::media_strip::strip_media_metadata_strict(&raw_bytes, mime_type, false)?;
    let (dim, _blurhash_omitted, thumbhash) =
        crate::stores::blossom_store::extract_image_placeholder_meta(&cleaned, mime_type).await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let filename = format!("{clean_shortcode}.{ext}");
    let group_blossom_endpoints: Vec<String> = MARMOT_GROUPS
        .peek()
        .iter()
        .find(|g| g.mls_group_id_hex == mls_group_id_hex)
        .map(|g| g.blossom_endpoints.clone())
        .unwrap_or_default();

    const MAX_EPOCH_PIN_ATTEMPTS: usize = 3;
    let mut last_err = String::new();
    for attempt in 0..MAX_EPOCH_PIN_ATTEMPTS {
        if !auth_store::session_current(session_gen) {
            return Err("Account session changed".to_string());
        }
        let pin = match call_marmot_engine(MarmotWorkerRequest::GetEpochPin {
            mls_group_id_hex: mls_group_id_hex.to_string(),
        })
        .await?
        {
            MarmotWorkerResponse::EpochPin(p) => p,
            _ => return Err("Unexpected response from Marmot GetEpochPin".to_string()),
        };

        let mut media_secret = zeroize::Zeroizing::new([0u8; 32]);
        let decoded = hex::decode(&pin.media_secret_hex)
            .map_err(|e| format!("Invalid MLS media secret hex: {e}"))?;
        if decoded.len() != 32 {
            return Err("Invalid MLS media secret length".to_string());
        }
        media_secret.copy_from_slice(&decoded);

        let encrypted = if pin.encrypted_media_v2 {
            encrypt_marmot_media_v2(&media_secret, &cleaned, mime_type, &filename)?
        } else {
            encrypt_marmot_media_v1(&media_secret, &cleaned, mime_type, &filename)?
        };

        let mut uploaded_url: Option<String> = None;
        let mut upload_err = String::new();
        let ephemeral_keys = Keys::generate();
        for ep in &group_blossom_endpoints {
            match crate::stores::blossom_store::upload_raw_blob_with_signer(
                encrypted.ciphertext.clone(),
                "application/octet-stream".to_string(),
                Some(ep.clone()),
                &ephemeral_keys,
            )
            .await
            {
                Ok(url) if nostrblue_protocol::validation::is_public_media_url(&url) => {
                    uploaded_url = Some(url);
                    break;
                }
                Ok(bad) => upload_err = format!("Non-public Blossom URL returned: {bad}"),
                Err(e) => upload_err = e,
            }
        }
        let uploaded_url = match uploaded_url {
            Some(url) => url,
            None => crate::stores::blossom_store::upload_encrypted_blob_ephemeral(
                encrypted.ciphertext,
                group_blossom_endpoints.first().cloned(),
            )
            .await
            .map_err(|e| {
                format!(
                    "Encrypted custom emoji upload failed (not sent unencrypted): {upload_err}; {e}"
                )
            })?,
        };
        if !auth_store::session_current(session_gen) {
            return Err("Account session changed".to_string());
        }

        if !pin.encrypted_media_v2
            && !v1_blossom_locator_matches_hash(&uploaded_url, &encrypted.ciphertext_sha256_hex)
        {
            return Err(format!(
                "Blossom upload URL does not carry matching encrypted-media-v1 SHA-256 hash: {uploaded_url}"
            ));
        }

        let attachment = MarmotMediaAttachment {
            version: encrypted.version,
            locators: vec![(BLOSSOM_LOCATOR_KIND_V1.to_string(), uploaded_url.clone())],
            ciphertext_sha256: encrypted.ciphertext_sha256_hex,
            plaintext_sha256: encrypted.plaintext_sha256_hex,
            nonce_hex: encrypted.nonce_hex,
            media_type: encrypted.canonical_mime,
            filename: encrypted.filename,
            dim: dim.clone(),
            thumbhash: thumbhash.clone(),
        };

        let content = format!(":{clean_shortcode}:");
        let tags = vec![
            vec!["e".to_string(), clean_target.to_string()],
            attachment.build_imeta_tag(),
            vec![
                "emoji".to_string(),
                clean_shortcode.to_string(),
                uploaded_url,
            ],
        ];

        match send_app_event_pinned(
            mls_group_id_hex,
            KIND_INNER_REACTION,
            &content,
            tags,
            Some(pin.epoch),
            Some(pin.identity_hex),
            Some(pin.member_pubkeys),
        )
        .await
        {
            Ok(msg) => return Ok(msg),
            Err(err)
                if attempt + 1 < MAX_EPOCH_PIN_ATTEMPTS
                    && (err.contains("app_message_epoch_mismatch")
                        || err.contains("app_message_epoch_unsettled")
                        || err.contains("MLS epoch changed")) =>
            {
                last_err = err;
                crate::platform::timer::sleep(Duration::from_millis(250)).await;
            }
            Err(err) => return Err(err),
        }
    }
    Err(last_err)
}

pub(super) fn is_pubkey_blocked_in_cache(pubkey: &str, fail_closed_when_unloaded: bool) -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return fail_closed_when_unloaded;
    }
    if let Some(entry) = nostr_client::MUTE_LIST_CACHE.peek().as_ref() {
        return nostr_client::is_user_blocked_cached(pubkey, &entry.blocked_users)
            .unwrap_or(fail_closed_when_unloaded);
    }
    if fail_closed_when_unloaded {
        nostr_client::ensure_mute_list_hydrated();
        return true;
    }
    false
}

/// Returns `true` when any cached message in the group carrying an `imeta` tag
/// bound to `ciphertext_sha256` was authored by a blocked sender (`P2-40`).
pub(super) fn attachment_sender_is_blocked(
    cached_msgs: &[DecryptedMarmotMessage],
    ciphertext_sha256: &str,
    is_blocked: impl Fn(&str) -> bool,
) -> bool {
    let target = ciphertext_sha256.trim().to_ascii_lowercase();
    if target.is_empty() {
        return false;
    }
    for msg in cached_msgs {
        let carries_attachment = msg.tags.iter().any(|tag| {
            tag.first().map(String::as_str) == Some("imeta")
                && tag
                    .iter()
                    .any(|field| field.to_ascii_lowercase().contains(&target))
        });
        if carries_attachment
            && !msg.sender_pubkey_hex.is_empty()
            && is_blocked(&msg.sender_pubkey_hex)
        {
            return true;
        }
    }
    false
}

/// Store-level zero-fetch privacy wall shared by both encrypted attachment and
/// `0x8002` group avatar downloads. Resolves any `ReInit` successor chain with
/// cycle protection and refuses fetches whenever the group is unknown, pending
/// invitation confirmation, removed, disbanded, or a 1:1 DM with a blocked peer.
pub(super) fn group_allows_remote_media_fetch(mls_group_id_hex: &str) -> Result<MarmotGroupSummary, String> {
    let groups = MARMOT_GROUPS.peek();
    let mut current_id = mls_group_id_hex.to_ascii_lowercase();
    let mut visited: HashSet<String> = HashSet::new();
    let mut resolved: Option<MarmotGroupSummary> = None;
    while visited.insert(current_id.clone()) {
        let Some(g) = groups
            .iter()
            .find(|g| g.mls_group_id_hex.eq_ignore_ascii_case(&current_id))
        else {
            break;
        };
        let next = g
            .reinit_successor_group_id_hex
            .as_deref()
            .map(str::to_ascii_lowercase);
        resolved = Some(g.clone());
        match next {
            Some(succ) if !succ.is_empty() => current_id = succ,
            _ => break,
        }
    }
    let group = resolved.ok_or_else(|| {
        "Refusing to fetch encrypted media for an unknown MLS group".to_string()
    })?;
    if group.pending_confirmation {
        return Err(
            "Refusing to fetch remote media before you accept this group invitation".to_string(),
        );
    }
    if group.is_removed || group.lifecycle == GroupLifecycle::Disbanded {
        return Err(
            "Refusing to fetch remote media for a removed or disbanded group".to_string(),
        );
    }
    let our_pk = auth_store::get_pubkey().unwrap_or_default();
    let others: Vec<&str> = group
        .members
        .iter()
        .map(String::as_str)
        .filter(|pk| our_pk.is_empty() || !pk.eq_ignore_ascii_case(&our_pk))
        .collect();
    if others.len() == 1 && is_pubkey_blocked_in_cache(others[0], true) {
        return Err("Refusing to fetch remote media from a blocked contact".to_string());
    }
    Ok(group)
}

/// Download a Marmot encrypted attachment from its `blossom-v1` locator(s),
/// verify `ciphertext_sha256`, decrypt via target-message + current + retained
/// MLS `encrypted-media` exporter secrets, and return the raw decrypted bytes.
///
/// Refuses automatic or uninvited media fetches for pending, removed,
/// disbanded, blocked-peer, or unknown groups, and enforces dial-safe public
/// HTTPS checks on every locator URL.
pub async fn fetch_and_decrypt_group_media_bytes(
    mls_group_id_hex: &str,
    attachment: &nostrblue_protocol::marmot_media::MarmotMediaAttachment,
) -> Result<Vec<u8>, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let allowed_group = group_allows_remote_media_fetch(mls_group_id_hex)?;

    // For `>= 3`-member groups (after `pending_confirmation` & 1:1 checks above),
    // also enforce per-message blocked-author zero-fetch protection before touching
    // cache or network (`P2-40`).
    let cached_msgs = peek_group_messages(mls_group_id_hex);
    if allowed_group.members.len() >= 3
        && attachment_sender_is_blocked(&cached_msgs, &attachment.ciphertext_sha256, |pk| {
            is_pubkey_blocked_in_cache(pk, true)
        })
    {
        return Err("Refusing to fetch remote media from a blocked sender".to_string());
    }

    let cache_key = (
        mls_group_id_hex.to_string(),
        attachment.ciphertext_sha256.to_ascii_lowercase(),
    );
    // 0. Fast path: bounded in-memory decrypted media cache (deduped across rerenders/emoji).
    if let Ok(mut cache) = decrypted_media_cache_lock().lock()
        && let Some(hit) = cache.get(&cache_key)
    {
        return Ok(hit.clone());
    }

    // Deduplicate concurrent fetches for the exact same `(group, ciphertext_sha256)`
    // and bound total concurrent Blossom downloads via a 4-permit semaphore.
    let key_lock = media_fetch_lock(&cache_key);
    let _key_guard = key_lock.lock().await;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    if let Ok(mut cache) = decrypted_media_cache_lock().lock()
        && let Some(hit) = cache.get(&cache_key)
    {
        return Ok(hit.clone());
    }
    let _permit = media_download_semaphore()
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| "Media download semaphore closed".to_string())?;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }

    let mut imported_file_keys: Vec<zeroize::Zeroizing<[u8; 32]>> = Vec::new();
    let mut seen_file_keys: HashSet<[u8; 32]> = HashSet::new();
    for msg in &cached_msgs {
        for tag in &msg.tags {
            if tag.first().map(String::as_str) == Some("marmot_file_key")
                && let (Some(sha), Some(raw_key)) = (tag.get(1), tag.get(2))
                && sha.eq_ignore_ascii_case(&attachment.ciphertext_sha256)
            {
                let trimmed = raw_key.trim();
                let decoded_opt = if trimmed.len() == 64
                    && trimmed.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    hex::decode(trimmed).ok()
                } else {
                    BASE64_STD.decode(trimmed.as_bytes()).ok()
                };
                if let Some(bytes) = decoded_opt
                    && bytes.len() == 32
                {
                    let mut raw = [0u8; 32];
                    raw.copy_from_slice(&bytes);
                    if seen_file_keys.insert(raw) {
                        imported_file_keys.push(zeroize::Zeroizing::new(raw));
                    }
                }
            }
        }
    }

    let mut candidates: Vec<(u64, zeroize::Zeroizing<[u8; 32]>)> = Vec::new();
    let mut seen_pairs: HashSet<(u64, [u8; 32])> = HashSet::new();
    let mut push_secret = |ep: u64, secret_hex: &str| {
        if let Ok(decoded) = hex::decode(secret_hex)
            && decoded.len() == 32
        {
            let mut raw = [0u8; 32];
            raw.copy_from_slice(&decoded);
            if seen_pairs.insert((ep, raw)) {
                candidates.push((ep, zeroize::Zeroizing::new(raw)));
            }
        }
    };

    // 1. Prioritize the target message's own cached `media_secret_hex` FIRST
    //    (matching by attachment `ciphertext_sha256`) so decryption succeeds in
    //    one AEAD attempt even after epoch forks or anchor pruning.
    for msg in &cached_msgs {
        if let Some(ref secret_hex) = msg.media_secret_hex
            && msg.tags.iter().any(|tag| {
                tag.first().map(String::as_str) == Some("imeta")
                    && tag
                        .iter()
                        .any(|field| field.contains(&attachment.ciphertext_sha256))
            })
        {
            push_secret(msg.epoch, secret_hex);
        }
    }

    // 2. Append live and retained anchor secrets from MDK.
    if let Ok(MarmotWorkerResponse::CandidateMediaSecrets { secrets }) = call_marmot_engine(
        MarmotWorkerRequest::CandidateMediaSecrets {
            mls_group_id_hex: mls_group_id_hex.to_string(),
        },
    )
    .await
    {
        if !auth_store::session_current(session_gen) {
            return Err("Account session changed".to_string());
        }
        for (ep, secret_hex) in secrets {
            push_secret(ep, &secret_hex);
        }
    }
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }

    // 3. Append any remaining distinct per-message secrets (preserving multiple
    //    different secrets at the same epoch number across forks/ReInit).
    for msg in &cached_msgs {
        if let Some(ref secret_hex) = msg.media_secret_hex {
            push_secret(msg.epoch, secret_hex);
        }
    }

    let is_v1 = attachment.version == nostrblue_protocol::marmot_media::ENCRYPTED_MEDIA_VERSION_V1;
    let urls: Vec<String> = attachment
        .blossom_urls()
        .into_iter()
        .filter(|u| {
            nostrblue_protocol::validation::is_public_media_url(u)
                && (!is_v1
                    || nostrblue_protocol::marmot_media::v1_blossom_locator_matches_hash(
                        u,
                        &attachment.ciphertext_sha256,
                    ))
        })
        .collect();
    if urls.is_empty() {
        return Err(if is_v1 {
            "encrypted-media-v1 attachment has no dial-safe public HTTPS blossom-v1 locator URL bound to ciphertext_sha256"
                .to_string()
        } else {
            "Attachment has no dial-safe public HTTPS blossom-v1 locator URL".to_string()
        });
    }

    let mut ciphertext = None;
    let mut last_err = String::from("Failed to download encrypted attachment");
    for url in urls {
        if !auth_store::session_current(session_gen) {
            return Err("Account session changed".to_string());
        }
        match crate::stores::blossom_store::download_public_blob_unauthenticated(
            &url,
            Some(&attachment.ciphertext_sha256),
        )
        .await
        {
            Ok(bytes) => {
                ciphertext = Some(bytes);
                break;
            }
            Err(e) => last_err = e,
        }
    }
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let ciphertext = ciphertext.ok_or(last_err)?;

    // Try direct per-file imported keys (from `kind 473` history sync) first,
    // falling back to epoch exporter secrets when absent or unmatched.
    // Offload ChaCha20-Poly1305 + SHA-256 decryption onto `spawn_blocking` on
    // native so multi-MB videos/images never stall UI frames, and yield once on WASM.
    let decrypted = {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let att_owned = attachment.clone();
            tokio::task::spawn_blocking(move || {
                let mut direct_err: Option<String> = None;
                for fk in &imported_file_keys {
                    match nostrblue_protocol::marmot_media::decrypt_marmot_media_with_file_key(
                        fk,
                        &ciphertext,
                        &att_owned,
                    ) {
                        Ok(pt) => return Ok(pt),
                        Err(e) => direct_err = Some(e),
                    }
                }
                nostrblue_protocol::marmot_media::decrypt_marmot_media(
                    &candidates,
                    &ciphertext,
                    &att_owned,
                )
                .map_err(|e| direct_err.unwrap_or(e))
            })
            .await
            .map_err(|e| format!("Encrypted media decrypt worker failed: {e}"))??
        }
        #[cfg(target_arch = "wasm32")]
        {
            crate::platform::timer::sleep_ms(0).await;
            let mut decrypted_opt: Option<Vec<u8>> = None;
            let mut direct_err: Option<String> = None;
            for fk in &imported_file_keys {
                match nostrblue_protocol::marmot_media::decrypt_marmot_media_with_file_key(
                    fk,
                    &ciphertext,
                    attachment,
                ) {
                    Ok(pt) => {
                        decrypted_opt = Some(pt);
                        break;
                    }
                    Err(e) => direct_err = Some(e),
                }
            }
            match decrypted_opt {
                Some(pt) => pt,
                None => match nostrblue_protocol::marmot_media::decrypt_marmot_media(
                    &candidates,
                    &ciphertext,
                    attachment,
                ) {
                    Ok(pt) => pt,
                    Err(e) => return Err(direct_err.unwrap_or(e)),
                },
            }
        }
    };
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    if decrypted.len() <= DECRYPTED_MEDIA_CACHE_MAX_ITEM_BYTES
        && let Ok(mut cache) = decrypted_media_cache_lock().lock()
    {
        cache.put(cache_key, decrypted.clone());
    }
    Ok(decrypted)
}

/// Encrypt a group avatar under `0x8002` (`marmot-group-image-v1`), upload
/// ciphertext to Blossom signed by its ephemeral `image_upload_key`, and commit
/// the `0x8002` component to the MLS group.
pub async fn upload_and_set_group_avatar(
    mls_group_id_hex: &str,
    plaintext_bytes: Vec<u8>,
    media_type: String,
) -> Result<MarmotGroupSummary, String> {
    ensure_initialized_async().await?;
    let cleaned = nostrblue_protocol::media_strip::strip_media_metadata_strict(
        &plaintext_bytes,
        &media_type,
        false,
    )?;
    let prep = match call_marmot_engine(MarmotWorkerRequest::PrepareGroupAvatar {
        plaintext_b64: BASE64_STD.encode(&cleaned),
        media_type,
    })
    .await?
    {
        MarmotWorkerResponse::PreparedGroupAvatar(p) => p,
        _ => return Err("Unexpected response from Marmot PrepareGroupAvatar".to_string()),
    };

    let ciphertext = BASE64_STD
        .decode(prep.ciphertext_b64.as_bytes())
        .map_err(|e| format!("Invalid prepared avatar ciphertext: {e}"))?;
    let upload_secret_bytes = hex::decode(&prep.image_upload_key_hex)
        .map_err(|e| format!("Invalid prepared avatar upload key: {e}"))?;
    let sk = SecretKey::from_slice(&upload_secret_bytes)
        .map_err(|e| format!("Invalid secp256k1 upload key: {e}"))?;
    let upload_keys = Keys::new(sk);

    let group_endpoints: Vec<String> = MARMOT_GROUPS
        .peek()
        .iter()
        .find(|g| g.mls_group_id_hex == mls_group_id_hex)
        .map(|g| g.blossom_endpoints.clone())
        .unwrap_or_default();
    let mut uploaded = false;
    for ep in &group_endpoints {
        if crate::stores::blossom_store::upload_raw_blob_with_signer(
            ciphertext.clone(),
            "application/octet-stream".to_string(),
            Some(ep.clone()),
            &upload_keys,
        )
        .await
        .is_ok()
        {
            uploaded = true;
            break;
        }
    }
    if !uploaded {
        crate::stores::blossom_store::upload_encrypted_blob_with_keys(
            ciphertext,
            &upload_keys,
            group_endpoints.first().cloned(),
        )
        .await?;
    }

    update_group_settings(
        mls_group_id_hex,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        Some(Some(prep)),
        false,
    )
    .await
}

/// Clear both encrypted (`0x8002`) and URL (`0x8007`) group avatars atomically.
pub async fn clear_group_avatar(mls_group_id_hex: &str) -> Result<MarmotGroupSummary, String> {
    update_group_settings(
        mls_group_id_hex,
        None,
        None,
        None,
        None,
        None,
        Some(None),
        None,
        None,
        Some(None),
        false,
    )
    .await
}

/// Download and decrypt a group's `0x8002` encrypted Blossom avatar into raw
/// verified bytes plus sanitized MIME type.
pub async fn fetch_and_decrypt_group_avatar_bytes(
    mls_group_id_hex: &str,
) -> Result<Option<nostrblue_core::lifecycle::DecryptedGroupAvatar>, String> {
    let session_gen = auth_store::session_generation();
    ensure_initialized_async().await?;
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let group = group_allows_remote_media_fetch(mls_group_id_hex)?;
    let Some(hash_hex) = group.encrypted_avatar_hash_hex else {
        return Ok(None);
    };

    let mut servers = group.blossom_endpoints;
    for fallback in crate::stores::blossom_store::get_servers() {
        if !servers.contains(&fallback) {
            servers.push(fallback);
        }
    }
    if servers.is_empty() {
        servers.push(crate::stores::blossom_store::DEFAULT_SERVER.to_string());
    }

    let mut ciphertext = None;
    let mut last_err = "Failed to download encrypted group avatar".to_string();
    for server in servers {
        if !auth_store::session_current(session_gen) {
            return Err("Account session changed".to_string());
        }
        let base = server.trim_end_matches('/');
        let url = format!("{base}/{hash_hex}");
        match crate::stores::blossom_store::download_public_blob_unauthenticated(
            &url,
            Some(&hash_hex),
        )
        .await
        {
            Ok(bytes) => {
                ciphertext = Some(bytes);
                break;
            }
            Err(e) => last_err = e,
        }
    }
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let ciphertext = ciphertext.ok_or(last_err)?;

    let (plaintext_b64, media_type) = match call_marmot_engine(
        MarmotWorkerRequest::DecryptGroupAvatar {
            mls_group_id_hex: mls_group_id_hex.to_string(),
            ciphertext_b64: BASE64_STD.encode(&ciphertext),
        },
    )
    .await?
    {
        MarmotWorkerResponse::DecryptedGroupAvatar {
            plaintext_b64,
            media_type,
        } => (plaintext_b64, media_type),
        _ => return Err("Unexpected response from Marmot DecryptGroupAvatar".to_string()),
    };
    if !auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }

    let safe_mime = sanitize_encrypted_media_mime(&media_type).to_string();
    let bytes = BASE64_STD
        .decode(plaintext_b64.as_bytes())
        .map_err(|e| format!("Invalid decrypted avatar bytes: {e}"))?;
    Ok(Some(nostrblue_core::lifecycle::DecryptedGroupAvatar {
        bytes,
        mime_type: safe_mime,
    }))
}

/// Strict allowlist for decrypted encrypted-media MIME types so active content
/// such as `image/svg+xml` or injected `;`/`,` parameters can never be
/// rendered inside a `data:` URI.
pub(crate) fn sanitize_encrypted_media_mime(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "image/png" => "image/png",
        "image/jpeg" | "image/jpg" => "image/jpeg",
        "image/gif" => "image/gif",
        "image/webp" => "image/webp",
        "image/avif" => "image/avif",
        "image/bmp" => "image/bmp",
        "video/mp4" => "video/mp4",
        "video/webm" => "video/webm",
        "video/quicktime" => "video/quicktime",
        "video/ogg" => "video/ogg",
        "audio/mpeg" | "audio/mp3" => "audio/mpeg",
        "audio/ogg" => "audio/ogg",
        "audio/wav" | "audio/x-wav" => "audio/wav",
        "audio/webm" => "audio/webm",
        "audio/mp4" | "audio/aac" => "audio/mp4",
        "audio/flac" => "audio/flac",
        "application/pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_msg(sender: &str, hash: &str) -> DecryptedMarmotMessage {
        DecryptedMarmotMessage {
            event_id: "11".repeat(32),
            outer_event_id: "22".repeat(32),
            mls_group_id_hex: "aa".repeat(32),
            nostr_group_id_hex: "bb".repeat(32),
            sender_pubkey_hex: sender.to_string(),
            kind: KIND_INNER_CHAT_RUMOR,
            tags: vec![vec![
                "imeta".to_string(),
                format!("x {hash}"),
                "url https://blossom.example/blob".to_string(),
            ]],
            content: String::new(),
            created_at: 1_700_000_000,
            epoch: 1,
            expires_at: None,
            retention_seconds: 0,
            moderation_grant: None,
            invalidated: false,
            origin_commit_id: None,
            media_secret_hex: None,
        }
    }

    #[test]
    fn p2_40_is_pubkey_blocked_in_cache_fails_closed_off_runtime() {
        let pk = "cc".repeat(32);
        assert!(
            is_pubkey_blocked_in_cache(&pk, true),
            "off-runtime block check must fail closed when fail_closed_when_unloaded is true"
        );
        assert!(
            !is_pubkey_blocked_in_cache(&pk, false),
            "fail-open callers still receive false off-runtime"
        );
    }

    #[test]
    fn p2_40_attachment_sender_is_blocked_detects_blocked_author_in_group() {
        let hash = "deadbeef".repeat(8);
        let mallory = "dd".repeat(32);
        let alice = "ee".repeat(32);
        let msgs = vec![
            sample_msg(&alice, &"00".repeat(32)),
            sample_msg(&mallory, &hash.to_ascii_uppercase()),
        ];

        assert!(attachment_sender_is_blocked(&msgs, &hash, |pk| {
            pk.eq_ignore_ascii_case(&mallory)
        }));
        assert!(!attachment_sender_is_blocked(&msgs, &hash, |pk| {
            pk.eq_ignore_ascii_case(&alice)
        }));
        assert!(!attachment_sender_is_blocked(&msgs, "", |_| true));
    }
}

