//! NIP-37: Draft Wraps - Kind 31234
//! NIP-37: Relay List for Private Content - Kind 10013
//!
//! This module provides draft management for articles using NIP-37 compliant
//! encrypted draft storage. Drafts are published to private relays (Kind 10013).
use nostrblue_protocol::CompactSortExt;
use crate::stores::nostr_client;
use dioxus::prelude::*;
use nostr::prelude::{EventBuilder, Filter, Kind, SingleLetterTag, Tag, Timestamp};
use serde::{Deserialize, Serialize};
use std::time::Duration;
/// Kind 31234 - Draft Wraps (NIP-37)
pub const KIND_DRAFT: u16 = 31234;
/// Kind 10013 - Relay List for Private Content (NIP-37)
pub const KIND_PRIVATE_RELAY_LIST: u16 = 10013;
/// Kind 30023 - Long-form Content / Articles (NIP-23)
pub const KIND_LONG_FORM: u16 = 30023;
/// Default expiration for drafts: 90 days
pub const DEFAULT_DRAFT_EXPIRATION_DAYS: u64 = 90;
/// Default private relays if user has none configured
pub const DEFAULT_PRIVATE_RELAYS: &[&str] = &["wss://relay.damus.io", "wss://nos.lol"];
/// Represents an article draft (maps to unsigned Kind 30023 event)
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ArticleDraft {
    pub title: String,
    pub summary: String,
    pub content: String,
    pub identifier: String,
    pub cover_image: String,
    pub hashtags: Vec<String>,
    pub created_at: u64,
    pub updated_at: u64,
}
impl ArticleDraft {
    /// Check if draft has any content worth saving
    pub fn has_content(&self) -> bool {
        !self.title.trim().is_empty() || !self.content.trim().is_empty()
    }
    /// Convert to unsigned Kind 30023 event JSON for encryption
    pub fn to_unsigned_event_json(&self, pubkey: &str) -> Result<String, String> {
        let now = current_timestamp();
        let mut tags: Vec<Vec<String>> = vec![
            vec!["d".to_string(), self.identifier.clone()],
            vec!["title".to_string(), self.title.clone()],
        ];
        if !self.summary.is_empty() {
            tags.push(vec!["summary".to_string(), self.summary.clone()]);
        }
        if !self.cover_image.is_empty() {
            tags.push(vec!["image".to_string(), self.cover_image.clone()]);
        }
        for tag in &self.hashtags {
            if !tag.trim().is_empty() {
                tags.push(vec!["t".to_string(), tag.trim().to_lowercase()]);
            }
        }
        let unsigned_event = serde_json::json!(
            { "kind" : KIND_LONG_FORM, "pubkey" : pubkey, "created_at" : now, "content" :
            self.content, "tags" : tags, }
        );
        serde_json::to_string(&unsigned_event)
            .map_err(|e| format!("Failed to serialize draft event: {}", e))
    }
    /// Parse from unsigned event JSON (after decryption)
    pub fn from_unsigned_event_json(json: &str) -> Result<Self, String> {
        let value: serde_json::Value =
            serde_json::from_str(json).map_err(|e| format!("Failed to parse draft JSON: {}", e))?;
        let content = value
            .get("content")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let created_at = value
            .get("created_at")
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        let tags = value
            .get("tags")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let mut draft = ArticleDraft {
            content,
            created_at,
            updated_at: created_at,
            ..Default::default()
        };
        for tag in tags {
            if let Some(arr) = tag.as_array()
                && arr.len() >= 2 {
                    let key = arr[0].as_str().unwrap_or("");
                    let value = arr[1].as_str().unwrap_or("");
                    match key {
                        "d" => draft.identifier = value.to_string(),
                        "title" => draft.title = value.to_string(),
                        "summary" => draft.summary = value.to_string(),
                        "image" => draft.cover_image = value.to_string(),
                        "t" => draft.hashtags.push(value.to_string()),
                        _ => {}
                    }
                }
        }
        Ok(draft)
    }
}
/// Draft save status for UI feedback
#[derive(Clone, Debug, Default, PartialEq)]
pub enum DraftStatus {
    /// No changes since last save (or new empty draft)
    #[default]
    Clean,
    /// Content has changed, needs saving
    Dirty,
    /// Currently saving to relays
    Saving,
    /// Successfully saved
    Saved { event_id: String, saved_at: u64 },
    /// Save failed
    Error(String),
}
/// A loaded draft with metadata
#[derive(Clone, Debug)]
pub struct LoadedDraft {
    pub draft: ArticleDraft,
}
/// Cached private relay URLs (Kind 10013)
pub static PRIVATE_RELAYS: GlobalSignal<Vec<String>> = Signal::global(Vec::new);
/// Flag indicating if private relays have been loaded
pub static PRIVATE_RELAYS_LOADED: GlobalSignal<bool> = Signal::global(|| false);

