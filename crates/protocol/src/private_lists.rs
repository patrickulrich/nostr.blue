//! NBIP-04 Stealth Encrypted Private Lists (`kind 30078`)
//!
//! Optional zero-metadata-leak private list format complementing interoperable NIP-51 lists.
//! Public relays see only an opaque `kind 30078` event with `["d", "nostr.blue/private-list/<uuid>"]`
//! and `["alt", "Encrypted private list"]`. Title, description, logical `listKind`, and all item tags
//! remain inside the NIP-44 ciphertext addressed to the user's own public key.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Addressable NIP-78 kind carrying encrypted stealth list payloads.
pub const KIND_STEALTH_PRIVATE_LIST: u16 = 30078;

/// Prefix for NBIP-04 Stealth Private List `d` tags.
pub const STEALTH_LIST_D_PREFIX: &str = "nostr.blue/private-list/";

/// Current supported JSON schema version.
pub const STEALTH_LIST_SCHEMA_VERSION: u32 = 1;

/// Plaintext JSON payload encrypted inside `.content` via NIP-44 to self.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StealthPrivateListPayload {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// Logical NIP-51 list kind represented by this stealth list (`30000`, `30002`, `30003`, `30004`, `30015`).
    pub list_kind: u16,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub image: Option<String>,
    /// Verbatim Nostr tag arrays (`["p", hex, relay]`, `["e", id]`, `["t", tag]`, `["relay", url]`, etc.).
    #[serde(default)]
    pub tags: Vec<Vec<String>>,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub updated_at: u64,
    /// Preserves unknown future fields across read -> edit -> write round trips.
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

fn default_schema_version() -> u32 {
    STEALTH_LIST_SCHEMA_VERSION
}

impl StealthPrivateListPayload {
    pub fn new(list_kind: u16, title: String, description: String, now_secs: u64) -> Self {
        Self {
            schema_version: STEALTH_LIST_SCHEMA_VERSION,
            list_kind,
            title,
            description,
            image: None,
            tags: Vec::new(),
            created_at: now_secs,
            updated_at: now_secs,
            extra: BTreeMap::new(),
        }
    }

    /// True if written by a newer client schema version; UI must open read-only to avoid clobbering fields.
    pub fn is_read_only_future_schema(&self) -> bool {
        self.schema_version > STEALTH_LIST_SCHEMA_VERSION
    }
}

/// Construct the canonical `d` tag value for a stealth private list UUID.
pub fn stealth_d_tag(uuid: &str) -> String {
    let trimmed = uuid.trim().trim_start_matches(STEALTH_LIST_D_PREFIX);
    format!("{STEALTH_LIST_D_PREFIX}{trimmed}")
}

/// Extract the UUID suffix from a stealth list `d` tag if it matches NBIP-04.
pub fn extract_stealth_uuid(d_tag: &str) -> Option<&str> {
    d_tag
        .strip_prefix(STEALTH_LIST_D_PREFIX)
        .filter(|s| !s.is_empty())
}

/// Check whether a `d` tag belongs to an NBIP-04 stealth private list.
pub fn is_stealth_list_d_tag(d_tag: &str) -> bool {
    extract_stealth_uuid(d_tag).is_some()
}

/// Parse a decrypted JSON string into a [`StealthPrivateListPayload`].
pub fn parse_stealth_payload(json: &str) -> Result<StealthPrivateListPayload, String> {
    serde_json::from_str::<StealthPrivateListPayload>(json)
        .map_err(|e| format!("Invalid stealth list JSON payload: {e}"))
}

/// Serialize a [`StealthPrivateListPayload`] to canonical JSON for NIP-44 encryption.
pub fn serialize_stealth_payload(payload: &StealthPrivateListPayload) -> Result<String, String> {
    serde_json::to_string(payload)
        .map_err(|e| format!("Failed to serialize stealth list payload: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_and_preserves_unknown_fields() {
        let raw = r#"{
            "schemaVersion": 1,
            "listKind": 30000,
            "title": "Health & Doctors",
            "description": "Private contacts",
            "image": null,
            "tags": [["p", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "wss://relay.example"]],
            "createdAt": 1766380000,
            "updatedAt": 1766380010,
            "futureFlag": true
        }"#;
        let parsed = parse_stealth_payload(raw).expect("valid payload");
        assert!(!parsed.is_read_only_future_schema());
        assert_eq!(parsed.list_kind, 30000);
        assert_eq!(parsed.title, "Health & Doctors");
        assert_eq!(parsed.tags.len(), 1);
        assert_eq!(parsed.extra.get("futureFlag"), Some(&Value::Bool(true)));

        let reencoded = serialize_stealth_payload(&parsed).expect("serialize");
        let reparsed = parse_stealth_payload(&reencoded).expect("reparse");
        assert_eq!(reparsed, parsed);
    }

    #[test]
    fn marks_future_schema_version_read_only() {
        let raw = r#"{"schemaVersion": 2, "listKind": 30003, "title": "Future", "tags": []}"#;
        let parsed = parse_stealth_payload(raw).expect("future schema parses");
        assert!(parsed.is_read_only_future_schema());
    }

    #[test]
    fn stealth_d_tag_helpers_handle_prefix() {
        let d = stealth_d_tag("7c3a9f10-4b2e");
        assert_eq!(d, "nostr.blue/private-list/7c3a9f10-4b2e");
        assert!(is_stealth_list_d_tag(&d));
        assert_eq!(extract_stealth_uuid(&d), Some("7c3a9f10-4b2e"));
        assert!(!is_stealth_list_d_tag("nostr.blue/prefs"));
    }
}
