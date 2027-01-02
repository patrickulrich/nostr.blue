//! NIP-38 General User Statuses (`kind 30315`, `d = "general"`).
//!
//! Aligns with `d = "music"` status handling using `nostr::nips::nip38`
//! (`LiveStatus`, `LiveStatusEvent`, `StatusType::General`), NIP-40
//! `expiration` tags, and O(1) per-pubkey reactive storage via
//! [`GlobalEntityStore`].

use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::nostr_client;
use dioxus::prelude::*;
use nostr::event::{Event, EventBuilder, IntoEventBuilder, Kind};
use nostr::filter::Filter;
use nostr::key::PublicKey;
use nostr::nips::nip38::{LiveStatus, LiveStatusEvent, StatusType};
use nostr::types::Timestamp;
use std::cmp::Reverse;

/// Maximum status text length accepted when publishing a general user status.
pub const MAX_GENERAL_STATUS_CHARS: usize = 160;

/// A parsed, active NIP-38 general user status (`kind 30315`, `d = "general"`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserGeneralStatus {
    pub content: String,
    pub url: Option<String>,
    pub expiration: Option<u64>,
    pub created_at: u64,
}

impl UserGeneralStatus {
    /// Returns `true` if this status has an explicit NIP-40 expiration that has
    /// elapsed at or before `now_secs`.
    pub fn is_expired_at(&self, now_secs: u64) -> bool {
        self.expiration.is_some_and(|exp| exp <= now_secs)
    }
}

/// O(1) per-pubkey reactive cache of NIP-38 general user statuses, keyed by
/// lowercase 64-character hex pubkey.
///
/// Value semantics:
/// - Key absent: not yet fetched.
/// - `Some(None)`: fetched or explicitly cleared; no active status.
/// - `Some(Some(status))`: active status (still re-checked against live clock on read).
pub static USER_GENERAL_STATUSES: GlobalEntityStore<String, Option<UserGeneralStatus>> =
    Global::new(|| EntityMap::new(1_024));

/// Validate an optional external link attached to a NIP-38 general status.
///
/// Strictly requires an absolute `https://` URL with a non-empty host.
pub fn validate_status_https_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = nostrblue_protocol::validation::parse_http_url(trimmed)?;
    if parsed.scheme() != "https" {
        return None;
    }
    match parsed.host_str() {
        Some(host) if !host.is_empty() => Some(trimmed.to_string()),
        _ => None,
    }
}

/// Parse a single `kind 30315` `d = "general"` event into a [`UserGeneralStatus`]
/// at reference timestamp `now_secs`.
///
/// Returns `None` for non-matching kinds/identifiers, empty clear events, or
/// expired statuses (`expiration <= now_secs`).
pub fn parse_general_status_event(event: &Event, now_secs: u64) -> Option<UserGeneralStatus> {
    if event.kind != Kind::UserStatus {
        return None;
    }
    if event.tags.identifier().as_deref() != Some(StatusType::General.as_str()) {
        return None;
    }
    let content = event.content.trim();
    if content.is_empty() {
        return None;
    }
    let expiration = event.tags.expiration().map(|ts| ts.as_secs());
    if expiration.is_some_and(|exp| exp <= now_secs) {
        return None;
    }
    let url = event.tags.iter().find_map(|tag| {
        let slice = tag.as_slice();
        if slice.len() >= 2 && slice[0] == "r" {
            validate_status_https_url(&slice[1])
        } else {
            None
        }
    });
    Some(UserGeneralStatus {
        content: content.to_string(),
        url,
        expiration,
        created_at: event.created_at.as_secs(),
    })
}

/// Resolve the newest `kind 30315` `d = "general"` event across relay responses
/// using NIP-01 replaceable tie-breaking `(created_at, Reverse(id))`, then
/// evaluate empty-content clearing and expiration on that winning event.
///
/// Selecting the newest event *before* dropping empty content ensures a newer
/// clear event (`content = ""`) properly overrides an older non-empty status
/// returned by a lagging relay.
pub fn resolve_latest_general_status(events: &[Event], now_secs: u64) -> Option<UserGeneralStatus> {
    let newest = events
        .iter()
        .filter(|ev| {
            ev.kind == Kind::UserStatus
                && ev.tags.identifier().as_deref() == Some(StatusType::General.as_str())
        })
        .max_by_key(|ev| (ev.created_at, Reverse(ev.id)))?;
    parse_general_status_event(newest, now_secs)
}

