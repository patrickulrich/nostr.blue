#![allow(unused_imports)]
use super::*;
use crate::error::NostrBlueError;
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::nostr_client::PublishResult;
use crate::stores::{auth_store, nostr_client, relay};
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use dioxus_stores::Store;
use universal_time::Instant;
use lru::LruCache;
use nostr::nips::nip17;
use nostr::prelude::{Event, EventId, Filter, Kind, PublicKey, Timestamp, UnsignedEvent};
use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const MAX_DECRYPT_CACHE_SIZE: usize = 500;
const MAX_GIFT_WRAP_CACHE_SIZE: usize = 1000;
const MAX_AUTO_DECRYPT_RETRIES: u8 = 3;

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
/// NIP-17 DMs and Marmot kind-444 Welcomes so signers never re-decrypt).
pub(super) enum GiftWrapCacheEntry {
    Unwrapped(nostr::nips::nip59::UnwrappedGift),
    PermanentFailure(String),
    RetryableFailure {
        attempts: u8,
        next_retry_at: Instant,
    },
}

static DECRYPT_CACHE: OnceLock<Mutex<LruCache<(String, EventId), DecryptResult>>> = OnceLock::new();
static GIFT_WRAP_CACHE: OnceLock<Mutex<LruCache<(String, EventId), GiftWrapCacheEntry>>> =
    OnceLock::new();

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

/// Clear a transient retry backoff entry so an explicit user "Retry decrypt"
/// action can immediately re-attempt unwrapping `wrap_id`.
#[allow(dead_code)]
pub fn clear_gift_wrap_retry_cooldown(wrap_id: &EventId) {
    let cache_key = (active_cache_owner(), *wrap_id);
    let mut cache = get_gift_wrap_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if matches!(cache.peek(&cache_key), Some(GiftWrapCacheEntry::RetryableFailure { .. })) {
        cache.pop(&cache_key);
    }
}

/// Unwrap a NIP-59 kind-1059 gift wrap using the shared per-account bounded LRU cache.
///
/// Prevents NIP-07, NIP-46, and NIP-55 signers from being prompted repeatedly
/// for the same gift wrap across DM init, live streams, and Marmot Welcome sync.
/// Structural/cryptographic errors (and local deterministic `Keys` decrypt
/// errors) are cached permanently; external-signer transient failures back off
/// exponentially (`10s -> 60s -> 5m -> 30m`, capped at 3 automatic retries).
pub async fn unwrap_gift_wrap_cached(
    signer: &dyn crate::stores::signer::BlueSigner,
    wrap: &Event,
) -> Result<nostr::nips::nip59::UnwrappedGift, String> {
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
) -> Result<nostr::nips::nip59::UnwrappedGift, String> {
    let cache_key = (owner, wrap.id);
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

    match crate::stores::signer::unwrap_gift_wrap_typed(signer, wrap, is_local_deterministic).await {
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


/// Decrypt a DM message (supports NIP-04 and NIP-17)
/// NIP-04 results are cached to avoid repeated signer popup spam.
pub async fn decrypt_dm(msg: &ConversationMessage) -> Result<String, NostrBlueError> {
    if let ConversationMessage::Nip17 { rumor, .. } = msg {
        if rumor.kind.as_u16() == nostrblue_protocol::nip17_media::KIND_ENCRYPTED_FILE_MESSAGE
            && let Some(meta) = msg.encrypted_file_attachment() {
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
