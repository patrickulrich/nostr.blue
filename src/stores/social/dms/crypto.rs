use super::*;
use crate::error::NostrBlueError;
use crate::platform::{secure_storage, storage};
use crate::stores::auth_store;
use base64::Engine as _;
use lru::LruCache;
use nostr::prelude::{Event, EventId, Kind, PublicKey, UnsignedEvent};
use nostrblue_protocol::CompactSortExt;
use nostrblue_protocol::nip17_media::{
    decrypt_aes256_gcm_with_key_hex, encrypt_aes256_gcm_with_key_hex, generate_aes256_key_hex,
    KIND_ENCRYPTED_FILE_MESSAGE,
};
use serde::{Deserialize, Serialize};
use std::num::NonZeroUsize;
use std::sync::{LazyLock, Mutex, OnceLock};
use std::time::Duration;
use universal_time::Instant;

const MAX_DECRYPT_CACHE_SIZE: usize = 500;
const MAX_GIFT_WRAP_CACHE_SIZE: usize = 1000;
const MAX_AUTO_DECRYPT_RETRIES: u8 = 3;

/// Hard upper bound on untrusted DM ciphertext payloads before invoking NIP-44
/// or NIP-04 decryption, preventing pathological length / OOM allocations from
/// malicious gift wraps or legacy kind-4 events.
pub const MAX_DM_CIPHERTEXT_BYTES: usize = 512 * 1024;

const UNWRAP_INDEX_STORAGE_PREFIX: &str = "nb_dm_unwrap_index_v1:";
const UNWRAP_INDEX_KEY_PREFIX: &str = "dm_unwrap_index_key_v1:";
const MAX_UNWRAP_INDEX_ENTRIES: usize = 200;
const MAX_UNWRAP_INDEX_STORAGE_BYTES: usize = 384 * 1024;

/// Validate untrusted DM ciphertext length before passing it to NIP-44/NIP-04 decryption.
pub fn validate_untrusted_dm_ciphertext_len(content: &str) -> Result<(), String> {
    if content.len() > MAX_DM_CIPHERTEXT_BYTES {
        return Err(format!(
            "DM ciphertext exceeds {MAX_DM_CIPHERTEXT_BYTES}-byte safety limit ({} bytes)",
            content.len()
        ));
    }
    Ok(())
}

fn retry_backoff_secs(attempts: u8) -> u64 {
    match attempts {
        0 | 1 => 10,
        2 => 60,
        3 => 300,
        _ => 1_800,
    }
}

/// Cached decryption result for NIP-04 messages
pub(super) enum DecryptResult {
    Success(String),
    PermanentFailure(String),
    RetryableFailure {
        attempts: u8,
        next_retry_at: Instant,
    },
}