/// Forget the cached private-relay list (logout): it belongs to the account
/// and is re-read (kind 10013) on the next login.
pub fn reset() {
    *PRIVATE_RELAYS.write() = Vec::new();
    *PRIVATE_RELAYS_LOADED.write() = false;
}
/// Store the private relay list this module just read or wrote.
fn cache_private_relays(relays: Vec<String>) {
    *PRIVATE_RELAYS.write() = relays;
    *PRIVATE_RELAYS_LOADED.write() = true;
}

/// Read the private relay list (kind 10013, NIP-37): where drafts are
/// published.
///
/// The relay layer's unified own-lists loader reads the same kind into
/// `nip65::OUTBOX_RELAYS`; its result is used when it already has one. Failing
/// that the list is fetched on demand, so a draft is never published against
/// the defaults merely because the post-login load has not finished — and
/// `ensure_private_relays` can then never overwrite a real list with them.
/// The newest version wins (the fetch result is a set, so its first element
/// says nothing about which is newest).
///
/// Decryption goes through the shared NIP-51 codec: public `relay` tags are
/// merged in and a legacy NIP-04 payload is still read.
/// Internal helper distinguishing "no kind-10013 configured (`Ok(None)`)"
/// from "configured list (`Ok(Some(urls))`)" and "fetch/decryption error (`Err`)".
async fn fetch_private_relays_opt() -> Result<Option<Vec<String>>, String> {
    if *PRIVATE_RELAYS_LOADED.read() {
        let relays = PRIVATE_RELAYS.read().clone();
        if !relays.is_empty() {
            return Ok(Some(relays));
        }
    }
    let loaded = crate::stores::relay::nip65::OUTBOX_RELAYS.peek().clone();
    if !loaded.is_empty() {
        cache_private_relays(loaded.clone());
        return Ok(Some(loaded));
    }
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("No signer available".to_string());
    }
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let pubkey = nostr_client::get_cached_pubkey()?;
    crate::stores::relay::wait_for_user_relays(Duration::from_secs(5), "draft_store::get_private_relays").await;
    let filter = Filter::new()
        .author(pubkey)
        .kind(Kind::from(KIND_PRIVATE_RELAY_LIST))
        .limit(5);
    let events = nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(vec![filter]),
        nostr_client::FetchProfile::Ui,
    )
    .await
    .map_err(|e| format!("Failed to fetch private relay list: {}", e))?;
    let Some(event) = events.into_iter().max_by_key(|event| event.created_at) else {
        log::info!("No Kind 10013 found on relays");
        return Ok(None);
    };
    let relays = match crate::stores::relay::nip51_lists::merge_relay_list_event(&event).await {
        crate::stores::relay::nip51_lists::MergedRelayList::Complete(urls) => urls,
        crate::stores::relay::nip51_lists::MergedRelayList::Partial(public) => {
            // A half-read list is neither cached nor treated as empty: the
            // caller sees the failure instead of `ensure_private_relays`
            // republishing defaults over the user's real list.
            return Err(format!(
                "Failed to decrypt private relay list (kind 10013); only {} public relay tag(s) were readable",
                public.len()
            ));
        }
    };
    if relays.is_empty() {
        log::info!("Kind 10013 contains no valid relay URLs");
        return Ok(None);
    }
    log::info!("Loaded {} private relays from Kind 10013", relays.len());
    cache_private_relays(relays.clone());
    Ok(Some(relays))
}