/// Build an unsigned NIP-38 general status [`EventBuilder`] (`kind 30315`, `d = "general"`).
pub fn build_general_status_event_builder(
    content: &str,
    url: Option<&str>,
    expiration_timestamp: Option<u64>,
) -> Result<EventBuilder, String> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return Err("Status text cannot be empty".to_string());
    }
    if trimmed.chars().count() > MAX_GENERAL_STATUS_CHARS {
        return Err(format!(
            "Status must be {MAX_GENERAL_STATUS_CHARS} characters or fewer"
        ));
    }
    let validated_url = match url.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(
            validate_status_https_url(raw)
                .ok_or_else(|| "Status link must be a valid https:// URL".to_string())?,
        ),
        None => None,
    };
    let status = LiveStatus {
        status_type: StatusType::General,
        expiration: expiration_timestamp.map(Timestamp::from),
        reference: validated_url,
    };
    Ok(LiveStatusEvent::new(status, trimmed).into_event_builder())
}

/// Build an unsigned NIP-38 clear-status [`EventBuilder`] (`kind 30315`, `d = "general"`, empty content).
pub fn build_clear_general_status_event_builder() -> EventBuilder {
    let status = LiveStatus::new(StatusType::General);
    LiveStatusEvent::new(status, "").into_event_builder()
}

/// Read the cached general status for `pubkey_hex` with O(1) per-pubkey reactivity,
/// automatically hiding any cached entry whose expiration has elapsed.
pub fn get_general_status_tracked(pubkey_hex: &str) -> Option<UserGeneralStatus> {
    dioxus::core::Runtime::try_current()?;
    let key = pubkey_hex.trim().to_ascii_lowercase();
    let now = crate::platform::timestamp::now_secs();
    USER_GENERAL_STATUSES
        .resolve()
        .get_tracked(&key)
        .flatten()
        .filter(|status| !status.is_expired_at(now))
}

/// Clear all cached user general statuses (called on logout/account switch).
pub fn reset_user_statuses() {
    if dioxus::core::Runtime::try_current().is_some() {
        USER_GENERAL_STATUSES.resolve().clear_entries();
    }
}

/// Fetch the active NIP-38 general status (`kind 30315`, `d = "general"`) for `pubkey_hex`
/// via [`nostr_client::fetch`] and update [`USER_GENERAL_STATUSES`].
pub async fn fetch_general_status(pubkey_hex: &str) -> Result<Option<UserGeneralStatus>, String> {
    let pk = PublicKey::parse(pubkey_hex.trim())
        .map_err(|e| format!("Invalid pubkey for user status: {e}"))?;
    let normalized_hex = pk.to_hex();
    let filter = Filter::new()
        .kind(Kind::UserStatus)
        .author(pk)
        .identifier(StatusType::General.as_str())
        .limit(5);
    let events = nostr_client::fetch(filter, nostr_client::FetchProfile::Ui)
        .await
        .map_err(|e| format!("Failed to fetch user status: {e}"))?;
    let now = crate::platform::timestamp::now_secs();
    let resolved = resolve_latest_general_status(&events, now);
    if dioxus::core::Runtime::try_current().is_some() {
        USER_GENERAL_STATUSES
            .resolve()
            .insert_entry(normalized_hex, resolved.clone());
    }
    Ok(resolved)
}

/// Publish a NIP-38 general user status (`kind 30315`, `d = "general"`).
///
/// * `content` - Non-empty status text (up to [`MAX_GENERAL_STATUS_CHARS`] chars).
/// * `url` - Optional external `https://` link stored in an `r` tag.
/// * `expiration_secs` - Optional lifetime in seconds from now (`None` = never expires).
pub async fn publish_general_status(
    content: String,
    url: Option<String>,
    expiration_secs: Option<u64>,
) -> Result<UserGeneralStatus, String> {
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("No signer attached. Sign in to update your status.".to_string());
    }
    let now = crate::platform::timestamp::now_secs();
    let expiration_ts = expiration_secs
        .filter(|&secs| secs > 0)
        .map(|secs| now.saturating_add(secs));
    let builder = build_general_status_event_builder(&content, url.as_deref(), expiration_ts)?;
    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Profile,
    )
    .await
    .map_err(|e| format!("Failed to publish user status: {e}"))?;
    let author_hex = event.pubkey.to_hex();
    let validated_url = url.as_deref().and_then(validate_status_https_url);
    let status = UserGeneralStatus {
        content: content.trim().to_string(),
        url: validated_url,
        expiration: expiration_ts,
        created_at: event.created_at.as_secs(),
    };
    if dioxus::core::Runtime::try_current().is_some() {
        USER_GENERAL_STATUSES
            .resolve()
            .insert_entry(author_hex, Some(status.clone()));
    }
    Ok(status)
}

