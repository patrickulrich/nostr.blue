//! SSH Keys Service
//!
//! Manages SSH public keys stored as Kind 52 events on Nostr.
//! Used for git authentication operations.
use nostrblue_protocol::CompactSortExt;
use crate::services::git_hosting::relay_routing::{
    fetch_code_events_with_db_merge, publish_code_event,
};
use crate::stores::nostr_client::FetchProfile;
use crate::stores::publish_queue::types::QueueEventType;
use nostr_sdk::prelude::*;

/// SSH public key stored as Kind 52 event
#[derive(Debug, Clone, PartialEq)]
pub struct SshKey {
    pub title: String,
    pub public_key: String,
    pub fingerprint: String,
    pub event_id: String,
    pub created_at: u64,
}

impl SshKey {
    pub fn from_event(event: &Event) -> Option<Self> {
        if event.kind != Kind::Custom(52) {
            return None;
        }
        let title = event
            .tags
            .iter()
            .find_map(|t| {
                let v = t.as_slice();
                if v.len() >= 2 && v[0] == "title" {
                    Some(v[1].to_string())
                } else {
                    None
                }
            })
            .unwrap_or_else(|| "Untitled Key".to_string());
        let fingerprint = event
            .tags
            .iter()
            .find_map(|t| {
                let v = t.as_slice();
                if v.len() >= 2 && v[0] == "fingerprint" {
                    Some(v[1].to_string())
                } else {
                    None
                }
            })
            .unwrap_or_default();
        Some(Self {
            title,
            public_key: event.content.to_string(),
            fingerprint,
            event_id: event.id.to_hex(),
            created_at: event.created_at.as_secs(),
        })
    }
}

/// Fetch SSH keys for a pubkey
pub async fn fetch_ssh_keys(pubkey: &PublicKey) -> Result<Vec<SshKey>, String> {
    let filter = Filter::new()
        .kind(Kind::Custom(52))
        .author(*pubkey)
        .limit(50);
    let events = fetch_code_events_with_db_merge(filter, &[], FetchProfile::Std)
        .await
        .map_err(|e| format!("Failed to fetch SSH keys: {e}"))?;
    let mut keys: Vec<SshKey> = events.iter().filter_map(SshKey::from_event).collect();
    keys.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
    Ok(keys)
}

/// Publish a new SSH public key (Kind 52) with NIP-31 `alt` tag.
pub async fn publish_ssh_key(title: &str, public_key: &str) -> Result<EventId, String> {
    if public_key.contains("PRIVATE KEY") {
        return Err("Private keys must not be uploaded. Please provide a public key only.".into());
    }
    let fingerprint = compute_ssh_fingerprint(public_key)
        .ok_or_else(|| "Invalid SSH public key format".to_string())?;
    let builder = EventBuilder::new(Kind::Custom(52), public_key.trim())
        .tag(Tag::custom("title", [title.trim()]))
        .tag(Tag::custom("fingerprint", [fingerprint]))
        .tag(Tag::custom("alt", [format!("SSH public key: {}", title.trim())]));
    let event = publish_code_event(builder, &[], QueueEventType::GitHosting).await?;
    Ok(event.id)
}

/// Compute an SSH fingerprint from an OpenSSH public key string.
fn compute_ssh_fingerprint(public_key: &str) -> Option<String> {
    use base64::Engine;
    use sha2::Digest;
    let parts: Vec<&str> = public_key.split_whitespace().collect();
    if parts.len() < 2 {
        return None;
    }
    let key_data = base64::engine::general_purpose::STANDARD
        .decode(parts[1])
        .ok()?;
    let hash = sha2::Sha256::digest(&key_data);
    let encoded = base64::engine::general_purpose::STANDARD_NO_PAD.encode(hash);
    Some(format!("SHA256:{encoded}"))
}

/// Delete an SSH key by publishing a NIP-09 deletion event (`e` + `k = 52`)
pub async fn delete_ssh_key(event_id: EventId) -> Result<(), String> {
    use nostr::nips::nip09::EventDeletionRequest;
    let request = EventDeletionRequest::new()
        .id(event_id)
        .reason("SSH key deleted");
    let builder = request
        .into_event_builder()
        .tag(Tag::custom("k", ["52"]));
    publish_code_event(builder, &[], QueueEventType::GitHosting).await?;
    Ok(())
}