pub async fn get_private_relays() -> Result<Vec<String>, String> {
    Ok(fetch_private_relays_opt()
        .await?
        .unwrap_or_else(default_private_relays))
}
/// Set and publish the private relay list (kind 10013) through the shared
/// NIP-51 publisher: NIP-44-encrypted content and a NIP-31 `alt` tag.
pub async fn set_private_relays(relays: Vec<String>) -> Result<String, String> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let event_id =
        crate::stores::relay::nip65::publish_outbox_relays(relays.clone(), client).await?;
    cache_private_relays(relays);
    Ok(event_id)
}
/// Ensure user has private relays configured, publishing defaults only when no kind 10013 exists.
pub async fn ensure_private_relays() -> Result<Vec<String>, String> {
    match fetch_private_relays_opt().await? {
        Some(relays) if !relays.is_empty() => Ok(relays),
        _ => {
            let defaults = default_private_relays();
            set_private_relays(defaults.clone()).await?;
            Ok(defaults)
        }
    }
}
/// Get default private relays
pub fn default_private_relays() -> Vec<String> {
    DEFAULT_PRIVATE_RELAYS
        .iter()
        .map(|s| s.to_string())
        .collect()
}
/// Fold replaceable NIP-37 kind-31234 events by `(author, d-tag)` keeping the
/// newest version (tie-breaking on lowest `event.id` per NIP-01), and only
/// AFTER folding drop empty-content tombstones.
///
/// Skipping empty-content events before folding would resurrect deleted drafts
/// whenever a slower relay still serves an older non-empty version alongside
/// a newer tombstone.
fn fold_latest_drafts(events: Vec<nostr::event::Event>) -> Vec<(String, nostr::event::Event)> {
    use std::collections::HashMap;
    let mut latest: HashMap<(nostr::key::PublicKey, String), nostr::event::Event> = HashMap::new();
    for event in events {
        let d_tag = event
            .tags
            .iter()
            .find(|t| t.kind() == "d")
            .and_then(|t| t.content().map(|s| s.to_string()))
            .unwrap_or_default();
        let key = (event.pubkey, d_tag);
        let replace = match latest.get(&key) {
            None => true,
            Some(existing) => match event.created_at.cmp(&existing.created_at) {
                std::cmp::Ordering::Greater => true,
                std::cmp::Ordering::Equal => event.id < existing.id,
                std::cmp::Ordering::Less => false,
            },
        };
        if replace {
            latest.insert(key, event);
        }
    }
    latest
        .into_iter()
        .filter(|(_, event)| !event.content.is_empty())
        .map(|((_, d_tag), event)| (d_tag, event))
        .collect()
}