/// Cached unwrap result for NIP-59 kind-1059 gift wraps (shared between
/// NIP-17 DMs and Marmot Welcomes/recovery so signers never re-decrypt).
pub(super) enum GiftWrapCacheEntry {
    Unwrapped(crate::stores::signer::UnwrappedGiftWithRaw),
    PermanentFailure(String),
    RetryableFailure {
        attempts: u8,
        next_retry_at: Instant,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PersistedUnwrapEntry {
    wrap_id: String,
    sender_hex: String,
    rumor_json: String,
    rumor_ts: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PersistedUnwrapIndex {
    version: u8,
    entries: Vec<PersistedUnwrapEntry>,
}

static DECRYPT_CACHE: OnceLock<Mutex<LruCache<(String, EventId), DecryptResult>>> = OnceLock::new();
static GIFT_WRAP_CACHE: OnceLock<Mutex<LruCache<(String, EventId), GiftWrapCacheEntry>>> =
    OnceLock::new();
static UNWRAP_INDEX_HYDRATED_OWNER: LazyLock<Mutex<Option<String>>> =
    LazyLock::new(|| Mutex::new(None));

pub(super) fn get_decrypt_cache() -> &'static Mutex<LruCache<(String, EventId), DecryptResult>> {
    DECRYPT_CACHE.get_or_init(|| {
        Mutex::new(LruCache::new(
            NonZeroUsize::new(MAX_DECRYPT_CACHE_SIZE).unwrap(),
        ))
    })
}

pub(super) fn get_gift_wrap_cache() -> &'static Mutex<LruCache<(String, EventId), GiftWrapCacheEntry>> {
    GIFT_WRAP_CACHE.get_or_init(|| {
        Mutex::new(LruCache::new(
            NonZeroUsize::new(MAX_GIFT_WRAP_CACHE_SIZE).unwrap(),
        ))
    })
}

pub(super) fn active_cache_owner() -> String {
    if dioxus::core::Runtime::try_current().is_none() {
        return String::new();
    }
    auth_store::get_pubkey()
        .unwrap_or_default()
        .to_ascii_lowercase()
}

pub(super) fn clear_unwrap_index_hydrated() {
    *UNWRAP_INDEX_HYDRATED_OWNER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = None;
}

fn unwrap_index_storage_key(owner_hex: &str) -> String {
    format!(
        "{UNWRAP_INDEX_STORAGE_PREFIX}{}",
        owner_hex.trim().to_ascii_lowercase()
    )
}

fn unwrap_index_secret_key(owner_hex: &str) -> String {
    format!(
        "{UNWRAP_INDEX_KEY_PREFIX}{}",
        owner_hex.trim().to_ascii_lowercase()
    )
}

fn get_or_create_unwrap_index_key(owner_hex: &str) -> Option<String> {
    let owner = owner_hex.trim().to_ascii_lowercase();
    if owner.is_empty() || !secure_storage::is_distinct_from_plain_storage() {
        return None;
    }
    let key_name = unwrap_index_secret_key(&owner);
    if let Some(existing) = secure_storage::get_secret(&key_name)
        && existing.len() == 64
        && existing.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Some(existing);
    }
    let generated = generate_aes256_key_hex();
    if let Err(err) = secure_storage::set_secret(&key_name, &generated) {
        log::debug!("Unable to persist encrypted DM unwrap index key: {err}");
        return None;
    }
    Some(generated)
}

fn encode_encrypted_unwrap_index(
    entries: &[PersistedUnwrapEntry],
    key_hex: &str,
) -> Result<String, String> {
    let mut bounded = entries.to_vec();
    bounded.sort_compact_by(|a, b| b.rumor_ts.cmp(&a.rumor_ts).then_with(|| a.wrap_id.cmp(&b.wrap_id)));
    bounded.truncate(MAX_UNWRAP_INDEX_ENTRIES);

    loop {
        let payload = PersistedUnwrapIndex {
            version: 1,
            entries: bounded.clone(),
        };
        let plaintext =
            serde_json::to_vec(&payload).map_err(|e| format!("Serialize unwrap index: {e}"))?;
        let (nonce_hex, ciphertext) = encrypt_aes256_gcm_with_key_hex(key_hex, &plaintext)?;
        let encoded = format!(
            "{nonce_hex}:{}",
            base64::engine::general_purpose::STANDARD.encode(&ciphertext)
        );
        if encoded.len() <= MAX_UNWRAP_INDEX_STORAGE_BYTES || bounded.len() <= 1 {
            return Ok(encoded);
        }
        let next_len = (bounded.len() * 3) / 4;
        bounded.truncate(next_len.max(1));
    }
}

fn decode_encrypted_unwrap_index(
    blob: &str,
    key_hex: &str,
) -> Result<Vec<PersistedUnwrapEntry>, String> {
    let (nonce_hex, ct_b64) = blob
        .split_once(':')
        .ok_or_else(|| "Malformed encrypted unwrap index envelope".to_string())?;
    let ciphertext = base64::engine::general_purpose::STANDARD
        .decode(ct_b64)
        .map_err(|e| format!("Invalid unwrap index base64: {e}"))?;
    let plaintext = decrypt_aes256_gcm_with_key_hex(key_hex, nonce_hex, &ciphertext)?;
    let parsed: PersistedUnwrapIndex =
        serde_json::from_slice(&plaintext).map_err(|e| format!("Parse unwrap index: {e}"))?;
    if parsed.version != 1 {
        return Err(format!("Unsupported unwrap index version {}", parsed.version));
    }
    Ok(parsed.entries)
}

