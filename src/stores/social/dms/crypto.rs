#![allow(unused_imports)]
use super::*;
use crate::error::NostrBlueError;
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::nostr_client::PublishResult;
use crate::stores::{auth_store, nostr_client, relay};
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use dioxus_stores::Store;
use instant::Instant;
use lru::LruCache;
use nostr::nips::nip17;
use nostr::prelude::{Event, EventId, Filter, Kind, PublicKey, Timestamp, UnsignedEvent};
use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const MAX_DECRYPT_CACHE_SIZE: usize = 500;
const MAX_GIFT_WRAP_CACHE_SIZE: usize = 1000;

/// Cached decryption result for NIP-04 messages
pub(super) enum DecryptResult {
    Success(String),
    RetryableFailure(Instant),
}

/// Cached unwrap result for NIP-59 kind-1059 gift wraps (shared between
/// NIP-17 DMs and Marmot kind-444 Welcomes so signers never re-decrypt).
pub(super) enum GiftWrapCacheEntry {
    Unwrapped(nostr::nips::nip59::UnwrappedGift),
    RetryableFailure(Instant),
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
    auth_store::get_pubkey()
        .unwrap_or_default()
        .to_ascii_lowercase()
}

const RETRY_COOLDOWN_SECS: u64 = 10;

/// Unwrap a NIP-59 kind-1059 gift wrap using the shared per-account bounded LRU cache.
///
/// Prevents NIP-07, NIP-46, and NIP-55 signers from being prompted repeatedly
/// for the same gift wrap across DM init, self-sent recovery, live streams,
/// and Marmot Welcome sync.
pub async fn unwrap_gift_wrap_cached(
    signer: &dyn crate::stores::signer::BlueSigner,
    wrap: &Event,
) -> Result<nostr::nips::nip59::UnwrappedGift, String> {
    let cache_key = (active_cache_owner(), wrap.id);
    {
        let mut cache = get_gift_wrap_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = cache.get(&cache_key) {
            match cached {
                GiftWrapCacheEntry::Unwrapped(unwrapped) => return Ok(unwrapped.clone()),
                GiftWrapCacheEntry::RetryableFailure(failed_at) => {
                    if failed_at.elapsed().as_secs() < RETRY_COOLDOWN_SECS {
                        return Err("Gift wrap unwrap failed, retrying soon".to_string());
                    }
                }
            }
        }
    }

    match crate::stores::signer::unwrap_gift_wrap(signer, wrap).await {
        Ok(unwrapped) => {
            let mut cache = get_gift_wrap_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            cache.put(cache_key, GiftWrapCacheEntry::Unwrapped(unwrapped.clone()));
            Ok(unwrapped)
        }
        Err(e) => {
            let mut cache = get_gift_wrap_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            cache.put(cache_key, GiftWrapCacheEntry::RetryableFailure(Instant::now()));
            Err(e)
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
    {
        let mut cache = get_decrypt_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = cache.get(&cache_key) {
            match cached {
                DecryptResult::Success(content) => return Ok(content.clone()),
                DecryptResult::RetryableFailure(failed_at) => {
                    if failed_at.elapsed().as_secs() < RETRY_COOLDOWN_SECS {
                        return Err(NostrBlueError::Other(
                            "Decryption failed, retrying soon".to_string(),
                        ));
                    }
                    // Cooldown expired, fall through to retry
                }
            }
        }
    }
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
            let mut cache = get_decrypt_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            cache.put(cache_key, DecryptResult::RetryableFailure(Instant::now()));
            Err(NostrBlueError::Other(format!(
                "Failed to decrypt NIP-04 message: {}",
                e
            )))
        }
    }
}
