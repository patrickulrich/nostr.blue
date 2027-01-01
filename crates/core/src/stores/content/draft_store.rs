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
/// Kind 1 - Short Text Note (NIP-01)
pub const KIND_TEXT_NOTE: u16 = 1;
/// Identifier prefix isolating regular Kind 1 note drafts from scheduled posts (`scheduled-*`).
pub const NOTE_DRAFT_PREFIX: &str = "note-";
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

/// Encrypted NIP-37 cloud draft for a Kind 1 text note (including Composer Power Tools fields).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CloudNoteDraft {
    pub id: String,
    pub content: String,
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default)]
    pub geohash: Option<String>,
    #[serde(default)]
    pub expiration_secs: Option<u64>,
    #[serde(default)]
    pub content_warning: Option<String>,
    #[serde(default)]
    pub is_protected: bool,
    #[serde(default)]
    pub pow_difficulty: u8,
    pub updated_at: u64,
}

impl CloudNoteDraft {
    /// Whether this note draft holds any content or subject worth syncing.
    pub fn has_content(&self) -> bool {
        !self.content.trim().is_empty()
            || self
                .subject
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
    }

    /// Serialize to a NIP-37 compliant unsigned Kind 1 event JSON payload.
    pub fn to_unsigned_event_json(&self, pubkey: &str) -> Result<String, String> {
        let now = if self.updated_at > 0 {
            self.updated_at
        } else {
            current_timestamp()
        };
        let mut tags: Vec<Vec<String>> = Vec::new();
        if let Some(ref subj) = self.subject {
            let trimmed = subj.trim();
            if !trimmed.is_empty() {
                tags.push(vec!["subject".to_string(), trimmed.to_string()]);
            }
        }
        if let Some(ref geo) = self.geohash {
            let trimmed = geo.trim().to_ascii_lowercase();
            if !trimmed.is_empty() {
                tags.push(vec!["g".to_string(), trimmed]);
            }
        }
        if let Some(exp) = self.expiration_secs
            && exp > 0
        {
            tags.push(vec!["expiration".to_string(), exp.to_string()]);
        }
        if let Some(ref cw) = self.content_warning {
            let trimmed = cw.trim();
            if trimmed.is_empty() {
                tags.push(vec!["content-warning".to_string()]);
            } else {
                tags.push(vec!["content-warning".to_string(), trimmed.to_string()]);
            }
        }
        if self.is_protected {
            tags.push(vec!["-".to_string()]);
        }
        if self.pow_difficulty > 0 {
            tags.push(vec![
                "pow-target".to_string(),
                self.pow_difficulty.to_string(),
            ]);
        }
        let unsigned_event = serde_json::json!({
            "kind": KIND_TEXT_NOTE,
            "pubkey": pubkey,
            "created_at": now,
            "content": self.content,
            "tags": tags,
        });
        serde_json::to_string(&unsigned_event)
            .map_err(|e| format!("Failed to serialize note draft event: {e}"))
    }