fn is_indexable_dm_rumor_kind(kind: Kind) -> bool {
    kind == Kind::PrivateDirectMessage
        || kind == Kind::Reaction
        || kind == Kind::EventDeletion
        || kind.as_u16() == KIND_ENCRYPTED_FILE_MESSAGE
}

/// Hydrate the per-account encrypted unwrap index into `GIFT_WRAP_CACHE` once
/// per signed-in session so page reloads on NIP-07 / NIP-46 / NIP-55 signers
/// avoid re-prompting for previously unwrapped DM gift wraps.
///
/// `Phase 0.2`: Only stamps `UNWRAP_INDEX_HYDRATED_OWNER` AFTER secure storage
/// is unlocked and readable (so calling before vault unlock retries cleanly).
/// `W2-P1-14`: Drops expired NIP-40 rumors on hydrate and rewrites/deletes the
/// persisted index when any expired rumors were present.
pub(super) fn hydrate_unwrap_index_for_owner(owner_hex: &str) {
    let owner = owner_hex.trim().to_ascii_lowercase();
    if owner.is_empty() {
        return;
    }
    {
        let hydrated = UNWRAP_INDEX_HYDRATED_OWNER
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if hydrated.as_deref() == Some(owner.as_str()) {
            return;
        }
    }
    if !secure_storage::is_distinct_from_plain_storage() {
        return;
    }
    let storage_key = unwrap_index_storage_key(&owner);
    let blob_opt = storage::get_string(&storage_key);
    let key_opt = secure_storage::get_secret(&unwrap_index_secret_key(&owner));
    let Some(key_hex) = key_opt else {
        // If an encrypted index blob exists on disk while the vault key is not
        // yet readable (vault locked / not yet hydrated), leave
        // `UNWRAP_INDEX_HYDRATED_OWNER` unset so we retry once unlocked.
        if blob_opt.is_none() {
            *UNWRAP_INDEX_HYDRATED_OWNER
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(owner);
        }
        return;
    };
    *UNWRAP_INDEX_HYDRATED_OWNER
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(owner.clone());
    let Some(blob) = blob_opt else {
        return;
    };
    let Ok(entries) = decode_encrypted_unwrap_index(&blob, &key_hex) else {
        log::debug!("Discarding unreadable encrypted DM unwrap index for {owner}");
        let _ = storage::delete(&storage_key);
        return;
    };

    let now = crate::platform::timestamp::now_secs();
    let mut cache = get_gift_wrap_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut restored = 0usize;
    let mut skipped_expired = false;
    for entry in entries {
        let Ok(wrap_id) = EventId::from_hex(&entry.wrap_id) else {
            continue;
        };
        let Ok(sender) = PublicKey::from_hex(&entry.sender_hex) else {
            continue;
        };
        let Ok(rumor) = serde_json::from_str::<UnsignedEvent>(&entry.rumor_json) else {
            continue;
        };
        if !is_indexable_dm_rumor_kind(rumor.kind) {
            continue;
        }
        if nostrblue_protocol::event::tags_expired_at(&rumor.tags, now) {
            skipped_expired = true;
            continue;
        }
        let key = (owner.clone(), wrap_id);
        if cache.peek(&key).is_none() {
            cache.put(
                key,
                GiftWrapCacheEntry::Unwrapped(crate::stores::signer::UnwrappedGiftWithRaw {
                    unwrapped: nostr::nips::nip59::UnwrappedGift { sender, rumor },
                    seal_json: String::new(),
                    rumor_json: entry.rumor_json,
                }),
            );
            restored += 1;
        }
    }
    drop(cache);
    if skipped_expired {
        persist_unwrap_index_for_owner(&owner);
    }
    if restored > 0 {
        log::debug!("Hydrated {restored} cached DM unwrap(s) from encrypted index");
    }
}