/// Save a generic NIP-37 draft wrap (Kind 31234) for any target event kind.
pub async fn save_generic_draft(
    target_kind: u16,
    identifier: &str,
    unsigned_event_json: &str,
) -> Result<String, String> {
    let signer = crate::stores::signer::get_signer()
        .ok_or("No signer available")?
        .as_nostr_signer();
    let pubkey = nostr_client::get_cached_pubkey()?;
    let private_relays = ensure_private_relays().await?;
    if private_relays.is_empty() {
        return Err("No private relays configured".to_string());
    }
    let encrypted = signer
        .nip44_encrypt(&pubkey, unsigned_event_json)
        .await
        .map_err(|e| format!("Failed to encrypt draft: {}", e))?;
    let expiration = Timestamp::from(
        current_timestamp().saturating_add(DEFAULT_DRAFT_EXPIRATION_DAYS * 24 * 60 * 60),
    );
    let tags = vec![
        Tag::identifier(identifier),
        Tag::custom("k", vec![target_kind.to_string()]),
        Tag::expiration(expiration),
    ];
    let builder = EventBuilder::new(Kind::from(KIND_DRAFT), encrypted).tags(tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign draft event: {}", e))?;
    let event_id = event.id.to_hex();
    let relay_strs: Vec<String> = private_relays.iter().map(|u| u.to_string()).collect();
    crate::stores::publish_queue::enqueue_targeted(
        event,
        crate::stores::publish_queue::types::QueueEventType::Other("draft".to_string()),
        relay_strs,
        std::collections::HashMap::new(),
    )
    .await?;
    log::info!("Draft (kind {}) saved and queued: {}", target_kind, event_id);
    Ok(event_id)
}

/// Save an article draft as Kind 31234 (encrypted, to private relays)
pub async fn save_draft(draft: &ArticleDraft) -> Result<String, String> {
    if !draft.has_content() {
        return Err("Draft has no content to save".to_string());
    }
    let pubkey = nostr_client::get_cached_pubkey()?;
    let unsigned_json = draft.to_unsigned_event_json(&pubkey.to_hex())?;
    save_generic_draft(KIND_LONG_FORM, &draft.identifier, &unsigned_json).await
}
/// Load and decrypt all non-tombstoned NIP-37 drafts (`kind 31234`) matching
/// `target_kind` (`k` tag) for the current user from their kind-10013 private
/// relays (falling back to general READ relays when no private relays connect).
///
/// Returns `(d_tag_identifier, decrypted_payload, event_created_at_secs)`.
pub async fn load_generic_drafts(target_kind: u16) -> Result<Vec<(String, String, u64)>, String> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let signer = crate::stores::signer::get_signer()
        .ok_or("No signer available")?
        .as_nostr_signer();
    let pubkey = nostr_client::get_cached_pubkey()?;
    let private_relays = get_private_relays()
        .await
        .unwrap_or_else(|_| default_private_relays());
    let eph = crate::stores::relay::coverage::connect_ephemeral_relays_guarded(
        &client,
        &private_relays,
    )
    .await;
    let target_urls: Vec<nostr::types::RelayUrl> = eph
        .connected
        .iter()
        .filter_map(|u| nostr::types::RelayUrl::parse(u).ok())
        .collect();
    let filter = Filter::new()
        .author(pubkey)
        .kind(Kind::from(KIND_DRAFT))
        .custom_tag(
            SingleLetterTag::from_char('k').unwrap(),
            target_kind.to_string(),
        );
    let target = if target_urls.is_empty() {
        nostr_client::FetchTarget::Auto(vec![filter])
    } else {
        nostr_client::FetchTarget::Targeted(
            target_urls
                .into_iter()
                .map(|url| (url, vec![filter.clone()]))
                .collect(),
        )
    };
    let events = nostr_client::fetch_with_client(
        &client,
        target,
        nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch drafts: {}", e))?;
    eph.cleanup().await;
    let mut results = Vec::new();
    for (identifier, event) in fold_latest_drafts(events) {
        match signer.nip44_decrypt(&event.pubkey, &event.content).await {
            Ok(decrypted) => results.push((identifier, decrypted, event.created_at.as_secs())),
            Err(e) => {
                log::warn!("Failed to decrypt draft {}: {}", event.id.to_hex(), e);
            }
        }
    }
    Ok(results)
}

/// Load all article drafts (`kind 30023`) for the current user.
pub async fn load_drafts() -> Result<Vec<LoadedDraft>, String> {
    let raw = load_generic_drafts(KIND_LONG_FORM).await?;
    let mut drafts = Vec::new();
    for (identifier, decrypted, _created_at) in raw {
        match ArticleDraft::from_unsigned_event_json(&decrypted) {
            Ok(mut draft) => {
                if draft.identifier.is_empty() {
                    draft.identifier = identifier;
                }
                drafts.push(LoadedDraft { draft });
            }
            Err(e) => {
                log::warn!("Failed to parse draft {}: {}", identifier, e);
            }
        }
    }
    drafts.sort_compact_by_key(|b| std::cmp::Reverse(b.draft.updated_at));
    log::info!("Loaded {} drafts", drafts.len());
    Ok(drafts)
}
/// Delete a generic NIP-37 draft by publishing a newer empty-content tombstone with
/// the matching target `k` tag and NIP-40 expiration.
pub async fn delete_generic_draft(target_kind: u16, identifier: &str) -> Result<(), String> {
    let private_relays = get_private_relays()
        .await
        .unwrap_or_else(|_| default_private_relays());
    let expiration = Timestamp::from(
        current_timestamp().saturating_add(DEFAULT_DRAFT_EXPIRATION_DAYS * 24 * 60 * 60),
    );
    let tags = vec![
        Tag::identifier(identifier),
        Tag::custom("k", vec![target_kind.to_string()]),
        Tag::expiration(expiration),
    ];
    let builder = EventBuilder::new(Kind::from(KIND_DRAFT), "").tags(tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign delete event: {}", e))?;
    let relay_strs: Vec<String> = private_relays.iter().map(|u| u.to_string()).collect();
    crate::stores::publish_queue::enqueue_targeted(
        event,
        crate::stores::publish_queue::types::QueueEventType::Other("draft".to_string()),
        relay_strs,
        std::collections::HashMap::new(),
    )
    .await?;
    log::info!("Draft (kind {}) deleted: {}", target_kind, identifier);
    Ok(())
}

/// Delete a long-form article draft (kind 30023) by publishing a newer empty-content tombstone.
pub async fn delete_draft(identifier: &str) -> Result<(), String> {
    delete_generic_draft(KIND_LONG_FORM, identifier).await
}
/// Get current WASM-compatible timestamp
fn current_timestamp() -> u64 {
    crate::platform::timestamp::now_secs()
}
/// Calculate content hash for dirty state tracking
/// Kept for future draft-level change detection
#[cfg(test)]
pub fn calculate_draft_hash(draft: &ArticleDraft) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    draft.title.hash(&mut hasher);
    draft.summary.hash(&mut hasher);
    draft.content.hash(&mut hasher);
    draft.identifier.hash(&mut hasher);
    draft.cover_image.hash(&mut hasher);
    draft.hashtags.hash(&mut hasher);
    hasher.finish()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_article_draft_default() {
        let draft = ArticleDraft::default();
        assert!(draft.title.is_empty());
        assert!(!draft.has_content());
    }
    #[test]
    fn test_article_draft_has_content() {
        let mut draft = ArticleDraft::default();
        assert!(!draft.has_content());
        draft.title = "Test".to_string();
        assert!(draft.has_content());
        draft.title = String::new();
        draft.content = "Some content".to_string();
        assert!(draft.has_content());
    }
    #[test]
    fn test_draft_status_default() {
        let status = DraftStatus::default();
        assert_eq!(status, DraftStatus::Clean);
    }
    #[test]
    fn test_draft_hash_changes() {
        let mut draft = ArticleDraft::default();
        let hash1 = calculate_draft_hash(&draft);
        draft.title = "Changed".to_string();
        let hash2 = calculate_draft_hash(&draft);
        assert_ne!(hash1, hash2);
    }

    #[test]
    fn test_fold_latest_drafts_suppresses_resurrected_deleted_draft() {
        use nostr::event::FinalizeEvent;
        use nostr::key::Keys;

        let keys = Keys::generate();
        let older_live = EventBuilder::new(Kind::from(KIND_DRAFT), "ciphertext-v1")
            .tags(vec![Tag::identifier("slug-1")])
            .custom_created_at(Timestamp::from(100))
            .finalize(&keys)
            .unwrap();
        let newer_tombstone = EventBuilder::new(Kind::from(KIND_DRAFT), "")
            .tags(vec![Tag::identifier("slug-1")])
            .custom_created_at(Timestamp::from(200))
            .finalize(&keys)
            .unwrap();
        let surviving = EventBuilder::new(Kind::from(KIND_DRAFT), "ciphertext-other")
            .tags(vec![Tag::identifier("slug-2")])
            .custom_created_at(Timestamp::from(150))
            .finalize(&keys)
            .unwrap();

        let folded = fold_latest_drafts(vec![older_live, newer_tombstone, surviving.clone()]);
        assert_eq!(folded.len(), 1);
        assert_eq!(folded[0].0, "slug-2");
        assert_eq!(folded[0].1.id, surviving.id);
    }
}