    /// Parse a decrypted NIP-37 unsigned Kind 1 event JSON payload.
    pub fn from_unsigned_event_json(
        id: &str,
        json: &str,
        event_created_at: u64,
    ) -> Result<Self, String> {
        let value: serde_json::Value = serde_json::from_str(json)
            .map_err(|e| format!("Failed to parse note draft JSON: {e}"))?;
        let content = value
            .get("content")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let created_at = value
            .get("created_at")
            .and_then(|v| v.as_u64())
            .filter(|&ts| ts > 0)
            .unwrap_or(event_created_at);
        let raw_tags = value
            .get("tags")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();

        let mut draft = Self {
            id: id.to_string(),
            content,
            updated_at: created_at,
            ..Default::default()
        };
        for tag in raw_tags {
            let Some(arr) = tag.as_array() else {
                continue;
            };
            let key = arr.first().and_then(|v| v.as_str()).unwrap_or("");
            let val = arr.get(1).and_then(|v| v.as_str()).unwrap_or("");
            match key {
                "subject" if !val.trim().is_empty() => {
                    draft.subject = Some(val.trim().to_string());
                }
                "g" if !val.trim().is_empty() => {
                    // Prefer the longest geohash if a pyramid was stored.
                    let clean = val.trim().to_ascii_lowercase();
                    if draft
                        .geohash
                        .as_ref()
                        .is_none_or(|prev| clean.len() > prev.len())
                    {
                        draft.geohash = Some(clean);
                    }
                }
                "expiration" => {
                    if let Ok(ts) = val.trim().parse::<u64>()
                        && ts > 0
                    {
                        draft.expiration_secs = Some(ts);
                    }
                }
                "content-warning" => {
                    draft.content_warning = Some(val.to_string());
                }
                "-" => {
                    draft.is_protected = true;
                }
                "pow-target" => {
                    if let Ok(bits) = val.trim().parse::<u8>() {
                        draft.pow_difficulty =
                            bits.min(nostrblue_protocol::nip13_policy::MAX_POW_DIFFICULTY);
                    }
                }
                _ => {}
            }
        }
        Ok(draft)
    }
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

/// Namespace a NIP-37 (`kind 31234`) `d`-tag by `target_kind` so drafts for
/// different target event kinds (e.g. article `30023`, wiki `30818`,
/// publication `30040`, custom NIP `30817`, scheduled note `1`) sharing the
/// same slug never collide and overwrite each other on relays.
pub fn namespaced_draft_d_tag(target_kind: u16, identifier: &str) -> String {
    let prefix = format!("{target_kind}:");
    if identifier.starts_with(&prefix) {
        identifier.to_string()
    } else {
        format!("{prefix}{identifier}")
    }
}

/// Strip the `{target_kind}:` namespace prefix (if present) from a `d`-tag to
/// recover the logical draft identifier for callers.
pub fn strip_draft_d_tag_namespace(target_kind: u16, d_tag: &str) -> &str {
    let prefix = format!("{target_kind}:");
    d_tag.strip_prefix(&prefix).unwrap_or(d_tag)
}

/// Resolve personal non-broadcast WRITE relays as an in-memory fallback when
/// the user has not explicitly configured a `kind 10013` private relay list.
/// Never publishes or mutates `kind 10013`.
async fn resolve_personal_write_relays() -> Vec<String> {
    let broadcast: std::collections::HashSet<String> =
        crate::stores::relay::nip65::BROADCAST_RELAYS
            .peek()
            .iter()
            .map(|u| u.trim().trim_end_matches('/').to_ascii_lowercase())
            .collect();
    if let Some(client) = nostr_client::get_client() {
        let write_relays = client
            .relays()
            .with_capabilities(nostr_sdk::relay::RelayCapabilities::WRITE)
            .await;
        let filtered: Vec<String> = write_relays
            .keys()
            .map(|u| u.as_str().trim().trim_end_matches('/').to_string())
            .filter(|u| !broadcast.contains(&u.to_ascii_lowercase()))
            .collect();
        if !filtered.is_empty() {
            return filtered;
        }
    }
    Vec::new()
}

pub async fn get_private_relays() -> Result<Vec<String>, String> {
    match fetch_private_relays_opt().await? {
        Some(relays) if !relays.is_empty() => Ok(relays),
        _ => Ok(resolve_personal_write_relays().await),
    }
}
/// Set and publish the private relay list (kind 10013) through the shared
/// NIP-51 publisher: NIP-44-encrypted content and a NIP-31 `alt` tag.
/// Call ONLY upon explicit user confirmation (e.g. from Settings → Relays).
pub async fn set_private_relays(relays: Vec<String>) -> Result<String, String> {
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let event_id =
        crate::stores::relay::nip65::publish_outbox_relays(relays.clone(), client).await?;
    cache_private_relays(relays);
    Ok(event_id)
}
/// Resolve private relays for NIP-37 draft storage without silently publishing
/// public relays into the user's private `kind 10013` relay list.
///
/// Uses configured `kind 10013` Private Outbox relays when present; otherwise
/// falls back in-memory to personal non-broadcast WRITE relays without creating
/// or modifying `kind 10013`.
pub async fn ensure_private_relays() -> Result<Vec<String>, String> {
    match fetch_private_relays_opt().await? {
        Some(relays) if !relays.is_empty() => Ok(relays),
        _ => {
            let personal = resolve_personal_write_relays().await;
            if personal.is_empty() {
                return Err(
                    "No private relays (kind 10013) or personal write relays configured. Configure Private Outbox relays in Settings → Relays to sync cloud drafts."
                        .to_string(),
                );
            }
            Ok(personal)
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
/// Fold replaceable NIP-37 kind-31234 events by `(author, logical_d_tag)` keeping
/// the newest version (tie-breaking on lowest `event.id` per NIP-01), and only
/// AFTER folding drop empty-content tombstones.
///
/// When `target_kind` is `Some(k)`:
/// - Events carrying a mismatched `k` tag are ignored (defends against relays
///   that do not filter on `#k`).
/// - Both namespaced (`"{k}:{slug}"`) and legacy un-namespaced (`"{slug}"`)
///   `d`-tags fold under the logical `{slug}` so newer namespaced updates and
///   tombstones cleanly supersede legacy drafts without overwriting other kinds.
///
/// Skipping empty-content events before folding would resurrect deleted drafts
/// whenever a slower relay still serves an older non-empty version alongside
/// a newer tombstone.
fn fold_latest_drafts_for_kind(
    events: Vec<nostr::event::Event>,
    target_kind: Option<u16>,
) -> Vec<(String, nostr::event::Event)> {
    use std::collections::HashMap;
    let target_kind_str = target_kind.map(|k| k.to_string());
    let mut latest: HashMap<(nostr::key::PublicKey, String), nostr::event::Event> = HashMap::new();
    for event in events {
        if let Some(ref expected_k) = target_kind_str {
            let event_k = event
                .tags
                .iter()
                .find(|t| t.kind() == "k")
                .and_then(|t| t.content());
            if event_k != Some(expected_k.as_str()) {
                continue;
            }
        }
        let raw_d_tag = event
            .tags
            .iter()
            .find(|t| t.kind() == "d")
            .and_then(|t| t.content().map(|s| s.to_string()))
            .unwrap_or_default();
        let logical_d_tag = match target_kind {
            Some(k) => strip_draft_d_tag_namespace(k, &raw_d_tag).to_string(),
            None => raw_d_tag,
        };
        let key = (event.pubkey, logical_d_tag);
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

#[cfg(test)]
fn fold_latest_drafts(events: Vec<nostr::event::Event>) -> Vec<(String, nostr::event::Event)> {
    fold_latest_drafts_for_kind(events, None)
}

/// Save a generic NIP-37 draft wrap (Kind 31234) for any target event kind.
///
/// The `d`-tag is automatically namespaced as `"{target_kind}:{identifier}"`
/// so drafts for different target kinds sharing the same slug never collide.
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
    let namespaced_id = namespaced_draft_d_tag(target_kind, identifier);
    let tags = vec![
        Tag::identifier(&namespaced_id),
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
    log::info!(
        "Draft (kind {}, d={}) saved and queued: {}",
        target_kind,
        namespaced_id,
        event_id
    );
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
    let private_relays = get_private_relays().await.unwrap_or_default();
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
    for (identifier, event) in fold_latest_drafts_for_kind(events, Some(target_kind)) {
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
    let private_relays = ensure_private_relays().await?;
    let expiration = Timestamp::from(
        current_timestamp().saturating_add(DEFAULT_DRAFT_EXPIRATION_DAYS * 24 * 60 * 60),
    );
    let namespaced_id = namespaced_draft_d_tag(target_kind, identifier);
    let tags = vec![
        Tag::identifier(&namespaced_id),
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
    log::info!("Draft (kind {}) deleted: {}", target_kind, namespaced_id);
    Ok(())
}

/// Delete a long-form article draft (kind 30023) by publishing a newer empty-content tombstone.
pub async fn delete_draft(identifier: &str) -> Result<(), String> {
    delete_generic_draft(KIND_LONG_FORM, identifier).await
}

/// Save a Kind 1 note draft encrypted via NIP-37 (`kind 31234`, `k="1"`, `d="1:note-<id>"`).
pub async fn save_note_draft_nip37(draft: &CloudNoteDraft) -> Result<String, String> {
    if !draft.has_content() {
        return Err("Draft has no content to save".to_string());
    }
    let pubkey = nostr_client::get_cached_pubkey()?;
    let unsigned_json = draft.to_unsigned_event_json(&pubkey.to_hex())?;
    let logical_id = format!("{NOTE_DRAFT_PREFIX}{}", draft.id);
    save_generic_draft(KIND_TEXT_NOTE, &logical_id, &unsigned_json).await
}

/// Load all non-tombstoned Kind 1 note drafts encrypted via NIP-37 (`d="1:note-*"`),
/// strictly ignoring scheduled post drafts (`d="1:scheduled-*"`).
pub async fn load_note_drafts_nip37() -> Result<Vec<CloudNoteDraft>, String> {
    let raw = load_generic_drafts(KIND_TEXT_NOTE).await?;
    let mut drafts = Vec::new();
    for (identifier, decrypted, created_at) in raw {
        let Some(note_id) = identifier.strip_prefix(NOTE_DRAFT_PREFIX) else {
            continue;
        };
        if note_id.is_empty() {
            continue;
        }
        match CloudNoteDraft::from_unsigned_event_json(note_id, &decrypted, created_at) {
            Ok(draft) if draft.has_content() => drafts.push(draft),
            Ok(_) => {}
            Err(e) => {
                log::warn!("Failed to parse NIP-37 note draft {}: {}", note_id, e);
            }
        }
    }
    drafts.sort_compact_by_key(|d| std::cmp::Reverse(d.updated_at));
    Ok(drafts)
}

/// Delete a Kind 1 note draft by publishing an empty-content NIP-37 tombstone.
pub async fn delete_note_draft_nip37(id: &str) -> Result<(), String> {
    let logical_id = format!("{NOTE_DRAFT_PREFIX}{id}");
    delete_generic_draft(KIND_TEXT_NOTE, &logical_id).await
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

    #[test]
    fn test_namespaced_draft_d_tag_prevents_cross_kind_collisions() {
        let article_d = namespaced_draft_d_tag(30023, "bitcoin");
        let wiki_d = namespaced_draft_d_tag(30818, "bitcoin");
        let pub_d = namespaced_draft_d_tag(30040, "bitcoin");
        let nip_d = namespaced_draft_d_tag(30817, "bitcoin");
        let sched_d = namespaced_draft_d_tag(1, "scheduled-abc");

        assert_eq!(article_d, "30023:bitcoin");
        assert_eq!(wiki_d, "30818:bitcoin");
        assert_eq!(pub_d, "30040:bitcoin");
        assert_eq!(nip_d, "30817:bitcoin");
        assert_eq!(sched_d, "1:scheduled-abc");
        // Idempotent when already namespaced.
        assert_eq!(namespaced_draft_d_tag(30818, &wiki_d), "30818:bitcoin");
        assert_eq!(strip_draft_d_tag_namespace(30818, &wiki_d), "bitcoin");
        assert_eq!(strip_draft_d_tag_namespace(30818, "bitcoin"), "bitcoin");
    }

    #[test]
    fn test_fold_latest_drafts_for_kind_isolates_kinds_and_tombstones_legacy() {
        use nostr::event::FinalizeEvent;
        use nostr::key::Keys;

        let keys = Keys::generate();
        let article_ev = EventBuilder::new(Kind::from(KIND_DRAFT), "article-cipher")
            .tags(vec![
                Tag::identifier(namespaced_draft_d_tag(30023, "bitcoin")),
                Tag::custom("k", vec!["30023".to_string()]),
            ])
            .custom_created_at(Timestamp::from(100))
            .finalize(&keys)
            .unwrap();
        let wiki_legacy = EventBuilder::new(Kind::from(KIND_DRAFT), "wiki-legacy-cipher")
            .tags(vec![
                Tag::identifier("bitcoin"),
                Tag::custom("k", vec!["30818".to_string()]),
            ])
            .custom_created_at(Timestamp::from(110))
            .finalize(&keys)
            .unwrap();
        let wiki_tombstone = EventBuilder::new(Kind::from(KIND_DRAFT), "")
            .tags(vec![
                Tag::identifier(namespaced_draft_d_tag(30818, "bitcoin")),
                Tag::custom("k", vec!["30818".to_string()]),
            ])
            .custom_created_at(Timestamp::from(150))
            .finalize(&keys)
            .unwrap();

        let all = vec![article_ev.clone(), wiki_legacy, wiki_tombstone];
        // Article draft survives unaffected by the wiki tombstone for the same slug.
        let articles = fold_latest_drafts_for_kind(all.clone(), Some(30023));
        assert_eq!(articles.len(), 1);
        assert_eq!(articles[0].0, "bitcoin");
        assert_eq!(articles[0].1.id, article_ev.id);

        // Newer namespaced wiki tombstone suppresses the older legacy un-namespaced wiki draft.
        let wikis = fold_latest_drafts_for_kind(all, Some(30818));
        assert!(wikis.is_empty());
    }

    #[test]
    fn test_cloud_note_draft_round_trip_preserves_power_tools() {
        let draft = CloudNoteDraft {
            id: "abc123".to_string(),
            content: "Hello $E = mc^2$".to_string(),
            subject: Some("Physics Update".to_string()),
            geohash: Some("u4pru".to_string()),
            expiration_secs: Some(1_800_000_000),
            content_warning: Some("math".to_string()),
            is_protected: true,
            pow_difficulty: 16,
            updated_at: 1_750_000_000,
        };
        let pk = "a".repeat(64);
        let json = draft.to_unsigned_event_json(&pk).expect("serialize");
        let parsed = CloudNoteDraft::from_unsigned_event_json("abc123", &json, 0).expect("parse");
        assert_eq!(parsed, draft);
        assert_eq!(
            namespaced_draft_d_tag(KIND_TEXT_NOTE, &format!("{NOTE_DRAFT_PREFIX}{}", draft.id)),
            "1:note-abc123"
        );
    }
}