/// Purge expired NIP-40 rumors from `GIFT_WRAP_CACHE` and rewrite (or delete if
/// empty) the encrypted persisted unwrap index (`W2-P1-14`).
pub(super) fn prune_expired_gift_wrap_cache(now_secs: u64) -> usize {
    let mut expired_keys: Vec<(String, EventId)> = Vec::new();
    let mut touched_owners: HashSet<String> = HashSet::new();
    {
        let mut cache = get_gift_wrap_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for (k, val) in cache.iter() {
            if let GiftWrapCacheEntry::Unwrapped(raw) = val
                && nostrblue_protocol::event::tags_expired_at(&raw.unwrapped.rumor.tags, now_secs)
            {
                expired_keys.push(k.clone());
                touched_owners.insert(k.0.clone());
            }
        }
        for k in &expired_keys {
            let _ = cache.pop(k);
        }
    }
    for owner in touched_owners {
        persist_unwrap_index_for_owner(&owner);
    }
    expired_keys.len()
}

/// Persist the newest non-expired DM/reaction entries in `GIFT_WRAP_CACHE` for
/// `owner_hex` to an AES-256-GCM encrypted per-account index (using a key held
/// strictly in `platform::secure_storage`), deleting the persisted index blob
/// if no non-expired entries remain (`W2-P1-14`).
pub(super) fn persist_unwrap_index_for_owner(owner_hex: &str) {
    let owner = owner_hex.trim().to_ascii_lowercase();
    if owner.is_empty() {
        return;
    }
    let Some(key_hex) = get_or_create_unwrap_index_key(&owner) else {
        return;
    };
    let now = crate::platform::timestamp::now_secs();
    let entries: Vec<PersistedUnwrapEntry> = {
        let cache = get_gift_wrap_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        cache
            .iter()
            .filter_map(|((entry_owner, wrap_id), val)| {
                if !entry_owner.eq_ignore_ascii_case(&owner) {
                    return None;
                }
                let GiftWrapCacheEntry::Unwrapped(raw) = val else {
                    return None;
                };
                if !is_indexable_dm_rumor_kind(raw.unwrapped.rumor.kind) {
                    return None;
                }
                if nostrblue_protocol::event::tags_expired_at(&raw.unwrapped.rumor.tags, now) {
                    return None;
                }
                let rumor_json = if !raw.rumor_json.is_empty() {
                    raw.rumor_json.clone()
                } else {
                    match serde_json::to_string(&raw.unwrapped.rumor) {
                        Ok(json) => json,
                        Err(_) => return None,
                    }
                };
                Some(PersistedUnwrapEntry {
                    wrap_id: wrap_id.to_hex(),
                    sender_hex: raw.unwrapped.sender.to_hex(),
                    rumor_json,
                    rumor_ts: raw.unwrapped.rumor.created_at.as_secs(),
                })
            })
            .collect()
    };
    if entries.is_empty() {
        let _ = storage::delete(&unwrap_index_storage_key(&owner));
        return;
    }
    match encode_encrypted_unwrap_index(&entries, &key_hex) {
        Ok(blob) => {
            if let Err(err) = storage::set_string(&unwrap_index_storage_key(&owner), &blob) {
                log::debug!("Failed to save encrypted DM unwrap index: {err}");
            }
        }
        Err(err) => {
            log::debug!("Failed to encrypt DM unwrap index: {err}");
        }
    }
}

/// Unwrap a NIP-59 kind-1059 gift wrap using the shared per-account bounded LRU
/// cache, returning the verified `UnwrappedGift` alongside the exact decrypted
/// `seal_json` and `rumor_json` for zero-double-prompt MDK inbox ingestion.
pub async fn unwrap_gift_wrap_cached_with_raw(
    signer: &dyn crate::stores::signer::BlueSigner,
    wrap: &Event,
) -> Result<crate::stores::signer::UnwrappedGiftWithRaw, String> {
    unwrap_gift_wrap_cached_with_mode(
        signer,
        wrap,
        active_cache_owner(),
        crate::stores::signer::is_active_signer_local(),
    )
    .await
}