/// Clear the signed-in user's NIP-38 general status by publishing an empty-content
/// `kind 30315` event with `d = "general"`.
pub async fn clear_general_status() -> Result<(), String> {
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("No signer attached. Sign in to clear your status.".to_string());
    }
    let builder = build_clear_general_status_event_builder();
    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Profile,
    )
    .await
    .map_err(|e| format!("Failed to clear user status: {e}"))?;
    let author_hex = event.pubkey.to_hex();
    if dioxus::core::Runtime::try_current().is_some() {
        USER_GENERAL_STATUSES
            .resolve()
            .insert_entry(author_hex, None);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{FinalizeEvent, Tag};
    use nostr::key::Keys;

    #[test]
    fn parses_active_general_status_with_https_url_and_expiration() {
        let keys = Keys::generate();
        let builder = build_general_status_event_builder(
            "  Shipping NIP-38 statuses  ",
            Some("https://nostr.blue/nips"),
            Some(2_000),
        )
        .expect("valid builder");
        let ev = builder
            .custom_created_at(Timestamp::from(1_500))
            .finalize(&keys)
            .expect("signed event");

        let parsed = parse_general_status_event(&ev, 1_999).expect("active status");
        assert_eq!(parsed.content, "Shipping NIP-38 statuses");
        assert_eq!(parsed.url.as_deref(), Some("https://nostr.blue/nips"));
        assert_eq!(parsed.expiration, Some(2_000));
        assert_eq!(parsed.created_at, 1_500);
        assert!(!parsed.is_expired_at(1_999));
        assert!(parsed.is_expired_at(2_000));
    }

    #[test]
    fn ignores_expired_empty_and_non_general_statuses() {
        let keys = Keys::generate();

        // Expired at boundary (expiration == now_secs) and past expiration
        let expiring = build_general_status_event_builder("Busy", None, Some(1_000))
            .unwrap()
            .custom_created_at(Timestamp::from(900))
            .finalize(&keys)
            .unwrap();
        assert!(parse_general_status_event(&expiring, 1_000).is_none());
        assert!(parse_general_status_event(&expiring, 1_001).is_none());
        assert!(parse_general_status_event(&expiring, 999).is_some());

        // Clear status (empty content)
        let cleared = build_clear_general_status_event_builder()
            .custom_created_at(Timestamp::from(1_100))
            .finalize(&keys)
            .unwrap();
        assert!(parse_general_status_event(&cleared, 1_100).is_none());

        // Music status (`d = "music"`) must not bleed into general status
        let music = LiveStatusEvent::new(LiveStatus::new(StatusType::Music), "Track - Artist")
            .into_event_builder()
            .custom_created_at(Timestamp::from(1_200))
            .finalize(&keys)
            .unwrap();
        assert!(parse_general_status_event(&music, 1_200).is_none());
    }

    #[test]
    fn newer_clear_event_supersedes_older_active_status() {
        let keys = Keys::generate();
        let active_old = build_general_status_event_builder("Working", None, None)
            .unwrap()
            .custom_created_at(Timestamp::from(500))
            .finalize(&keys)
            .unwrap();
        let clear_new = build_clear_general_status_event_builder()
            .custom_created_at(Timestamp::from(600))
            .finalize(&keys)
            .unwrap();

        assert_eq!(
            resolve_latest_general_status(&[active_old.clone(), clear_new], 700),
            None
        );

        let newer_active = build_general_status_event_builder("Back online", None, None)
            .unwrap()
            .custom_created_at(Timestamp::from(650))
            .finalize(&keys)
            .unwrap();
        let resolved =
            resolve_latest_general_status(&[active_old, newer_active], 700).expect("active");
        assert_eq!(resolved.content, "Back online");
    }

    #[test]
    fn validates_strict_https_urls_on_build_and_parse() {
        assert_eq!(
            validate_status_https_url("https://example.com/status"),
            Some("https://example.com/status".to_string())
        );
        assert_eq!(validate_status_https_url("http://example.com"), None);
        assert_eq!(validate_status_https_url("javascript:alert(1)"), None);
        assert_eq!(validate_status_https_url("nostr:npub1abc"), None);
        assert_eq!(validate_status_https_url("   "), None);

        assert!(
            build_general_status_event_builder("Hi", Some("http://insecure.example"), None)
                .is_err()
        );
        assert!(build_general_status_event_builder("   ", None, None).is_err());

        // Incoming event with non-https `r` tag preserves text while stripping unsafe URL.
        let keys = Keys::generate();
        let ev = EventBuilder::new(Kind::UserStatus, "Reading")
            .tags(vec![
                Tag::identifier("general"),
                Tag::custom("r", vec!["javascript:alert(1)".to_string()]),
            ])
            .custom_created_at(Timestamp::from(100))
            .finalize(&keys)
            .unwrap();
        let parsed = parse_general_status_event(&ev, 100).expect("status text kept");
        assert_eq!(parsed.content, "Reading");
        assert_eq!(parsed.url, None);
    }
}