async fn unwrap_gift_wrap_cached_with_mode(
    signer: &dyn crate::stores::signer::BlueSigner,
    wrap: &Event,
    owner: String,
    is_local_deterministic: bool,
) -> Result<crate::stores::signer::UnwrappedGiftWithRaw, String> {
    let cache_key = (owner, wrap.id);
    if let Err(reason) = validate_untrusted_dm_ciphertext_len(&wrap.content) {
        let mut cache = get_gift_wrap_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        cache.put(cache_key, GiftWrapCacheEntry::PermanentFailure(reason.clone()));
        return Err(reason);
    }

    let prev_attempts = {
        let mut cache = get_gift_wrap_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = cache.get(&cache_key) {
            match cached {
                GiftWrapCacheEntry::Unwrapped(unwrapped) => return Ok(unwrapped.clone()),
                GiftWrapCacheEntry::PermanentFailure(reason) => return Err(reason.clone()),
                GiftWrapCacheEntry::RetryableFailure {
                    attempts,
                    next_retry_at,
                } => {
                    if *attempts >= MAX_AUTO_DECRYPT_RETRIES {
                        return Err(
                            "Gift wrap unwrap paused after repeated transient signer errors"
                                .to_string(),
                        );
                    }
                    if Instant::now() < *next_retry_at {
                        return Err("Gift wrap unwrap failed, retrying soon".to_string());
                    }
                    *attempts
                }
            }
        } else {
            0
        }
    };

    match crate::stores::signer::unwrap_gift_wrap_typed_with_raw(
        signer,
        wrap,
        is_local_deterministic,
    )
    .await
    {
        Ok(unwrapped) => {
            let mut cache = get_gift_wrap_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            cache.put(cache_key, GiftWrapCacheEntry::Unwrapped(unwrapped.clone()));
            Ok(unwrapped)
        }
        Err(crate::stores::signer::UnwrapError::Permanent(reason)) => {
            let mut cache = get_gift_wrap_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            cache.put(cache_key, GiftWrapCacheEntry::PermanentFailure(reason.clone()));
            Err(reason)
        }
        Err(crate::stores::signer::UnwrapError::Transient(reason)) => {
            let attempts = prev_attempts.saturating_add(1);
            let next_retry_at = Instant::now() + Duration::from_secs(retry_backoff_secs(attempts));
            let mut cache = get_gift_wrap_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            cache.put(
                cache_key,
                GiftWrapCacheEntry::RetryableFailure {
                    attempts,
                    next_retry_at,
                },
            );
            Err(reason)
        }
    }
}

/// Classify whether a DM decryption error can meaningfully be retried by the user.
pub fn is_decrypt_error_retryable(msg: &ConversationMessage, err: &NostrBlueError) -> bool {
    if let ConversationMessage::Nip04 { event } = msg
        && (event.kind != Kind::EncryptedDirectMessage
            || !event.content.contains("?iv=")
            || validate_untrusted_dm_ciphertext_len(&event.content).is_err())
    {
        return false;
    }
    let msg_text = err.to_string();
    !(msg_text.contains("missing IV")
        || msg_text.contains("Unsupported message kind")
        || msg_text.contains("safety limit"))
}

/// Evict any cached failure for `msg` and attempt decryption again immediately.
pub async fn retry_decrypt_dm(msg: &ConversationMessage) -> Result<String, NostrBlueError> {
    if let ConversationMessage::Nip04 { event } = msg {
        let cache_key = (active_cache_owner(), event.id);
        let mut cache = get_decrypt_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        cache.pop(&cache_key);
    }
    decrypt_dm(msg).await
}

/// Decrypt a DM message (supports NIP-04 and NIP-17)
/// NIP-04 results are cached to avoid repeated signer popup spam.
pub async fn decrypt_dm(msg: &ConversationMessage) -> Result<String, NostrBlueError> {
    if let ConversationMessage::Nip17 { rumor, .. } = msg {
        if rumor.kind.as_u16() == KIND_ENCRYPTED_FILE_MESSAGE
            && let Some(meta) = msg.encrypted_file_attachment()
        {
            if let Some(caption) = meta.summary.as_ref().or(meta.alt.as_ref()) {
                return Ok(caption.clone());
            }
            if let Some(ref fname) = meta.filename {
                return Ok(format!("[Encrypted file: {fname}]"));
            }
            return Ok(format!("[Encrypted attachment: {}]", meta.file_type));
        }
        log::debug!("Returning NIP-17 message content from rumor");
        return Ok(rumor.content.clone());
    }
    let ConversationMessage::Nip04 { event } = msg else {
        return Err(NostrBlueError::Other("Invalid message type".to_string()));
    };
    if event.kind != Kind::EncryptedDirectMessage {
        return Err(NostrBlueError::Other(format!(
            "Unsupported message kind: {:?}",
            event.kind
        )));
    }
    if let Err(reason) = validate_untrusted_dm_ciphertext_len(&event.content) {
        let cache_key = (active_cache_owner(), event.id);
        let mut cache = get_decrypt_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        cache.put(cache_key, DecryptResult::PermanentFailure(reason.clone()));
        return Err(NostrBlueError::Other(reason));
    }
    // NIP-04 content always carries an IV. Without one this is not an
    // encrypted message at all — anyone can author a kind-4 event with
    // arbitrary plaintext, and returning it here rendered that plaintext as
    // if it were a decrypted private message from the sender.
    if !event.content.contains("?iv=") {
        return Err(NostrBlueError::Other(
            "Message is not encrypted (missing IV) and was not displayed".to_string(),
        ));
    }
    // Check decrypt cache first (scoped per signed-in account pubkey)
    let cache_key = (active_cache_owner(), event.id);
    let prev_attempts = {
        let mut cache = get_decrypt_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = cache.get(&cache_key) {
            match cached {
                DecryptResult::Success(content) => return Ok(content.clone()),
                DecryptResult::PermanentFailure(reason) => {
                    return Err(NostrBlueError::Other(reason.clone()));
                }
                DecryptResult::RetryableFailure {
                    attempts,
                    next_retry_at,
                } => {
                    if *attempts >= MAX_AUTO_DECRYPT_RETRIES {
                        return Err(NostrBlueError::Other(
                            "Decryption paused after repeated transient signer errors".to_string(),
                        ));
                    }
                    if Instant::now() < *next_retry_at {
                        return Err(NostrBlueError::Other(
                            "Decryption failed, retrying soon".to_string(),
                        ));
                    }
                    *attempts
                }
            }
        } else {
            0
        }
    };
    let my_pubkey = auth_store::get_pubkey().ok_or(NostrBlueError::NotAuthenticated)?;
    let other_pubkey = if event.pubkey.to_string() == my_pubkey {
        event
            .tags
            .iter()
            .find(|tag| tag.kind() == "p")
            .and_then(|tag| tag.content())
            .ok_or(NostrBlueError::Other(
                "No recipient found in sent message".to_string(),
            ))?
            .to_string()
    } else {
        event.pubkey.to_string()
    };
    let other_pk = PublicKey::parse(&other_pubkey)?;
    let is_local = crate::stores::signer::is_active_signer_local();
    let signer = match crate::stores::signer::get_signer() {
        Some(s) => s.as_nostr_signer(),
        None => return Err(NostrBlueError::SignerNotAvailable),
    };
    match signer.nip04_decrypt(&other_pk, &event.content).await {
        Ok(decrypted) => {
            log::debug!("Successfully decrypted NIP-04 message");
            let mut cache = get_decrypt_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            cache.put(cache_key, DecryptResult::Success(decrypted.clone()));
            Ok(decrypted)
        }
        Err(e) => {
            log::error!("Failed to decrypt NIP-04 message: {}", e);
            let err_msg = format!("Failed to decrypt NIP-04 message: {}", e);
            let mut cache = get_decrypt_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if is_local {
                cache.put(cache_key, DecryptResult::PermanentFailure(err_msg.clone()));
            } else {
                let attempts = prev_attempts.saturating_add(1);
                let next_retry_at =
                    Instant::now() + Duration::from_secs(retry_backoff_secs(attempts));
                cache.put(
                    cache_key,
                    DecryptResult::RetryableFailure {
                        attempts,
                        next_retry_at,
                    },
                );
            }
            Err(NostrBlueError::Other(err_msg))
        }
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn validate_untrusted_dm_ciphertext_len_rejects_oversized_payloads() {
        let ok_payload = "a".repeat(MAX_DM_CIPHERTEXT_BYTES);
        assert!(validate_untrusted_dm_ciphertext_len(&ok_payload).is_ok());

        let too_large = "a".repeat(MAX_DM_CIPHERTEXT_BYTES + 1);
        let err = validate_untrusted_dm_ciphertext_len(&too_large)
            .expect_err("oversized DM ciphertext must be rejected before decrypt");
        assert!(err.contains("safety limit"));
    }

    #[test]
    fn encrypted_unwrap_index_round_trips_and_rejects_wrong_key() {
        let key = generate_aes256_key_hex();
        let other_key = generate_aes256_key_hex();
        let entries = vec![
            PersistedUnwrapEntry {
                wrap_id: "aa".repeat(32),
                sender_hex: "11".repeat(32),
                rumor_json: r#"{"kind":14,"content":"hello"}"#.to_string(),
                rumor_ts: 1_700_000_002,
            },
            PersistedUnwrapEntry {
                wrap_id: "bb".repeat(32),
                sender_hex: "22".repeat(32),
                rumor_json: r#"{"kind":14,"content":"older"}"#.to_string(),
                rumor_ts: 1_700_000_001,
            },
        ];

        let blob = encode_encrypted_unwrap_index(&entries, &key).expect("encode index");
        assert!(
            !blob.contains("hello"),
            "encrypted unwrap index must never expose plaintext"
        );
        let decoded = decode_encrypted_unwrap_index(&blob, &key).expect("decode index");
        assert_eq!(decoded, entries);
        assert!(
            decode_encrypted_unwrap_index(&blob, &other_key).is_err(),
            "wrong AES key must fail AEAD authentication"
        );
    }
}

#[cfg(all(test, not(target_arch = "wasm32"), not(feature = "web")))]
mod cache_tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent};
    use nostr::key::Keys;

    #[tokio::test]
    async fn local_keys_decrypt_error_caches_as_permanent_and_external_backs_off() {
        let keys = Keys::generate();
        let other = Keys::generate();
        let bad_wrap = EventBuilder::new(Kind::GiftWrap, "not-valid-nip44-ciphertext")
            .finalize(&other)
            .unwrap();

        let owner_local = format!("test_local_{}", keys.public_key().to_hex());
        let _ = unwrap_gift_wrap_cached_with_mode(&keys, &bad_wrap, owner_local.clone(), true).await;
        {
            let mut cache = get_gift_wrap_cache().lock().unwrap();
            assert!(
                matches!(
                    cache.get(&(owner_local.clone(), bad_wrap.id)),
                    Some(GiftWrapCacheEntry::PermanentFailure(_))
                ),
                "local Keys decrypt failure must cache permanently"
            );
            cache.pop(&(owner_local, bad_wrap.id));
        }

        let owner_ext = format!("test_ext_{}", keys.public_key().to_hex());
        let _ = unwrap_gift_wrap_cached_with_mode(&keys, &bad_wrap, owner_ext.clone(), false).await;
        {
            let mut cache = get_gift_wrap_cache().lock().unwrap();
            assert!(
                matches!(
                    cache.get(&(owner_ext.clone(), bad_wrap.id)),
                    Some(GiftWrapCacheEntry::RetryableFailure { attempts: 1, .. })
                ),
                "external signer decrypt failure must use exponential backoff"
            );
            cache.pop(&(owner_ext, bad_wrap.id));
        }
    }
}
